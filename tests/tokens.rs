//! Token payments, checked against HiveDEX's real ledger code.
use hivedex_nft::*;
use hivedex_protocol::{CustomJsonOp, HiveBlock, HiveOperation, HiveTransaction, L1Asset, L1TransferOp};
use serde_json::{json, Value};

const START: u64 = 112_830_000; // after every HiveDEX rule change so far
const FEES: &str = "hivedex.exchange";
const PARTNER: &str = "hivedex-nft-fees";
const ONE: u64 = 1_000_000; // HASHSCORE has 6 decimals
const PRICE: &str = "500.000000 HASHSCORE";

struct Sim {
    chain: NftChain,
    ledger: HivedexLedger,
    next: u64,
    _dir: tempfile::TempDir,
}

fn act(id: &str, who: &str, body: Value) -> HiveOperation {
    HiveOperation::CustomJson(CustomJsonOp {
        id: id.into(),
        required_auths: vec![who.into()],
        required_posting_auths: vec![],
        json: body.to_string(),
    })
}
fn hive(from: &str, to: &str, raw: u128, memo: &str) -> HiveOperation {
    HiveOperation::Transfer(L1TransferOp {
        from: from.into(), to: to.into(), amount_raw: raw, asset: L1Asset::Hive, memo: memo.into(),
    })
}
fn nft(who: &str, body: Value) -> HiveOperation {
    act("hivedex-nft", who, body)
}
fn hold(who: &str) -> HiveOperation {
    hive(who, FEES, 10, &format!("hivedex-nft:hold:STAR/1:{PRICE}"))
}
fn tokens(who: &str, symbol: &str, shares: &[(&str, u64)]) -> HiveOperation {
    let recipients: Vec<_> = shares.iter().map(|(to, raw)| json!([to, raw.to_string()])).collect();
    act("hivedex", who, json!({"op": "token.transfer_many", "symbol": symbol, "recipients": recipients,
        "memo": "hivedex-nft:buy:STAR/1"}))
}
const DUE: [(&str, u64); 4] = [("bob", 470 * ONE), ("alice", 25 * ONE), (FEES, 5 * ONE / 2), (PARTNER, 5 * ONE / 2)];

impl Sim {
    /// bob is selling STAR #1 for 500 HASHSCORE, with 5% to alice. carol has 1,000 and dave has 100.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let chain = NftChain::open(dir.path().join("n.redb"), ChainConfig::mainnet(START)).unwrap();
        let ledger = HivedexLedger::open(dir.path().join("t.redb"), START).unwrap();
        let next = ledger.synced_block().unwrap() + 1;
        let mut s = Sim { chain, ledger, next, _dir: dir };
        while s.next < START {
            s.tokens_only(vec![]);
        }
        for symbol in ["HASHSCORE", "PEPE"] {
            s.block(vec![
                hive("issuer", "hive-swap.com", 50_000, &format!("hivedex:reserve:{symbol}")),
                act("hivedex", "issuer", json!({"op": "token.create", "symbol": symbol, "precision": 6,
                    "max_supply": "1000000000000000", "mintable": false, "initial_supply": "1000000000000000"})),
            ]);
        }
        for (to, amount) in [("carol", 1_000 * ONE), ("dave", 100 * ONE)] {
            s.block(vec![act("hivedex", "issuer", json!({"op": "token.transfer", "symbol": "HASHSCORE", "to": to, "amount": amount.to_string()}))]);
        }
        s.block(vec![act("hivedex", "issuer", json!({"op": "token.transfer", "symbol": "PEPE", "to": "carol", "amount": "9000000000"}))]);
        s.block(vec![
            hive("alice", FEES, 25_000, "hivedex-nft:reserve:STAR"),
            hive("alice", PARTNER, 25_000, "hivedex-nft:reserve:STAR"),
            nft("alice", json!({"op": "nft.create", "code": "STAR", "max_supply": 10, "royalty_bps": 500, "metadata": {"name": "Star"}})),
            nft("alice", json!({"op": "nft.mint", "code": "STAR", "items": [{"to": "bob"}]})),
            nft("bob", json!({"op": "nft.list", "nfts": [{"code": "STAR", "id": 1}], "price": PRICE})),
        ]);
        assert_eq!(s.last().error, None);
        assert_eq!(s.has("carol"), 1_000 * ONE);
        s
    }
    fn make(&mut self, operations: Vec<HiveOperation>) -> HiveBlock {
        let n = self.next;
        self.next += 1;
        HiveBlock {
            block_num: n,
            block_id: format!("{n:08x}{:032}", 0),
            previous: format!("{:08x}{:032}", n - 1, 0),
            timestamp: "2026-12-25T07:00:00".into(),
            witness: "w".into(),
            transactions: vec![HiveTransaction { tx_id: format!("{n:040x}"), operations }],
        }
    }
    fn tokens_only(&mut self, ops: Vec<HiveOperation>) {
        let b = self.make(ops);
        self.ledger.apply_block(&b).unwrap();
    }
    fn block(&mut self, ops: Vec<HiveOperation>) {
        let b = self.make(ops);
        self.ledger.apply_block(&b).unwrap();
        self.chain.apply_block(&b, &self.ledger).unwrap();
    }
    fn last(&self) -> Activity {
        self.chain.activity("", None, 1).unwrap().remove(0)
    }
    fn has(&self, who: &str) -> u64 {
        self.ledger.balance(who, "HASHSCORE").unwrap() as u64
    }
    fn owner(&self) -> String {
        self.chain.nft("STAR", 1).unwrap().unwrap().nft.owner
    }
    #[track_caller]
    fn refused(&mut self, op: HiveOperation, why: &str) {
        self.block(vec![op]);
        let error = self.last().error.expect("it was accepted");
        assert!(error.contains(why), "refused for another reason: {error}");
        assert_eq!(self.owner(), "bob");
    }
}

