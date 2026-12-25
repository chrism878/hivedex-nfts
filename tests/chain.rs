use hivedex_nft::*;
use hivedex_protocol::{CustomJsonOp, HiveBlock, HiveOperation, HiveTransaction, L1Asset, L1TransferOp};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const START: u64 = 1_000;
const FEES: &str = "hivedex.exchange";
const PARTNER: &str = "hive-swap.com";

/// A chain fed with made-up blocks. Also keeps the blocks, so a second node can replay them.
struct Sim {
    chain: NftChain,
    blocks: Vec<HiveBlock>,
    dir: tempfile::TempDir,
}

fn act(who: &str, body: Value) -> HiveOperation {
    HiveOperation::CustomJson(CustomJsonOp {
        id: "hivedex-nft".into(),
        required_auths: vec![who.into()],
        required_posting_auths: vec![],
        json: body.to_string(),
    })
}

fn pay(from: &str, to: &str, raw: u128, asset: L1Asset, memo: &str) -> HiveOperation {
    HiveOperation::Transfer(L1TransferOp {
        from: from.into(),
        to: to.into(),
        amount_raw: raw,
        asset,
        memo: memo.into(),
    })
}

/// Both halves of the creation fee.
fn reserve(from: &str, code: &str) -> Vec<HiveOperation> {
    let half = |to| pay(from, to, 25_000, L1Asset::Hive, &format!("hivedex-nft:reserve:{code}"));
    vec![half(FEES), half(PARTNER)]
}

fn create(who: &str, code: &str, max: u64) -> HiveOperation {
    act(who, json!({"op": "nft.create", "code": code, "max_supply": max, "royalty_bps": 500,
        "metadata": {"name": "Rock Stars"}, "fields": {
            "type": {"type": "string", "permanent": true},
            "level": {"type": "number", "editors": ["gamebot"]},
            "retired": {"type": "boolean"}}}))
}

fn edit(who: &str, id: u64, fields: Value) -> HiveOperation {
    act(who, json!({"op": "nft.set_fields", "code": "STAR", "nfts": [{"id": id, "fields": fields}]}))
}

/// Turns an action into one signed with a Posting key.
fn posting(op: HiveOperation) -> HiveOperation {
    let HiveOperation::CustomJson(mut cj) = op else { unreachable!() };
    std::mem::swap(&mut cj.required_auths, &mut cj.required_posting_auths);
    HiveOperation::CustomJson(cj)
}

fn mint(who: &str, code: &str, to: &[&str]) -> HiveOperation {
    let items: Vec<_> = to.iter().map(|t| json!({"to": t, "fields": {"type": "Guitar", "level": 1}})).collect();
    act(who, json!({"op": "nft.mint", "code": code, "items": items}))
}

fn send(who: &str, code: &str, ids: &[u64], to: &str) -> HiveOperation {
    let nfts: Vec<_> = ids.iter().map(|id| json!({"code": code, "id": id})).collect();
    act(who, json!({"op": "nft.transfer", "nfts": nfts, "to": to}))
}

fn burn(who: &str, code: &str, ids: &[u64]) -> HiveOperation {
    let nfts: Vec<_> = ids.iter().map(|id| json!({"code": code, "id": id})).collect();
    act(who, json!({"op": "nft.burn", "nfts": nfts}))
}

trait Ops {
    fn ops(self) -> Vec<HiveOperation>;
}
impl Ops for HiveOperation {
    fn ops(self) -> Vec<HiveOperation> {
        vec![self]
    }
}
impl Ops for Vec<HiveOperation> {
    fn ops(self) -> Vec<HiveOperation> {
        self
    }
}

impl Sim {
    fn with(cfg: ChainConfig) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let chain = NftChain::open(dir.path().join("a.redb"), cfg).unwrap();
        Sim { chain, blocks: vec![], dir }
    }
    fn new() -> Self {
        Self::with(ChainConfig::mainnet(START))
    }
    /// A chain where alice has the STAR collection.
    fn star(max: u64) -> Self {
        let mut s = Self::new();
        s.ok(reserve("alice", "STAR"));
        s.ok(create("alice", "STAR", max));
        s
    }
    /// One transaction holding all of these.
    fn block(&mut self, ops: Vec<HiveOperation>) -> String {
        self.block_of(vec![ops])
    }
    fn block_of(&mut self, txs: Vec<Vec<HiveOperation>>) -> String {
        let n = START + self.blocks.len() as u64;
        let b = HiveBlock {
            block_num: n,
            block_id: format!("id{n}"),
            previous: format!("id{}", n - 1),
            timestamp: String::new(),
            witness: String::new(),
            transactions: txs
                .into_iter()
                .enumerate()
                .map(|(i, operations)| {
                    let tx_id = if i == 0 { format!("tx{n}") } else { format!("tx{n}-{i}") };
                    HiveTransaction { tx_id, operations }
                })
                .collect(),
        };
        let root = self.chain.apply_block(&b, &NoTokens).unwrap();
        self.blocks.push(b);
        root
    }
    fn skip(&mut self, blocks: u64) {
        for _ in 0..blocks {
            self.block(vec![]);
        }
    }
    /// What came of one transaction, which should leave one line of history.
    fn result(&mut self, ops: impl Ops) -> Option<String> {
        let before = self.activity().len();
        self.block(ops.ops());
        assert_eq!(self.activity().len(), before + 1);
        self.activity().pop().expect("no activity").error
    }
    #[track_caller]
    fn ok(&mut self, op: impl Ops) {
        assert_eq!(self.result(op), None);
    }
    /// Refused for this reason, and nothing changed.
    #[track_caller]
    fn no(&mut self, op: impl Ops, why: &str) {
        let before = self.chain.snapshot_fingerprint().unwrap();
        let error = self.result(op).expect("it was accepted");
        assert!(error.contains(why), "refused for another reason: {error}");
        assert_eq!(before, self.chain.snapshot_fingerprint().unwrap());
    }
    /// Oldest first.
    fn activity(&self) -> Vec<Activity> {
        let mut all = self.chain.activity("", None, usize::MAX).unwrap();
        all.reverse();
        all
    }
    fn owned(&self, account: &str) -> Vec<(String, u64)> {
        let all = self.chain.owned_by(account, "", usize::MAX).unwrap();
        all.into_iter().map(|n| (n.nft.code, n.nft.id)).collect()
    }
    fn owner(&self, code: &str, id: u64) -> Option<String> {
        self.chain.nft(code, id).unwrap().map(|n| n.nft.owner)
    }
}

