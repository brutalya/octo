//! A storage device that keeps a space without being able to read it. It knows only content
//! ids and sealed records, and decides nothing: devices with access tell it what to purge.
use super::records::{Holding, MAX_NOW};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The records of one device, as it last sent them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedRecords {
    pub rev: u64,
    pub sealed: Vec<u8>,
}

/// Content to purge: its id, and the highest stamp of the versions that are over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Purge {
    pub id: String,
    pub up_to: u64,
}

/// The storage device's records changed since they were read: read them again first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the records on the storage device changed")]
pub struct Changed;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Storage {
    holding: Holding,
    /// Changes with every change of `records`.
    rev: u64,
    records: BTreeMap<String, SealedRecords>,
    /// Content purged here, with the highest stamp of the versions that were over. Another
    /// device, whose period ends later, does not send it again for one of these.
    purged: BTreeMap<String, u64>,
}

impl Storage {
    pub fn new(node: &str) -> Self {
        Self {
            holding: Holding {
                node: node.into(),
                ..Default::default()
            },
            rev: 0,
            records: BTreeMap::new(),
            purged: BTreeMap::new(),
        }
    }

    /// One that starts at `now`: what devices still believe of an earlier state is over.
    pub fn started(node: &str, now: u64) -> Self {
        let mut s = Self::new(node);
        s.next_seq(now);
        s
    }

    pub fn node(&self) -> &str {
        &self.holding.node
    }

    /// This device had Private itself until now, and told the others at up to `last` what it
    /// has: from here on this counts.
    pub fn take_turn(&mut self, last: u64, now: u64) {
        self.holding.seq = self.holding.seq.max(last);
        self.next_seq(now);
    }

    /// Records that are not on the disk any more: their devices send them again.
    pub fn lost_records(&mut self, node: &str) {
        if self.records.remove(node).is_some() {
            self.rev += 1;
        }
    }

    /// Number of the present state of the contents.
    pub fn seq(&self) -> u64 {
        self.holding.seq
    }

    /// By the clock, so that a storage device that lost its state is believed again.
    fn next_seq(&mut self, now: u64) {
        self.holding.seq = now.min(MAX_NOW).max(self.holding.seq + 1);
    }

    pub fn contents(&self) -> &BTreeSet<String> {
        &self.holding.files
    }

    /// The content was purged when a version stamped `ts` was over already.
    pub fn was_purged(&self, id: &str, ts: u64) -> bool {
        self.purged.get(id).is_some_and(|t| ts <= *t)
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn records(&self) -> &BTreeMap<String, SealedRecords> {
        &self.records
    }

    /// Keeps the records of `node`, which alone may write them. If it has newer ones, their
    /// revision is the error: the device merges them and goes on above
    /// ([`super::Engine::rev_above`]).
    pub fn put_records(&mut self, node: &str, rev: u64, sealed: Vec<u8>) -> Result<(), u64> {
        match self.records.get(node) {
            Some(c) if c.rev > rev => return Err(c.rev),
            Some(c) if c.rev == rev => return Ok(()),
            _ => {}
        }
        self.records
            .insert(node.into(), SealedRecords { rev, sealed });
        self.rev += 1;
        Ok(())
    }

    /// Drops the records of a device that left the network, chosen by a device that merged
    /// what could be read of all records at `seen`. Otherwise records nobody can open would
    /// stop every purge for good.
    pub fn forget_records(&mut self, node: &str, seen: u64) -> Result<(), Changed> {
        if seen != self.rev {
            return Err(Changed);
        }
        if self.records.remove(node).is_some() {
            self.rev += 1;
        }
        Ok(())
    }

    /// Content `id` is completely on the disk.
    pub fn stored(&mut self, id: &str, now: u64) {
        self.purged.remove(id);
        if self.holding.files.insert(id.into()) {
            self.next_seq(now);
        }
    }

    /// Content that is not on the disk any more, or damaged: devices send it again.
    pub fn lost(&mut self, ids: &[String], now: u64) {
        let before = self.holding.files.len();
        self.holding.files.retain(|x| !ids.contains(x));
        if self.holding.files.len() < before {
            self.next_seq(now);
        }
    }

    /// May `node` remove its copy of `id`? Only when it is here (`on_disk`: the caller
    /// looked) and the records `node` relies on (`rev` or later) are here too: whoever purges reads
    /// them first.
    pub fn confirm(&self, id: &str, node: &str, rev: u64, on_disk: bool) -> bool {
        on_disk
            && self.holding.files.contains(id)
            && self.records.get(node).is_some_and(|c| c.rev >= rev)
    }

    /// Forgets `what`, chosen by a device that read all records at `seen`. Returns the
    /// content to remove from the disk once this is saved.
    pub fn purge(&mut self, what: &[Purge], seen: u64, now: u64) -> Result<Vec<String>, Changed> {
        if seen != self.rev {
            return Err(Changed);
        }
        let mut gone = vec![];
        for p in what {
            if self.holding.files.remove(&p.id) {
                self.purged.insert(p.id.clone(), p.up_to);
                gone.push(p.id.clone());
            }
        }
        if !gone.is_empty() {
            self.next_seq(now);
        }
        Ok(gone)
    }
}
