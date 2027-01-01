use crate::archive::{ArchiveInfo, ArchiveWriter};
use crate::nodes::*;
use crate::ops::*;
use hivedex_protocol::{
    parse_custom_json, AccountName, HiveBlock, HiveOperation, HiveTransaction,
    L1TransferOp, ParsedCustomJson, ProtocolOp, Symbol, TokenMetadata,
};
use redb::{Database, ReadableTable, Table, TableDefinition};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Everything nodes must agree on. Keys: `c/CODE` collection, `r/CODE` paid reservation,
/// `n/CODE/ID` NFT, `o/ACCOUNT/CODE/ID` who owns what, `s/CODE/ID` for sale,
/// `t/CODE/NUMBER` template.
const STATE: TableDefinition<&str, &[u8]> = TableDefinition::new("nft_state");
const META: TableDefinition<&str, &[u8]> = TableDefinition::new("nft_meta");
const ROOTS: TableDefinition<u64, &[u8]> = TableDefinition::new("nft_state_roots");
/// History for the website. Not part of what nodes compare.
const ACTIVITY: TableDefinition<u64, &[u8]> = TableDefinition::new("nft_activity");

/// Finds activity: `tx/ID/SEQ`, `account/NAME/SEQ`, `code/CODE/SEQ`, `nft/CODE/ID/SEQ`.
const LOOKUP: TableDefinition<&str, ()> = TableDefinition::new("nft_lookup");
/// Who runs a node, by account. Not part of the ledger or its fingerprint.
const NODES: TableDefinition<&str, &[u8]> = TableDefinition::new("nft_nodes");
/// Raise this when stored history changes shape. The node then reads the chain again from the start.
const FORMAT: &str = "3";
/// The newest rules this program knows. See `is_outdated`.
const RULES: &str = "3";

/// How long a buyer has to pay after reserving an NFT (about 3 minutes, as in HiveDEX).
pub const HOLD_BLOCKS: u64 = 60;

/// How long a paid collection code is held for the payer (about 50 minutes, as in HiveDEX).
pub const RESERVATION_BLOCKS: u64 = 1_000;
/// Where the test chain begins (about 5:20 AM Eastern, 2026-12-29). Every node must use the same one.
/// Earlier tests ran from block 112,825,000. A node that still has one throws it away.
pub const TEST_START_BLOCK: u64 = 112_945_000;
/// The highest maximum supply before `v3_block`.
const OLD_MAX_SUPPLY: u64 = 10_000_000;

/// Who gets the creation and sale fees, and what creating costs, from one block on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeeRule {
    pub from_block: u64,
    /// Gets half of the creation and sale fees, any amount too small to halve, and every reservation fee.
    pub account: String,
    /// The pool for people who run nodes. Gets the other half, and everything paid for mint credits.
    /// `None` means `account` gets it all.
    pub partner: Option<String>,
    pub create_fee_raw: u64,
}

impl FeeRule {
    /// How a fee is divided. Nobody holds the money: the payer pays each account directly.
    pub fn split(&self, raw: u64) -> Vec<(&str, u64)> {
        let half = self.partner.as_ref().map_or(0, |_| raw / 2);
        let mut shares = vec![(self.account.as_str(), raw - half)];
        if let Some(partner) = self.partner.as_deref().filter(|_| half > 0) {
            shares.push((partner, half));
        }
        shares
    }

