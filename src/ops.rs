use hivedex_protocol::{AccountName, CustomJsonOp, L1Asset, Symbol, TokenMetadata, MAX_PAYLOAD_BYTES};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_COLLECTION_SUPPLY: u64 = 1_000_000_000;
pub const MAX_ROYALTY_BPS: u16 = 1_000; // 10%
/// Most NFTs in one action. Hive's 8 KB limit can be reached first when minting.
pub const MAX_BATCH: usize = 50;
pub const MAX_FIELDS: usize = 32;
pub const MAX_FIELD_NAME: usize = 25;
pub const MAX_EDITORS: usize = 10;
/// 0.100 to 1,000,000,000.000 HIVE or HBD.
pub const MIN_PRICE_RAW: u64 = 100;
pub const MAX_PRICE_RAW: u64 = 1_000_000_000_000;
/// Largest whole number that JavaScript also reads exactly.
pub const MAX_NUMBER: i64 = 9_007_199_254_740_991;
pub const MAX_MINTERS: usize = 20;
/// Most currencies a creator can name. Naming none means all of them.
pub const MAX_CURRENCIES: usize = 50;
pub const MAX_TEMPLATES: u64 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    Number,
    String,
    Boolean,
}

/// Whole numbers only: decimals can be rounded differently by different software, and every node
/// has to get exactly the same result. A decimal can go in a string field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FieldValue {
    Boolean(bool),
    Number(i64),
    String(String),
}

impl FieldValue {
    pub fn field_type(&self) -> FieldType {
        match self {
            FieldValue::Boolean(_) => FieldType::Boolean,
            FieldValue::Number(_) => FieldType::Number,
            FieldValue::String(_) => FieldType::String,
        }
    }
}

pub type Fields = BTreeMap<String, FieldValue>;

/// A field every NFT in the collection can have, set up once like a Hive Engine data property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldDef {
    #[serde(rename = "type")]
    pub field_type: FieldType,
    /// Can be filled in once on each NFT, then never changed.
    #[serde(default)]
    pub permanent: bool,
    /// Who can fill it in or change it, besides the creator.
    #[serde(default)]
    pub editors: BTreeSet<AccountName>,
}

pub fn currency_of(asset: L1Asset) -> &'static str {
    match asset {
        L1Asset::Hive => "HIVE",
        L1Asset::Hbd => "HBD",
    }
}

/// An exact amount and what it's in, such as `10.000 HIVE` or `500.000000 HASHSCORE`. HIVE and HBD
/// always have 3 decimals, and a HiveDEX token has as many as it was created with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Price {
    pub raw: u64,
    pub decimals: u8,
    pub currency: String,
}

impl Price {
    pub fn is_token(&self) -> bool {
        self.currency != "HIVE" && self.currency != "HBD"
    }

    /// For sorting prices with different numbers of decimals.
    pub fn sort_key(&self) -> u128 {
        u128::from(self.raw) * 10u128.pow(8 - u32::from(self.decimals.min(8)))
    }
}

impl From<Price> for String {
    fn from(p: Price) -> String {
        if p.decimals == 0 {
            return format!("{} {}", p.raw, p.currency);
        }
        let one = 10u64.pow(u32::from(p.decimals));
        let width = usize::from(p.decimals);
        format!("{}.{:0width$} {}", p.raw / one, p.raw % one, p.currency)
    }
}

