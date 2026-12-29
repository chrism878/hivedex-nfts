//! How often each node on the list passed its check, day by day, so the pool can be shared fairly.
//! This is only what our server saw. It isn't part of the ledger.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const FILE: &str = "uptime.json";
const KEEP_DAYS: u64 = 35;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Day {
    /// How many times everyone on the list was checked.
    rounds: u32,
    passed: BTreeMap<String, u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Uptime {
    /// By days since 1970, UTC.
    days: BTreeMap<u64, Day>,
}

/// The last 7 whole days, not counting today.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Week {
    pub passed: u32,
    /// Every check there was, including before this node joined the list.
    pub checks: u32,
}

pub fn today() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs() / 86_400)
}

impl Uptime {
    pub fn load(dir: &Path) -> Self {
        let stored = std::fs::read(dir.join(FILE)).ok();
        stored.and_then(|s| serde_json::from_slice(&s).ok()).unwrap_or_default()
    }

    /// A full disk must not stop the checks.
    pub fn save(&self, dir: &Path) {
        let new = dir.join("uptime.new");
        let saved = serde_json::to_vec(self).map_err(std::io::Error::from).and_then(|s| std::fs::write(&new, s));
        if let Err(e) = saved.and_then(|()| std::fs::rename(&new, dir.join(FILE))) {
            println!("couldn't save the uptime record: {e}");
        }
    }

    pub fn record<'a>(&mut self, today: u64, results: impl Iterator<Item = (&'a str, bool)>) {
        let day = self.days.entry(today).or_default();
        day.rounds += 1;
        for (account, _) in results.filter(|(_, passed)| *passed) {
            *day.passed.entry(account.to_string()).or_default() += 1;
        }
        self.days.retain(|day, _| day + KEEP_DAYS > today);
    }

    pub fn week(&self, account: &str, today: u64) -> Week {
        let days = self.days.range(today.saturating_sub(7)..today);
        days.fold(Week { passed: 0, checks: 0 }, |sum, (_, day)| Week {
            passed: sum.passed + day.passed.get(account).copied().unwrap_or(0),
            checks: sum.checks + day.rounds,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_week_counts_whole_days_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut up = Uptime::load(dir.path());
        for day in 100..110 {
            up.record(day, [("alice", true), ("bob", day % 2 == 0)].into_iter());
        }
        up.record(109, [("alice", true)].into_iter()); // bob left the list
        up.save(dir.path());
        let up = Uptime::load(dir.path());
        assert_eq!(up.week("alice", 109), Week { passed: 7, checks: 7 }); // 102 to 108: today isn't over
        assert_eq!(up.week("bob", 109), Week { passed: 4, checks: 7 });
        assert_eq!(up.week("alice", 110), Week { passed: 8, checks: 8 });
        assert_eq!(up.week("nobody", 110), Week { passed: 0, checks: 8 });
    }

    #[test]
    fn old_days_are_dropped_and_a_broken_file_starts_again() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), "{oops").unwrap();
        let mut up = Uptime::load(dir.path());
        up.record(100, std::iter::empty());
        up.record(100 + KEEP_DAYS, std::iter::empty());
        assert_eq!(up.days.len(), 1);
    }
}