    /// Who mint credits are paid to.
    pub fn pool(&self) -> &str {
        self.partner.as_deref().unwrap_or(&self.account)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainConfig {
    pub id: String,
    pub start_block: u64,
    /// Oldest first. To change something after launch, add a rule with a future block and give
    /// every node time to update.
    pub fees: Vec<FeeRule>,
    /// The market's share of each sale, in hundredths of a percent.
    pub sale_fee_bps: u64,
    /// What a buyer pays to reserve an NFT, so blocking sales isn't free.
    pub hold_fee_bps: u64,
    /// Templates, prices in any HiveDEX token, and each creator's choice of currencies start here.
    pub v2_block: u64,
    /// Collections with no limit, or one over 10,000,000, start here.
    pub v3_block: u64,
    /// The only tokens accepted before `v2_block`, and their decimals.
    pub tokens: Vec<(String, u8)>,
    /// What making a template costs, shared like the creation fee.
    pub template_fee_raw: u64,
    /// Reserving an NFT that's priced in a token costs this much HIVE.
    pub token_hold_fee_raw: u64,
    /// How many mint credits 0.001 HIVE buys, the least Hive can send. Minting one NFT uses one.
    pub credits_per_raw: u64,
    /// What every new collection starts with.
    pub free_credits: u64,
}

impl ChainConfig {
    pub fn mainnet(start_block: u64) -> Self {
        Self {
            id: "hivedex-nft".into(),
            start_block,
            fees: vec![FeeRule {
                from_block: 0,
                account: "hivedex.exchange".into(),
                partner: Some("hivedex-nft-fees".into()),
                create_fee_raw: 50_000, // 50.000 HIVE
            }],
            sale_fee_bps: 100,      // 1%
            hold_fee_bps: 10,       // 0.1%
            v2_block: 0,
            v3_block: 0,
            tokens: vec![],
            template_fee_raw: 10,   // 0.010 HIVE
            token_hold_fee_raw: 10, // 0.010 HIVE
            credits_per_raw: 10,    // 0.0001 HIVE each
            free_credits: 10_000,
        }
    }

    /// Same rules under a separate ID, with a token fee so trying it out is nearly free.
    pub fn testnet(start_block: u64) -> Self {
        let real = Self::mainnet(start_block);
        let fees = vec![FeeRule { create_fee_raw: 2, ..real.fees[0].clone() }]; // 0.002 HIVE, the least that can be halved
        Self {
            id: "hivedex-nft-test".into(),
            fees,
            tokens: vec![("HASHSCORE".into(), 6), ("SWAP".into(), 8)],
            ..real
        }
    }

    pub fn fee_rule(&self, block_num: u64) -> &FeeRule {
        let current = self.fees.iter().rev().find(|rule| rule.from_block <= block_num);
        current.unwrap_or(&self.fees[0])
    }

    /// What reserving costs, and in what.
    pub fn hold_fee<'a>(&self, price: &'a Price) -> (u64, &'a str) {
        if price.is_token() {
            return (self.token_hold_fee_raw, "HIVE");
        }
        ((price.raw * self.hold_fee_bps).div_ceil(10_000).max(1), &price.currency)
    }

    /// How many decimals a token has. `None` if it can't be used here.
    fn decimals(&self, block_num: u64, symbol: &str, ledger: &dyn TokenLedger) -> Result<Option<u8>, ChainError> {
        if block_num >= self.v2_block {
            return ledger.decimals(block_num, symbol);
        }
        Ok(self.tokens.iter().find(|(name, _)| name == symbol).map(|(_, decimals)| *decimals))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collection {
    pub code: String,
    pub creator: String,
    pub metadata: TokenMetadata,
    /// `None` means no limit.
    pub max_supply: Option<u64>,
    /// How many were ever minted, which is also the newest NFT's number.
    pub minted: u64,
    pub burned: u64,
    pub royalty_bps: u16,
    pub minting_closed: bool,
    pub minters: BTreeSet<String>,
    pub fields: BTreeMap<String, FieldDef>,
    pub created_block: u64,
    /// How many templates were ever made, which is also the newest one's number.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub templates: u64,
    /// What its NFTs can be sold for. `None` means HIVE, HBD and every HiveDEX token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currencies: Option<BTreeSet<String>>,
    /// How many more NFTs can be minted before someone has to buy credits.
    #[serde(default)]
    pub credits: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A card that was set up once. The design can't change after the first copy is minted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Template {
    pub code: String,
    pub id: u64,
    #[serde(flatten)]
    pub design: Design,
    /// How many copies were ever minted, which is also the newest copy's number.
    pub minted: u64,
    pub created_block: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Nft {
    pub code: String,
    pub id: u64,
    pub owner: String,
    pub name: String,
    pub image: String,
    pub image_sha256: String,
    pub fields: Fields,
    pub minted_block: u64,
    /// The template it's a copy of. The name, image and any fields it doesn't have itself are then
    /// kept there, not here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<u64>,
    /// Which copy it is, counting from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<u64>,
}

/// An NFT that is for sale. It can't be sent or burned until it's sold or unlisted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    pub code: String,
    pub id: u64,
    pub seller: String,
    pub price: Price,
    pub listed_block: u64,
    pub hold: Option<Hold>,
}

/// A buyer's turn to pay. The shares are fixed here, so nothing can change under a buyer who is paying.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub buyer: String,
    pub last_block: u64,
    /// Who must be paid what, in thousandths, all in one transaction.
    pub payments: BTreeMap<String, u64>,
}

impl Listing {
    fn held(&self, block_num: u64) -> bool {
        self.hold.as_ref().is_some_and(|h| h.last_block >= block_num)
    }
}

/// An NFT with everything its template gives it, and its listing if it's for sale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NftView {
    #[serde(flatten)]
    pub nft: Nft,
    /// The most copies its template allows, if it has a limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_copies: Option<u64>,
    pub listing: Option<Listing>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarketSort {
    Newest,
    Cheapest,
    Dearest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Reservation {
    account: String,
    last_block: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    #[serde(default)]
    pub seq: u64,
    pub block_num: u64,
    pub tx_id: String,
    pub account: String,
    pub kind: String,
    /// Why it was refused. `None` means it went through.
    pub error: Option<String>,
    /// What was paid, in thousandths, for payments only.
    pub paid_raw: Option<u64>,
    pub paid_in: Option<String>,
    /// NFTs this changed, as `CODE/ID`.
    pub nfts: Vec<String>,
    /// The Hive block's time, UTC.
    #[serde(default)]
    pub time: String,
    /// The action itself, or the payment's memo. `None` if it couldn't be read.
    #[serde(default)]
    pub details: Option<serde_json::Value>,
}

#[derive(Debug, thiserror::Error)]
pub enum ChainError {
    #[error("expected block {expected}, got {got}")]
    WrongBlock { expected: u64, got: u64 },
    #[error("block {0} doesn't follow the one before it")]
    BrokenChain(u64),
    #[error("this data belongs to a different chain ID or starting block")]
    WrongChain,
    #[error("waiting for the token ledger to reach block {0}")]
    LedgerBehind(u64),
    #[error("storage: {0}")]
    Storage(String),
}

macro_rules! storage_errors {
    ($($t:ty),*) => {$(
        impl From<$t> for ChainError {
            fn from(e: $t) -> Self { ChainError::Storage(e.to_string()) }
        }
    )*};
}
storage_errors!(
    redb::DatabaseError,
    redb::TransactionError,
    redb::TableError,
    redb::StorageError,
    redb::CommitError,
    serde_json::Error
);

/// A refused action changes nothing. A storage fault stops the whole block.
enum Fail {
    Refused(&'static str),
    Fault(ChainError),
}
impl<E: Into<ChainError>> From<E> for Fail {
    fn from(e: E) -> Self {
        Fail::Fault(e.into())
    }
}
type Outcome<T = ()> = Result<T, Fail>;

fn require(ok: bool, why: &'static str) -> Outcome {
    ok.then_some(()).ok_or(Fail::Refused(why))
}

fn nft_key(code: &str, id: u64) -> String {
    format!("n/{code}/{id:010}")
}
fn sale_key(code: &str, id: u64) -> String {
    format!("s/{code}/{id:010}")
}
fn template_key(code: &str, id: u64) -> String {
    format!("t/{code}/{id:010}")
}
fn owner_key(owner: &str, code: &str, id: u64) -> String {
    format!("o/{owner}/{code}/{id:010}")
}

impl Collection {
    fn add_field(&mut self, name: &str, def: &FieldDef) -> Outcome {
        // "Rarity" and "rarity" would only confuse people.
        let taken = self.fields.keys().any(|k| k.eq_ignore_ascii_case(name));
        require(!taken, "the collection already has that field")?;
        require(self.fields.len() < MAX_FIELDS, "at most 32 fields")?;
        self.fields.insert(name.to_string(), def.clone());
        Ok(())
    }

    fn check_currency(&self, currency: &str) -> Outcome {
        let ok = self.currencies.as_ref().is_none_or(|all| all.contains(currency));
        require(ok, "the collection's creator doesn't accept that currency")
    }

    /// A design this collection can have.
    fn check_design(&self, design: &Design) -> Outcome {
        for (name, value) in &design.fields {
            self.check_field(name, value)?;
        }
        let fits = design.max_copies.is_none_or(|max| max <= self.max_supply.unwrap_or(MAX_COLLECTION_SUPPLY));
        require(fits, "the limit is over the collection's maximum supply")
    }

    /// Whether the sender may mint this many, and takes the credits for them.
    fn use_credits(&mut self, sender: &AccountName, count: u64) -> Outcome {
        let allowed = self.creator == sender.as_str() || self.minters.contains(sender.as_str());
        require(allowed, "you can't mint in this collection")?;
        require(!self.minting_closed, "minting is closed for good")?;
        require(self.max_supply.is_none_or(|max| self.minted + count <= max), "that would go over the maximum supply")?;
        self.credits = self.credits.checked_sub(count).ok_or(Fail::Refused("not enough mint credits"))?;
        Ok(())
    }

    fn check_field(&self, name: &str, value: &FieldValue) -> Outcome<&FieldDef> {
        let def = self
            .fields
            .get(name)
            .ok_or(Fail::Refused("the collection has no such field"))?;
        require(def.field_type == value.field_type(), "wrong type of value for that field")?;
        Ok(def)
    }
}

/// One action's changes, held back until the whole action is known to be good.
struct Draft<'a, 'txn> {
    state: &'a Table<'txn, &'static str, &'static [u8]>,
    ledger: &'a dyn TokenLedger,
    changes: BTreeMap<String, Option<Vec<u8>>>,
}

impl Draft<'_, '_> {
    fn get<T: DeserializeOwned>(&self, key: &str) -> Outcome<Option<T>> {
        if let Some(change) = self.changes.get(key) {
            return Ok(change.as_deref().map(serde_json::from_slice).transpose()?);
        }
        let stored = self.state.get(key)?;
        Ok(stored.map(|v| serde_json::from_slice(v.value())).transpose()?)
    }

    fn put<T: Serialize>(&mut self, key: String, value: &T) -> Outcome {
        self.changes.insert(key, Some(serde_json::to_vec(value)?));
        Ok(())
    }

    fn collection(&self, code: &Symbol) -> Outcome<Collection> {
        self.get(&format!("c/{code}"))?
            .ok_or(Fail::Refused("no such collection"))
    }

    fn put_collection(&mut self, c: &Collection) -> Outcome {
        self.put(format!("c/{}", c.code), c)
    }

    fn own_collection(&self, code: &Symbol, sender: &AccountName) -> Outcome<Collection> {
        let c = self.collection(code)?;
        require(c.creator == sender.as_str(), "only the collection's creator can do this")?;
        Ok(c)
    }

    fn template(&self, code: &Symbol, id: u64) -> Outcome<Template> {
        self.get(&template_key(code.as_str(), id))?.ok_or(Fail::Refused("no such template"))
    }

    fn put_template(&mut self, t: &Template) -> Outcome {
        self.put(template_key(&t.code, t.id), t)
    }

    fn own_nft(&self, r: &NftRef, sender: &AccountName) -> Outcome<Nft> {
        let nft: Nft = self
            .get(&nft_key(r.code.as_str(), r.id))?
            .ok_or(Fail::Refused("no such NFT"))?;
        require(nft.owner == sender.as_str(), "you don't own that NFT")?;
        Ok(nft)
    }

    fn listing(&self, code: &str, id: u64) -> Outcome<Option<Listing>> {
        self.get(&sale_key(code, id))
    }

    /// An NFT its owner is free to send or burn.
    fn free_nft(&self, r: &NftRef, sender: &AccountName) -> Outcome<Nft> {
        let nft = self.own_nft(r, sender)?;
        let listed = self.listing(&nft.code, nft.id)?.is_some();
        require(!listed, "take it off the market first")?;
        Ok(nft)
    }

    fn change_owner(&mut self, mut nft: Nft, to: &str) -> Outcome {
        self.changes.insert(owner_key(&nft.owner, &nft.code, nft.id), None);
        nft.owner = to.to_string();
        self.put(owner_key(&nft.owner, &nft.code, nft.id), &())?;
        self.put(nft_key(&nft.code, nft.id), &nft)
    }

    /// `ID:hold:CODE/ID:PRICE`, paid to the fee account. Naming the price means a buyer can't be
    /// caught out by a last-second change. `None` when the transfer isn't for this chain.
    fn hold(&mut self, cfg: &ChainConfig, block_num: u64, t: &L1TransferOp) -> Option<Outcome> {
        let rest = t.memo.strip_prefix(&cfg.id)?.strip_prefix(":hold:")?;
        if t.to != cfg.fee_rule(block_num).account {
            return None;
        }
        Some((|| {
            let bad = Fail::Refused("unreadable reservation");
            let Some((nft, price)) = rest.split_once(':') else { return Err(bad) };
            let Some(r) = parse_ref(nft) else { return Err(bad) };
            let price = Price::try_from(price.to_string()).map_err(Fail::Refused)?;
            let mut l = self
                .listing(r.code.as_str(), r.id)?
                .ok_or(Fail::Refused("it isn't for sale"))?;
            require(l.price == price, "the price has changed")?;
            require(l.seller != t.from, "it's your own NFT")?;
            require(!l.held(block_num), "someone else is buying it right now")?;
            let (hold_fee, currency) = cfg.hold_fee(&price);
            require(currency_of(t.asset) == currency, "paid in the wrong currency")?;
            require(
                t.amount_raw >= u128::from(hold_fee),
                "the reservation fee is too low",
            )?;
            let c = self.collection(&r.code)?;
            c.check_currency(&price.currency)?;
            let fee = price.raw * cfg.sale_fee_bps / 10_000;
            let royalty = price.raw * u64::from(c.royalty_bps) / 10_000;
            let mut payments = BTreeMap::new();
            let mut shares = vec![(l.seller.as_str(), price.raw - fee - royalty), (c.creator.as_str(), royalty)];
            shares.extend(cfg.fee_rule(block_num).split(fee));
            for (to, raw) in shares {
                // Nobody has to pay themselves.
                if raw > 0 && to != t.from {
                    *payments.entry(to.to_string()).or_insert(0) += raw;
                }
            }
            l.hold = Some(Hold {
                buyer: t.from.clone(),
                last_block: block_num + HOLD_BLOCKS,
                payments,
            });
            self.put(sale_key(&l.code, l.id), &l)
        })())
    }

    /// Every payment for one NFT in one transaction. All the shares have to be there.
    fn buy(&mut self, r: Option<NftRef>, paid: &Payment) -> Outcome {
        let r = r.ok_or(Fail::Refused("unreadable payment"))?;
        let l = self
            .listing(r.code.as_str(), r.id)?
            .ok_or(Fail::Refused("it isn't for sale"))?;
        let hold = l.hold.ok_or(Fail::Refused("reserve it before paying"))?;
        // A late payment still counts, as long as nobody else has reserved it since.
        require(
            paid.from == Some(hold.buyer.as_str()),
            "someone else has reserved it",
        )?;
        require(paid.currency == Some(l.price.currency.as_str()), "paid in the wrong currency")?;
        for (to, due) in &hold.payments {
            require(paid.to(to) >= u128::from(*due), "part of the payment is missing")?;
        }
        let nft: Nft = self
            .get(&nft_key(&l.code, l.id))?
            .ok_or(Fail::Refused("no such NFT"))?;
        self.changes.insert(sale_key(&l.code, l.id), None);
        self.change_owner(nft, &hold.buyer)
    }

    /// `ID:reserve:CODE`, paid to the fee account. The partner's half has the same memo and is in
    /// the same transaction (`all`). `None` when the transfer isn't for this chain.
    fn reserve(&mut self, cfg: &ChainConfig, block_num: u64, t: &L1TransferOp, all: &Payment) -> Option<Outcome> {
        let code = t.memo.strip_prefix(&cfg.id)?.strip_prefix(":reserve:")?;
        let rule = cfg.fee_rule(block_num);
        if t.to != rule.account {
            return None;
        }
        Some((|| {
            let code = Symbol::parse(code)
                .map_err(|_| Fail::Refused("a code is 2 to 10 letters and digits, letter first"))?;
            require(all.currency == Some("HIVE"), "the creation fee must be paid in HIVE")?;
            for (to, due) in rule.split(rule.create_fee_raw) {
                // Nobody has to pay themselves.
                let paid = all.to(to) >= u128::from(due) || to == t.from;
                require(paid, "the creation fee is too low")?;
            }
            require(
                self.get::<Collection>(&format!("c/{code}"))?.is_none(),
                "that code is taken",
            )?;
            let key = format!("r/{code}");
            let held = self.get::<Reservation>(&key)?;
            require(
                held.is_none_or(|r| r.last_block < block_num),
                "that code is reserved right now",
            )?;
            let last_block = block_num + RESERVATION_BLOCKS;
            self.put(key, &Reservation { account: t.from.clone(), last_block })
        })())
    }

    /// `ID:credits:CODE`, paid to the pool in HIVE. Anyone can buy them for any collection. They belong to
    /// the collection, and can't be sent on or paid back. `None` when the transfer isn't for this chain.
    fn buy_credits(&mut self, cfg: &ChainConfig, block_num: u64, t: &L1TransferOp) -> Option<Outcome> {
        let code = t.memo.strip_prefix(&cfg.id)?.strip_prefix(":credits:")?;
        let pool = cfg.fee_rule(block_num).pool();
        if t.to != pool {
            return None;
        }
        Some((|| {
            let code = Symbol::parse(code).ok().filter(|c| c.as_str() == code);
            let code = code.ok_or(Fail::Refused("no such collection"))?;
            require(currency_of(t.asset) == "HIVE", "credits must be paid for in HIVE")?;
            require(t.from != pool, "the pool can't buy credits from itself")?;
            let mut c = self.collection(&code)?;
            require(!c.minting_closed, "minting is closed for good")?;
            let bought = u64::try_from(t.amount_raw).ok().and_then(|raw| raw.checked_mul(cfg.credits_per_raw));
            let bought = bought.filter(|n| *n > 0).ok_or(Fail::Refused("that amount can't buy credits"))?;
            c.credits = c.credits.checked_add(bought).ok_or(Fail::Refused("that amount can't buy credits"))?;
            self.put_collection(&c)
        })())
    }

    /// `ID:template:CODE`, paid in the same transaction. Each template made there needs its own fee.
    fn template_fee(&self, cfg: &ChainConfig, block_num: u64, paid: &Payment, sender: &str, made: u64) -> Outcome {
        for (to, due) in cfg.fee_rule(block_num).split(cfg.template_fee_raw) {
            // Nobody has to pay themselves.
            let ok = paid.to(to) >= u128::from(due * (made + 1)) || to == sender;
            require(ok, "the template fee is missing or too low")?;
        }
        require(paid.shares.is_empty() || paid.currency == Some("HIVE"), "the template fee must be paid in HIVE")
    }

    fn run(&mut self, cfg: &ChainConfig, block_num: u64, sender: &AccountName, op: &NftOp) -> Outcome {
        require(!op.is_v2() || block_num >= cfg.v2_block, "that isn't switched on yet")?;
        match op {
            NftOp::Create { code, max_supply, royalty_bps, metadata, fields } => {
                let ok = block_num >= cfg.v3_block || max_supply.is_some_and(|max| max <= OLD_MAX_SUPPLY);
                require(ok, "the maximum supply must be 1 to 10,000,000 for now")?;
                let key = format!("r/{code}");
                let paid = self.get::<Reservation>(&key)?.is_some_and(|r| {
                    r.account == sender.as_str() && r.last_block >= block_num
                });
                require(paid, "pay the creation fee for this code first")?;
                self.changes.insert(key, None);
                let mut c = Collection {
                    code: code.to_string(),
                    creator: sender.to_string(),
                    metadata: metadata.clone(),
                    max_supply: *max_supply,
                    minted: 0,
                    burned: 0,
                    royalty_bps: *royalty_bps,
                    minting_closed: false,
                    minters: BTreeSet::new(),
                    fields: BTreeMap::new(),
                    created_block: block_num,
                    templates: 0,
                    currencies: None,
                    credits: cfg.free_credits,
                };
                for (name, def) in fields {
                    c.add_field(name, def)?;
                }
                self.put_collection(&c)
            }
            NftOp::SetMeta { code, metadata } => {
                let mut c = self.own_collection(code, sender)?;
                c.metadata = metadata.clone();
                self.put_collection(&c)
            }
            NftOp::LowerLimits { code, max_supply, royalty_bps } => {
                let mut c = self.own_collection(code, sender)?;
                if let Some(max) = *max_supply {
                    require(max <= c.max_supply.unwrap_or(MAX_COLLECTION_SUPPLY), "the maximum supply can't go up")?;
                    require(max >= c.minted.max(1), "more than that are already minted")?;
                    c.max_supply = Some(max);
                }
                if let Some(bps) = *royalty_bps {
                    require(bps <= c.royalty_bps, "the royalty can't go up")?;
                    c.royalty_bps = bps;
                }
                self.put_collection(&c)
            }
            NftOp::SetMinter { code, account, allowed } => {
                let mut c = self.own_collection(code, sender)?;
                if *allowed {
                    c.minters.insert(account.to_string());
                    require(c.minters.len() <= MAX_MINTERS, "at most 20 minters")?;
                } else {
                    c.minters.remove(account.as_str());
                }
                self.put_collection(&c)
            }
            NftOp::CloseMinting { code } => {
                let mut c = self.own_collection(code, sender)?;
                c.minting_closed = true;
                self.put_collection(&c)
            }
            NftOp::Mint { code, items } => {
                let mut c = self.collection(code)?;
                c.use_credits(sender, items.len() as u64)?;
                for item in items {
                    for (name, value) in &item.fields {
                        c.check_field(name, value)?;
                    }
                    c.minted += 1;
                    let nft = Nft {
                        code: c.code.clone(),
                        id: c.minted,
                        owner: item.to.to_string(),
                        name: item.name.clone(),
                        image: item.image.clone(),
                        image_sha256: item.image_sha256.clone(),
                        fields: item.fields.clone(),
                        minted_block: block_num,
                        template: None,
                        copy: None,
                    };
                    self.put(owner_key(&nft.owner, &nft.code, nft.id), &())?;
                    self.put(nft_key(&nft.code, nft.id), &nft)?;
                }
                self.put_collection(&c)
            }
            NftOp::CreateTemplate { code, design } => {
                let mut c = self.own_collection(code, sender)?;
                require(!c.minting_closed, "minting is closed for good")?;
                require(c.templates < MAX_TEMPLATES, "at most 100,000 templates")?;
                c.check_design(design)?;
                c.templates += 1;
                self.put_template(&Template {
                    code: c.code.clone(),
                    id: c.templates,
                    design: design.clone(),
                    minted: 0,
                    created_block: block_num,
                })?;
                self.put_collection(&c)
            }
            NftOp::SetTemplate { code, template, design } => {
                let c = self.own_collection(code, sender)?;
                let mut t = self.template(code, *template)?;
                require(t.minted == 0, "it can't change after the first copy is minted")?;
                c.check_design(design)?;
                t.design = design.clone();
                self.put_template(&t)
            }
            NftOp::LimitTemplate { code, template, max_copies } => {
                let c = self.own_collection(code, sender)?;
                let mut t = self.template(code, *template)?;
                let now = t.design.max_copies.or(c.max_supply).unwrap_or(MAX_COLLECTION_SUPPLY);
                require(*max_copies <= now, "the limit can't go up")?;
                require(*max_copies >= t.minted, "more copies than that are already minted")?;
                t.design.max_copies = Some(*max_copies);
                self.put_template(&t)
            }
            NftOp::MintTemplate { code, template, items } => {
                let mut c = self.collection(code)?;
                let count = items.iter().map(|i| i.copies).sum::<u64>();
                c.use_credits(sender, count)?;
                let mut t = self.template(code, *template)?;
                let fits = t.design.max_copies.is_none_or(|max| t.minted + count <= max);
                require(fits, "that would go over the template's limit")?;
                for item in items {
                    for (name, value) in &item.fields {
                        let def = c.check_field(name, value)?;
                        let fixed = def.permanent && t.design.fields.contains_key(name);
                        require(!fixed, "the template already fills in that permanent field")?;
                    }
                    for _ in 0..item.copies {
                        c.minted += 1;
                        t.minted += 1;
                        let nft = Nft {
                            code: c.code.clone(),
                            id: c.minted,
                            owner: item.to.to_string(),
                            name: String::new(),
                            image: String::new(),
                            image_sha256: String::new(),
                            fields: item.fields.clone(),
                            minted_block: block_num,
                            template: Some(t.id),
                            copy: Some(t.minted),
                        };
                        self.put(owner_key(&nft.owner, &nft.code, nft.id), &())?;
                        self.put(nft_key(&nft.code, nft.id), &nft)?;
                    }
                }
                self.put_template(&t)?;
                self.put_collection(&c)
            }
            NftOp::SetCurrencies { code, currencies } => {
                let mut c = self.own_collection(code, sender)?;
                for name in currencies.iter().flatten().filter(|n| *n != "HIVE" && *n != "HBD") {
                    let exists = cfg.decimals(block_num, name, self.ledger)?.is_some();
                    require(exists, "there's no such token on HiveDEX")?;
                }
                c.currencies = currencies.clone();
                self.put_collection(&c)
            }
            NftOp::Transfer { nfts, to, .. } => {
                for r in nfts {
                    let nft = self.free_nft(r, sender)?;
                    require(to != sender, "you already own it")?;
                    self.change_owner(nft, to.as_str())?;
                }
                Ok(())
            }
            NftOp::List { nfts, price } => {
                if price.is_token() {
                    let decimals = cfg.decimals(block_num, &price.currency, self.ledger)?;
                    require(decimals == Some(price.decimals), "that token, or its decimals, isn't accepted here")?;
                }
                for r in nfts {
                    let nft = self.own_nft(r, sender)?;
                    self.collection(&r.code)?.check_currency(&price.currency)?;
                    let old = self.listing(&nft.code, nft.id)?;
                    require(!old.is_some_and(|l| l.held(block_num)), "someone is buying it right now")?;
                    self.put(sale_key(&nft.code, nft.id), &Listing {
                        code: nft.code,
                        id: nft.id,
                        seller: nft.owner,
                        price: price.clone(),
                        listed_block: block_num,
                        hold: None,
                    })?;
                }
                Ok(())
            }
            NftOp::Unlist { nfts } => {
                for r in nfts {
                    let nft = self.own_nft(r, sender)?;
                    let old = self.listing(&nft.code, nft.id)?.ok_or(Fail::Refused("it isn't for sale"))?;
                    require(!old.held(block_num), "someone is buying it right now")?;
                    self.changes.insert(sale_key(&nft.code, nft.id), None);
                }
                Ok(())
            }
            NftOp::Burn { nfts } => {
                for r in nfts {
                    let nft = self.free_nft(r, sender)?;
                    self.changes.insert(owner_key(&nft.owner, &nft.code, nft.id), None);
                    self.changes.insert(nft_key(&nft.code, nft.id), None);
                    let mut c = self.collection(&r.code)?;
                    c.burned += 1;
                    self.put_collection(&c)?;
                }
                Ok(())
            }
            NftOp::AddField { code, name, def } => {
                let mut c = self.own_collection(code, sender)?;
                c.add_field(name, def)?;
                self.put_collection(&c)
            }
            NftOp::SetEditors { code, name, editors } => {
                let mut c = self.own_collection(code, sender)?;
                let def = c.fields.get_mut(name);
                def.ok_or(Fail::Refused("the collection has no such field"))?.editors =
                    editors.clone();
                self.put_collection(&c)
            }
            NftOp::SetFields { code, nfts } => {
                let c = self.collection(code)?;
                for edit in nfts {
                    let key = nft_key(code.as_str(), edit.id);
                    let mut nft: Nft = self.get(&key)?.ok_or(Fail::Refused("no such NFT"))?;
                    let design = nft.template.map(|id| self.template(code, id)).transpose()?.map(|t| t.design);
                    for (name, value) in &edit.fields {
                        let def = c.check_field(name, value)?;
                        require(
                            c.creator == sender.as_str() || def.editors.contains(sender),
                            "you can't edit that field",
                        )?;
                        require(
                            !(def.permanent
                                && (nft.fields.contains_key(name)
                                    || design.as_ref().is_some_and(|d| d.fields.contains_key(name)))),
                            "that field is permanent",
                        )?;
                        nft.fields.insert(name.clone(), value.clone());
                    }
                    self.put(key, &nft)?;
                }
                Ok(())
            }
        }
    }
}

/// `CODE/ID`, written only one way.
fn parse_ref(text: &str) -> Option<NftRef> {
    let (code, id) = text.split_once('/')?;
    let r = NftRef { code: Symbol::parse(code).ok()?, id: id.parse().ok()? };
    (format!("{}/{}", r.code, r.id) == text).then_some(r)
}

/// `ID:buy:CODE/ID`: the part after `buy:`.
fn buy_memo<'a>(chain_id: &str, t: &'a L1TransferOp) -> Option<&'a str> {
    t.memo.strip_prefix(chain_id)?.strip_prefix(":buy:")
}

/// Everything paid towards one NFT at once.
struct Payment<'a> {
    /// `None` if it came from more than one account.
    from: Option<&'a str>,
    /// `None` if it was in more than one currency.
    currency: Option<&'a str>,
    shares: Vec<(&'a str, u128)>,
}

impl<'a> Payment<'a> {
    fn of(transfers: &[&'a L1TransferOp]) -> Self {
        let first = transfers.first();
        Payment {
            from: first.map(|t| t.from.as_str()).filter(|f| transfers.iter().all(|t| t.from == *f)),
            currency: first
                .map(|t| currency_of(t.asset))
                .filter(|c| transfers.iter().all(|t| currency_of(t.asset) == *c)),
            shares: transfers.iter().map(|t| (t.to.as_str(), t.amount_raw)).collect(),
        }
    }

    fn to(&self, account: &str) -> u128 {
        let theirs = self.shares.iter().filter(|(who, _)| *who == account);
        theirs.fold(0, |sum, (_, raw)| sum.saturating_add(*raw))
    }

    fn total(&self) -> Option<u64> {
        let sum = self.shares.iter().try_fold(0u128, |sum, (_, raw)| sum.checked_add(*raw))?;
        u64::try_from(sum).ok()
    }

    fn details(&self, memo: &str) -> serde_json::Value {
        let shares = self.shares.iter();
        let shares: Vec<_> =
            shares.map(|(to, raw)| serde_json::json!({"to": to, "raw": raw.to_string()})).collect();
        serde_json::json!({"memo": memo, "payments": shares})
    }
}

fn transfers(tx: &HiveTransaction) -> impl Iterator<Item = &L1TransferOp> {
    tx.operations.iter().filter_map(|op| match op {
        HiveOperation::Transfer(t) => Some(t),
        _ => None,
    })
}

/// This transfer and any others from the same account with the same memo.
fn same_payment<'a>(tx: &'a HiveTransaction, t: &L1TransferOp) -> Vec<&'a L1TransferOp> {
    transfers(tx).filter(|o| o.from == t.from && o.memo == t.memo).collect()
}

fn template_fees<'a>(chain_id: &str, tx: &'a HiveTransaction, from: &str, code: &str) -> Vec<&'a L1TransferOp> {
    let memo = format!("{chain_id}:template:{code}");
    transfers(tx).filter(|t| t.from == from && t.memo == memo).collect()
}