#[test]
fn an_nft_can_be_bought_with_a_token() {
    let mut s = Sim::new();
    s.block(vec![hold("carol")]);
    assert_eq!(s.last().error, None);
    s.block(vec![tokens("carol", "HASHSCORE", &DUE)]);
    let sale = s.last();
    assert_eq!((sale.kind.as_str(), sale.error, sale.paid_raw, sale.paid_in.as_deref()),
        ("nft.buy", None, Some(500 * ONE), Some("HASHSCORE")));
    assert_eq!(s.owner(), "carol");
    assert_eq!((s.has("carol"), s.has("bob"), s.has("alice")), (500 * ONE, 470 * ONE, 25 * ONE));
    assert_eq!((s.has(FEES), s.has(PARTNER)), (5 * ONE / 2, 5 * ONE / 2));
}

#[test]
fn tokens_nobody_has_buy_nothing() {
    let mut s = Sim::new();
    s.block(vec![hold("dave")]); // dave has 100 of the 500
    s.refused(tokens("dave", "HASHSCORE", &DUE), "no tokens moved");
    assert_eq!(s.last().paid_raw, None);
    assert_eq!((s.has("dave"), s.has("bob")), (100 * ONE, 0)); // all or nothing
    // Someone with nothing at all, and a token that doesn't exist.
    s.refused(tokens("mallory", "HASHSCORE", &DUE), "no tokens moved");
    s.refused(tokens("dave", "FAKECOIN", &DUE), "no tokens moved");
}

#[test]
fn the_right_token_and_every_share_are_needed() {
    let mut s = Sim::new();
    s.refused(tokens("carol", "HASHSCORE", &[("bob", ONE)]), "reserve it before paying");
    s.block(vec![hold("carol")]);
    s.refused(tokens("carol", "PEPE", &DUE), "wrong currency");
    s.refused(tokens("carol", "HASHSCORE", &DUE[..3]), "missing");
    s.refused(hive("carol", "bob", 470_000, "hivedex-nft:buy:STAR/1"), "wrong currency");
    s.refused(tokens("dave", "HASHSCORE", &[("bob", ONE)]), "someone else has reserved it");
    // A Posting key can't move tokens, so it can't buy either. HiveDEX ignores it, and so do we.
    let seq = s.last().seq;
    let HiveOperation::CustomJson(mut cj) = tokens("carol", "HASHSCORE", &DUE) else { unreachable!() };
    std::mem::swap(&mut cj.required_auths, &mut cj.required_posting_auths);
    s.block(vec![HiveOperation::CustomJson(cj)]);
    assert_eq!((s.last().seq, s.owner().as_str()), (seq, "bob"));
}

#[test]
fn reserving_costs_hive_even_when_the_price_is_in_tokens() {
    let mut s = Sim::new();
    s.refused(hive("carol", FEES, 9, &format!("hivedex-nft:hold:STAR/1:{PRICE}")), "too low");
    s.refused(hive("carol", FEES, 10, "hivedex-nft:hold:STAR/1:499.000000 HASHSCORE"), "price has changed");
}