#[test]
fn the_launch_fees_and_how_they_split() {
    let cfg = ChainConfig::mainnet(START);
    let rule = cfg.fee_rule(START);
    assert_eq!(rule.split(rule.create_fee_raw), [(FEES, 25_000), (PARTNER, 25_000)]);
    // An odd amount goes to the first account, and so does one that can't be halved.
    assert_eq!(rule.split(3), [(FEES, 2), (PARTNER, 1)]);
    assert_eq!(rule.split(1), [(FEES, 1)]);
}

#[test]
fn the_test_chain_shares_its_fees_from_a_set_block() {
    let cfg = ChainConfig::testnet(TEST_START_BLOCK);
    let shares = |block| {
        let rule = cfg.fee_rule(block);
        rule.split(rule.create_fee_raw)
    };
    assert_eq!(shares(TEST_SHARED_FEES_BLOCK - 1), [(FEES, 1)]);
    assert_eq!(shares(TEST_SHARED_FEES_BLOCK), [(FEES, 1), (PARTNER, 1)]);
}

#[test]
fn both_halves_of_the_creation_fee_are_needed() {
    let mut s = Sim::new();
    for half in reserve("alice", "STAR").into_iter().take(1) {
        s.no(half, "too low");
    }
    // The partner's half alone isn't a payment at all, and a half for another code doesn't count.
    s.block(vec![reserve("alice", "STAR").remove(1)]);
    s.no(create("alice", "STAR", 10), "pay the creation fee");
    s.no(vec![reserve("alice", "STAR").remove(0), reserve("alice", "ROCK").remove(1)], "too low");
    s.no(vec![reserve("alice", "STAR").remove(0), reserve("bob", "STAR").remove(1)], "too low");
    s.ok(reserve("alice", "STAR"));
    assert_eq!(s.activity().pop().unwrap().paid_raw, Some(50_000));
    // The partner doesn't pay itself.
    s.ok(reserve(PARTNER, "SWAPPERS").remove(0));
    s.ok(create(PARTNER, "SWAPPERS", 10));
}

#[test]
fn a_collection_from_start_to_finish() {
    let mut s = Sim::star(3);
    s.ok(mint("alice", "STAR", &["alice", "bob"]));
    s.ok(send("bob", "STAR", &[2], "carol"));
    assert_eq!(s.owner("STAR", 2).as_deref(), Some("carol"));
    assert_eq!(s.owned("bob"), vec![]);
    s.ok(burn("carol", "STAR", &[2]));
    assert_eq!(s.owner("STAR", 2), None);
    // A burned number is never used again, and burning doesn't make room for more.
    s.ok(mint("alice", "STAR", &["bob"]));
    assert_eq!(s.owned("bob"), vec![("STAR".to_string(), 3)]);
    s.no(mint("alice", "STAR", &["bob"]), "maximum supply");
    let c = s.chain.collection("STAR").unwrap().unwrap();
    assert_eq!((c.minted, c.burned, c.royalty_bps), (3, 1, 500));
}

#[test]
fn paying_and_creating_works_in_one_transaction() {
    let mut s = Sim::new();
    s.block([reserve("alice", "STAR"), vec![create("alice", "STAR", 10), mint("alice", "STAR", &["bob"])]].concat());
    assert_eq!(s.owner("STAR", 1).as_deref(), Some("bob"));
}

#[test]
fn the_creation_fee_cannot_be_dodged() {
    let mut s = Sim::new();
    let memo = "hivedex-nft:reserve:STAR";
    s.no(create("alice", "STAR", 10), "pay the creation fee");
    let halves = |a, b, asset| vec![pay("alice", FEES, a, asset, memo), pay("alice", PARTNER, b, asset, memo)];
    s.no(halves(24_999, 25_000, L1Asset::Hive), "too low");
    s.no(halves(25_000, 24_999, L1Asset::Hive), "too low");
    s.no(halves(50_000, 0, L1Asset::Hive), "too low");
    s.no(halves(25_000, 25_000, L1Asset::Hbd), "paid in HIVE");
    s.block(vec![pay("alice", "mallory", 50_000, L1Asset::Hive, memo)]); // someone else's account
    s.no(create("alice", "STAR", 10), "pay the creation fee");
    s.ok(reserve("alice", "STAR"));
    s.no(create("mallory", "STAR", 10), "pay the creation fee"); // alice paid, not mallory
    s.no(reserve("mallory", "STAR"), "reserved right now");
    s.ok(create("alice", "STAR", 10));
    s.no(create("alice", "STAR", 10), "pay the creation fee"); // one payment, one collection
    s.no(reserve("mallory", "STAR"), "taken");
    // A refused payment is on record, so it can be paid back.
    let last = s.activity().pop().unwrap();
    assert_eq!((last.account.as_str(), last.paid_raw), ("mallory", Some(50_000)));
}