fn payments_for<'a>(chain_id: &str, tx: &'a HiveTransaction, nft: &str) -> Vec<&'a L1TransferOp> {
    transfers(tx).filter(|t| buy_memo(chain_id, t) == Some(nft)).collect()
}

/// Knows whether HiveDEX let a token transfer through. Posting one on Hive proves nothing by itself:
/// anyone can post a transfer of tokens they don't have.
pub trait TokenLedger {
    /// `ChainError::LedgerBehind` if it hasn't got to that block yet. The NFT block then waits.
    fn went_through(&self, block_num: u64, tx_id: &str, op_index: u32) -> Result<bool, ChainError>;
    /// How many decimals a token has, or `None` if it wasn't created before this block.
    fn decimals(&self, block_num: u64, symbol: &str) -> Result<Option<u8>, ChainError>;
}

/// For a chain without tokens.
pub struct NoTokens;
impl TokenLedger for NoTokens {
    fn went_through(&self, block_num: u64, _: &str, _: u32) -> Result<bool, ChainError> {
        Err(ChainError::LedgerBehind(block_num))
    }
    fn decimals(&self, _: u64, _: &str) -> Result<Option<u8>, ChainError> {
        Ok(None)
    }
}

fn changed_nfts(changes: &BTreeMap<String, Option<Vec<u8>>>) -> Vec<String> {
    let mut nfts = BTreeSet::new();
    for key in changes.keys() {
        if let ["n" | "s", code, id] = key.split('/').collect::<Vec<_>>()[..] {
            nfts.insert((code, id.parse::<u64>().unwrap_or(0)));
        }
    }
    nfts.into_iter().map(|(code, id)| format!("{code}/{id}")).collect()
}

