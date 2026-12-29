use hivedex_nft::*;
use hivedex_protocol::{CustomJsonOp, HiveBlock, HiveOperation, HiveTransaction, L1Asset, L1TransferOp};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const START: u64 = 1_000;
const FEES: &str = "hivedex.exchange";
const PARTNER: &str = "hivedex-nft-fees";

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
fn the_test_chain_costs_less_and_has_every_rule_from_its_first_block() {
    let cfg = ChainConfig::testnet(TEST_START_BLOCK);
    let rule = cfg.fee_rule(TEST_START_BLOCK);
    assert_eq!(rule.split(rule.create_fee_raw), [(FEES, 1), (PARTNER, 1)]);
    assert!(cfg.v2_block <= TEST_START_BLOCK && cfg.v3_block <= TEST_START_BLOCK);
}

#[test]
fn starting_the_chain_over_throws_the_old_ledger_away() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nft.redb");
    let open = |start, id: &str| NftChain::open(&path, ChainConfig { id: id.into(), ..ChainConfig::testnet(start) });
    let mut s = Sim::new();
    s.ok(reserve("alice", "STAR"));
    let old = open(START, "x").unwrap();
    s.blocks.iter().for_each(|b| { old.apply_block(b, &NoTokens).unwrap(); });
    assert!(old.synced_block().unwrap().is_some());
    drop(old);
    assert!(open(START + 500, "y").is_err(), "another chain's file is left alone");
    assert!(open(START - 1, "x").is_err(), "an older program doesn't throw a newer ledger away");
    let new = open(START + 500, "x").unwrap();
    assert_eq!(new.synced_block().unwrap(), None);
    drop(new);
    assert!(open(START + 500, "x").is_ok());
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
    let half = |to| pay("alice", to, 1, L1Asset::Hive, "hivedex-nft-test:reserve:STAR");
    s.ok(vec![half(FEES), half(PARTNER)]);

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
    s.no(list("bob", &[2], "1.000000 SWAP"), "isn't accepted");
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

/* ---------- templates ---------- */

fn template_fee(who: &str, code: &str, times: u128) -> Vec<HiveOperation> {
    let half = |to| pay(who, to, 5 * times, L1Asset::Hive, &format!("hivedex-nft:template:{code}"));
    vec![half(FEES), half(PARTNER)]
}
fn design(who: &str, op: &str, extra: Value) -> HiveOperation {
    let mut body = json!({"op": op, "code": "STAR", "name": "Busker", "image": "https://x.io/b.png",
        "fields": {"type": "Guitar", "level": 1}});
    body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    act(who, body)
}
fn template(who: &str, extra: Value) -> Vec<HiveOperation> {
    let mut ops = template_fee(who, "STAR", 1);
    ops.push(design(who, "nft.create_template", extra));
    ops
}
fn copies(who: &str, template: u64, items: Value) -> HiveOperation {
    act(who, json!({"op": "nft.mint_template", "code": "STAR", "template": template, "items": items}))
}

#[test]
fn a_template_mints_matching_copies() {
    let mut s = Sim::star(100);
    s.ok(template("alice", json!({"max_copies": 5})));
    assert_eq!(s.activity().last().unwrap().paid_raw, Some(10));
    s.ok(copies("alice", 1, json!([{"to": "bob", "copies": 3}, {"to": "carol", "fields": {"level": 7}}])));
    let n = |s: &Sim, id| s.chain.nft("STAR", id).unwrap().unwrap();
    let third = n(&s, 3);
    assert_eq!((third.nft.owner.as_str(), third.nft.name.as_str(), third.nft.image.as_str()), ("bob", "Busker", "https://x.io/b.png"));
    assert_eq!((third.nft.template, third.nft.copy, third.max_copies), (Some(1), Some(3), Some(5)));
    assert_eq!(serde_json::to_value(&third.nft.fields).unwrap(), json!({"type": "Guitar", "level": 1}));
    assert_eq!(serde_json::to_value(&n(&s, 4).nft.fields).unwrap(), json!({"type": "Guitar", "level": 7}));
    // Two more would be six, or five with only one left.
    s.no(copies("alice", 1, json!([{"to": "bob", "copies": 2}])), "template's limit");
    s.ok(burn("bob", "STAR", &[1]));
    s.ok(copies("alice", 1, json!([{"to": "bob"}])));
    assert_eq!(n(&s, 5).nft.copy, Some(5));
    s.no(copies("alice", 1, json!([{"to": "bob"}])), "template's limit"); // burning doesn't make room
    // Copies can be sent and sold like any other NFT, and plain minting still works.
    s.ok(send("bob", "STAR", &[2], "dave"));
    s.ok(mint("alice", "STAR", &["bob"]));
    assert_eq!(n(&s, 6).nft.template, None);
    // Every reader sees the design.
    assert!(s.chain.owned_by("dave", "", 9).unwrap().iter().all(|v| v.nft.name == "Busker"));
    assert_eq!(s.chain.nfts("STAR", 0, 9).unwrap()[0].nft.name, "Busker");
    s.ok(list("dave", &[2], "1.000 HIVE"));
    assert_eq!(s.chain.market(None, None, MarketSort::Newest, 0, 9).unwrap().0[0].nft.name, "Busker");
}