#[test]
fn a_reservation_runs_out() {
    let mut s = Sim::new();
    s.ok(reserve("alice", "STAR"));
    s.skip(RESERVATION_BLOCKS - 1);
    s.no(reserve("bob", "STAR"), "reserved right now"); // its last block
    s.no(create("alice", "STAR", 10), "pay the creation fee");
    s.ok(reserve("bob", "STAR"));
    s.ok(create("bob", "STAR", 10));

    let mut s = Sim::new();
    s.ok(reserve("alice", "STAR"));
    s.skip(RESERVATION_BLOCKS - 1);
    s.ok(create("alice", "STAR", 10)); // still good in its last block
}

#[test]
fn nobody_can_touch_what_is_not_theirs() {
    let mut s = Sim::star(100);
    s.ok(mint("alice", "STAR", &["bob", "carol"]));
    s.no(send("mallory", "STAR", &[1], "mallory"), "don't own");
    s.no(send("alice", "STAR", &[1], "alice"), "don't own"); // not even the creator
    s.no(send("bob", "STAR", &[1], "bob"), "already own");
    s.no(burn("alice", "STAR", &[1]), "don't own");
    s.no(send("bob", "STAR", &[1, 2], "dave"), "don't own"); // one bad NFT stops the whole batch
    assert_eq!(s.owner("STAR", 1).as_deref(), Some("bob"));
    s.no(send("bob", "STAR", &[1, 1], "dave"), "twice");
    s.no(burn("bob", "STAR", &[1, 1]), "twice");
    s.no(send("bob", "STAR", &[1], "null"), "nft.burn");
    s.no(send("bob", "STAR", &[99], "dave"), "no such NFT");
    s.no(mint("mallory", "STAR", &["mallory"]), "can't mint");
    for body in [
        json!({"op": "nft.set_meta", "code": "STAR", "metadata": {"name": "Hacked"}}),
        json!({"op": "nft.lower_limits", "code": "STAR", "max_supply": 2}),
        json!({"op": "nft.set_minter", "code": "STAR", "account": "mallory", "allowed": true}),
        json!({"op": "nft.close_minting", "code": "STAR"}),
        json!({"op": "nft.add_field", "code": "STAR", "name": "power", "type": "number"}),
        json!({"op": "nft.set_editors", "code": "STAR", "name": "level", "editors": ["mallory"]}),
    ] {
        s.no(act("mallory", body), "only the collection's creator");
    }
    s.no(edit("mallory", 1, json!({"level": 9})), "can't edit");
    s.no(edit("bob", 1, json!({"level": 9})), "can't edit"); // owning it isn't enough
}

#[test]
fn fields_work_like_hive_engine() {
    let mut s = Sim::star(10);
    let get = |s: &Sim, id| serde_json::to_value(s.chain.nft("STAR", id).unwrap().unwrap().nft.fields).unwrap();
    s.ok(mint("alice", "STAR", &["bob", "bob"]));
    // The creator and the editor can change it, and a Posting key is enough.
    s.ok(edit("alice", 1, json!({"level": 2, "retired": true})));
    s.ok(posting(edit("gamebot", 1, json!({"level": 3}))));
    assert_eq!(get(&s, 1), json!({"type": "Guitar", "level": 3, "retired": true}));
    // Editors only get the fields they were given.
    s.no(posting(edit("gamebot", 1, json!({"level": 4, "retired": false}))), "can't edit");
    s.no(edit("alice", 1, json!({"type": "Drums"})), "permanent");
    s.no(edit("alice", 1, json!({"level": "4"})), "wrong type");
    s.no(edit("alice", 1, json!({"Level": 4})), "no such field");
    s.no(edit("alice", 9, json!({"level": 4})), "no such NFT");
    s.no(edit("alice", 1, json!({})), "nothing to change");
    s.no(edit("alice", 1, json!({"level": 1.5})), "invalid action");
    s.no(edit("alice", 1, json!({"level": MAX_NUMBER + 1})), "too big");
    let both = |a: u64, b: u64| act("alice", json!({"op": "nft.set_fields", "code": "STAR",
        "nfts": [{"id": a, "fields": {"level": 7}}, {"id": b, "fields": {"level": 8}}]}));
    s.no(both(1, 9), "no such NFT"); // one bad NFT stops the whole batch
    s.no(both(1, 1), "twice");
    s.ok(both(1, 2));
    assert_eq!((&get(&s, 1)["level"], &get(&s, 2)["level"]), (&json!(7), &json!(8)));

    // A permanent field added later can be filled in once.
    let add = |name: &str, kind: &str| act("alice", json!({"op": "nft.add_field", "code": "STAR",
        "name": name, "type": kind, "permanent": true}));
    s.no(add("Level", "number"), "already has that field");
    s.no(add("big power", "number"), "letters and digits");
    s.no(add("power", "decimal"), "invalid action");
    s.ok(add("power", "number"));
    s.ok(edit("alice", 1, json!({"power": 5})));
    s.no(edit("alice", 1, json!({"power": 6})), "permanent");

    // Editors can be replaced.
    let editors = |who: Value| act("alice", json!({"op": "nft.set_editors", "code": "STAR", "name": "level", "editors": who}));
    s.ok(editors(json!(["newbot"])));
    s.no(edit("gamebot", 1, json!({"level": 9})), "can't edit");
    s.ok(edit("newbot", 1, json!({"level": 9})));
    let eleven: Vec<_> = (10..21).map(|i| format!("bot{i}")).collect();
    s.no(editors(json!(eleven)), "at most 10 editors");
    for i in 4..MAX_FIELDS {
        s.ok(add(&format!("f{i}"), "string"));
    }
    s.no(add("onemore", "string"), "at most 32");
}