pub(crate) fn hash_part(h: &mut blake3::Hasher, bytes: &[u8]) {
    h.update(&(bytes.len() as u64).to_be_bytes());
    h.update(bytes);
}

fn last_block(
    meta: &impl ReadableTable<&'static str, &'static [u8]>,
) -> Result<Option<(u64, String)>, ChainError> {
    let stored = meta.get("last_block")?;
    Ok(stored.map(|v| serde_json::from_slice(v.value())).transpose()?)
}

/// Whether the file has to be thrown away and the chain read again from the start: the history has
/// another shape, this node passed a block that changed the rules before it knew the new ones, or the
/// chain was started over from a later block.
fn is_outdated(db: &Database, cfg: &ChainConfig) -> Result<bool, ChainError> {
    let read = db.begin_read()?;
    let meta = match read.open_table(META) {
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(false),
        other => other?,
    };
    let format = meta.get("format")?;
    let knew = meta.get("rules")?.map_or(b'1', |r| r.value().first().copied().unwrap_or(b'1'));
    let last = last_block(&meta)?.map(|(num, _)| num);
    let missed = [(b'2', cfg.v2_block), (b'3', cfg.v3_block)]
        .iter()
        .any(|(rules, from)| knew < *rules && last.is_some_and(|num| num >= *from));
    let restarted = meta.get("identity")?.is_some_and(|v| {
        let old = std::str::from_utf8(v.value()).ok().and_then(|v| v.rsplit_once('@'));
        old.is_some_and(|(id, from)| id == cfg.id && from.parse::<u64>().is_ok_and(|from| from < cfg.start_block))
    });
    Ok(missed || restarted || format.is_none_or(|f| f.value() != FORMAT.as_bytes()))
}