impl TryFrom<String> for Price {
    type Error = &'static str;
    fn try_from(text: String) -> Result<Self, Self::Error> {
        let bad = "invalid price";
        let (amount, currency) = text.split_once(' ').ok_or(bad)?;
        let decimals = amount.split_once('.').map_or(0, |(_, d)| d.len());
        let price = Price {
            raw: amount.replacen('.', "", 1).parse().map_err(|_| bad)?,
            decimals: u8::try_from(decimals).ok().filter(|d| *d <= 8).ok_or(bad)?,
            currency: currency.to_string(),
        };
        let name_ok = if price.is_token() { Symbol::parse(currency).is_ok() } else { decimals == 3 };
        // Only one way to write each price: no "010.000", "+1.000" or "1.0".
        if name_ok && String::from(price.clone()) == text { Ok(price) } else { Err(bad) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldEdit {
    pub id: u64,
    pub fields: Fields,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MintItem {
    pub to: AccountName,
    #[serde(default)]
    pub name: String,
    /// `https://` or `ipfs://`
    #[serde(default)]
    pub image: String,
    /// SHA-256 of the image file, so a swapped picture can be detected.
    #[serde(default)]
    pub image_sha256: String,
    #[serde(default)]
    pub fields: Fields,
}

/// What every copy made from a template has in common.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Design {
    pub name: String,
    /// `https://` or `ipfs://`
    #[serde(default)]
    pub image: String,
    /// SHA-256 of the image file, so a swapped picture can be detected.
    #[serde(default)]
    pub image_sha256: String,
    /// Permanent fields are the same on every copy. The others are where each copy starts.
    #[serde(default)]
    pub fields: Fields,
    /// The most copies there can ever be. `None` leaves it to the collection's maximum supply.
    #[serde(default)]
    pub max_copies: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyItem {
    pub to: AccountName,
    #[serde(default = "one")]
    pub copies: u64,
    /// Fields the template leaves open, or different starting values for ones that aren't permanent.
    #[serde(default)]
    pub fields: Fields,
}

fn one() -> u64 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NftRef {
    pub code: Symbol,
    pub id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op")]
pub enum NftOp {
    #[serde(rename = "nft.create")]
    Create {
        code: Symbol,
        /// `null` means no limit. It has to be written out, so nobody leaves it off by accident.
        #[serde(deserialize_with = "Option::deserialize")]
        max_supply: Option<u64>,
        royalty_bps: u16,
        metadata: TokenMetadata,
        #[serde(default)]
        fields: BTreeMap<String, FieldDef>,
    },
    /// Fields can be added later, but never removed or changed to another type.
    #[serde(rename = "nft.add_field")]
    AddField {
        code: Symbol,
        name: String,
        #[serde(flatten)]
        def: FieldDef,
    },
    /// Replaces the field's list of editors.
    #[serde(rename = "nft.set_editors")]
    SetEditors {
        code: Symbol,
        name: String,
        editors: BTreeSet<AccountName>,
    },
    #[serde(rename = "nft.set_meta")]
    SetMeta { code: Symbol, metadata: TokenMetadata },
    /// Lower the maximum supply, the royalty, or both. Neither can go up.
    #[serde(rename = "nft.lower_limits")]
    LowerLimits {
        code: Symbol,
        #[serde(default)]
        max_supply: Option<u64>,
        #[serde(default)]
        royalty_bps: Option<u16>,
    },
    #[serde(rename = "nft.set_minter")]
    SetMinter {
        code: Symbol,
        account: AccountName,
        allowed: bool,
    },
    /// No more minting, forever.
    #[serde(rename = "nft.close_minting")]
    CloseMinting { code: Symbol },
    #[serde(rename = "nft.mint")]
    Mint { code: Symbol, items: Vec<MintItem> },
    #[serde(rename = "nft.transfer")]
    Transfer {
        nfts: Vec<NftRef>,
        to: AccountName,
        #[serde(default)]
        memo: Option<String>,
    },
    #[serde(rename = "nft.burn")]
    Burn { nfts: Vec<NftRef> },
    /// Put NFTs up for sale at this price each, or change the price.
    #[serde(rename = "nft.list")]
    List { nfts: Vec<NftRef>, price: Price },
    #[serde(rename = "nft.unlist")]
    Unlist { nfts: Vec<NftRef> },
    /// Which currencies this collection's NFTs can be sold for. `null` means HIVE, HBD and every
    /// HiveDEX token, including ones created later.
    #[serde(rename = "nft.set_currencies")]
    SetCurrencies { code: Symbol, currencies: Option<BTreeSet<String>> },
    /// Set a card up once, to mint copies of it by number. The fee is paid in the same transaction.
    #[serde(rename = "nft.create_template")]
    CreateTemplate {
        code: Symbol,
        #[serde(flatten)]
        design: Design,
    },
    /// Replace a template that has no copies yet.
    #[serde(rename = "nft.set_template")]
    SetTemplate {
        code: Symbol,
        template: u64,
        #[serde(flatten)]
        design: Design,
    },
    /// Give a template a limit, or lower the one it has. It can't go up again.
    #[serde(rename = "nft.limit_template")]
    LimitTemplate { code: Symbol, template: u64, max_copies: u64 },
    #[serde(rename = "nft.mint_template")]
    MintTemplate { code: Symbol, template: u64, items: Vec<CopyItem> },
    /// The only action a Posting key can sign, so a game server doesn't need an Active key.
    #[serde(rename = "nft.set_fields")]
    SetFields { code: Symbol, nfts: Vec<FieldEdit> },
}

impl NftOp {
    pub fn kind(&self) -> &'static str {
        match self {
            NftOp::Create { .. } => "nft.create",
            NftOp::SetMeta { .. } => "nft.set_meta",
            NftOp::LowerLimits { .. } => "nft.lower_limits",
            NftOp::SetMinter { .. } => "nft.set_minter",
            NftOp::CloseMinting { .. } => "nft.close_minting",
            NftOp::Mint { .. } => "nft.mint",
            NftOp::Transfer { .. } => "nft.transfer",
            NftOp::Burn { .. } => "nft.burn",
            NftOp::List { .. } => "nft.list",
            NftOp::Unlist { .. } => "nft.unlist",
            NftOp::SetFields { .. } => "nft.set_fields",
            NftOp::AddField { .. } => "nft.add_field",
            NftOp::SetEditors { .. } => "nft.set_editors",
            NftOp::SetCurrencies { .. } => "nft.set_currencies",
            NftOp::CreateTemplate { .. } => "nft.create_template",
            NftOp::SetTemplate { .. } => "nft.set_template",
            NftOp::LimitTemplate { .. } => "nft.limit_template",
            NftOp::MintTemplate { .. } => "nft.mint_template",
        }
    }

    /// Whether the action came with the second set of rules (`ChainConfig::v2_block`).
    pub fn is_v2(&self) -> bool {
        use NftOp::*;
        matches!(
            self,
            SetCurrencies { .. } | CreateTemplate { .. } | SetTemplate { .. } | LimitTemplate { .. } | MintTemplate { .. }
        )
    }

    /// Checks that need nothing but the action itself.
    fn validate(&self) -> Result<(), &'static str> {
        match self {
            NftOp::Create {
                max_supply,
                royalty_bps,
                metadata,
                fields,
                ..
            } => {
                if max_supply.is_some_and(|max| !(1..=MAX_COLLECTION_SUPPLY).contains(&max)) {
                    return Err("max_supply must be 1 to 1,000,000,000, or null for no limit");
                }
                if *royalty_bps > MAX_ROYALTY_BPS {
                    return Err("royalty can't be over 10%");
                }
                fields.iter().try_for_each(|(name, def)| validate_def(name, def))?;
                validate_metadata(metadata)
            }
            NftOp::AddField { name, def, .. } => validate_def(name, def),
            NftOp::SetEditors { editors, .. } if editors.len() > MAX_EDITORS => {
                Err("at most 10 editors for a field")
            }
            NftOp::SetMeta { metadata, .. } => validate_metadata(metadata),
            NftOp::LowerLimits {
                max_supply: None,
                royalty_bps: None,
                ..
            } => Err("nothing to change"),
            NftOp::Mint { items, .. } => {
                if items.is_empty() || items.len() > MAX_BATCH {
                    return Err("mint 1 to 50 NFTs at a time");
                }
                items.iter().try_for_each(|item| {
                    if item.to.as_str() == "null" {
                        return Err("can't mint to @null");
                    }
                    validate_look(&item.name, &item.image, &item.image_sha256)?;
                    validate_fields(&item.fields)
                })
            }
            NftOp::SetCurrencies { currencies: Some(names), .. } => {
                if names.is_empty() || names.len() > MAX_CURRENCIES {
                    return Err("choose 1 to 50 currencies");
                }
                let known = |c: &String| c == "HIVE" || c == "HBD" || Symbol::parse(c).is_ok();
                if !names.iter().all(known) {
                    return Err("invalid currency name");
                }
                Ok(())
            }
            NftOp::CreateTemplate { design, .. } | NftOp::SetTemplate { design, .. } => {
                if design.name.trim().is_empty() {
                    return Err("the template needs a name");
                }
                if design.max_copies == Some(0) {
                    return Err("the limit must be at least 1");
                }
                validate_look(&design.name, &design.image, &design.image_sha256)?;
                validate_fields(&design.fields)
            }
            NftOp::LimitTemplate { max_copies: 0, .. } => Err("the limit must be at least 1"),
            NftOp::MintTemplate { items, .. } => {
                let copies = items.iter().fold(0u64, |sum, i| sum.saturating_add(i.copies));
                if copies > MAX_BATCH as u64 || items.is_empty() || items.iter().any(|i| i.copies == 0) {
                    return Err("mint 1 to 50 NFTs at a time");
                }
                if items.iter().any(|i| i.to.as_str() == "null") {
                    return Err("can't mint to @null");
                }
                items.iter().try_for_each(|i| validate_fields(&i.fields))
            }
            NftOp::Transfer { nfts, to, memo } => {
                if to.as_str() == "null" {
                    return Err("use nft.burn to destroy an NFT");
                }
                hivedex_protocol::validate_opt_memo(memo).map_err(|_| "invalid memo")?;
                validate_refs(nfts)
            }
            NftOp::List { nfts, price } => {
                let max = if price.is_token() { MAX_NUMBER as u64 } else { MAX_PRICE_RAW };
                if !(MIN_PRICE_RAW..=max).contains(&price.raw) {
                    return Err("the price is too low or too high");
                }
                validate_refs(nfts)
            }
            NftOp::Burn { nfts } | NftOp::Unlist { nfts } => validate_refs(nfts),
            NftOp::SetFields { nfts, .. } => {
                if nfts.is_empty() || nfts.len() > MAX_BATCH {
                    return Err("choose 1 to 50 NFTs");
                }
                if nfts.iter().map(|n| n.id).collect::<BTreeSet<_>>().len() != nfts.len() {
                    return Err("the same NFT is listed twice");
                }
                if nfts.iter().any(|n| n.fields.is_empty()) {
                    return Err("nothing to change");
                }
                nfts.iter().try_for_each(|n| validate_fields(&n.fields))
            }
            _ => Ok(()),
        }
    }
}

fn validate_look(name: &str, image: &str, hash: &str) -> Result<(), &'static str> {
    let shown = TokenMetadata { name: name.into(), icon_url: image.into(), ..Default::default() };
    if shown.validate().is_err() || shown.validate_v3().is_err() {
        return Err("invalid NFT name or image link");
    }
    let hash_ok = hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !hash.is_empty() && !hash_ok {
        return Err("image_sha256 must be 64 lowercase hex characters");
    }
    Ok(())
}

fn validate_metadata(m: &TokenMetadata) -> Result<(), &'static str> {
    if m.name.trim().is_empty() {
        return Err("the collection needs a name");
    }
    if m.validate().is_err() || m.validate_v3().is_err() {
        return Err("invalid collection name, description or link");
    }
    Ok(())
}

fn validate_def(name: &str, def: &FieldDef) -> Result<(), &'static str> {
    if name.is_empty()
        || name.len() > MAX_FIELD_NAME
        || !name.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err("a field name is 1 to 25 letters and digits");
    }
    if def.editors.len() > MAX_EDITORS {
        return Err("at most 10 editors for a field");
    }
    Ok(())
}