#[test]
fn only_an_active_key_counts() {
    let mut s = Sim::star(10);
    s.ok(mint("alice", "STAR", &["bob"]));
    let json = json!({"op": "nft.transfer", "nfts": [{"code": "STAR", "id": 1}], "to": "mallory"}).to_string();
    for (active, posting) in [(vec![], vec!["bob"]), (vec!["bob"], vec!["bob"]), (vec!["mallory", "bob"], vec![])] {
        let names = |v: Vec<&str>| v.into_iter().map(String::from).collect();
        s.no(
            HiveOperation::CustomJson(CustomJsonOp {
                id: "hivedex-nft".into(),
                required_auths: names(active),
                required_posting_auths: names(posting),
                json: json.clone(),
            }),
            "Active key",
        );
    }
}

#[test]
fn promises_to_buyers_hold() {
    let mut s = Sim::star(10);
    let limits = |max: Option<u64>, bps: Option<u16>| {
        act("alice", json!({"op": "nft.lower_limits", "code": "STAR", "max_supply": max, "royalty_bps": bps}))
    };
    s.ok(mint("alice", "STAR", &["bob", "bob"]));
    s.no(limits(Some(11), None), "can't go up");
    s.no(limits(None, Some(501)), "can't go up");
    s.no(limits(Some(1), None), "already minted");
    s.no(limits(None, None), "nothing to change");
    s.ok(limits(Some(5), Some(200)));
    s.no(limits(Some(6), None), "can't go up");

    s.ok(act("alice", json!({"op": "nft.close_minting", "code": "STAR"})));
    s.no(mint("alice", "STAR", &["alice"]), "closed for good");
}

#[test]
fn approved_minters_can_mint_until_removed() {
    let mut s = Sim::star(10);
    let set = |on: bool| act("alice", json!({"op": "nft.set_minter", "code": "STAR", "account": "gamebot", "allowed": on}));
    s.ok(set(true));
    s.ok(mint("gamebot", "STAR", &["bob"]));
    s.no(act("gamebot", json!({"op": "nft.close_minting", "code": "STAR"})), "only the collection's creator");
    s.ok(set(false));
    s.no(mint("gamebot", "STAR", &["bob"]), "can't mint");
}

#[test]
fn junk_is_refused() {
    let mut s = Sim::star(1_000);
    let item = |extra: Value| {
        let mut i = json!({"to": "bob"});
        i.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        act("alice", json!({"op": "nft.mint", "code": "STAR", "items": [i]}))
    };
    s.no(item(json!({"image": "javascript:alert(1)"})), "image link");
    s.no(item(json!({"image": "http://x.com/a.png"})), "image link");
    s.no(item(json!({"name": "a\u{202E}b"})), "invalid NFT name");
    s.no(item(json!({"image_sha256": "abc"})), "64 lowercase hex");
    s.no(item(json!({"fields": {"type": "y".repeat(281)}})), "280 bytes");
    s.no(item(json!({"fields": {"type": "a\u{202E}b"}})), "hidden characters");
    s.no(item(json!({"fields": {"nope": "x"}})), "no such field");
    s.no(item(json!({"fields": {"type": 5}})), "wrong type");
    s.no(item(json!({"fields": {"type": ["x"]}})), "invalid action");
    s.no(item(json!({"to": "null"})), "@null");
    s.no(mint("alice", "STAR", &[]), "1 to 50");
    s.no(mint("alice", "STAR", &["bob"; 51]), "1 to 50");
    s.no(item(json!({"name": "x".repeat(9_000)})), "8192");
    s.no(act("alice", json!({"op": "nft.nope"})), "invalid action");
    s.no(act("alice", json!({"op": "nft.burn", "nfts": [{"code": "STAR", "id": -1}]})), "invalid action");
    s.ok(mint("alice", "STAR", &["bob"; 50]));
    s.ok(item(json!({"image": "ipfs://abc", "image_sha256": "a".repeat(64)})));
    s.ok(reserve("alice", "BAD"));
    for (max, bps, name, why) in [(0, 0, "n", "max_supply"), (1, 1_001, "n", "royalty"), (1, 0, " ", "needs a name")] {
        s.no(act("alice", json!({"op": "nft.create", "code": "BAD", "max_supply": max, "royalty_bps": bps,
            "metadata": {"name": name}})), why);
    }
}

#[test]
fn test_and_real_chains_ignore_each_other() {
    let mut s = Sim::with(ChainConfig::testnet(START));
    s.block([reserve("alice", "STAR"), vec![create("alice", "STAR", 10)]].concat());
    assert!(s.activity().is_empty());
    s.ok(pay("alice", "hivedex.exchange", 1, L1Asset::Hive, "hivedex-nft-test:reserve:STAR"));

    let mut s = Sim::new();
    s.block(vec![pay("alice", "hivedex.exchange", 50_000, L1Asset::Hive, "hivedex-nft-test:reserve:STAR")]);
    assert!(s.activity().is_empty());
}