pub struct NftChain {
    db: Database,
    cfg: ChainConfig,
}

impl NftChain {
    pub fn open(path: impl AsRef<Path>, cfg: ChainConfig) -> Result<Self, ChainError> {
        // redb would otherwise use up to 1 GB of memory as a cache.
        let open = || Database::builder().set_cache_size(16 << 20).create(&path);
        let mut db = open()?;
        if is_outdated(&db, &cfg)? {
            drop(db);
            std::fs::remove_file(&path).map_err(|e| ChainError::Storage(e.to_string()))?;
            db = open()?;
        }
        let w = db.begin_write()?;
        {
            let mut meta = w.open_table(META)?;
            w.open_table(STATE)?;
            w.open_table(ROOTS)?;
            w.open_table(ACTIVITY)?;
            w.open_table(LOOKUP)?;
            w.open_table(NODES)?;
            meta.insert("format", FORMAT.as_bytes())?;
            meta.insert("rules", RULES.as_bytes())?;
            let identity = format!("{}@{}", cfg.id, cfg.start_block);
            let stored = meta.get("identity")?.map(|v| v.value().to_vec());
            match stored {
                Some(v) if v != identity.as_bytes() => return Err(ChainError::WrongChain),
                Some(_) => {}
                None => {
                    meta.insert("identity", identity.as_bytes())?;
                }
            }
        }
        w.commit()?;
        Ok(Self { db, cfg })
    }

