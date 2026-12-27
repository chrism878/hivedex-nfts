//! HiveDEX's own token ledger, run inside this node with HiveDEX's own code.

use crate::{ChainError, TokenLedger};
use hivedex_engine::{Engine, EngineConfig, EngineError};
use hivedex_protocol::HiveBlock;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct HivedexLedger {
    engine: Engine,
    /// Set when another HiveDEX node has a different fingerprint for the same block.
    disagrees: AtomicBool,
}

impl From<EngineError> for ChainError {
    fn from(e: EngineError) -> Self {
        ChainError::Storage(format!("token ledger: {e}"))
    }
}

impl HivedexLedger {
    pub fn open(path: impl AsRef<Path>, genesis_block: u64) -> Result<Self, ChainError> {
        let path = path.as_ref();
        // HiveDEX's own check for data written under older rules.
        if path.exists() && Engine::check_resync_needed(path, genesis_block)?.is_some() {
            std::fs::remove_file(path).map_err(|e| ChainError::Storage(e.to_string()))?;
        }
        // 0 keeps all history, so an old NFT payment can always be checked again.
        let engine = Engine::open_with_config(path, genesis_block, EngineConfig { history_days: 0 })?;
        Ok(Self { engine, disagrees: AtomicBool::new(false) })
    }

    pub fn synced_block(&self) -> Result<u64, ChainError> {
        Ok(self.engine.synced_block()?)
    }

    pub fn apply_block(&self, block: &HiveBlock) -> Result<(), ChainError> {
        self.engine.apply_block(block)?;
        Ok(())
    }

    pub fn state_root(&self, block_num: u64) -> Result<Option<String>, ChainError> {
        Ok(self.engine.get_state_root_at(block_num)?)
    }

    pub fn balance(&self, account: &str, symbol: &str) -> Result<u128, ChainError> {
        Ok(self.engine.get_balance(account, symbol)?)
    }

    pub fn set_disagrees(&self, disagrees: bool) {
        self.disagrees.store(disagrees, Ordering::Relaxed);
    }

    pub fn disagrees(&self) -> bool {
        self.disagrees.load(Ordering::Relaxed)
    }
}

impl TokenLedger for HivedexLedger {
    fn went_through(&self, block_num: u64, tx_id: &str, op_index: u32) -> Result<bool, ChainError> {
        // Better to wait than to give an NFT away on a ledger that might be wrong.
        if self.synced_block()? < block_num || self.disagrees() {
            return Err(ChainError::LedgerBehind(block_num));
        }
        let results = self.engine.get_tx_results(tx_id)?.unwrap_or_default();
        Ok(results.iter().any(|r| r.block_num == block_num && r.op_index == op_index && r.ok))
    }

    fn decimals(&self, block_num: u64, symbol: &str) -> Result<Option<u8>, ChainError> {
        if self.synced_block()? < block_num || self.disagrees() {
            return Err(ChainError::LedgerBehind(block_num));
        }
        // A token's decimals never change and tokens are never removed, so it doesn't matter how far
        // ahead this ledger is.
        let token = self.engine.get_token(symbol)?;
        Ok(token.filter(|t| t.created_block < block_num).map(|t| t.precision))
    }
}
