//! hivedex-nftd: follows Hive and answers questions about collections and NFTs.
//! It only reads. It holds no keys and can't post or spend anything.

mod check;
mod guard;
mod uptime;

use axum::body::Body;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{middleware, routing::get, Json, Router};
use guard::{Guard, Internal};
use hivedex_hive_rpc::{validate_node_urls, HiveRpcClient};
use hivedex_nft::{
    check_archive, is_node_url, ArchiveInfo, ChainConfig, ChainError, HivedexLedger, MarketSort, NftChain, ARCHIVE_EVERY,
    TEST_START_BLOCK,
};
use hivedex_protocol::MAINNET_GENESIS_BLOCK;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BATCH: u64 = 20;
/// The token ledger has far more to catch up on, once.
const LEDGER_BATCH: u64 = 50;
const LEDGER_PAUSE: Duration = Duration::from_millis(700);
const POLL: Duration = Duration::from_secs(3);
/// Without news from Hive for this long, the node reports itself unhealthy.
const SILENCE: Duration = Duration::from_secs(120);
const MAX_PAGE: usize = 100;
/// Sorting the market looks at every listing, so a page can't be asked for from arbitrarily deep.
const MAX_OFFSET: usize = 10_000;
const DOWNLOADS_AT_ONCE: usize = 3;

struct App {
    chain: NftChain,
    ledger: HivedexLedger,
    /// Hive's last irreversible block, 0 until Hive has answered.
    hive_block: AtomicU64,
    last_progress: Mutex<Option<Instant>>,
    dir: PathBuf,
    /// This node's own public address, if it has one.
    public_url: Option<String>,
    /// How every node on the list did, and when that was.
    checks: Mutex<Option<(Instant, BTreeMap<String, check::Check>)>>,
    /// How often each of them passed, day by day.
    uptime: Mutex<uptime::Uptime>,
    downloads: Arc<tokio::sync::Semaphore>,
}

impl App {
    fn archive_file(&self) -> PathBuf {
        self.dir.join("archive.txt.gz")
    }
    fn archive_info(&self) -> Option<ArchiveInfo> {
        serde_json::from_slice(&std::fs::read(self.dir.join("archive.json")).ok()?).ok()
    }
    /// Saves the ledger for download. The old file stays until the new one is complete.
    fn save_archive(&self) -> Result<(), ChainError> {
        let new = self.dir.join("archive.new");
        let Some(info) = self.chain.write_archive(std::fs::File::create(&new)?)? else { return Ok(()) };
        std::fs::rename(&new, self.archive_file())?;
        std::fs::write(&new, serde_json::to_vec(&info)?)?;
        std::fs::rename(&new, self.dir.join("archive.json"))?;
        println!("archive saved at block {} fingerprint {}", info.block, info.fingerprint);
        Ok(())
    }
}