    /// Apply the next irreversible Hive block. All of it is saved, or none of it.
    pub fn apply_block(&self, block: &HiveBlock, tokens: &impl TokenLedger) -> Result<String, ChainError> {
        let w = self.db.begin_write()?;
        let root;
        {
            let mut meta = w.open_table(META)?;
            let mut state = w.open_table(STATE)?;
            let mut roots = w.open_table(ROOTS)?;
            let mut activity = w.open_table(ACTIVITY)?;
            let mut lookup = w.open_table(LOOKUP)?;
            let mut nodes = w.open_table(NODES)?;

            let last = last_block(&meta)?;
            let expected = last.as_ref().map_or(self.cfg.start_block, |(n, _)| n + 1);
            if block.block_num != expected {
                return Err(ChainError::WrongBlock { expected, got: block.block_num });
            }
            let mut h = blake3::Hasher::new();
            if let Some((num, id)) = &last {
                if *id != block.previous {
                    return Err(ChainError::BrokenChain(block.block_num));
                }
                h.update(roots.get(num)?.ok_or(ChainError::BrokenChain(*num))?.value());
            } else {
                hash_part(&mut h, self.cfg.id.as_bytes());
            }
            h.update(&block.block_num.to_be_bytes());
            hash_part(&mut h, block.block_id.as_bytes());

            let mut next_activity = activity.last()?.map_or(0, |(k, _)| k.value() + 1);
            for tx in &block.transactions {
                let mut bought = BTreeSet::new();
                let mut templates_made: BTreeMap<String, u64> = BTreeMap::new();
                for (op_index, op) in tx.operations.iter().enumerate() {
                    let mut draft = Draft { state: &state, ledger: tokens, changes: BTreeMap::new() };
                    let mut counts = true; // whether it's part of the ledger and its fingerprint
                    let (account, kind, paid, details, outcome) = match op {
                        HiveOperation::Transfer(t) => {
                            let (kind, transfers, outcome) = if let Some(nft) = buy_memo(&self.cfg.id, t) {
                                if !bought.insert(nft) {
                                    continue; // dealt with at its first payment
                                }
                                let all = payments_for(&self.cfg.id, tx, nft);
                                let outcome = draft.buy(parse_ref(nft), &Payment::of(&all));
                                ("nft.buy", all, outcome)
                            } else if let Some(o) = draft.hold(&self.cfg, block.block_num, t) {
                                ("nft.hold", vec![t], o)
                            } else if let Some(o) = draft.buy_credits(&self.cfg, block.block_num, t) {
                                ("nft.credits", vec![t], o)
                            } else {
                                let all = same_payment(tx, t);
                                match draft.reserve(&self.cfg, block.block_num, t, &Payment::of(&all)) {
                                    Some(o) => ("nft.reserve", all, o),
                                    None => continue,
                                }
                            };
                            let payment = Payment::of(&transfers);
                            let paid = payment.total().zip(payment.currency.map(str::to_string));
                            let details = payment.details(&t.memo);
                            (t.from.clone(), kind, paid, Some(details), outcome)
                        }
                        HiveOperation::CustomJson(cj) if cj.id == hivedex_protocol::PROTOCOL_ID => {
                            // A HiveDEX token payment: one action that pays everyone or nobody.
                            let Ok(Some(ParsedCustomJson {
                                sender,
                                op: ProtocolOp::TokenTransferMany { symbol, recipients, memo: Some(memo) },
                                posting: _,
                            })) = parse_custom_json(cj)
                            else {
                                continue;
                            };
                            let Some(nft) = memo.strip_prefix(&self.cfg.id).and_then(|m| m.strip_prefix(":buy:"))
                            else {
                                continue;
                            };
                            let payment = Payment {
                                from: Some(sender.as_str()),
                                currency: Some(symbol.as_str()),
                                shares: recipients.iter().map(|r| (r.to.as_str(), r.amount)).collect(),
                            };
                            let moved = tokens.went_through(block.block_num, &tx.tx_id, op_index as u32)?;
                            let outcome = if moved {
                                draft.buy(parse_ref(nft), &payment)
                            } else {
                                Err(Fail::Refused("HiveDEX refused the token payment, so no tokens moved"))
                            };
                            let paid = payment.total().filter(|_| moved).map(|raw| (raw, symbol.to_string()));
                            let details = Some(payment.details(&memo));
                            (sender.to_string(), "nft.buy", paid, details, outcome)
                        }
                        HiveOperation::CustomJson(cj) if parse_node_op(&self.cfg.id, cj).is_some() => {
                            counts = false;
                            match parse_node_op(&self.cfg.id, cj) {
                                Some(Ok((sender, op))) => {
                                    let account = sender.to_string();
                                    let details = Some(serde_json::to_value(&op)?);
                                    let kind = op.kind();
                                    match op {
                                        NodeOp::Announce { name, url, region } => {
                                            let block_num = block.block_num;
                                            let account = account.clone();
                                            let entry = NodeEntry { account, name, url, region, block_num };
                                            nodes.insert(sender.as_str(), serde_json::to_vec(&entry)?.as_slice())?;
                                        }
                                        NodeOp::Remove {} => {
                                            nodes.remove(sender.as_str())?;
                                        }
                                    }
                                    (account, kind, None, details, Ok(()))
                                }
                                Some(Err(why)) => {
                                    let signer = cj.required_posting_auths.first().or(cj.required_auths.first());
                                    let account = signer.cloned().unwrap_or_default();
                                    (account, "node.announce", None, None, Err(Fail::Refused(why)))
                                }
                                None => continue,
                            }
                        }
                        HiveOperation::CustomJson(cj) => match parse_nft_op(&self.cfg.id, cj) {
                            None => continue,
                            Some(Err(why)) => {
                                let signer = cj.required_auths.first();
                                let signer = signer.or(cj.required_posting_auths.first());
                                let account = signer.cloned().unwrap_or_default();
                                (account, "invalid", None, None, Err(Fail::Refused(why)))
                            }
                            Some(Ok((sender, op))) => {
                                let mut paid = None;
                                let mut o = draft.run(&self.cfg, block.block_num, &sender, &op);
                                if let (Ok(()), NftOp::CreateTemplate { code, .. }) = (&o, &op) {
                                    let fees = template_fees(&self.cfg.id, tx, sender.as_str(), code.as_str());
                                    let fees = Payment::of(&fees);
                                    let made = templates_made.entry(code.to_string()).or_insert(0);
                                    o = draft.template_fee(&self.cfg, block.block_num, &fees, sender.as_str(), *made);
                                    if o.is_ok() {
                                        *made += 1;
                                        paid = Some((self.cfg.template_fee_raw, "HIVE".to_string()));
                                    }
                                }
                                let details = Some(serde_json::to_value(&op)?);
                                (sender.to_string(), op.kind(), paid, details, o)
                            }
                        },
                        _ => continue,
                    };
                    let changes = draft.changes;
                    let error = match outcome {
                        Err(Fail::Fault(e)) => return Err(e),
                        Err(Fail::Refused(why)) => Some(why.to_string()),
                        Ok(()) if !counts => None,
                        Ok(()) => {
                            h.update(&(changes.len() as u64).to_be_bytes());
                            for (key, value) in &changes {
                                hash_part(&mut h, key.as_bytes());
                                match value {
                                    Some(v) => {
                                        h.update(&[1]);
                                        hash_part(&mut h, v);
                                        state.insert(key.as_str(), v.as_slice())?;
                                    }
                                    None => {
                                        h.update(&[0]);
                                        state.remove(key.as_str())?;
                                    }
                                }
                            }
                            None
                        }
                    };
                    let nfts = if error.is_none() { changed_nfts(&changes) } else { vec![] };
                    let mut finds = vec![format!("tx/{}", tx.tx_id), format!("account/{account}")];
                    if error.is_none() {
                        for key in changes.keys() {
                            let mut parts = key.split('/');
                            match (parts.next(), parts.next()) {
                                (Some("o"), Some(owner)) => finds.push(format!("account/{owner}")),
                                (Some("c" | "n" | "s" | "t"), Some(code)) => finds.push(format!("code/{code}")),
                                _ => {}
                            }
                        }
                        finds.extend(nfts.iter().map(|n| format!("nft/{n}")));
                    }
                    for find in finds {
                        lookup.insert(format!("{find}/{next_activity:012}").as_str(), ())?;
                    }
                    let entry = Activity {
                        seq: next_activity,
                        block_num: block.block_num,
                        tx_id: tx.tx_id.clone(),
                        account,
                        kind: kind.into(),
                        error,
                        paid_raw: paid.as_ref().map(|(raw, _)| *raw),
                        paid_in: paid.map(|(_, currency)| currency),
                        nfts,
                        time: block.timestamp.clone(),
                        details,
                    };
                    activity.insert(next_activity, serde_json::to_vec(&entry)?.as_slice())?;
                    next_activity += 1;
                }
            }
            root = h.finalize();
            roots.insert(block.block_num, root.as_bytes().as_slice())?;
            let last = serde_json::to_vec(&(block.block_num, &block.block_id))?;
            meta.insert("last_block", last.as_slice())?;
        }
        w.commit()?;
        Ok(hex::encode(root.as_bytes()))
    }

