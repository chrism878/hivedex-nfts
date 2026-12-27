//! HiveDEX NFTs. Every node reads the same irreversible Hive blocks, applies these rules, and gets
//! the same collections and owners. Changing a rule after launch needs an activation block.

mod archive;
mod chain;
mod ledger;
mod nodes;
mod ops;

pub use archive::{check_archive, ArchiveInfo, ARCHIVE_EVERY};
pub use chain::*;
pub use ledger::*;
pub use nodes::*;
pub use ops::*;

use chain::hash_part;