#[test]
fn the_fee_account_can_change_at_a_future_block() {
    let mut cfg = ChainConfig::mainnet(START);
    cfg.fees.push(FeeRule { from_block: START + 2, account: "new.account".into(), partner: None, create_fee_raw: 50_000 });
    let mut s = Sim::with(cfg);
    let to_new = |code| pay("alice", "new.account", 50_000, L1Asset::Hive, &format!("hivedex-nft:reserve:{code}"));
    s.ok(reserve("alice", "ONE"));
    s.block(vec![to_new("TWO")]); // too early
    s.ok(to_new("THREE"));
    s.block(reserve("alice", "FOUR")); // too late
    s.no(create("alice", "TWO", 1), "pay the creation fee");
    s.no(create("alice", "FOUR", 1), "pay the creation fee");
    s.ok(create("alice", "ONE", 1));
    s.ok(create("alice", "THREE", 1));
}

#[test]
fn blocks_must_follow_on_and_files_must_match() {
    let mut s = Sim::star(10);
    let mut next = s.blocks[1].clone();
    assert!(matches!(s.chain.apply_block(&next, &NoTokens), Err(ChainError::WrongBlock { .. })));
    next.block_num += 1;
    next.previous = "fork".into();
    assert!(matches!(s.chain.apply_block(&next, &NoTokens), Err(ChainError::BrokenChain(_))));
    s.ok(mint("alice", "STAR", &["bob"])); // carries on fine afterwards
    let path = s.dir.path().join("a.redb");
    drop(s.chain);
    assert!(matches!(NftChain::open(path, ChainConfig::testnet(START)), Err(ChainError::WrongChain)));
}

/// Thousands of random actions, checked against a simple list of who should own what.
#[test]
fn random_actions_never_lose_or_copy_an_nft() {
    let people = ["alice", "bob", "carol", "dave"];
    let mut seed = 42u64;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut s = Sim::star(600);
    let mut expect: BTreeMap<u64, &str> = BTreeMap::new();
    let (mut minted, mut done, mut roots) = (0u64, 0, vec![]);
    let mut listed = std::collections::BTreeSet::new();
    let mut stuck = std::collections::BTreeSet::new();
    for _ in 0..1_000 {
        let mut txs = vec![];
        for _ in 0..4 {
            let mut ops = vec![];
            let (who, to) = (people[rnd(4) as usize], people[rnd(4) as usize]);
            let ids: Vec<u64> = (0..=rnd(2)).map(|_| 1 + rnd(minted + 2)).collect();
            let clean = ids.len() == 1 || ids[0] != ids[1];
            // Leave alone what a dishonest buyer reserved, so the simple list here stays simple.
            if ids.iter().any(|i| stuck.contains(i)) {
                continue;
            }
            let owns = clean && ids.iter().all(|i| expect.get(i) == Some(&who));
            // Mostly plain actions, plus listings that must lock what they cover.
            let free = ids.iter().all(|i| !listed.contains(i));
            match rnd(10) {
                8 => {
                    if owns {
                        listed.extend(&ids);
                        done += 1;
                    }
                    ops.push(list(who, &ids, "1.000 HIVE"));
                }
                9 => {
                    // Reserve and pay at once. Only allowed here because nobody can get in between.
                    let open: Vec<u64> = listed.difference(&stuck).copied().collect();
                    let id = if open.is_empty() { ids[0] } else { open[rnd(open.len() as u64) as usize] };
                    let seller = expect.get(&id).copied().unwrap_or("bob");
                    ops.push(hold(who, id, "1.000 HIVE", 1));
                    let honest = rnd(10) > 0;
                    let mut due = BTreeMap::new();
                    for (p, raw) in [(seller, 940), ("alice", 50), (FEES, 5), (PARTNER, 5)] {
                        if p != who { *due.entry(p).or_insert(0) += raw; }
                    }
                    for (p, raw) in due { ops.push(share(who, p, raw - u128::from(!honest), id)); }
                    if listed.contains(&id) && seller != who {
                        // A dishonest payer still holds it until the next block's relisting is refused.
                        done += 1;
                        if honest {
                            done += 1;
                            listed.remove(&id);
                            expect.insert(id, who);
                        } else {
                            stuck.insert(id);
                        }
                    }
                }
                0 | 1 => {
                    if who == "alice" && minted + 2 <= 600 {
                        expect.insert(minted + 1, to);
                        expect.insert(minted + 2, who);
                        minted += 2;
                        done += 1;
                    }
                    ops.push(mint(who, "STAR", &[to, who]));
                }
                2 => {
                    if owns && free {
                        ids.iter().for_each(|i| { expect.remove(i); });
                        done += 1;
                    }
                    ops.push(burn(who, "STAR", &ids));
                }
                3 => {
                    let ok = who == "alice" && expect.contains_key(&ids[0]);
                    done += ok as usize;
                    ops.push(edit(who, ids[0], json!({"level": minted})));
                }
                _ => {
                    if owns && free && who != to {
                        ids.iter().for_each(|i| { expect.insert(*i, to); });
                        done += 1;
                    }
                    ops.push(send(who, "STAR", &ids, to));
                }
            }
            txs.push(ops);
        }
        roots.push(s.block_of(txs));
    }
    let accepted = s.activity().iter().filter(|a| a.error.is_none()).count();
    assert_eq!(accepted, done + 2); // plus the reservation and creation
    assert!(done > 500, "only {done} actions went through");
    for id in 1..=minted {
        assert_eq!(s.owner("STAR", id).as_deref(), expect.get(&id).copied(), "#{id}");
    }
    let mut held = 0;
    for p in people {
        for (_, id) in s.owned(p) {
            assert_eq!(expect[&id], p);
            held += 1;
        }
    }
    assert_eq!(held, expect.len());
    let sales = s.activity().iter().filter(|a| a.kind == "nft.buy" && a.error.is_none()).count();
    assert!(sales > 50, "only {sales} sales");
    let (for_sale, _) = s.chain.market(None, None, MarketSort::Newest, 0, usize::MAX).unwrap();
    assert_eq!(for_sale.iter().map(|n| n.nft.id).collect::<std::collections::BTreeSet<_>>(), listed);
    assert!(for_sale.iter().all(|n| n.listing.as_ref().unwrap().seller == n.nft.owner));
    let c = s.chain.collection("STAR").unwrap().unwrap();
    assert_eq!((c.minted, c.minted - c.burned), (minted, expect.len() as u64));

    // A second node, restarted halfway, has to agree on every single block.
    let path = s.dir.path().join("b.redb");
    let mut other = NftChain::open(&path, ChainConfig::mainnet(START)).unwrap();
    for (i, b) in s.blocks.iter().enumerate() {
        if i == 500 {
            drop(other);
            other = NftChain::open(&path, ChainConfig::mainnet(START)).unwrap();
        }
        let root = other.apply_block(b, &NoTokens).unwrap();
        if i >= 2 {
            assert_eq!(root, roots[i - 2], "block {i}");
        }
    }
    assert_eq!(other.snapshot_fingerprint().unwrap(), s.chain.snapshot_fingerprint().unwrap());
}