    fn read<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, ChainError> {
        let state = self.db.begin_read()?.open_table(STATE)?;
        let stored = state.get(key)?;
        Ok(stored.map(|v| serde_json::from_slice(v.value())).transpose()?)
    }

    pub fn collection(&self, code: &str) -> Result<Option<Collection>, ChainError> {
        self.read(&format!("c/{code}"))
    }

    pub fn nft(&self, code: &str, id: u64) -> Result<Option<NftView>, ChainError> {
        let nft = self.read(&nft_key(code, id))?;
        nft.map(|nft| self.view(nft)).transpose()
    }

    fn view(&self, mut nft: Nft) -> Result<NftView, ChainError> {
        let listing = self.read(&sale_key(&nft.code, nft.id))?;
        let mut max_copies = None;
        if let Some(t) = nft.template.map(|id| self.template(&nft.code, id)).transpose()?.flatten() {
            max_copies = t.design.max_copies;
            nft.name = t.design.name;
            nft.image = t.design.image;
            nft.image_sha256 = t.design.image_sha256;
            for (name, value) in t.design.fields {
                nft.fields.entry(name).or_insert(value);
            }
        }
        Ok(NftView { nft, max_copies, listing })
    }

    pub fn template(&self, code: &str, id: u64) -> Result<Option<Template>, ChainError> {
        self.read(&template_key(code, id))
    }