fn validate_fields(fields: &Fields) -> Result<(), &'static str> {
    fields.values().try_for_each(|value| match value {
        FieldValue::Number(n) if !(-MAX_NUMBER..=MAX_NUMBER).contains(n) => {
            Err("that number is too big")
        }
        FieldValue::String(text) => {
            let text = TokenMetadata {
                description: text.clone(),
                ..Default::default()
            };
            text.validate()
                .and_then(|_| text.validate_v3())
                .map_err(|_| "text in a field is over 280 bytes or has hidden characters")
        }
        _ => Ok(()),
    })
}

fn validate_refs(nfts: &[NftRef]) -> Result<(), &'static str> {
    if nfts.is_empty() || nfts.len() > MAX_BATCH {
        return Err("choose 1 to 50 NFTs");
    }
    if nfts.iter().collect::<BTreeSet<_>>().len() != nfts.len() {
        return Err("the same NFT is listed twice");
    }
    Ok(())
}

/// `None` when the action isn't for this chain.
pub fn parse_nft_op(
    chain_id: &str,
    cj: &CustomJsonOp,
) -> Option<Result<(AccountName, NftOp), &'static str>> {
    (cj.id == chain_id).then(|| {
        if cj.json.len() > MAX_PAYLOAD_BYTES {
            return Err("over 8192 bytes");
        }
        let op: NftOp = serde_json::from_str(&cj.json).map_err(|_| "invalid action")?;
        let signer = match (cj.required_auths.as_slice(), cj.required_posting_auths.as_slice()) {
            ([active], []) => active,
            ([], [posting]) if matches!(op, NftOp::SetFields { .. }) => posting,
            _ => return Err("must be signed with exactly one Active key"),
        };
        let sender = AccountName::parse(signer).map_err(|_| "invalid account")?;
        op.validate()?;
        Ok((sender, op))
    })
}