fn env(name: &str, default: &str) -> String {
    let value = std::env::var(name).unwrap_or_default();
    if value.trim().is_empty() { default.into() } else { value }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let [_, command, file] = &std::env::args().collect::<Vec<_>>()[..] {
        if command != "check-archive" {
            return Err("the only command is: check-archive FILE".into());
        }
        let info = check_archive(std::fs::File::open(file)?)?;
        println!("complete: {} entries of {} at block {}", info.entries, info.chain, info.block);
        println!("fingerprint {}\nstate root  {}", info.fingerprint, info.state_root);
        return Ok(());
    }
    let hive_nodes: Vec<String> = env("HIVE_API_NODES", "")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    validate_node_urls(&hive_nodes, false)?;
    let dir = env("DATA_DIR", "data");
    std::fs::create_dir_all(&dir)?;
    let chain = NftChain::open(format!("{dir}/nft.redb"), ChainConfig::testnet(TEST_START_BLOCK))?;
    let cfg = chain.config();
    println!("hivedex-nftd {} on {}, starting block {}", env!("CARGO_PKG_VERSION"), cfg.id, cfg.start_block);

    // An archive from before the chain was started over isn't this ledger's.
    if let Ok(old) = std::fs::read(format!("{dir}/archive.json")) {
        if serde_json::from_slice::<ArchiveInfo>(&old).map_or(true, |info| info.block < cfg.start_block) {
            for file in ["archive.json", "archive.txt.gz"] {
                let _ = std::fs::remove_file(format!("{dir}/{file}"));
            }
        }
    }

    // Only a made-up chain for local testing would start anywhere else.
    let genesis = env("HIVEDEX_GENESIS_BLOCK", &MAINNET_GENESIS_BLOCK.to_string()).parse()?;
    let ledger = HivedexLedger::open(format!("{dir}/hivedex-tokens.redb"), genesis)?;
    println!("token ledger is at block {}", ledger.synced_block()?);

    let public_url = Some(env("PUBLIC_URL", "")).filter(|u| !u.is_empty());
    if public_url.as_deref().is_some_and(|u| !is_node_url(u)) {
        return Err("PUBLIC_URL must look like https://nft.example.com, with nothing after it".into());
    }
    let app = Arc::new(App {
        chain,
        ledger,
        hive_block: AtomicU64::new(0),
        last_progress: Mutex::default(),
        uptime: Mutex::new(uptime::Uptime::load(std::path::Path::new(&dir))),
        dir: dir.into(),
        public_url: public_url.clone(),
        checks: Mutex::default(),
        downloads: Arc::new(tokio::sync::Semaphore::new(DOWNLOADS_AT_ONCE)),
    });
    if env("CHECK_NODES", "false") == "true" {
        tokio::spawn(check::watch(app.clone(), public_url));
    }
    let listener = tokio::net::TcpListener::bind(env("BIND", "127.0.0.1:8095")).await?;
    let hive = Arc::new(HiveRpcClient::new(hive_nodes));
    let follower = tokio::spawn(follow(app.clone(), hive.clone()));
    let tokens = tokio::spawn(follow_tokens(app.clone(), hive, env("HIVEDEX_RPC", "")));
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // Stopping at any moment is safe: each block is saved whole or not at all.
    tokio::select! {
        r = axum::serve(listener, routes(app).into_make_service_with_connect_info::<SocketAddr>()) => r?,
        r = follower => r?,
        r = tokens => r?,
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
    Ok(())
}

/// Reads irreversible blocks forever. The Hive client only accepts blocks that at least two
/// Hive servers agree on.
async fn follow(app: Arc<App>, hive: Arc<HiveRpcClient>) {
    let mut last_error = String::new();
    loop {
        match step(&app, &hive).await {
            Ok(caught_up) => {
                *app.last_progress.lock().unwrap() = Some(Instant::now());
                if !last_error.is_empty() {
                    println!("working again");
                    last_error.clear();
                }
                if !caught_up {
                    continue;
                }
            }
            Err(e) => {
                let e = e.to_string();
                if e != last_error {
                    println!("will retry: {e}");
                    last_error = e;
                }
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

async fn step(app: &Arc<App>, hive: &HiveRpcClient) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let next = match app.chain.synced_block()? {
        Some(block) => block + 1,
        None => app.chain.config().start_block,
    };
    let mut target = app.hive_block.load(Ordering::Relaxed);
    if target < next {
        let latest = hive.get_dynamic_global_properties().await?.last_irreversible_block_num;
        target = app.hive_block.fetch_max(latest, Ordering::Relaxed).max(latest);
    }
    if target < next {
        if !app.archive_file().exists() {
            // The first one doesn't wait for the daily block.
            let worker = app.clone();
            tokio::task::spawn_blocking(move || worker.save_archive()).await??;
        }
        return Ok(true);
    }
    let count = (target - next + 1).min(BATCH) as u32;
    let blocks = hive.get_block_range(next, count).await?;
    let worker = app.clone();
    tokio::task::spawn_blocking(move || {
        blocks.iter().try_for_each(|b| {
            let root = worker.chain.apply_block(b, &worker.ledger)?;
            if b.block_num % 1_000 == 0 {
                println!("block {} root {root}", b.block_num);
            }
            if b.block_num % ARCHIVE_EVERY == 0 && target - b.block_num < ARCHIVE_EVERY {
                // A full disk must not stop the ledger.
                worker.save_archive().unwrap_or_else(|e| println!("couldn't save the archive: {e}"));
            }
            Ok::<_, ChainError>(())
        })
    })
    .await??;
    Ok(false)
}

/// Keeps the token ledger level with Hive, on its own, so its long first catch-up holds nothing up.
async fn follow_tokens(app: Arc<App>, hive: Arc<HiveRpcClient>, compare_with: String) {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(8)).build().unwrap_or_default();
    let mut last_error = String::new();
    let mut compared = Instant::now();
    loop {
        match tokens_step(&app, &hive).await {
            Ok(false) => {
                // Unhurried, so public Hive servers don't start refusing this server's other programs.
                tokio::time::sleep(LEDGER_PAUSE).await;
                continue;
            }
            Ok(true) => last_error.clear(),
            Err(e) => {
                let e = e.to_string();
                if e != last_error {
                    println!("token ledger will retry: {e}");
                    last_error = e;
                }
            }
        }
        if !compare_with.is_empty() && compared.elapsed() > Duration::from_secs(60) {
            compared = Instant::now();
            compare(&app, &http, &compare_with).await;
        }
        tokio::time::sleep(POLL).await;
    }
}

async fn tokens_step(app: &Arc<App>, hive: &HiveRpcClient) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let next = app.ledger.synced_block()? + 1;
    let target = app.hive_block.load(Ordering::Relaxed); // the NFT side keeps this fresh
    if target < next {
        return Ok(true);
    }
    let blocks = hive.get_block_range(next, (target - next + 1).min(LEDGER_BATCH) as u32).await?;
    let worker = app.clone();
    tokio::task::spawn_blocking(move || {
        blocks.iter().try_for_each(|b| {
            if b.block_num % 10_000 == 0 {
                println!("token ledger at block {}", b.block_num);
            }
            worker.ledger.apply_block(b)
        })
    })
    .await??;
    Ok(false)
}

/// Checks our token ledger against a HiveDEX node. If they differ, token sales wait.
async fn compare(app: &App, http: &reqwest::Client, node: &str) {
    let Ok(block) = app.ledger.synced_block().map(|b| b.saturating_sub(20)) else { return };
    let Ok(Some(ours)) = app.ledger.state_root(block) else { return };
    let url = format!("{}/v1/state-root/{block}", node.trim_end_matches('/'));
    let Ok(answer) = http.get(url).send().await else { return };
    let Ok(answer) = answer.json::<Value>().await else { return };
    let Some(theirs) = answer["state_root"].as_str() else { return };
    let differs = theirs != ours;
    if differs != app.ledger.disagrees() {
        println!("token ledger {} the HiveDEX node at block {block}", if differs { "DIFFERS FROM" } else { "agrees with" });
    }
    app.ledger.set_disagrees(differs);
}

fn routes(app: Arc<App>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/state-root/{block}", get(state_root))
        .route("/v1/snapshot", get(snapshot))
        .route("/v1/collections", get(collections))
        .route("/v1/collections/{code}", get(collection))
        .route("/v1/collections/{code}/nfts", get(nfts))
        .route("/v1/collections/{code}/templates", get(templates))
        .route("/v1/collections/{code}/templates/{id}", get(template))
        .route("/v1/nfts/{code}/{id}", get(nft))
        .route("/v1/accounts/{account}/nfts", get(owned))
        .route("/v1/market", get(market))
        .route("/v1/activity", get(activity))
        .route("/v1/nodes", get(nodes))
        .route("/v1/archive", get(archive))
        .route("/v1/archive/download", get(download))
        .with_state(app)
        .layer(middleware::from_fn_with_state(Guard::new(), guard::guard))
}

struct Fault(ChainError);
impl From<ChainError> for Fault {
    fn from(e: ChainError) -> Self {
        Fault(e)
    }
}
impl IntoResponse for Fault {
    fn into_response(self) -> Response {
        println!("request failed: {}", self.0);
        let body = json!({"ok": false, "error": "internal error"});
        (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
    }
}
type Reply = Result<Response, Fault>;

fn found(name: &str, value: Option<impl Serialize>) -> Reply {
    Ok(match value {
        Some(v) => Json(json!({"ok": true, name: v})).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({"ok": false, "error": "not found"}))).into_response(),
    })
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    tx: Option<String>,
    account: Option<String>,
    code: Option<String>,
    /// `CODE/ID`
    nft: Option<String>,
    before: Option<u64>,
    offset: Option<usize>,
    /// `new`, `low` or `high`
    sort: Option<String>,
    currency: Option<String>,
}
impl Page {
    fn limit(&self) -> usize {
        self.limit.unwrap_or(50).clamp(1, MAX_PAGE)
    }
}

async fn health(State(app): State<Arc<App>>) -> Reply {
    let cfg = app.chain.config();
    let synced = app.chain.synced_block()?;
    let hive = app.hive_block.load(Ordering::Relaxed);
    let rule = cfg.fee_rule(hive);
    let behind = hive.saturating_sub(synced.unwrap_or(cfg.start_block - 1));
    let heard = app.last_progress.lock().unwrap().is_some_and(|t| t.elapsed() < SILENCE);
    let ledger = app.ledger.synced_block()?;
    let ok = heard && hive > 0 && behind < 100;
    let root = synced.map(|b| app.chain.state_root(b)).transpose()?.flatten();
    let body: Value = json!({
        "ok": ok, "chain": cfg.id, "version": env!("CARGO_PKG_VERSION"), "start_block": cfg.start_block,
        "fee_account": rule.account, "fee_partner": rule.partner, "create_fee_raw": rule.create_fee_raw,
        "sale_fee_bps": cfg.sale_fee_bps, "hold_fee_bps": cfg.hold_fee_bps,
        "token_hold_fee_raw": cfg.token_hold_fee_raw,
        "template_fee_raw": cfg.template_fee_raw, "credits_per_raw": cfg.credits_per_raw, "free_credits": cfg.free_credits,
        "v2_block": cfg.v2_block, "v3_block": cfg.v3_block, "unlimited": hive >= cfg.v3_block, "any_token": hive >= cfg.v2_block,
        "tokens": cfg.tokens.iter().map(|(symbol, decimals)| json!({"symbol": symbol, "decimals": decimals})).collect::<Vec<_>>(),
        "token_ledger": {"synced_block": ledger, "ready": ledger + 100 >= hive && !app.ledger.disagrees(), "disagrees": app.ledger.disagrees()},
        "synced_block": synced, "hive_block": hive, "blocks_behind": behind, "state_root": root,
    });
    let status = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    Ok((status, Json(body)).into_response())
}

async fn state_root(State(app): State<Arc<App>>, Path(block): Path<u64>) -> Reply {
    found("state_root", app.chain.state_root(block)?)
}

/// Reads the whole ledger, so only this server itself may ask. The archive has it for everyone else.
async fn snapshot(State(app): State<Arc<App>>, Extension(internal): Extension<Internal>) -> Reply {
    if !internal.0 {
        return found("fingerprint", None::<()>);
    }
    found("fingerprint", Some(app.chain.snapshot_fingerprint()?))
}

async fn collections(State(app): State<Arc<App>>, Query(p): Query<Page>) -> Reply {
    found("collections", Some(app.chain.collections(p.after.as_deref().unwrap_or(""), p.limit())?))
}

async fn collection(State(app): State<Arc<App>>, Path(code): Path<String>) -> Reply {
    found("collection", app.chain.collection(&code)?)
}

async fn nfts(State(app): State<Arc<App>>, Path(code): Path<String>, Query(p): Query<Page>) -> Reply {
    let after = p.after.as_deref().and_then(|a| a.parse().ok()).unwrap_or(0);
    found("nfts", Some(app.chain.nfts(&code, after, p.limit())?))
}

async fn templates(State(app): State<Arc<App>>, Path(code): Path<String>, Query(p): Query<Page>) -> Reply {
    let after = p.after.as_deref().and_then(|a| a.parse().ok()).unwrap_or(0);
    found("templates", Some(app.chain.templates(&code, after, p.limit())?))
}

async fn template(State(app): State<Arc<App>>, Path((code, id)): Path<(String, u64)>) -> Reply {
    found("template", app.chain.template(&code, id)?)
}

async fn nft(State(app): State<Arc<App>>, Path((code, id)): Path<(String, u64)>) -> Reply {
    found("nft", app.chain.nft(&code, id)?)
}

async fn owned(State(app): State<Arc<App>>, Path(account): Path<String>, Query(p): Query<Page>) -> Reply {
    let after = p.after.as_deref().unwrap_or("");
    found("nfts", Some(app.chain.owned_by(&account, after, p.limit())?))
}

async fn market(State(app): State<Arc<App>>, Query(p): Query<Page>) -> Reply {
    let sort = match p.sort.as_deref() {
        Some("low") => MarketSort::Cheapest,
        Some("high") => MarketSort::Dearest,
        _ => MarketSort::Newest,
    };
    let (nfts, total) =
        app.chain.market(p.code.as_deref(), p.currency.as_deref(), sort, p.offset.unwrap_or(0).min(MAX_OFFSET), p.limit())?;
    Ok(Json(json!({"ok": true, "nfts": nfts, "total": total})).into_response())
}

async fn activity(State(app): State<Arc<App>>, Query(p): Query<Page>) -> Reply {
    let find = match (&p.tx, &p.nft, &p.account, &p.code) {
        (Some(tx), ..) => format!("tx/{tx}"),
        (_, Some(nft), ..) => format!("nft/{nft}"),
        (_, _, Some(account), _) => format!("account/{account}"),
        (_, _, _, Some(code)) => format!("code/{code}"),
        _ => String::new(),
    };
    found("activity", Some(app.chain.activity(&find, p.before, p.limit())?))
}

/// Who runs a node, and how each did when last asked. `check` is null if this node doesn't ask.
async fn nodes(State(app): State<Arc<App>>) -> Reply {
    let list = app.chain.nodes()?;
    let checks = app.checks.lock().unwrap();
    let of = |name: &str| checks.as_ref().and_then(|(_, all)| all.get(name));
    let uptime = app.uptime.lock().unwrap();
    let today = uptime::today();
    let list: Vec<_> = list
        .iter()
        .map(|n| json!({"account": n.account, "name": n.name, "url": n.url, "region": n.region, "since_block": n.block_num, "check": of(&n.account), "week": uptime.week(&n.account, today)}))
        .collect();
    let archive = app.public_url.as_ref().map(|url| json!({"url": url, "check": of(check::OURS)}));
    let ago = checks.as_ref().map(|(at, _)| at.elapsed().as_secs());
    Ok(Json(json!({"ok": true, "archive": archive, "nodes": list, "checked_seconds_ago": ago})).into_response())
}

async fn archive(State(app): State<Arc<App>>) -> Reply {
    let bytes = std::fs::metadata(app.archive_file()).map(|m| m.len()).ok();
    found("archive", app.archive_info().zip(bytes).map(|(info, bytes)| {
        json!({"chain": info.chain, "block": info.block, "state_root": info.state_root, "entries": info.entries,
            "fingerprint": info.fingerprint, "bytes": bytes, "url": app.public_url.as_ref().map(|u| format!("{u}/v1/archive/download"))})
    }))
}

async fn download(State(app): State<Arc<App>>) -> Reply {
    let Ok(slot) = app.downloads.clone().try_acquire_owned() else {
        let busy = Json(json!({"ok": false, "error": "Others are downloading right now. Try again in a minute."}));
        return Ok((StatusCode::SERVICE_UNAVAILABLE, busy).into_response());
    };
    let Some(info) = app.archive_info() else { return found("archive", None::<()>) };
    let Ok(file) = tokio::fs::File::open(app.archive_file()).await else { return found("archive", None::<()>) };
    let size = file.metadata().await.map_err(ChainError::from)?.len();
    // The slot is given back when the download ends or is broken off.
    let reader = Held { file, _slot: slot };
    let name = format!("attachment; filename=\"{}-{}.txt.gz\"", info.chain, info.block);
    let headers = [
        (header::CONTENT_TYPE, "application/gzip".to_string()),
        (header::CONTENT_LENGTH, size.to_string()),
        (header::CONTENT_DISPOSITION, name),
    ];
    Ok((headers, Body::from_stream(tokio_util::io::ReaderStream::new(reader))).into_response())
}

struct Held {
    file: tokio::fs::File,
    _slot: tokio::sync::OwnedSemaphorePermit,
}
impl tokio::io::AsyncRead for Held {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.file).poll_read(cx, buf)
    }
}