#[test]
fn a_sale_waits_for_the_token_ledger() {
    let mut s = Sim::new();
    s.block(vec![hold("carol")]);
    let b = s.make(vec![tokens("carol", "HASHSCORE", &DUE)]);
    // The ledger hasn't seen this block, so nobody can say yet whether carol paid.
    assert!(matches!(s.chain.apply_block(&b, &s.ledger), Err(ChainError::LedgerBehind(_))));
    assert_eq!(s.owner(), "bob");
    s.ledger.apply_block(&b).unwrap();
    // Nor while it disagrees with another HiveDEX node.
    s.ledger.set_disagrees(true);
    assert!(matches!(s.chain.apply_block(&b, &s.ledger), Err(ChainError::LedgerBehind(_))));
    s.ledger.set_disagrees(false);
    s.chain.apply_block(&b, &s.ledger).unwrap();
    assert_eq!(s.owner(), "carol");
}

#[test]
fn prices_are_written_one_way() {
    for good in ["500.000000 HASHSCORE", "7 STARBITS", "0.00000100 SWAP", "10.000 HIVE"] {
        assert_eq!(String::from(Price::try_from(good.to_string()).unwrap()), good);
    }
    for bad in ["7. STARBITS", "07 STARBITS", "1.0 HIVE", "1.000  HIVE", "1.000 hive", "1.0.00 SWAP", "1e3 SWAP", "-1 SWAP", "1 ", " SWAP"] {
        assert!(Price::try_from(bad.to_string()).is_err(), "{bad}");
    }
    let key = |p: &str| Price::try_from(p.to_string()).unwrap().sort_key();
    assert!(key("2.000 HIVE") > key("1.50000000 SWAP"));
}

/* ---------- any token ---------- */

fn sell(price: &str) -> HiveOperation {
    nft("bob", json!({"op": "nft.list", "nfts": [{"code": "STAR", "id": 1}], "price": price}))
}
fn accept(what: Value) -> HiveOperation {
    nft("alice", json!({"op": "nft.set_currencies", "code": "STAR", "currencies": what}))
}

#[test]
fn a_token_works_as_soon_as_it_exists() {
    let mut s = Sim::new();
    s.refused(sell("5.0000 LATE"), "isn't accepted");
    s.refused(accept(json!(["LATE"])), "no such token");
    s.block(vec![
        hive("carol", "hive-swap.com", 50_000, "hivedex:reserve:LATE"),
        act("hivedex", "carol", json!({"op": "token.create", "symbol": "LATE", "precision": 4,
            "max_supply": "1000000000", "mintable": false, "initial_supply": "1000000000"})),
        sell("5.0000 LATE"), // not in the very block it's made in
    ]);
    assert!(s.last().error.unwrap().contains("isn't accepted"));
    s.refused(sell("5.000 LATE"), "isn't accepted"); // it has 4 decimals
    s.block(vec![sell("5.0000 LATE")]);
    assert_eq!(s.last().error, None);
    s.block(vec![hive("carol", FEES, 10, "hivedex-nft:hold:STAR/1:5.0000 LATE")]);
    assert_eq!(s.last().error, None);
    s.block(vec![tokens("carol", "LATE", &[("bob", 47_000), ("alice", 2_500), (FEES, 250), (PARTNER, 250)])]);
    assert_eq!((s.last().error, s.owner().as_str()), (None, "carol"));
    assert_eq!(s.ledger.balance("bob", "LATE").unwrap(), 47_000);
}

#[test]
fn a_creator_can_add_and_remove_tokens() {
    let mut s = Sim::new();
    s.block(vec![accept(json!(["PEPE", "HIVE"]))]);
    assert_eq!(s.last().error, None);
    s.refused(sell(PRICE), "doesn't accept");
    s.refused(hold("carol"), "doesn't accept"); // it was listed for HASHSCORE before
    s.block(vec![sell("1.000000 PEPE")]);
    assert_eq!(s.last().error, None);
    s.block(vec![accept(json!(["HASHSCORE"]))]);
    s.block(vec![sell(PRICE)]);
    s.block(vec![hold("carol")]);
    // Taking it away again doesn't cut off a buyer who is already paying.
    s.block(vec![accept(json!(["HBD"]))]);
    s.block(vec![tokens("carol", "HASHSCORE", &DUE)]);
    assert_eq!((s.last().error, s.owner().as_str()), (None, "carol"));
}

#[test]
fn naming_a_token_waits_for_the_token_ledger() {
    let mut s = Sim::new();
    for op in [sell("1.000000 PEPE"), accept(json!(["PEPE"]))] {
        let b = s.make(vec![op]);
        assert!(matches!(s.chain.apply_block(&b, &s.ledger), Err(ChainError::LedgerBehind(_))));
        s.ledger.apply_block(&b).unwrap();
        s.chain.apply_block(&b, &s.ledger).unwrap();
        assert_eq!(s.last().error, None);
    }
}
