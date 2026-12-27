//! The whole NFT ledger in one file anyone can download, keep and check.
//!
//! Gzipped text. The first line says which block it is from. Then one line for each entry: its key, a
//! tab, and its value as JSON. The last line has the number of entries and their fingerprint.

use crate::{hash_part, ChainError};
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};

/// Every node writes one at the same blocks, about once a day, so the files can be compared.
pub const ARCHIVE_EVERY: u64 = 28_800;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveInfo {
    pub chain: String,
    pub block: u64,
    pub state_root: String,
    pub entries: u64,
    /// The same as `/v1/snapshot` gave at that block.
    pub fingerprint: String,
}

#[derive(Serialize, Deserialize)]
struct Head {
    chain: String,
    block: u64,
    state_root: String,
}
#[derive(Serialize, Deserialize)]
struct Tail {
    entries: u64,
    fingerprint: String,
}

impl From<std::io::Error> for ChainError {
    fn from(e: std::io::Error) -> Self {
        ChainError::Storage(e.to_string())
    }
}

/// Collects entries in key order.
pub(crate) struct ArchiveWriter<W: Write> {
    out: BufWriter<GzEncoder<W>>,
    head: Head,
    hash: blake3::Hasher,
    entries: u64,
}

impl<W: Write> ArchiveWriter<W> {
    pub fn new(to: W, chain: &str, block: u64, state_root: String) -> Result<Self, ChainError> {
        let mut out = BufWriter::new(GzEncoder::new(to, Compression::default()));
        let head = Head { chain: chain.into(), block, state_root };
        writeln!(out, "{}", serde_json::to_string(&head)?)?;
        Ok(Self { out, head, hash: blake3::Hasher::new(), entries: 0 })
    }

    pub fn add(&mut self, key: &str, value: &[u8]) -> Result<(), ChainError> {
        hash_part(&mut self.hash, key.as_bytes());
        hash_part(&mut self.hash, value);
        self.entries += 1;
        self.out.write_all(key.as_bytes())?;
        self.out.write_all(b"\t")?;
        self.out.write_all(value)?; // JSON, so it holds no line breaks or tabs of its own
        self.out.write_all(b"\n")?;
        Ok(())
    }

    pub fn finish(mut self) -> Result<ArchiveInfo, ChainError> {
        let tail = Tail { entries: self.entries, fingerprint: hex::encode(self.hash.finalize().as_bytes()) };
        writeln!(self.out, "{}", serde_json::to_string(&tail)?)?;
        self.out.into_inner().map_err(|e| ChainError::Storage(e.to_string()))?.finish()?.flush()?;
        let Head { chain, block, state_root } = self.head;
        Ok(ArchiveInfo { chain, block, state_root, entries: tail.entries, fingerprint: tail.fingerprint })
    }
}

/// Reads a downloaded file and works its fingerprint out again. An error if it doesn't add up.
pub fn check_archive(file: impl Read) -> Result<ArchiveInfo, ChainError> {
    let bad = |why: &str| ChainError::Storage(format!("not a complete archive: {why}"));
    let mut lines = BufReader::new(GzDecoder::new(file)).lines();
    let head: Head = serde_json::from_str(&lines.next().ok_or_else(|| bad("it's empty"))??)?;
    let mut hash = blake3::Hasher::new();
    for (entries, line) in (0u64..).zip(lines) {
        let line = line?;
        let Some((key, value)) = line.split_once('\t') else {
            let tail: Tail = serde_json::from_str(&line)?;
            let fingerprint = hex::encode(hash.finalize().as_bytes());
            if tail.entries != entries || tail.fingerprint != fingerprint {
                return Err(bad("the fingerprint doesn't match what's in it"));
            }
            let Head { chain, block, state_root } = head;
            return Ok(ArchiveInfo { chain, block, state_root, entries, fingerprint });
        };
        hash_part(&mut hash, key.as_bytes());
        hash_part(&mut hash, value.as_bytes());
    }
    Err(bad("the end is missing"))
}