#[test]
fn copies_change_only_where_they_may() {
    let mut s = Sim::star(100);
    s.ok(template("alice", json!({})));
    s.no(copies("alice", 1, json!([{"to": "bob", "fields": {"type": "Drums"}}])), "permanent");
    s.no(copies("alice", 1, json!([{"to": "bob", "fields": {"colour": "red"}}])), "no such field");
    s.no(copies("alice", 1, json!([{"to": "bob", "fields": {"level": "high"}}])), "wrong type");
    s.ok(copies("alice", 1, json!([{"to": "bob", "copies": 2}])));
    s.no(edit("alice", 1, json!({"type": "Drums"})), "permanent");
    s.ok(posting(edit("gamebot", 1, json!({"level": 9}))));
    let level = |id| s.chain.nft("STAR", id).unwrap().unwrap().nft.fields["level"].clone();
    assert_eq!((level(1), level(2)), (FieldValue::Number(9), FieldValue::Number(1)));
}

#[test]
fn a_design_locks_with_its_first_copy() {
    let mut s = Sim::star(100);
    s.ok(template("alice", json!({"max_copies": 9})));
    s.ok(design("alice", "nft.set_template", json!({"template": 1, "name": "Singer", "max_copies": 20})));
    s.no(design("bob", "nft.set_template", json!({"template": 1})), "only the collection's creator");
    s.no(design("alice", "nft.set_template", json!({"template": 2})), "no such template");
    s.ok(copies("alice", 1, json!([{"to": "bob", "copies": 4}])));
    s.no(design("alice", "nft.set_template", json!({"template": 1})), "first copy");
    let limit = |who, max| act(who, json!({"op": "nft.limit_template", "code": "STAR", "template": 1, "max_copies": max}));
    s.no(limit("alice", 21), "can't go up");
    s.no(limit("alice", 3), "already minted");
    s.no(limit("alice", 0), "at least 1");
    s.no(limit("bob", 10), "only the collection's creator");
    s.ok(limit("alice", 4));
    s.no(copies("alice", 1, json!([{"to": "bob"}])), "template's limit");
    // One without a limit can be given one later.
    s.ok(template("alice", json!({})));
    let t = s.chain.templates("STAR", 0, 9).unwrap();
    assert_eq!(t.iter().map(|t| (t.id, t.minted, t.design.max_copies)).collect::<Vec<_>>(), [(1, 4, Some(4)), (2, 0, None)]);
    s.no(act("alice", json!({"op": "nft.limit_template", "code": "STAR", "template": 2, "max_copies": 101})), "can't go up");
    s.ok(act("alice", json!({"op": "nft.limit_template", "code": "STAR", "template": 2, "max_copies": 50})));
}