#[test]
fn lists_come_in_pages() {
    let mut s = Sim::star(100);
    s.ok(reserve("alice", "STARS")); // starts the same as STAR, and must not mix with it
    s.ok(create("alice", "STARS", 5));
    s.ok(mint("alice", "STARS", &["bob"]));
    s.ok(mint("alice", "STAR", &["bob"; 12]));
    let ids = |after, limit| s.chain.nfts("STAR", after, limit).unwrap().iter().map(|n| n.nft.id).collect::<Vec<_>>();
    assert_eq!(ids(0, 5), [1, 2, 3, 4, 5]);
    assert_eq!(ids(10, 5), [11, 12]);
    let codes = |after| s.chain.collections(after, 10).unwrap().into_iter().map(|c| c.code).collect::<Vec<_>>();
    assert_eq!(codes(""), ["STAR", "STARS"]);
    assert_eq!(codes("STAR"), ["STARS"]);
    let owned = |after, limit| s.chain.owned_by("bob", after, limit).unwrap().iter().map(|n| format!("{}/{}", n.nft.code, n.nft.id)).collect::<Vec<_>>();
    assert_eq!(owned("STAR/10", 9), ["STAR/11", "STAR/12", "STARS/1"]);
    assert_eq!(owned("", 2), ["STAR/1", "STAR/2"]);
    let newest = s.activity().pop().unwrap();
    assert_eq!(newest.details.unwrap()["items"][0]["to"], "bob");
    let tx = format!("tx{}", START + 2);
    assert_eq!(s.chain.activity(&format!("tx/{tx}"), None, 10).unwrap()[0].kind, "nft.reserve");
    assert_eq!(s.chain.synced_block().unwrap(), Some(START + 5));
}

/* ---------- marketplace ---------- */

fn list(who: &str, ids: &[u64], price: &str) -> HiveOperation {
    let nfts: Vec<_> = ids.iter().map(|id| json!({"code": "STAR", "id": id})).collect();
    act(who, json!({"op": "nft.list", "nfts": nfts, "price": price}))
}
fn unlist(who: &str, id: u64) -> HiveOperation {
    act(who, json!({"op": "nft.unlist", "nfts": [{"code": "STAR", "id": id}]}))
}
fn hold(who: &str, id: u64, price: &str, fee: u128) -> HiveOperation {
    let asset = if price.ends_with("HBD") { L1Asset::Hbd } else { L1Asset::Hive };
    pay(who, FEES, fee, asset, &format!("hivedex-nft:hold:STAR/{id}:{price}"))
}
fn share(who: &str, to: &str, raw: u128, id: u64) -> HiveOperation {
    pay(who, to, raw, L1Asset::Hive, &format!("hivedex-nft:buy:STAR/{id}"))
}

impl Sim {
    /// Several payments in one transaction. Returns why it was refused, if it was.
    fn pays(&mut self, ops: Vec<HiveOperation>) -> Option<String> {
        let before = self.activity().len();
        self.block(ops);
        let all = self.activity();
        assert_eq!(all.len(), before + 1, "one sale should be one line of history");
        all.last().unwrap().error.clone()
    }
    /// alice's collection (5% royalty), with STAR #1 and #2 owned by bob and #1 for sale.
    fn shop() -> Self {
        let mut s = Self::star(100);
        s.ok(mint("alice", "STAR", &["bob", "bob"]));
        s.ok(list("bob", &[1], "100.000 HIVE"));
        s
    }
    fn full_price(&self) -> Vec<HiveOperation> {
        vec![share("carol", "bob", 94_000, 1), share("carol", "alice", 5_000, 1), share("carol", FEES, 500, 1), share("carol", PARTNER, 500, 1)]
    }
}

