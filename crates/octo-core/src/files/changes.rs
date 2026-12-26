//! What devices tell each other of one space: records that changed since they asked last.
use super::engine::{Holding, Records, new_id};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Bytes of entries in one [`Changes`].
const CHANGES_BYTES: usize = 8 * 1024 * 1024;

/// What a device says it has, whole or as a step from the state `base`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldingStep {
    pub node: String,
    pub seq: u64,
    pub base: Option<u64>,
    pub add: BTreeSet<String>,
    pub remove: BTreeSet<String>,
    pub leaving: BTreeSet<String>,
}

/// What another device knows already.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Since {
    /// [`Changes::run`] and [`Changes::upto`] of the last answer.
    pub run: String,
    pub upto: u64,
    /// The `seq` of every holding it has.
    pub holdings: BTreeMap<String, u64>,
}

/// Records that changed since then.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Changes {
    pub run: String,
    pub upto: u64,
    /// There is more: ask again with this `upto`.
    pub more: bool,
    pub records: Records,
    pub holdings: Vec<HoldingStep>,
}

/// Steps kept for each device to answer [`Since`] with.
const STEPS: usize = 64;

/// What changed since this process started, so that devices ask only for that. Lives in memory:
/// after a restart they read everything once.
pub(super) struct Journal {
    run: String,
    next: u64,
    /// The versions, and the number of deletions and of what those cover, by entry.
    prints: HashMap<String, (u64, usize, usize)>,
    changed: HashMap<String, u64>,
    order: BTreeMap<u64, String>,
    last: BTreeMap<String, Holding>,
    steps: HashMap<String, Vec<HoldingStep>>,
}

impl Journal {
    pub(super) fn new() -> Self {
        Self {
            run: new_id(),
            next: 1,
            prints: HashMap::new(),
            changed: HashMap::new(),
            order: BTreeMap::new(),
            last: BTreeMap::new(),
            steps: HashMap::new(),
        }
    }

    pub(super) fn note(&mut self, r: &Records) {
        for (id, e) in &r.entries {
            let seen = e.deletions.iter().map(|d| d.seen.len()).sum();
            // a version can be replaced by another one with its stamp
            let mut h = std::hash::DefaultHasher::new();
            e.versions.iter().for_each(|v| v.print(&mut h));
            let print = (std::hash::Hasher::finish(&h), e.deletions.len(), seen);
            if self.prints.get(id) == Some(&print) {
                continue;
            }
            self.prints.insert(id.clone(), print);
            if let Some(old) = self.changed.insert(id.clone(), self.next) {
                self.order.remove(&old);
            }
            self.order.insert(self.next, id.clone());
            self.next += 1;
        }
        for (node, h) in &r.holdings {
            let step = match self.last.get(node) {
                Some(x) if x == h => continue,
                Some(x) if x.seq < h.seq => HoldingStep {
                    base: Some(x.seq),
                    add: h.files.difference(&x.files).cloned().collect(),
                    remove: x.files.difference(&h.files).cloned().collect(),
                    ..whole(h)
                },
                _ => {
                    self.steps.remove(node);
                    self.last.insert(node.clone(), h.clone());
                    continue;
                }
            };
            let l = self.steps.entry(node.clone()).or_default();
            l.push(step);
            if l.len() > STEPS {
                l.remove(0);
            }
            self.last.insert(node.clone(), h.clone());
        }
    }

    /// The way from `seq` to the present holding of `node`, if it is known.
    fn way(&self, node: &str, seq: u64) -> Option<HoldingStep> {
        let l = self.steps.get(node)?;
        let i = l.iter().position(|s| s.base == Some(seq))?;
        let (mut add, mut remove) = (BTreeSet::new(), BTreeSet::new());
        for s in &l[i..] {
            for h in &s.add {
                remove.remove(h);
                add.insert(h.clone());
            }
            for h in &s.remove {
                add.remove(h);
                remove.insert(h.clone());
            }
        }
        let last = l.last()?;
        Some(HoldingStep {
            base: Some(seq),
            add,
            remove,
            ..last.clone()
        })
    }

    pub(super) fn since(&self, s: &Since, r: &Records) -> Changes {
        let from = if s.run == self.run { s.upto } else { 0 };
        let mut out = Changes {
            run: self.run.clone(),
            upto: from,
            ..Default::default()
        };
        let mut bytes = 0;
        for (at, id) in self.order.range(from + 1..) {
            if bytes > CHANGES_BYTES {
                out.more = true;
                return out;
            }
            let Some(e) = r.entries.get(id) else { continue };
            // about what JSON takes
            bytes += 120
                + e.versions
                    .iter()
                    .map(|v| 350 + v.path.len() + 150 * v.parents.len())
                    .sum::<usize>()
                + e.deletions
                    .iter()
                    .map(|d| 150 + 100 * d.seen.len())
                    .sum::<usize>();
            out.records.entries.insert(id.clone(), e.clone());
            out.upto = *at;
        }
        for (node, h) in &r.holdings {
            let step = match s.holdings.get(node) {
                Some(seq) if *seq >= h.seq => continue,
                Some(seq) => self.way(node, *seq),
                None => None,
            };
            out.holdings.push(step.unwrap_or_else(|| whole(h)));
        }
        out
    }
}

fn whole(h: &Holding) -> HoldingStep {
    HoldingStep {
        node: h.node.clone(),
        seq: h.seq,
        base: None,
        add: h.files.clone(),
        remove: BTreeSet::new(),
        leaving: h.leaving.clone(),
    }
}

impl Changes {
    /// The records in it, with whole holdings: steps are taken from those in `now`.
    pub(super) fn onto(self, now: &Records) -> Records {
        let mut r = self.records;
        r.holdings.clear();
        for s in self.holdings {
            let mut h = Holding {
                node: s.node.clone(),
                seq: s.seq,
                files: s.add,
                leaving: s.leaving,
            };
            if let Some(base) = s.base {
                // another device told a newer state meanwhile: the next round has it
                let Some(now) = now.holdings.get(&s.node).filter(|x| x.seq == base) else {
                    continue;
                };
                h.files.extend(now.files.difference(&s.remove).cloned());
            }
            r.holdings.insert(s.node, h);
        }
        r
    }
}
