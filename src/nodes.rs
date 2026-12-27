//! The list of nodes. Anyone who runs one can post its address to Hive, signed with a Posting key.
//! It isn't part of the NFT ledger: it never changes the fingerprint nodes compare.

use hivedex_protocol::{AccountName, CustomJsonOp};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op")]
pub enum NodeOp {
    /// Adds the sender's node, or replaces what was there. One for each account.
    #[serde(rename = "node.announce")]
    Announce {
        name: String,
        /// `https://name.example`, with a port if it needs one, and nothing after it.
        url: String,
        #[serde(default)]
        region: String,
    },
    #[serde(rename = "node.remove")]
    Remove {},
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeEntry {
    pub account: String,
    pub name: String,
    pub url: String,
    pub region: String,
    pub block_num: u64,
}

impl NodeOp {
    pub fn kind(&self) -> &'static str {
        match self {
            NodeOp::Announce { .. } => "node.announce",
            NodeOp::Remove {} => "node.remove",
        }
    }

    fn validate(&self) -> Result<(), &'static str> {
        let NodeOp::Announce { name, url, region } = self else { return Ok(()) };
        let shown = |s: &str, max| s.chars().count() <= max && !s.chars().any(char::is_control);
        if name.trim().is_empty() || !shown(name, 40) {
            return Err("the node's name must be 1 to 40 characters");
        }
        if !shown(region, 24) {
            return Err("the region can be up to 24 characters");
        }
        if !is_node_url(url) {
            return Err("the address must look like https://nft.example.com, with nothing after it");
        }
        Ok(())
    }
}

/// `https://`, a domain name and maybe a port. No bare IP addresses, paths or sign-in details.
pub fn is_node_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let (host, port) = rest.split_once(':').map_or((rest, None), |(h, p)| (h, Some(p)));
    let port_ok = port.is_none_or(|p| !p.starts_with(['0', '+']) && p.parse::<u16>().is_ok_and(|p| p == 443 || p >= 1024));
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    let labels: Vec<_> = host.split('.').collect();
    let last = labels.last().copied().unwrap_or("");
    port_ok && url.len() <= 128 && labels.len() >= 2 && labels.iter().all(|l| label(l)) && last.bytes().any(|b| b.is_ascii_lowercase())
}

/// `None` if it isn't about the node list.
pub fn parse_node_op(chain_id: &str, cj: &CustomJsonOp) -> Option<Result<(AccountName, NodeOp), &'static str>> {
    if cj.id != chain_id || cj.json.len() > 1_000 {
        return None;
    }
    let op: NodeOp = serde_json::from_str(&cj.json).ok()?;
    let signer = match (cj.required_auths.as_slice(), cj.required_posting_auths.as_slice()) {
        ([one], []) | ([], [one]) => one,
        _ => return Some(Err("must be signed by exactly one account")),
    };
    let Ok(sender) = AccountName::parse(signer) else { return Some(Err("invalid account")) };
    Some(op.validate().map(|()| (sender, op)))
}