#[test]
fn a_sale_pays_everyone_and_moves_the_nft() {
    let mut s = Sim::shop();
    s.ok(hold("carol", 1, "100.000 HIVE", 100));
    let l = s.chain.nft("STAR", 1).unwrap().unwrap().listing.unwrap();
    let due: Vec<_> = l.hold.unwrap().payments.into_iter().collect();
    assert_eq!(due, [("alice".into(), 5_000), ("bob".into(), 94_000), (PARTNER.into(), 500), (FEES.into(), 500)]);
    let ops = s.full_price();
    assert_eq!(s.pays(ops), None);
    assert_eq!(s.owner("STAR", 1).as_deref(), Some("carol"));
    assert_eq!(s.owned("bob"), [("STAR".to_string(), 2)]);
    assert_eq!(s.chain.nft("STAR", 1).unwrap().unwrap().listing, None);
    // Everyone involved can find it.
    for find in ["nft/STAR/1", "account/bob", "account/carol", "code/STAR"] {
        let a = &s.chain.activity(find, None, 1).unwrap()[0];
        assert_eq!(a.paid_in.as_deref(), Some("HIVE"));
        assert_eq!((a.kind.as_str(), a.paid_raw, a.nfts.as_slice()), ("nft.buy", Some(100_000), ["STAR/1".to_string()].as_slice()), "{find}");
    }
    // Paying again buys nothing, and the new owner can sell it on.
    let ops = s.full_price();
    assert!(s.pays(ops).unwrap().contains("isn't for sale"));
    s.ok(list("carol", &[1], "7.500 HBD"));
}

#[test]
fn underpaying_never_works() {
    let mut s = Sim::shop();
    let ops = s.full_price();
    assert!(s.pays(ops).unwrap().contains("reserve it before paying"));
    s.ok(hold("carol", 1, "100.000 HIVE", 100));
    for missing in 0..4 {
        let mut ops = s.full_price();
        ops.remove(missing);
        assert!(s.pays(ops).unwrap().contains("missing"), "share {missing}");
    }
    let short = vec![share("carol", "bob", 93_999, 1), share("carol", "alice", 5_000, 1), share("carol", FEES, 500, 1), share("carol", PARTNER, 500, 1)];
    assert!(s.pays(short).unwrap().contains("missing"));
    let hbd = s.full_price().into_iter().map(|op| match op {
        HiveOperation::Transfer(t) => HiveOperation::Transfer(L1TransferOp { asset: L1Asset::Hbd, ..t }),
        op => op,
    });
    let hbd = hbd.collect();
    assert!(s.pays(hbd).unwrap().contains("wrong currency"));
    // The shares can't be spread over two transactions.
    let ops = s.full_price();
    let n = START + s.blocks.len() as u64;
    let b = HiveBlock {
        block_num: n, block_id: format!("id{n}"), previous: format!("id{}", n - 1),
        timestamp: String::new(), witness: String::new(),
        transactions: ops.into_iter().map(|op| HiveTransaction { tx_id: "t".into(), operations: vec![op] }).collect(),
    };
    s.chain.apply_block(&b, &NoTokens).unwrap();
    s.blocks.push(b);
    assert_eq!(s.owner("STAR", 1).as_deref(), Some("bob"));
    // Someone else can't pay on a reservation that isn't theirs.
    let ops = vec![share("dave", "bob", 94_000, 1), share("dave", "alice", 5_000, 1), share("dave", FEES, 1_000, 1)];
    assert!(s.pays(ops).unwrap().contains("someone else"));
    let ops = s.full_price();
    assert_eq!(s.pays(ops), None);
}

#[test]
fn a_reservation_protects_the_buyer() {
    let mut s = Sim::shop();
    s.no(hold("carol", 1, "99.000 HIVE", 100), "price has changed");
    s.no(hold("carol", 1, "100.000 HIVE", 99), "too low");
    s.no(hold("carol", 1, "100.0 HIVE", 100), "invalid price");
    s.no(hold("bob", 1, "100.000 HIVE", 100), "your own");
    s.no(hold("carol", 2, "100.000 HIVE", 100), "isn't for sale");
    s.ok(hold("carol", 1, "100.000 HIVE", 100));
    s.no(hold("dave", 1, "100.000 HIVE", 100), "someone else is buying");
    s.no(list("bob", &[1], "900.000 HIVE"), "buying it right now");
    s.no(unlist("bob", 1), "buying it right now");
    // Lowering the royalty now can't make carol's payment wrong.
    s.ok(act("alice", json!({"op": "nft.lower_limits", "code": "STAR", "royalty_bps": 0})));
    let ops = s.full_price();
    assert_eq!(s.pays(ops), None);
}

#[test]
fn reservations_run_out() {
    let mut s = Sim::shop();
    s.ok(hold("carol", 1, "100.000 HIVE", 100));
    s.skip(HOLD_BLOCKS - 1);
    s.no(hold("dave", 1, "100.000 HIVE", 100), "someone else is buying"); // its last block
    // Late, but nobody else has it: carol still gets what she paid for.
    let ops = s.full_price();
    assert_eq!(s.pays(ops), None);
    assert_eq!(s.owner("STAR", 1).as_deref(), Some("carol"));

    let mut s = Sim::shop();
    s.ok(hold("carol", 1, "100.000 HIVE", 100));
    s.skip(HOLD_BLOCKS);
    s.ok(hold("dave", 1, "100.000 HIVE", 100));
    let ops = s.full_price();
    assert!(s.pays(ops).unwrap().contains("someone else"));

    let mut s = Sim::shop();
    s.ok(hold("carol", 1, "100.000 HIVE", 100));
    s.skip(HOLD_BLOCKS);
    s.ok(list("bob", &[1], "200.000 HIVE")); // a new price ends the old reservation
    let ops = s.full_price();
    assert!(s.pays(ops).unwrap().contains("reserve it"));
}