#[test]
fn who_can_use_templates() {
    let mut s = Sim::star(6);
    s.ok(act("alice", json!({"op": "nft.set_minter", "code": "STAR", "account": "gamebot", "allowed": true})));
    s.no(template("bob", json!({})), "only the collection's creator");
    s.no(template("gamebot", json!({})), "only the collection's creator"); // minters mint, they don't design
    s.no(template("alice", json!({"max_copies": 7})), "collection's maximum");
    s.no(template("alice", json!({"max_copies": 0})), "at least 1");
    s.no(template("alice", json!({"name": " "})), "needs a name");
    s.no(template("alice", json!({"image": "javascript:x"})), "image link");
    s.no(template("alice", json!({"fields": {"colour": "red"}})), "no such field");
    s.ok(template("alice", json!({})));
    s.no(copies("bob", 1, json!([{"to": "bob"}])), "can't mint");
    s.no(copies("alice", 9, json!([{"to": "bob"}])), "no such template");
    s.no(copies("alice", 1, json!([{"to": "bob", "copies": 0}])), "1 to 50");
    s.no(copies("alice", 1, json!([])), "1 to 50");
    s.no(copies("alice", 1, json!([{"to": "bob", "copies": u64::MAX}, {"to": "bob", "copies": 2}])), "1 to 50");
    s.no(copies("alice", 1, json!([{"to": "null"}])), "null");
    s.no(posting(copies("alice", 1, json!([{"to": "bob"}]))), "Active key");
    s.no(copies("alice", 1, json!([{"to": "bob", "copies": 7}])), "maximum supply"); // no limit of its own
    s.ok(copies("gamebot", 1, json!([{"to": "bob", "copies": 6}])));
    s.ok(act("alice", json!({"op": "nft.close_minting", "code": "STAR"})));
    s.no(template("alice", json!({})), "closed");
}

#[test]
fn every_template_needs_its_own_fee() {
    let mut s = Sim::star(100);
    let make = || design("alice", "nft.create_template", json!({}));
    s.no(make(), "fee is missing");
    let mut half = template_fee("alice", "STAR", 1);
    half.truncate(1);
    half.push(make());
    s.no(half, "fee is missing");
    let mut other = template_fee("alice", "ROCK", 1); // paid for another collection
    other.push(make());
    s.no(other, "fee is missing");
    let mut theirs = template_fee("bob", "STAR", 1); // paid by somebody else
    theirs.push(make());
    s.no(theirs, "fee is missing");
    let hbd = |to| pay("alice", to, 5, L1Asset::Hbd, "hivedex-nft:template:STAR");
    s.no(vec![hbd(FEES), hbd(PARTNER), make()], "in HIVE");
    // One fee, two templates: only the first is made. Two fees make both.
    let mut two = template_fee("alice", "STAR", 1);
    two.extend([make(), make()]);
    s.block(two);
    assert_eq!(s.chain.collection("STAR").unwrap().unwrap().templates, 1);
    let mut paid = template_fee("alice", "STAR", 2);
    paid.extend([make(), make()]);
    s.block(paid);
    assert_eq!(s.chain.collection("STAR").unwrap().unwrap().templates, 3);
}

#[test]
fn new_rules_start_at_their_block_and_leave_the_past_alone() {
    let cfg = |v2_block| ChainConfig { v2_block, ..ChainConfig::mainnet(START) };
    let mut s = Sim::with(cfg(START + 6));
    s.ok(reserve("alice", "STAR"));
    s.ok(create("alice", "STAR", 100));
    s.no(template("alice", json!({})), "isn't switched on yet");
    s.no(act("alice", json!({"op": "nft.set_currencies", "code": "STAR", "currencies": ["HIVE"]})), "isn't switched on yet");
    // Nothing the older program wouldn't have written.
    let stored = serde_json::to_string(&s.chain.collection("STAR").unwrap().unwrap()).unwrap();
    assert!(!stored.contains("templates") && !stored.contains("currencies"), "{stored}");
    s.skip(2);
    s.ok(template("alice", json!({})));

    // A node that went past that block without knowing the rules has to start again. One that
    // updated in time carries on.
    let path = s.dir.path().join("late.redb");
    for (blocks, kept) in [(6, true), (7, false)] {
        let cfg = |v2_block| ChainConfig { v3_block: START + 99, ..cfg(v2_block) };
        let _ = std::fs::remove_file(&path);
        let late = NftChain::open(&path, cfg(START + 6)).unwrap();
        s.blocks[..blocks].iter().for_each(|b| { late.apply_block(b, &NoTokens).unwrap(); });
        drop(late);
        let db = redb::Database::create(&path).unwrap();
        let w = db.begin_write().unwrap();
        w.open_table(redb::TableDefinition::<&str, &[u8]>::new("nft_meta")).unwrap().remove("rules").unwrap();
        w.commit().unwrap();
        drop(db);
        let again = NftChain::open(&path, cfg(START + 6)).unwrap();
        assert_eq!(again.synced_block().unwrap().is_some(), kept, "{blocks} blocks");
    }
}

