//! Asks each node on the list how it's doing, once a minute, and compares its ledger with ours.
//!
//! The addresses come from strangers, so this only ever connects to public addresses over https,
//! follows no redirects, and reads little.

use crate::guard::is_public;
use crate::App;
use hivedex_nft::NodeEntry;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(60);
const MAX_ANSWER: usize = 64 << 10;
/// Our own public address is checked under this name. It can't be a Hive account.
pub const OURS: &str = "(archive)";

#[derive(Debug, Clone, Default, Serialize)]
pub struct Check {
    pub online: bool,
    /// How long it took to answer, in milliseconds, from this server.
    pub ms: u64,
    pub version: Option<String>,
    /// It's a HiveDEX node that keeps the NFT ledger too, not a node of ours.
    pub inside_hivedex: bool,
    pub synced_block: Option<u64>,
    pub blocks_behind: Option<u64>,
    /// Whether it worked out the same ledger as we did, at `compared_block`.
    pub matches: Option<bool>,
    pub compared_block: Option<u64>,
}

impl Check {
    /// Up, level with Hive, and with the same ledger as ours.
    pub fn passed(&self) -> bool {
        self.online && self.matches == Some(true) && self.blocks_behind.is_some_and(|b| b < 100)
    }
}

/// Finds only public addresses, whatever a domain name points to.
struct PublicOnly;
impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let public: Vec<_> = found.filter(|a| is_public(a.ip().to_canonical())).collect();
            if public.is_empty() {
                return Err("no public address".into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

pub fn client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(PublicOnly))
        .https_only(true)
        .no_proxy()
        .user_agent("hivedex-nftd")
        .build()
}

async fn ask(http: &reqwest::Client, url: String) -> Option<Value> {
    let mut res = http.get(url).send().await.ok()?;
    let mut body = Vec::new();
    while let Some(part) = res.chunk().await.ok()? {
        if body.len() + part.len() > MAX_ANSWER {
            return None;
        }
        body.extend_from_slice(&part);
    }
    serde_json::from_slice(&body).ok()
}

async fn check(app: &App, http: &reqwest::Client, url: &str) -> Check {
    let id = app.chain.config().id.as_str();
    let ours = |v: &Value| v["chain"].as_str() == Some(id);
    let started = Instant::now();
    let mut answer = ask(http, format!("{url}/health")).await.filter(ours);
    let mut ms = started.elapsed().as_millis() as u64;
    let mut base = "/v1";
    if answer.is_none() {
        let again = Instant::now();
        answer = ask(http, format!("{url}/v1/nft/status")).await.filter(ours);
        ms = again.elapsed().as_millis() as u64;
        base = "/v1/nft";
    }
    let Some(answer) = answer else { return Check::default() };
    let theirs = answer["synced_block"].as_u64();
    let mut out = Check {
        online: true,
        ms,
        version: answer["version"].as_str().map(|v| v.chars().filter(|c| c.is_ascii_graphic()).take(16).collect()),
        inside_hivedex: base == "/v1/nft",
        synced_block: theirs,
        blocks_behind: theirs.map(|b| app.hive_block.load(Ordering::Relaxed).saturating_sub(b)),
        ..Check::default()
    };
    let Some(block) = theirs.zip(app.chain.synced_block().ok().flatten()).map(|(a, b)| a.min(b)) else { return out };
    let Ok(Some(root)) = app.chain.state_root(block) else { return out };
    let answer = ask(http, format!("{url}{base}/state-root/{block}")).await;
    if let Some(theirs) = answer.as_ref().and_then(|a| a["state_root"].as_str()) {
        out.matches = Some(theirs == root);
        out.compared_block = Some(block);
    }
    out
}

/// Whether this server can't judge others right now: it has no news from Hive, is behind, or can't even
/// reach its own public address.
fn own_is_down(app: &App, has_address: bool, results: &BTreeMap<String, Check>) -> bool {
    let hive = app.hive_block.load(Ordering::Relaxed);
    let synced = app.chain.synced_block().ok().flatten().unwrap_or(0);
    let heard = app.last_progress.lock().unwrap().is_some_and(|t| t.elapsed() < crate::SILENCE);
    !heard || hive.saturating_sub(synced) > 20 || (has_address && !results.get(OURS).is_some_and(Check::passed))
}