#[test]
fn listed_nfts_are_locked() {
    let mut s = Sim::shop();
    s.no(send("bob", "STAR", &[1], "dave"), "off the market");
    s.no(burn("bob", "STAR", &[1]), "off the market");
    s.no(list("mallory", &[1], "1.000 HIVE"), "don't own");
    s.no(unlist("mallory", 1), "don't own");
    s.no(unlist("bob", 2), "isn't for sale");
    for bad in ["1 HIVE", "01.000 HIVE", "+1.000 HIVE", "1.0000 HIVE", "1 HBD", "1.000 HP", "1.000000000 SWAP", "-1.000 HIVE", ".100 HIVE", "10.00 HIVE", ""] {
        s.no(list("bob", &[2], bad), "invalid action");
    }
    s.no(list("bob", &[2], "0.099 HIVE"), "too low");
    s.no(list("bob", &[2], "1.000000 SWAP"), "decimals");
    s.no(list("bob", &[2], "5.000 PEPE"), "isn't accepted");
    s.ok(list("bob", &[1], "0.100 HBD"));
    s.ok(unlist("bob", 1));
    s.ok(send("bob", "STAR", &[1], "dave"));
}

#[test]
fn shares_add_up_when_people_have_two_roles() {
    // The creator sells her own NFT: one payment covers price and royalty.
    let mut s = Sim::star(100);
    s.ok(mint("alice", "STAR", &["alice", "bob"]));
    s.ok(list("alice", &[1], "100.000 HIVE"));
    s.ok(hold("carol", 1, "100.000 HIVE", 100));
    assert_eq!(s.pays(vec![share("carol", "alice", 99_000, 1), share("carol", FEES, 500, 1), share("carol", PARTNER, 500, 1)]), None);
    // The creator buys one back: she doesn't pay herself a royalty.
    s.ok(list("bob", &[2], "100.000 HIVE"));
    s.ok(hold("alice", 2, "100.000 HIVE", 100));
    assert_eq!(s.pays(vec![share("alice", "bob", 94_000, 2), share("alice", FEES, 500, 2), share("alice", PARTNER, 500, 2)]), None);
    // The partner buys one: it pays the other half and keeps its own.
    s.ok(list("carol", &[1], "100.000 HIVE"));
    s.ok(hold(PARTNER, 1, "100.000 HIVE", 100));
    assert_eq!(s.pays(vec![share(PARTNER, "carol", 94_000, 1), share(PARTNER, "alice", 5_000, 1), share(PARTNER, FEES, 500, 1)]), None);
    // The smallest price still pays the market. A fee of 0.001 can't be halved.
    s.ok(list("alice", &[2], "0.100 HIVE"));
    s.ok(hold("bob", 2, "0.100 HIVE", 1));
    assert_eq!(s.pays(vec![share("bob", "alice", 99, 2), share("bob", FEES, 1, 2)]), None);
}

#[test]
fn the_market_can_be_sorted_and_filtered() {
    let mut s = Sim::star(100);
    s.ok(mint("alice", "STAR", &["bob"; 4]));
    for (id, price) in [(1, "5.000 HIVE"), (2, "1.000 HBD"), (3, "2.000 HIVE"), (4, "9.000 HIVE")] {
        s.ok(list("bob", &[id], price));
    }
    let ids = |code, cur, sort, offset, limit| {
        let (page, total) = s.chain.market(code, cur, sort, offset, limit).unwrap();
        (page.iter().map(|n| n.nft.id).collect::<Vec<_>>(), total)
    };
    assert_eq!(ids(None, None, MarketSort::Newest, 0, 10), (vec![4, 3, 2, 1], 4));
    assert_eq!(ids(None, Some("HIVE"), MarketSort::Cheapest, 0, 2), (vec![3, 1], 3));
    assert_eq!(ids(Some("STAR"), Some("HIVE"), MarketSort::Dearest, 1, 2), (vec![1, 3], 3));
    assert_eq!(ids(Some("ROCK"), None, MarketSort::Newest, 0, 10), (vec![], 0));
}

#[test]
fn an_old_data_file_is_started_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.redb");
    let db = redb::Database::create(&path).unwrap();
    let w = db.begin_write().unwrap();
    w.open_table(redb::TableDefinition::<&str, &[u8]>::new("nft_meta")).unwrap().insert("identity", b"x".as_slice()).unwrap();
    w.commit().unwrap();
    drop(db);
    let chain = NftChain::open(&path, ChainConfig::mainnet(START)).unwrap();
    assert_eq!(chain.synced_block().unwrap(), None);
}

#[test]
fn two_buyers_in_one_transaction_cannot_mix_payments() {
    let mut s = Sim::shop();
    s.ok(hold("carol", 1, "100.000 HIVE", 100));
    let mut ops = s.full_price();
    ops.push(share("dave", "bob", 1, 1));
    assert!(s.pays(ops).unwrap().contains("someone else"));
    assert_eq!(s.owner("STAR", 1).as_deref(), Some("bob"));
}