#[test]
fn a_creator_can_choose_hive_or_hbd() {
    let mut s = Sim::shop(); // #1 is for sale for 100 HIVE
    let accept = |who, what: Value| act(who, json!({"op": "nft.set_currencies", "code": "STAR", "currencies": what}));
    s.no(accept("bob", json!(["HIVE"])), "only the collection's creator");
    s.no(accept("alice", json!([])), "1 to 50");
    s.no(accept("alice", json!(["hive"])), "invalid currency");
    s.no(accept("alice", json!(["HP"])), "invalid currency");
    s.no(accept("alice", json!(["NOSUCH"])), "no such token");
    s.ok(hold("carol", 1, "100.000 HIVE", 100));
    s.ok(accept("alice", json!(["HBD"])));
    s.no(list("bob", &[2], "1.000 HIVE"), "doesn't accept");
    s.ok(list("bob", &[2], "1.000 HBD"));
    // Someone already paying isn't cut off. Nobody new can start.
    let ops = s.full_price();
    assert_eq!(s.pays(ops), None);
    s.ok(accept("alice", Value::Null));
    s.ok(list("carol", &[1], "100.000 HIVE"));
    s.ok(accept("alice", json!(["HBD"])));
    s.no(hold("dave", 1, "100.000 HIVE", 100), "doesn't accept");
    s.ok(accept("alice", json!(["HBD", "HIVE"])));
    s.ok(hold("dave", 1, "100.000 HIVE", 100));
}

/* ---------- no limit ---------- */

fn create_with(code: &str, max: Value) -> Vec<HiveOperation> {
    let mut ops = vec![];
    ops.extend(reserve("alice", code));
    ops.push(act("alice", json!({"op": "nft.create", "code": code, "max_supply": max, "royalty_bps": 0, "metadata": {"name": "X"}})));
    ops
}
fn lower(max: u64) -> HiveOperation {
    act("alice", json!({"op": "nft.lower_limits", "code": "OPEN", "max_supply": max}))
}

#[test]
fn a_collection_can_have_no_limit_and_get_one_later() {
    let mut s = Sim::new();
    s.block(create_with("OPEN", Value::Null));
    let max = |s: &Sim| s.chain.collection("OPEN").unwrap().unwrap().max_supply;
    assert_eq!(max(&s), None);
    let plain = |n| act("alice", json!({"op": "nft.mint", "code": "OPEN", "items": vec![json!({"to": "bob"}); n]}));
    s.ok(plain(3));
    // A template in it can still be limited, or not.
    let make = |extra: Value| {
        let mut body = json!({"op": "nft.create_template", "code": "OPEN", "name": "Rare"});
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let mut ops = template_fee("alice", "OPEN", 1);
        ops.push(act("alice", body));
        ops
    };
    s.ok(make(json!({"max_copies": 2})));
    s.ok(make(json!({})));
    s.no(make(json!({"max_copies": MAX_COLLECTION_SUPPLY + 1})), "collection's maximum");
    let copies = |t, n| act("alice", json!({"op": "nft.mint_template", "code": "OPEN", "template": t, "items": [{"to": "bob", "copies": n}]}));
    s.no(copies(1, 3), "template's limit");
    s.ok(copies(2, 50));
    s.ok(act("alice", json!({"op": "nft.limit_template", "code": "OPEN", "template": 2, "max_copies": 60})));
    // 53 are minted. The first limit can be anything from there, and then only goes down.
    s.no(lower(52), "already minted");
    s.no(lower(MAX_COLLECTION_SUPPLY + 1), "can't go up");
    s.ok(lower(28_800_000));
    assert_eq!(max(&s), Some(28_800_000));
    s.no(lower(28_800_001), "can't go up");
    s.ok(lower(53));
    s.no(plain(1), "maximum supply");
}