/// Checks everyone forever, a few at a time.
pub async fn watch(app: Arc<App>, own: Option<String>) {
    let Ok(http) = client() else { return };
    loop {
        let nodes: Vec<NodeEntry> = app.chain.nodes().unwrap_or_default();
        let mut todo: Vec<_> = nodes.into_iter().map(|n| (n.account, n.url)).collect();
        todo.extend(own.clone().map(|url| (OURS.to_string(), url)));
        let mut results = BTreeMap::new();
        for few in todo.chunks(8) {
            let mut set = tokio::task::JoinSet::new();
            for (account, url) in few.iter().cloned() {
                let (app, http) = (app.clone(), http.clone());
                set.spawn(async move { (account, check(&app, &http, &url).await) });
            }
            while let Some(done) = set.join_next().await {
                results.extend(done);
            }
        }
        // When the trouble is on our side, nobody else is marked down for it.
        if !own_is_down(&app, own.is_some(), &results) {
            let passed = results.iter().filter(|(name, _)| *name != OURS).map(|(name, c)| (name.as_str(), c.passed()));
            let mut uptime = app.uptime.lock().unwrap();
            uptime.record(crate::uptime::today(), passed);
            uptime.save(&app.dir);
        }
        *app.checks.lock().unwrap() = Some((Instant::now(), results));
        tokio::time::sleep(EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Json, Router};
    use hivedex_nft::{ChainConfig, HivedexLedger, NftChain, NoTokens};
    use hivedex_protocol::HiveBlock;
    use serde_json::json;

    const FROM: u64 = 5_000;

    /// A node that has read three empty blocks.
    fn node(dir: &std::path::Path, salt: &str) -> Arc<App> {
        let chain = NftChain::open(dir.join("n.redb"), ChainConfig::testnet(FROM)).unwrap();
        for n in FROM..FROM + 3 {
            let (block_id, previous) = (format!("{salt}{n}"), format!("{salt}{}", n - 1));
            let (timestamp, witness) = (String::new(), String::new());
            chain.apply_block(&HiveBlock { block_num: n, block_id, previous, timestamp, witness, transactions: vec![] }, &NoTokens).unwrap();
        }
        Arc::new(App {
            chain,
            ledger: HivedexLedger::open(dir.join("t.redb"), FROM).unwrap(),
            hive_block: (FROM + 12).into(),
            last_progress: Default::default(),
            dir: dir.into(),
            public_url: None,
            checks: Default::default(),
            uptime: Default::default(),
            downloads: Arc::new(tokio::sync::Semaphore::new(1)),
        })
    }

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let service = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, service).await });
        url
    }

    #[tokio::test]
    async fn each_kind_of_node_is_told_apart() {
        let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let ours = node(dirs[0].path(), "a");
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        let same = check(&ours, &http, &serve(crate::routes(node(dirs[1].path(), "a"))).await).await;
        assert_eq!((same.online, same.matches, same.compared_block, same.blocks_behind), (true, Some(true), Some(FROM + 2), Some(10)));
        assert_eq!((same.version.as_deref(), same.inside_hivedex), (Some(env!("CARGO_PKG_VERSION")), false));

        let other = check(&ours, &http, &serve(crate::routes(node(dirs[2].path(), "b"))).await).await;
        assert_eq!((other.online, other.matches), (true, Some(false)));

        // A HiveDEX node that keeps the NFT ledger too.
        let root = ours.chain.state_root(FROM + 1).unwrap().unwrap();
        let inside = Router::new()
            .route("/health", get(|| async { Json(json!({"ok": true})) }))
            .route("/v1/nft/status", get(|| async { Json(json!({"chain": "hivedex-nft-test", "synced_block": FROM + 1})) }))
            .route(&format!("/v1/nft/state-root/{}", FROM + 1), get(move || async move { Json(json!({"state_root": root})) }));
        let inside = check(&ours, &http, &serve(inside).await).await;
        assert_eq!((inside.online, inside.matches, inside.inside_hivedex), (true, Some(true), true));

        // Something else entirely, a node of another chain, far too much, and nothing at all.
        let other_chain = Router::new().route("/health", get(|| async { Json(json!({"chain": "hivedex-nft", "synced_block": 1})) }));
        let huge = Router::new().route("/health", get(|| async { format!("{{\"chain\":\"hivedex-nft-test\",\"x\":\"{}\"}}", "x".repeat(MAX_ANSWER)) }));
        for not_a_node in [Router::new(), other_chain, huge] {
            assert!(!check(&ours, &http, &serve(not_a_node).await).await.online);
        }
        assert!(!check(&ours, &http, "http://127.0.0.1:9").await.online);
    }

    #[test]
    fn nobody_is_marked_down_for_trouble_on_our_side() {
        let dir = tempfile::tempdir().unwrap();
        let app = node(dir.path(), "a");
        let good = Check { online: true, matches: Some(true), blocks_behind: Some(3), ..Check::default() };
        assert!(good.passed());
        for bad in [Check { online: false, ..good.clone() }, Check { matches: Some(false), ..good.clone() },
            Check { matches: None, ..good.clone() }, Check { blocks_behind: Some(100), ..good.clone() }] {
            assert!(!bad.passed());
        }
        let seen = |c: &Check| BTreeMap::from([(OURS.to_string(), c.clone())]);
        assert!(own_is_down(&app, true, &seen(&good)), "no news from Hive yet");
        *app.last_progress.lock().unwrap() = Some(Instant::now());
        assert!(!own_is_down(&app, true, &seen(&good)));
        assert!(own_is_down(&app, true, &seen(&Check::default())), "our own address doesn't answer");
        assert!(!own_is_down(&app, false, &BTreeMap::new()));
        app.hive_block.store(FROM + 100, Ordering::Relaxed);
        assert!(own_is_down(&app, true, &seen(&good)), "we're behind");
    }

    #[tokio::test]
    async fn a_name_that_points_inside_is_refused() {
        let found = PublicOnly.resolve("localhost".parse().unwrap()).await;
        assert!(found.is_err());
        let http = client().unwrap();
        assert!(ask(&http, "https://localhost:8095/health".into()).await.is_none());
        assert!(ask(&http, "http://example.com/".into()).await.is_none()); // not https
    }
}
