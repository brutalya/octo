//! A storage device that keeps a space without being able to read it. It knows only content
//! ids and sealed records, and decides nothing: devices with access tell it what to purge.
use super::records::Holding;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The records of one device, as it last sent them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedRecords {
    pub rev: u64,
    pub sealed: Vec<u8>,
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
    /// Content purged here. Another device, whose period ends later, does not send it again
    /// as an old version.
    purged: BTreeSet<String>,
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
            purged: BTreeSet::new(),
        }
    }

    pub fn node(&self) -> &str {
        &self.holding.node
    }

    pub fn holding(&self) -> Holding {
        self.holding.clone()
    }

    pub fn contents(&self) -> &BTreeSet<String> {
        &self.holding.files
    }

    pub fn was_purged(&self, id: &str) -> bool {
        self.purged.contains(id)
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn records(&self) -> &BTreeMap<String, SealedRecords> {
        &self.records
    }

    /// Keeps the records of `node`, which alone may write them, unless it has newer ones.
    pub fn put_records(&mut self, node: &str, rev: u64, sealed: Vec<u8>) -> bool {
        if self.records.get(node).is_some_and(|c| c.rev >= rev) {
            return false;
        }
        self.records
            .insert(node.into(), SealedRecords { rev, sealed });
        self.rev += 1;
        true
    }

    /// Content `id` is completely on the disk.
    pub fn stored(&mut self, id: &str) {
        self.purged.remove(id);
        if self.holding.files.insert(id.into()) {
            self.holding.seq += 1;
        }
    }

    /// May `node` remove its copy of `id`? Only when it is here (`on_disk`: the caller
    /// looked) and the records `node` relies on (`rev`) are here too: whoever purges reads
    /// them first.
    pub fn confirm(&self, id: &str, node: &str, rev: u64, on_disk: bool) -> bool {
        on_disk
            && self.holding.files.contains(id)
            && self.records.get(node).is_some_and(|c| c.rev == rev)
    }

    /// Forgets `ids`, chosen by a device that read all records at `seen`. Returns the
    /// content to remove from the disk once this is saved.
    pub fn purge(&mut self, ids: &[String], seen: u64) -> Result<Vec<String>, Changed> {
        if seen != self.rev {
            return Err(Changed);
        }
        let mut gone = vec![];
        for id in ids {
            if self.holding.files.remove(id) {
                self.purged.insert(id.clone());
                gone.push(id.clone());
            }
        }
        if !gone.is_empty() {
            self.holding.seq += 1;
        }
        Ok(gone)
    }
}