    /// In number order, starting after `after` (0 for the first page).
    pub fn templates(&self, code: &str, after: u64, limit: usize) -> Result<Vec<Template>, ChainError> {
        self.list(&format!("t/{code}/"), &format!("{after:010}"), limit)
    }

    /// What an account owns, starting after `after`, which is `CODE/ID` (empty for the first page).
    pub fn owned_by(&self, account: &str, after: &str, limit: usize) -> Result<Vec<NftView>, ChainError> {
        let state = self.db.begin_read()?.open_table(STATE)?;
        let prefix = format!("o/{account}/");
        let start = match after.split_once('/').and_then(|(c, id)| Some((c, id.parse().ok()?))) {
            Some((code, id)) => owner_key(account, code, id),
            None => prefix.clone(),
        };
        let mut owned = Vec::new();
        for entry in state.range(start.as_str()..)? {
            let (key, _) = entry?;
            let Some(rest) = key.value().strip_prefix(&prefix) else { break };
            if owned.len() == limit {
                break;
            }
            if key.value() != start {
                if let Some(v) = state.get(format!("n/{rest}").as_str())? {
                    owned.push(self.view(serde_json::from_slice(v.value())?)?);
                }
            }
        }
        Ok(owned)
    }

    pub fn config(&self) -> &ChainConfig {
        &self.cfg
    }

    /// The last block applied, or `None` before the first one.
    pub fn synced_block(&self) -> Result<Option<u64>, ChainError> {
        let meta = self.db.begin_read()?.open_table(META)?;
        Ok(last_block(&meta)?.map(|(num, _)| num))
    }

    /// Two nodes that agree on this agree on everything up to that block.
    pub fn state_root(&self, block_num: u64) -> Result<Option<String>, ChainError> {
        let roots = self.db.begin_read()?.open_table(ROOTS)?;
        let root = roots.get(block_num)?.map(|v| hex::encode(v.value()));
        Ok(root)
    }

    fn list<T: DeserializeOwned>(
        &self,
        prefix: &str,
        after: &str,
        limit: usize,
    ) -> Result<Vec<T>, ChainError> {
        let state = self.db.begin_read()?.open_table(STATE)?;
        let start = format!("{prefix}{after}");
        let mut found = Vec::new();
        for entry in state.range(start.as_str()..)? {
            let (key, value) = entry?;
            if !key.value().starts_with(prefix) || found.len() == limit {
                break;
            }
            if key.value() != start {
                found.push(serde_json::from_slice(value.value())?);
            }
        }
        Ok(found)
    }

    /// In code order, starting after `after` (empty for the first page).
    pub fn collections(&self, after: &str, limit: usize) -> Result<Vec<Collection>, ChainError> {
        self.list("c/", after, limit)
    }

    /// In number order, starting after `after` (0 for the first page).
    pub fn nfts(&self, code: &str, after: u64, limit: usize) -> Result<Vec<NftView>, ChainError> {
        let nfts: Vec<Nft> = self.list(&format!("n/{code}/"), &format!("{after:010}"), limit)?;
        nfts.into_iter().map(|nft| self.view(nft)).collect()
    }

    /// What's for sale, and how many that is in all. Sorting looks at every match, which is fine
    /// up to the tens of thousands. After that it needs an index by price.
    pub fn market(
        &self,
        code: Option<&str>,
        currency: Option<&str>,
        sort: MarketSort,
        offset: usize,
        limit: usize,
    ) -> Result<(Vec<NftView>, usize), ChainError> {
        let prefix = code.map_or("s/".to_string(), |c| format!("s/{c}/"));
        let mut all: Vec<Listing> = self.list(&prefix, "", usize::MAX)?;
        all.retain(|l| currency.is_none_or(|c| c == l.price.currency));
        match sort {
            MarketSort::Newest => all.sort_by_key(|l| std::cmp::Reverse(l.listed_block)),
            MarketSort::Cheapest => all.sort_by_key(|l| l.price.sort_key()),
            MarketSort::Dearest => all.sort_by_key(|l| std::cmp::Reverse(l.price.sort_key())),
        }
        let total = all.len();
        let mut page = Vec::new();
        for l in all.into_iter().skip(offset).take(limit) {
            page.extend(self.nft(&l.code, l.id)?);
        }
        Ok((page, total))
    }

    /// Newest first, older than `before`. `find` is `tx/ID`, `account/NAME`, `code/CODE` or
    /// `nft/CODE/ID`, and empty for everything.
    pub fn activity(&self, find: &str, before: Option<u64>, limit: usize) -> Result<Vec<Activity>, ChainError> {
        let read = self.db.begin_read()?;
        let table = read.open_table(ACTIVITY)?;
        let before = before.unwrap_or(u64::MAX);
        let mut found = Vec::new();
        if find.is_empty() {
            for entry in table.range(..before)?.rev().take(limit) {
                found.push(serde_json::from_slice(entry?.1.value())?);
            }
            return Ok(found);
        }
        let lookup = read.open_table(LOOKUP)?;
        let start = format!("{find}/");
        let end = format!("{find}/{:012}", before.min(999_999_999_999));
        for entry in lookup.range(start.as_str()..end.as_str())?.rev().take(limit) {
            let key = entry?.0.value().to_string();
            let seq = key.rsplit('/').next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            if let Some(v) = table.get(seq)? {
                found.push(serde_json::from_slice(v.value())?);
            }
        }
        Ok(found)
    }

    /// Everyone who runs a node, longest on the list first.
    pub fn nodes(&self) -> Result<Vec<NodeEntry>, ChainError> {
        let nodes = self.db.begin_read()?.open_table(NODES)?;
        let mut all = vec![];
        for entry in nodes.iter()? {
            all.push(serde_json::from_slice::<NodeEntry>(entry?.1.value())?);
        }
        all.sort_by(|a, b| (a.block_num, &a.account).cmp(&(b.block_num, &b.account)));
        Ok(all)
    }

    /// Writes the whole ledger as it is right now. `None` before the first block.
    pub fn write_archive(&self, to: impl std::io::Write) -> Result<Option<ArchiveInfo>, ChainError> {
        let read = self.db.begin_read()?;
        let Some((block, _)) = last_block(&read.open_table(META)?)? else { return Ok(None) };
        let root = read.open_table(ROOTS)?.get(block)?.map(|r| hex::encode(r.value())).unwrap_or_default();
        let mut out = ArchiveWriter::new(to, &self.cfg.id, block, root)?;
        for entry in read.open_table(STATE)?.iter()? {
            let (key, value) = entry?;
            out.add(key.value(), value.value())?;
        }
        out.finish().map(Some)
    }

    /// One fingerprint of every collection, NFT and owner right now. This is what people would
    /// compare if the chain is moved into HiveDEX.
    pub fn snapshot_fingerprint(&self) -> Result<String, ChainError> {
        let state = self.db.begin_read()?.open_table(STATE)?;
        let mut h = blake3::Hasher::new();
        for entry in state.iter()? {
            let (key, value) = entry?;
            hash_part(&mut h, key.value().as_bytes());
            hash_part(&mut h, value.value());
        }
        Ok(hex::encode(h.finalize().as_bytes()))
    }
}