#[test]
fn leaving_the_limit_out_is_not_the_same_as_having_none() {
    let mut s = Sim::new();
    let mut ops = create_with("OPEN", json!(5));
    let body = json!({"op": "nft.create", "code": "OPEN", "royalty_bps": 0, "metadata": {"name": "X"}});
    *ops.last_mut().unwrap() = act("alice", body);
    s.block(ops);
    assert!(s.chain.collection("OPEN").unwrap().is_none());
    for bad in [json!(0), json!(MAX_COLLECTION_SUPPLY + 1)] {
        s.block(create_with("OPEN", bad));
        assert!(s.chain.collection("OPEN").unwrap().is_none());
    }
    s.block(create_with("OPEN", json!(MAX_COLLECTION_SUPPLY)));
    assert!(s.chain.collection("OPEN").unwrap().is_some());
}

#[test]
fn no_limit_starts_at_its_block() {
    let cfg = ChainConfig { v3_block: START + 3, ..ChainConfig::mainnet(START) };
    let mut s = Sim::with(cfg.clone());
    for max in [Value::Null, json!(10_000_001)] {
        s.block(create_with("OPEN", max));
        assert!(s.activity().last().unwrap().error.as_ref().unwrap().contains("for now"));
    }
    s.block(create_with("OLD", json!(10_000_000)));
    // Stored exactly as the older program wrote it.
    let stored = serde_json::to_string(&s.chain.collection("OLD").unwrap().unwrap()).unwrap();
    assert!(stored.contains(r#""max_supply":10000000,"#), "{stored}");
    s.block(create_with("OPEN", Value::Null));
    assert!(s.chain.collection("OPEN").unwrap().is_some());

    // The version before this one wrote "2". Past the block it has to read the chain again.
    let path = s.dir.path().join("late.redb");
    for (blocks, kept) in [(3, true), (4, false)] {
        let _ = std::fs::remove_file(&path);
        let late = NftChain::open(&path, cfg.clone()).unwrap();
        s.blocks[..blocks].iter().for_each(|b| { late.apply_block(b, &NoTokens).unwrap(); });
        drop(late);
        let db = redb::Database::create(&path).unwrap();
        let w = db.begin_write().unwrap();
        w.open_table(redb::TableDefinition::<&str, &[u8]>::new("nft_meta")).unwrap().insert("rules", b"2".as_slice()).unwrap();
        w.commit().unwrap();
        drop(db);
        assert_eq!(NftChain::open(&path, cfg.clone()).unwrap().synced_block().unwrap().is_some(), kept, "{blocks} blocks");
    }
}

/* ---------- the list of nodes, and the archive ---------- */

fn announce(who: &str, url: &str) -> HiveOperation {
    posting(act(who, json!({"op": "node.announce", "name": "My node", "url": url, "region": "US-East"})))
}

#[test]
fn a_node_can_be_listed_changed_and_removed() {
    let mut s = Sim::new();
    s.ok(announce("bob", "https://nft.bob.example"));
    s.ok(announce("alice", "https://a.example:8443"));
    s.ok(announce("bob", "https://new.bob.example"));
    let list = |s: &Sim| s.chain.nodes().unwrap().iter().map(|n| format!("{} {}", n.account, n.url)).collect::<Vec<_>>();
    assert_eq!(list(&s), ["alice https://a.example:8443", "bob https://new.bob.example"]);
    assert_eq!(s.activity().last().unwrap().kind, "node.announce");
    for bad in [
        "http://a.example", "https://a.example/", "https://a.example/path", "https://localhost", "https://127.0.0.1", "https://1.2.3.4:8443",
        "https://a.example:80", "https://a.example:0443", "https://a.example:99999", "https://u@a.example", "https://A.example", "https://a..example", "https://-a.example",
        "https://[::1]", "https://a.example?x", "javascript:x", "",
    ] {
        s.no(announce("carol", bad), "address must look like");
    }
    s.no(act("carol", json!({"op": "node.announce", "name": " ", "url": "https://a.example"})), "name");
    s.no(act("carol", json!({"op": "node.announce", "name": "a\nb", "url": "https://a.example"})), "name");
    s.ok(posting(act("alice", json!({"op": "node.remove"}))));
    assert_eq!(list(&s).len(), 1);
}

#[test]
fn the_node_list_never_changes_the_fingerprint() {
    // The version before this one saw an action it didn't know. Both must end up with the same ledger.
    let run = |op: &str| {
        let mut s = Sim::star(9);
        s.block(vec![posting(act("bob", json!({"op": op, "name": "N", "url": "https://a.example"})))]);
        s.block(vec![mint("alice", "STAR", &["bob"])])
    };
    assert_eq!(run("node.announce"), run("nothing.known"));
    assert_eq!(run("node.remove"), run("nothing.known"));
}

#[test]
fn an_archive_holds_everything_and_shows_tampering() {
    let mut s = Sim::shop();
    s.ok(announce("bob", "https://nft.bob.example"));
    let mut file = vec![];
    let info = s.chain.write_archive(&mut file).unwrap().unwrap();
    assert_eq!(info.fingerprint, s.chain.snapshot_fingerprint().unwrap());
    assert_eq!(Some(info.state_root.clone()), s.chain.state_root(info.block).unwrap());
    assert_eq!(check_archive(&file[..]).unwrap(), info);
    // Another node's file is the same, byte for byte.
    let mut again = vec![];
    s.chain.write_archive(&mut again).unwrap();
    assert_eq!(file, again);

    use std::io::{Read, Write};
    let mut text = String::new();
    flate2::read::GzDecoder::new(&file[..]).read_to_string(&mut text).unwrap();
    assert!(text.contains("\"owner\":\"bob\""));
    let pack = |text: &str| {
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        gz.write_all(text.as_bytes()).unwrap();
        gz.finish().unwrap()
    };
    assert!(check_archive(&pack(&text)[..]).is_ok());
    let changed = text.replacen("\"owner\":\"bob\"", "\"owner\":\"eve\"", 1);
    assert!(check_archive(&pack(&changed)[..]).is_err());
    let cut = &text[..text.trim_end().rfind('\n').unwrap()];
    assert!(check_archive(&pack(cut)[..]).is_err());
    assert!(check_archive(&file[..file.len() / 2]).is_err());
}

/* ---------- mint credits ---------- */

fn credits(from: &str, raw: u128, code: &str) -> HiveOperation {
    pay(from, PARTNER, raw, L1Asset::Hive, &format!("hivedex-nft:credits:{code}"))
}
/// alice has STAR, with no limit, and new collections start with only this many credits.
fn with_credits(free_credits: u64) -> Sim {
    let mut s = Sim::with(ChainConfig { free_credits, ..ChainConfig::mainnet(START) });
    s.ok(reserve("alice", "STAR"));
    s.ok(act("alice", json!({"op": "nft.create", "code": "STAR", "max_supply": null, "royalty_bps": 0, "metadata": {"name": "Rock Stars"},
        "fields": {"type": {"type": "string"}, "level": {"type": "number"}}})));
    s
}
fn left(s: &Sim) -> u64 {
    s.chain.collection("STAR").unwrap().unwrap().credits
}

#[test]
fn credits_cost_a_ten_thousandth_of_a_hive_and_new_collections_get_10_000() {
    let mut s = Sim::star(10);
    assert_eq!(left(&s), 10_000);
    s.ok(credits("alice", 1, "STAR")); // 0.001 HIVE, the least Hive can send
    assert_eq!(left(&s), 10_010);
    s.ok(credits("alice", 1_000, "STAR")); // 1 HIVE
    assert_eq!(left(&s), 20_010);
    let last = s.activity().pop().unwrap();
    assert_eq!((last.kind.as_str(), last.paid_raw, last.paid_in.as_deref()), ("nft.credits", Some(1_000), Some("HIVE")));
}

#[test]
fn every_nft_uses_one_credit_however_it_is_minted() {
    let mut s = with_credits(5);
    s.ok(mint("alice", "STAR", &["bob", "carol"]));
    assert_eq!(left(&s), 3);
    s.ok(template("alice", json!({"max_copies": 9}))); // making a template uses none
    assert_eq!(left(&s), 3);
    s.no(copies("alice", 1, json!([{"to": "bob", "copies": 4}])), "not enough mint credits");
    s.ok(copies("alice", 1, json!([{"to": "bob", "copies": 2}, {"to": "carol"}])));
    assert_eq!(left(&s), 0);
    s.no(mint("alice", "STAR", &["bob"]), "not enough mint credits");
    s.ok(burn("bob", "STAR", &[1])); // burning gives nothing back
    s.no(mint("alice", "STAR", &["bob"]), "not enough mint credits");
    // Buying and minting works in one transaction, in that order only.
    s.block(vec![mint("alice", "STAR", &["dave"]), credits("alice", 1, "STAR")]);
    assert_eq!((left(&s), s.owned("dave").len()), (10, 0));
    s.block(vec![credits("alice", 1, "STAR"), mint("alice", "STAR", &["dave"; 15])]);
    assert_eq!((left(&s), s.owned("dave").len()), (5, 15));
}

#[test]
fn credits_belong_to_the_collection() {
    let mut s = with_credits(0);
    s.ok(credits("bob", 1, "STAR")); // anyone can pay
    s.no(mint("bob", "STAR", &["bob"]), "can't mint"); // which doesn't let them mint
    s.ok(act("alice", json!({"op": "nft.set_minter", "code": "STAR", "account": "gamebot", "allowed": true})));
    s.ok(mint("gamebot", "STAR", &["bob"]));
    assert_eq!(left(&s), 9);
    s.ok(reserve("bob", "ROCK"));
    s.ok(create("bob", "ROCK", 5));
    s.no(mint("bob", "ROCK", &["bob"]), "not enough mint credits"); // STAR's don't count
}

#[test]
fn credits_cannot_be_had_for_less() {
    let mut s = with_credits(0);
    let memo = "hivedex-nft:credits:STAR";
    s.no(pay("alice", PARTNER, 1_000, L1Asset::Hbd, memo), "in HIVE");
    s.no(credits("alice", 0, "STAR"), "can't buy");
    s.no(credits("alice", u128::MAX, "STAR"), "can't buy");
    s.no(credits("alice", u128::from(u64::MAX / 10) + 1, "STAR"), "can't buy");
    s.no(credits(PARTNER, 1_000, "STAR"), "from itself");
    for code in ["ROCK", "star", "STAR ", ""] {
        s.no(credits("alice", 1_000, code), "no such collection");
    }
    // Money sent anywhere else, or for the other chain, buys nothing.
    s.block(vec![pay("alice", FEES, 1_000, L1Asset::Hive, memo), pay("alice", "mallory", 1_000, L1Asset::Hive, memo)]);
    s.block(vec![pay("alice", PARTNER, 1_000, L1Asset::Hive, "hivedex-nft-test:credits:STAR")]);
    assert_eq!(left(&s), 0);
    // Nor does a creation or template fee count twice.
    s.ok(template("alice", json!({})));
    assert_eq!(left(&s), 0);
    s.ok(act("alice", json!({"op": "nft.close_minting", "code": "STAR"})));
    s.no(credits("alice", 1_000, "STAR"), "closed for good");
}

#[test]
fn credits_always_add_up() {
    // Whatever order things happen in: free + bought = minted + left.
    let mut s = with_credits(7);
    let mut bought = 0;
    for n in 0..200u64 {
        match n * 7919 % 5 {
            0 => {
                let raw = n % 3;
                s.block(vec![credits("bob", raw.into(), "STAR")]);
                bought += raw * 10;
            }
            1 | 2 => { s.block(vec![mint("alice", "STAR", &vec!["bob"; (n % 9 + 1) as usize])]); }
            3 => { s.block(vec![burn("bob", "STAR", &[n / 2])]); }
            _ => { s.block(vec![mint("mallory", "STAR", &["mallory"])]); }
        }
        let c = s.chain.collection("STAR").unwrap().unwrap();
        assert_eq!(7 + bought, c.minted + c.credits);
    }
    assert!(s.chain.collection("STAR").unwrap().unwrap().minted > 100);
}
