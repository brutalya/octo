//! Simulation of the file engine (`docs/files.md`, "Simulation"): several devices and storage
//! devices in one process with a controlled clock, network and disk. A run is a pure function
//! of its seed. After every step no content may be gone except by rule 5 (or by a program
//! outside Octo); after every run all lists are equal and storage devices are complete.
//!
//! Long run: `SIM_RUNS=200000 cargo test --release -p octo-core --test file_engine_sim -- --ignored`
use octo_core::files::engine::{
    Ask, Content, DAY_MS, Engine, Found, Net, Purge, Records, Ref, Removal, Scan, Storage, items,
};
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// splitmix64: the same numbers for a seed on every platform and with every crate version.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// Mistakes made on purpose, to show that the checks notice them.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Fault {
    None,
    /// Replaced and deleted content is purged at once.
    PurgeWithoutPeriod,
    /// A delete also covers versions its author had not seen.
    DeleteCoversUnseen,
    /// A device removes its copy without asking anyone.
    RemoveWithoutConfirmation,
    /// A device confirms even while it is removing its own copy.
    ConfirmWhileRemoving,
    /// A storage device drops what one device's list does not mention (the old `retain`).
    Retain,
    /// A storage device purges although its records changed since they were read.
    PurgeOnStaleRecords,
    /// Records stamped ahead of the local clock are refused.
    RefuseFutureStamps,
}

struct Dev {
    id: String,
    /// In memory; `saved` is what a crash leaves.
    engine: Engine,
    saved: Engine,
    /// Content on disk, by hash.
    disk: BTreeSet<String>,
    clock: i64,
    /// Revision of `saved` that the truth has.
    learned: Option<u64>,
    online: bool,
    unplugged: bool,
    full: bool,
    /// Purge prepared for a storage device: its records revision and the content.
    purge: Option<(usize, u64, Vec<Purge>)>,
}

struct Blind {
    s: Storage,
    online: bool,
}

#[derive(Clone)]
enum Msg {
    Records(Records),
    Ask(Ask),
    Reply { hash: String, seq: u64, ok: bool },
    Get(String),
    Content(String),
}

struct Sim {
    rng: Rng,
    fault: Fault,
    now: u64,
    period: u64,
    devs: Vec<Dev>,
    blinds: Vec<Blind>,
    storage: BTreeSet<String>,
    /// (from, to, message); device indexes first, then storage devices.
    wire: Vec<(usize, usize, Msg)>,
    /// Everything any device ever saved, and when each version stopped being current.
    truth: Records,
    deleted_at: BTreeMap<Ref, u64>,
    covered_at: BTreeMap<(Ref, Ref), u64>,
    /// Renames made by a device that did not have the content.
    bare: BTreeSet<Ref>,
    /// Content removed by a program outside Octo: Octo cannot vouch for it.
    outside: BTreeSet<String>,
    /// Clock jumps so far; each may count for up to a day.
    jumps: u64,
    outside_deletes: bool,
    /// Programs outside Octo make, edit, move and remove files, too.
    programs: bool,
    settling: bool,
    next_content: u64,
    next_id: u64,
    log: Vec<String>,
}

/// Seeds from here on have programs outside Octo at work.
const PROGRAMS: u64 = 1 << 40;

const PATHS: [&str; 10] = [
    "a.txt",
    "A.txt",
    "b.txt",
    "docs/a.txt",
    "docs/b.txt",
    "docs/sub/c.txt",
    "docs",
    "noext",
    "a.txt/x",
    "Docs/a.txt",
];

/// The id a storage device keeps content under: not the hash.
fn sid(h: &str) -> String {
    format!("id-{h}")
}

fn hash(n: u64) -> String {
    format!("{n:064x}")
}

impl Sim {
    fn new(seed: u64, fault: Fault) -> Self {
        let mut rng = Rng(seed);
        let now = 1_800_000_000_000;
        let n = 2 + rng.below(4);
        let mut storage = BTreeSet::new();
        let devs: Vec<Dev> = (0..n)
            .map(|i| {
                let id = format!("dev{i}");
                let mut engine = Engine::new(&id, &format!("Device {i}"));
                engine.set_autosync(rng.chance(40));
                if rng.chance(20) {
                    storage.insert(id.clone());
                }
                let clock = match rng.below(6) {
                    0 => -(now as i64) + 1000,
                    1 => 3650 * DAY_MS as i64,
                    2 => -(rng.below(100_000_000) as i64),
                    _ => rng.below(5000) as i64,
                };
                Dev {
                    id,
                    saved: engine.clone(),
                    engine,
                    disk: BTreeSet::new(),
                    clock,
                    learned: None,
                    online: true,
                    unplugged: false,
                    full: false,
                    purge: None,
                }
            })
            .collect();
        let blinds: Vec<Blind> = (0..rng.below(3))
            .map(|i| Blind {
                s: Storage::new(&format!("box{i}")),
                online: true,
            })
            .collect();
        storage.extend(blinds.iter().map(|b| b.s.node().to_string()));
        let period = [0, 7, 30, 30, 90][rng.below(5)] * DAY_MS;
        let outside_deletes = rng.chance(25);
        Self {
            rng,
            fault,
            now,
            period,
            devs,
            blinds,
            storage,
            wire: vec![],
            truth: Records::default(),
            deleted_at: BTreeMap::new(),
            covered_at: BTreeMap::new(),
            bare: BTreeSet::new(),
            outside: BTreeSet::new(),
            jumps: 0,
            outside_deletes,
            programs: seed >= PROGRAMS,
            settling: false,
            next_content: 1000,
            next_id: 0,
            log: vec![],
        }
    }

    fn net(&self) -> Net {
        let mut members: BTreeSet<String> = self.devs.iter().map(|d| d.id.clone()).collect();
        let mut online: BTreeSet<String> = self
            .devs
            .iter()
            .filter(|d| d.online)
            .map(|d| d.id.clone())
            .collect();
        for b in &self.blinds {
            members.insert(b.s.node().into());
            if b.online {
                online.insert(b.s.node().into());
            }
        }
        Net {
            members,
            online,
            storage: self.storage.clone(),
            period_ms: self.period,
        }
    }

    fn time(&self, i: usize) -> u64 {
        self.now.saturating_add_signed(self.devs[i].clock)
    }

    fn index(&self, id: &str) -> usize {
        match self.devs.iter().position(|d| d.id == id) {
            Some(i) => i,
            None => {
                let b = self.blinds.iter().position(|b| b.s.node() == id);
                self.devs.len() + b.expect("known node")
            }
        }
    }

    fn node_online(&self, i: usize) -> bool {
        match self.devs.get(i) {
            Some(d) => d.online,
            None => self.blinds[i - self.devs.len()].online,
        }
    }

    /// The content is really there and can be read.
    fn has(&self, node: usize, h: &str) -> bool {
        match self.devs.get(node) {
            Some(d) => !d.unplugged && d.disk.contains(h),
            None => self.blinds[node - self.devs.len()]
                .s
                .contents()
                .contains(&sid(h)),
        }
    }

    fn say(&mut self, s: String) {
        self.log.push(format!("{} {s}", self.log.len()));
    }

    fn send(&mut self, from: usize, to: usize, m: Msg) {
        if self.node_online(from) && self.node_online(to) {
            self.wire.push((from, to, m));
        }
    }

    // ------------------------------------------------------------ disk and crashes

    fn scan(&self, i: usize) -> Scan {
        let d = &self.devs[i];
        if d.unplugged {
            // an unplugged drive is a missing folder or an empty mount point
            if self.now.is_multiple_of(2) {
                Scan::Missing
            } else {
                Scan::Found(BTreeSet::new())
            }
        } else if d.disk.is_empty() && (self.settling || self.now.is_multiple_of(3)) {
            Scan::Emptied
        } else {
            Scan::Found(d.disk.clone())
        }
    }

    fn restart(&mut self, i: usize) {
        let scan = self.scan(i);
        let now = self.time(i);
        let d = &mut self.devs[i];
        d.engine = d.saved.clone();
        d.purge = None;
        d.engine.start(&scan, now);
        d.saved = d.engine.clone();
        self.learn(i);
    }

    /// Saves device `i`, or crashes before that. Nothing may be sent or removed before.
    fn save(&mut self, i: usize) -> bool {
        if self.rng.chance(3) {
            self.say(format!("dev{i} crashes before saving"));
            self.restart(i);
            return false;
        }
        self.devs[i].saved = self.devs[i].engine.clone();
        self.learn(i);
        true
    }

    /// Removes content from the disk of `i` once the records are saved.
    fn unlink(&mut self, i: usize, hashes: &[String]) {
        for h in hashes {
            if self.rng.chance(3) {
                self.say(format!("dev{i} crashes while removing"));
                return self.restart(i);
            }
            if !self.devs[i].unplugged {
                self.devs[i].disk.remove(h);
            }
        }
    }

    /// Writes content to the disk of `i`: false when it is full or unplugged.
    fn put(&mut self, i: usize, h: &str) -> bool {
        let d = &mut self.devs[i];
        if d.full || d.unplugged {
            return false;
        }
        d.disk.insert(h.to_string());
        if self.rng.chance(2) {
            self.say(format!("dev{i} crashes after writing content"));
            self.restart(i);
            return false;
        }
        true
    }

    // ------------------------------------------------------------ the checks

    /// Adds what device `i` itself wrote and saved to the common truth. What it took from
    /// others does not count: a mistake there must not change the truth.
    fn learn(&mut self, i: usize) {
        let rev = Some(self.devs[i].saved.rev());
        if self.devs[i].learned == rev {
            return;
        }
        self.devs[i].learned = rev;
        let id = &self.devs[i].id;
        let mut own = self.devs[i].saved.records().clone();
        for e in own.entries.values_mut() {
            e.versions.retain(|v| v.ver.by == *id);
            e.deletions.retain(|d| d.at.by == *id);
        }
        self.truth.merge(&own);
        for (id, e) in &self.truth.entries {
            for d in &e.deletions {
                for v in &d.seen {
                    let r = Ref {
                        file_id: id.clone(),
                        ver: v.clone(),
                    };
                    self.deleted_at.entry(r).or_insert(self.now);
                }
            }
            for v in &e.versions {
                let child = Ref {
                    file_id: id.clone(),
                    ver: v.ver.clone(),
                };
                for p in &v.parents {
                    self.covered_at
                        .entry((p.clone(), child.clone()))
                        .or_insert(self.now);
                }
            }
        }
    }

    /// Content the rules still owe the user.
    fn owed(&self) -> BTreeSet<String> {
        let slack = self.period.min(self.jumps * DAY_MS);
        let over = |t: u64| self.now >= t + self.period - slack;
        let mut covered: BTreeMap<&Ref, u64> = BTreeMap::new();
        for ((p, _), t) in &self.covered_at {
            let c = covered.entry(p).or_insert(*t);
            *c = (*c).min(*t);
        }
        let mut out = BTreeSet::new();
        for (id, e) in &self.truth.entries {
            for v in e.versions.iter().filter(|v| !v.hash.is_empty()) {
                let r = Ref {
                    file_id: id.clone(),
                    ver: v.ver.clone(),
                };
                let gone = [covered.get(&r), self.deleted_at.get(&r)]
                    .into_iter()
                    .flatten()
                    .any(|t| over(*t));
                if !gone && !self.bare_and_over(&r, &over) && !self.outside.contains(&v.hash) {
                    out.insert(v.hash.clone());
                }
            }
        }
        out
    }

    /// A rename made without the content, of a version deleted or replaced elsewhere longer
    /// than the period ago: rule 5 already took the content.
    fn bare_and_over(&self, r: &Ref, over: &dyn Fn(u64) -> bool) -> bool {
        if !self.bare.contains(r) {
            return false;
        }
        let Some(v) = self.truth.version(r) else {
            return false;
        };
        v.parents.iter().any(|p| {
            self.deleted_at.get(p).is_some_and(|t| over(*t))
                || self
                    .covered_at
                    .iter()
                    .any(|((q, c), t)| q == p && c != r && over(*t))
                || self.bare_and_over(p, over)
        })
    }

    fn everywhere(&self) -> BTreeSet<String> {
        let mut all: BTreeSet<String> = self.devs.iter().flat_map(|d| d.disk.clone()).collect();
        all.extend(
            self.blinds
                .iter()
                .flat_map(|b| b.s.contents().iter().map(|h| h[3..].to_string())),
        );
        all
    }

    fn check_content(&self) {
        let all = self.everywhere();
        for h in self.owed() {
            assert!(
                all.contains(&h),
                "content {} is gone",
                h.trim_start_matches('0')
            );
        }
    }

    // ------------------------------------------------------------ what happens

    fn content(&mut self) -> String {
        // a small pool, so that the same content meets itself
        if self.rng.chance(40) {
            hash(1 + self.rng.below(4) as u64)
        } else {
            self.next_content += 1;
            hash(self.next_content)
        }
    }

    fn id(&mut self) -> String {
        self.next_id += 1;
        let mut n = self.rng.next() ^ self.next_id;
        (0..26)
            .map(|_| {
                let c = b"abcdefghijklmnopqrstuvwxyz234567"[(n % 32) as usize] as char;
                n = n.rotate_right(5).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ self.next_id;
                c
            })
            .collect()
    }

    fn some_item(&mut self, i: usize) -> Option<String> {
        let l = items(self.devs[i].engine.records());
        (!l.is_empty()).then(|| l[self.rng.below(l.len())].path.clone())
    }

    /// The version of the file at `path`; none for a folder.
    fn shown(&self, i: usize, path: &str) -> Option<Ref> {
        let l = items(self.devs[i].engine.records());
        let x = l
            .into_iter()
            .find(|x| x.path == path && !x.hash.is_empty())?;
        x.heads.into_iter().next()
    }

    /// Something the user does on device `i`.
    fn user(&mut self, i: usize) {
        let now = self.time(i);
        if self.programs && self.rng.chance(40) {
            return self.program(i);
        }
        match self.rng.below(12) {
            0..=3 => {
                let path = if self.rng.chance(50) {
                    self.some_item(i)
                } else {
                    None
                };
                let path = path.unwrap_or_else(|| PATHS[self.rng.below(PATHS.len())].to_string());
                let h = self.content();
                let id = self.id();
                let there = self.devs[i].disk.contains(&h) && !self.devs[i].unplugged;
                if there || self.put(i, &h) {
                    // a program edits what the disk shows, which can be an older version
                    let base = self.devs[i].engine.present(&path);
                    let c = Content {
                        hash: h.clone(),
                        size: 1,
                        modified: 0,
                    };
                    let r = self.devs[i]
                        .engine
                        .write(&path, &c, base.as_ref(), &id, now);
                    if self.save(i) {
                        self.say(format!(
                            "dev{i} writes {path} = {}: {}",
                            &h[60..],
                            r.is_ok()
                        ));
                    }
                }
            }
            4 => {
                let p = PATHS[self.rng.below(PATHS.len())];
                let id = self.id();
                let _ = self.devs[i].engine.mkdir(p, &id, now);
                self.save(i);
            }
            5 | 6 => {
                let Some(from) = self.some_item(i) else {
                    return;
                };
                let from = match from.split_once('/') {
                    Some((dir, _)) if self.rng.chance(40) => dir.to_string(),
                    _ => from,
                };
                let to = PATHS[self.rng.below(PATHS.len())];
                let shown = self.shown(i, &from);
                let made = self.devs[i].engine.rename(&from, shown.as_ref(), to, now);
                let bare: Vec<Ref> = made
                    .into_iter()
                    .flatten()
                    .filter(|r| {
                        let v = self.devs[i].engine.records().version(r);
                        v.is_some_and(|v| !self.devs[i].disk.contains(&v.hash))
                    })
                    .collect();
                if self.save(i) {
                    self.bare.extend(bare);
                    self.say(format!("dev{i} renames {from} to {to}"));
                }
            }
            7 => {
                let Some(p) = self.some_item(i) else { return };
                let shown = self.shown(i, &p);
                let _ = self.devs[i].engine.delete(&p, shown.as_ref(), now);
                if self.save(i) {
                    self.say(format!("dev{i} deletes {p} everywhere"));
                }
            }
            8 => {
                let Some(p) = self.some_item(i) else { return };
                let Some(r) = self.shown(i, &p) else { return };
                let _ = self.devs[i].engine.get(&p, &r, now);
                self.save(i);
            }
            9 | 10 => {
                let Some(p) = self.some_item(i) else { return };
                self.remove(i, &p);
                if self.rng.chance(50) {
                    let other = self.rng.below(self.devs.len());
                    self.remove(other, &p);
                }
            }
            _ => {
                let net = self.net();
                let gone = self.devs[i].engine.recently_deleted(&net);
                let old = self.devs[i].engine.records().all_refs();
                let pool = if gone.is_empty() || self.rng.chance(50) {
                    old
                } else {
                    gone
                };
                if pool.is_empty() {
                    return;
                }
                let r = pool[self.rng.below(pool.len())].clone();
                let held = self.devs[i]
                    .engine
                    .records()
                    .version(&r)
                    .is_some_and(|v| self.devs[i].disk.contains(&v.hash));
                if held {
                    let e = &self.devs[i].engine;
                    let onto = items(e.records())
                        .into_iter()
                        .find(|x| e.history(&x.path).is_ok_and(|l| l.contains(&r)))
                        .map(|x| (x.path, x.heads[0].clone()));
                    let onto = onto.as_ref().map(|(p, r)| (p.as_str(), r));
                    let ok = self.devs[i].engine.restore(&r, onto, now).is_ok();
                    if self.save(i) {
                        self.say(format!("dev{i} restores {r:?}: {ok}"));
                    }
                }
            }
        }
    }

    /// Something a program outside Octo does in the folder of device `i`.
    fn program(&mut self, i: usize) {
        let now = self.time(i);
        if self.devs[i].unplugged {
            return;
        }
        let net = self.net();
        let there: Vec<(String, Ref)> = self.devs[i]
            .engine
            .places(&net)
            .into_iter()
            .filter(|p| !p.item.is_dir())
            .filter_map(|p| Some((p.item.path, p.show?)))
            .collect();
        let some = (!there.is_empty()).then(|| there[self.rng.below(there.len())].clone());
        let path = PATHS[self.rng.below(PATHS.len())].to_string();
        let id = self.id();
        let hash_of = |s: &Self, r: &Ref| {
            let v = s.devs[i].engine.records().version(r);
            v.map(|v| v.hash.clone()).unwrap_or_default()
        };
        let (path, base, h) = match (self.rng.below(4), some) {
            (0, Some((p, r))) => {
                self.say(format!("a program removes {p} from dev{i}, a twin stays"));
                self.devs[i].engine.gone(&[(p, r)], now);
                self.save(i);
                return;
            }
            (1, Some((_, r))) => {
                let h = hash_of(self, &r);
                (path, Some(r), h)
            }
            (2, Some((p, r))) => (p, Some(r), self.content()),
            // the disk shows no file there
            _ if there.iter().any(|(p, _)| *p == path) => return,
            _ => (path, None, self.content()),
        };
        if !self.devs[i].disk.contains(&h) && !self.put(i, &h) {
            return;
        }
        let f = Found {
            path: path.clone(),
            content: Content {
                hash: h.clone(),
                size: 1,
                modified: 0,
            },
            base,
            id,
        };
        let ok = self.devs[i].engine.found(&[f], now).is_ok();
        if self.save(i) {
            self.say(format!(
                "a program puts {path} = {} on dev{i}: {ok}",
                &h[60..]
            ));
        }
    }

    fn remove(&mut self, i: usize, p: &str) {
        let now = self.time(i);
        if self.fault == Fault::RemoveWithoutConfirmation {
            let l = items(self.devs[i].engine.records());
            if let Some(x) = l.iter().find(|x| x.path == p) {
                self.devs[i].disk.remove(&x.hash);
                self.say(format!("dev{i} just removes {p}"));
            }
            return;
        }
        let net = self.net();
        let Some(r) = self.shown(i, p) else { return };
        if let Ok(Removal::Ask(ask)) = self.devs[i].engine.remove(p, &r, &net, now)
            && self.save(i)
        {
            self.say(format!("dev{i} wants to remove its copy of {p}"));
            self.ask(i, ask);
        }
    }

    fn ask(&mut self, i: usize, ask: Ask) {
        let mut others: Vec<usize> = (0..self.devs.len() + self.blinds.len())
            .filter(|k| *k != i)
            .collect();
        if self.rng.chance(80) && others.iter().any(|k| self.has(*k, &ask.hash)) {
            others.retain(|k| self.has(*k, &ask.hash));
        }
        let to = others[self.rng.below(others.len())];
        // a storage device answers for the records it was given
        if to >= self.devs.len() {
            self.upload_records(i, to - self.devs.len());
        }
        self.send(i, to, Msg::Ask(ask));
    }

    /// What a device does by itself: records, fetches, purges, uploads.
    fn background(&mut self, i: usize) {
        let now = self.time(i);
        let mut net = self.net();
        self.devs[i].engine.tick(now);
        match self.rng.below(10) {
            0..=2 => {
                let to = self.rng.below(self.devs.len());
                if to != i {
                    let r = self.devs[i].saved.records().clone();
                    self.send(i, to, Msg::Records(r));
                }
            }
            3 => {
                for f in self.devs[i].engine.fetches(&net) {
                    if let Some(from) = f.from.first() {
                        let to = self.index(from);
                        self.send(i, to, Msg::Get(f.hash));
                    }
                }
            }
            4 => {
                if self.fault == Fault::PurgeWithoutPeriod {
                    net.period_ms = 0;
                }
                let gone = self.devs[i].engine.purge(&net, now);
                if self.save(i) {
                    self.unlink(i, &gone);
                }
            }
            5 => {
                for ask in self.devs[i].engine.release(&net, now) {
                    if self.save(i) {
                        self.ask(i, ask);
                    }
                }
            }
            6 => {
                let scan = self.scan(i);
                self.devs[i].engine.scan(&scan, now);
                self.save(i);
            }
            _ => self.storage_round(i),
        }
    }

    fn upload_records(&mut self, i: usize, b: usize) {
        if !self.devs[i].online || !self.blinds[b].online {
            return;
        }
        let e = &self.devs[i].saved;
        let sealed = serde_json::to_vec(e.records()).unwrap();
        let r = self.blinds[b]
            .s
            .put_records(&self.devs[i].id, e.rev(), sealed);
        // records of a device only grow: nothing newer is there
        assert_eq!(r, Ok(()));
    }

    /// Merges the records kept on storage device `b` into device `i`.
    fn read_records(&mut self, i: usize, b: usize) -> bool {
        let now = self.time(i);
        let copies: Vec<Records> = self.blinds[b]
            .s
            .records()
            .values()
            .map(|c| serde_json::from_slice(&c.sealed).unwrap())
            .collect();
        for c in &copies {
            self.merge(i, c, now);
        }
        self.devs[i]
            .engine
            .merge_storage(&self.blinds[b].s, &sid, now);
        self.save(i)
    }

    /// One step of the work of device `i` with a storage device: it can be interrupted, and
    /// other devices act, between any two.
    fn storage_round(&mut self, i: usize) {
        if self.blinds.is_empty() || !self.devs[i].online {
            return;
        }
        let net = self.net();
        if let Some((b, rev, hashes)) = self.devs[i].purge.take() {
            if self.blinds[b].online {
                let rev = match self.fault {
                    Fault::PurgeOnStaleRecords => self.blinds[b].s.rev(),
                    _ => rev,
                };
                let r = self.blinds[b].s.purge(&hashes, rev, self.now);
                self.say(format!("dev{i} purges on box{b}: {r:?}"));
            }
            return;
        }
        let b = self.rng.below(self.blinds.len());
        if !self.blinds[b].online {
            return;
        }
        if self.fault == Fault::Retain {
            let keep: BTreeSet<String> = items(self.devs[i].engine.records())
                .into_iter()
                .map(|x| sid(&x.hash))
                .collect();
            let s = &mut self.blinds[b].s;
            let drop = s.contents().difference(&keep).cloned();
            let drop: Vec<Purge> = drop
                .map(|id| Purge {
                    id,
                    up_to: u64::MAX,
                })
                .collect();
            let _ = s.purge(&drop, s.rev(), self.now);
        }
        if !self.read_records(i, b) {
            return;
        }
        self.upload_records(i, b);
        let s = &self.blinds[b].s;
        for f in self.devs[i].engine.to_store(s, &sid, &net) {
            let from = self.index(&f.from[0]);
            if self.has(from, &f.hash) && self.node_online(from) && self.rng.chance(90) {
                self.blinds[b].s.stored(&sid(&f.hash), self.now);
            }
        }
        let s = &self.blinds[b].s;
        let hashes = self.devs[i].engine.purgeable(s, &sid, &net);
        if !hashes.is_empty() {
            self.devs[i].purge = Some((b, s.rev(), hashes));
        }
    }

    fn merge(&mut self, i: usize, r: &Records, now: u64) {
        let mut r = r.clone();
        if self.fault == Fault::DeleteCoversUnseen {
            let mine = self.devs[i].engine.records();
            for (id, e) in &mut r.entries {
                let known = mine.entries.get(id).map(|e| e.versions.as_slice());
                let all: Vec<_> = known.unwrap_or(&[]).iter().map(|v| v.ver.clone()).collect();
                for d in &mut e.deletions {
                    d.seen.extend(all.iter().cloned());
                }
            }
        }
        if self.fault == Fault::RefuseFutureStamps {
            for e in r.entries.values_mut() {
                e.versions.retain(|v| v.ver.ts <= now + 600_000);
            }
        }
        self.devs[i].engine.merge(&r, now);
    }

    fn deliver(&mut self) {
        if self.wire.is_empty() {
            return;
        }
        let k = self.rng.below(self.wire.len());
        let (from, to, m) = self.wire.swap_remove(k);
        if !self.node_online(from) || !self.node_online(to) || self.rng.chance(5) {
            return;
        }
        if to >= self.devs.len() {
            return self.deliver_to_storage(from, to, m);
        }
        let now = self.time(to);
        match m {
            Msg::Records(r) => {
                self.merge(to, &r, now);
                self.save(to);
            }
            Msg::Ask(a) => {
                let d = &mut self.devs[to];
                let there = d.disk.contains(&a.hash) && !d.unplugged;
                let ok = if self.fault == Fault::ConfirmWhileRemoving {
                    there
                } else {
                    d.engine.confirm(&a, there, now)
                };
                if self.save(to) {
                    let r = Msg::Reply {
                        hash: a.hash,
                        seq: a.seq,
                        ok,
                    };
                    self.send(to, from, r);
                }
            }
            Msg::Reply { hash, seq, ok } => {
                let net = self.net();
                let e = &mut self.devs[to].engine;
                if !ok {
                    e.refused(&hash, seq, now);
                    self.save(to);
                } else if e.confirmed(&hash, seq, &net, now) && self.save(to) {
                    self.say(format!(
                        "dev{to} removes {} (node {from} has it)",
                        &hash[60..]
                    ));
                    self.unlink(to, &[hash]);
                }
            }
            Msg::Get(h) => {
                if self.devs[to].disk.contains(&h) && !self.devs[to].unplugged {
                    self.send(to, from, Msg::Content(h));
                }
            }
            Msg::Content(h) => {
                if self.put(to, &h) {
                    let net = self.net();
                    self.devs[to].engine.stored(&[h], &net, now);
                    self.save(to);
                }
            }
        }
    }

    fn deliver_to_storage(&mut self, from: usize, to: usize, m: Msg) {
        let s = &self.blinds[to - self.devs.len()].s;
        let r = match m {
            Msg::Ask(a) => Msg::Reply {
                ok: s.confirm(
                    &sid(&a.hash),
                    &a.node,
                    a.rev,
                    s.contents().contains(&sid(&a.hash)),
                ),
                hash: a.hash,
                seq: a.seq,
            },
            Msg::Get(h) if s.contents().contains(&sid(&h)) => Msg::Content(h),
            _ => return,
        };
        self.send(to, from, r);
    }

    fn world(&mut self) {
        let i = self.rng.below(self.devs.len());
        match self.rng.below(10) {
            0..=2 => {
                let k = self.rng.below(self.devs.len() + self.blinds.len());
                match k.checked_sub(self.devs.len()) {
                    None => self.devs[k].online = !self.devs[k].online,
                    Some(b) => self.blinds[b].online = !self.blinds[b].online,
                }
            }
            3 => {
                self.say(format!("dev{i} restarts"));
                self.restart(i);
            }
            4 => self.devs[i].full = !self.devs[i].full,
            5 => self.devs[i].unplugged = !self.devs[i].unplugged,
            6 => {
                self.jumps += 1;
                self.devs[i].clock = self.rng.below(5000) as i64;
            }
            7 if self.outside_deletes && !self.devs[i].unplugged => {
                let l: Vec<String> = self.devs[i].disk.iter().cloned().collect();
                if l.len() > 1 {
                    let h = l[self.rng.below(l.len())].clone();
                    self.say(format!("a program removes {} from dev{i}", &h[60..]));
                    self.devs[i].disk.remove(&h);
                    self.outside.insert(h);
                }
            }
            _ => {
                let days = 1 + self.rng.below(50);
                self.say(format!("{days} days pass"));
                for _ in 0..days {
                    self.now += DAY_MS;
                    for i in 0..self.devs.len() {
                        if self.rng.chance(90) {
                            let now = self.time(i);
                            self.devs[i].engine.tick(now);
                            self.devs[i].saved = self.devs[i].engine.clone();
                        }
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ one run

    fn run(&mut self, steps: usize) {
        for _ in 0..steps {
            self.now += 1 + self.rng.below(60_000) as u64;
            let i = self.rng.below(self.devs.len());
            match self.rng.below(100) {
                0..=19 => self.user(i),
                20..=54 => self.background(i),
                55..=94 => self.deliver(),
                _ => self.world(),
            }
            self.check_content();
        }
        self.settle();
    }

    /// Everything works again: devices exchange what they have until nothing changes.
    fn settle(&mut self) {
        self.say("settle".into());
        self.settling = true;
        self.wire.clear();
        for i in 0..self.devs.len() {
            self.devs[i].online = true;
            self.devs[i].unplugged = false;
            self.devs[i].full = false;
            self.restart(i);
        }
        for b in &mut self.blinds {
            b.online = true;
        }
        let net = self.net();
        for _ in 0..4 {
            for i in 0..self.devs.len() {
                let now = self.time(i);
                for k in 0..self.devs.len() {
                    let r = self.devs[k].engine.records().clone();
                    self.merge(i, &r, now);
                }
                for b in 0..self.blinds.len() {
                    let copies: Vec<Records> = self.blinds[b]
                        .s
                        .records()
                        .values()
                        .map(|c| serde_json::from_slice(&c.sealed).unwrap())
                        .collect();
                    for c in &copies {
                        self.merge(i, c, now);
                    }
                }
                for b in 0..self.blinds.len() {
                    self.devs[i]
                        .engine
                        .merge_storage(&self.blinds[b].s, &sid, now);
                }
                for b in 0..self.blinds.len() {
                    for f in self.devs[i].engine.to_store(&self.blinds[b].s, &sid, &net) {
                        let from = self.index(&f.from[0]);
                        assert!(
                            self.has(from, &f.hash),
                            "{} has not what it says",
                            f.from[0]
                        );
                        self.blinds[b].s.stored(&sid(&f.hash), self.now);
                    }
                }
                for f in self.devs[i].engine.fetches(&net) {
                    let Some(from) = f.from.first() else { continue };
                    let from = self.index(from);
                    assert!(
                        self.has(from, &f.hash),
                        "{} has not what it says",
                        f.from[0]
                    );
                    self.devs[i].disk.insert(f.hash.clone());
                    self.devs[i].engine.stored(&[f.hash], &net, now);
                }
                self.devs[i].saved = self.devs[i].engine.clone();
                self.learn(i);
            }
        }
        self.check_settled(&net);
    }

    fn check_settled(&self, net: &Net) {
        self.check_content();
        let first = items(self.devs[0].engine.records());
        let mut paths = BTreeSet::new();
        for x in &first {
            assert!(paths.insert(&x.path), "{} is listed twice", x.path);
        }
        for x in first.iter().filter(|x| !x.hash.is_empty()) {
            let dir = format!("{}/", x.path);
            assert!(
                !paths.iter().any(|p| p.starts_with(&dir)),
                "{} is a file and a folder",
                x.path
            );
        }
        let all = self.everywhere();
        for d in &self.devs {
            assert_eq!(items(d.engine.records()), first, "lists differ on {}", d.id);
            for l in d.engine.list(net) {
                let get = !l.item.hash.is_empty() && all.contains(&l.item.hash);
                assert!(
                    !get || !l.wanted || (l.here && d.disk.contains(&l.item.hash)),
                    "{} did not arrive on {}",
                    l.item.path,
                    d.id
                );
                if get && net.storage.contains(&d.id) {
                    assert!(l.here, "storage device {} lacks {}", d.id, l.item.path);
                }
            }
            let json = serde_json::to_vec(&d.engine).unwrap();
            let back: Engine = serde_json::from_slice(&json).unwrap();
            assert_eq!(back.records(), d.engine.records());
        }
        for b in &self.blinds {
            for d in &self.devs {
                let missing = d.engine.to_store(&b.s, &sid, net);
                assert!(missing.is_empty(), "{} lacks {missing:?}", b.s.node());
            }
            for x in first.iter().filter(|x| all.contains(&x.hash)) {
                assert!(
                    b.s.contents().contains(&sid(&x.hash)),
                    "storage device {} lacks {}",
                    b.s.node(),
                    x.path
                );
            }
        }
    }
}

/// Runs one seed; on failure the message and the end of the log.
fn run(seed: u64, fault: Fault) -> Result<(), String> {
    let mut sim = Sim::new(seed, fault);
    let steps = 100 + (seed % 7) as usize * 60;
    catch_unwind(AssertUnwindSafe(|| sim.run(steps))).map_err(|e| {
        let why = e
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        let tail = sim.log.len().saturating_sub(60);
        format!("seed {seed}: {why}\n{}", sim.log[tail..].join("\n"))
    })
}

/// Two threads: at most half of a usual machine.
fn run_all(seeds: &[u64]) {
    let half = |k: usize| {
        move || {
            seeds
                .iter()
                .skip(k)
                .step_by(2)
                .find_map(|s| run(*s, Fault::None).err())
        }
    };
    let failed = std::thread::scope(|s| {
        let other = s.spawn(half(1));
        half(0)().or(other.join().expect("a run does not panic"))
    });
    if let Some(e) = failed {
        panic!("{e}\nadd the seed to `found_seeds`");
    }
}

/// Seeds that failed once.
#[test]
fn found_seeds() {
    run_all(&[66, 290, 1200]);
}

#[test]
fn short_run() {
    run_all(&(0..3000).collect::<Vec<_>>());
}

#[test]
fn short_run_with_programs() {
    run_all(&(PROGRAMS..PROGRAMS + 2000).collect::<Vec<_>>());
}

#[test]
#[ignore = "long: by hand before the engine is used for a space"]
fn long_run() {
    let runs = std::env::var("SIM_RUNS").ok().and_then(|s| s.parse().ok());
    let from = |start: u64| start + 1_000_000..start + 1_000_000 + runs.unwrap_or(100_000) / 2;
    let seeds: Vec<u64> = from(0)
        .zip(from(PROGRAMS))
        .flat_map(|(a, b)| [a, b])
        .collect();
    run_all(&seeds);
}

/// The planted fault must fail some run, for the expected reason.
fn caught(fault: Fault, why: &str) {
    let hit = |s| run(s, fault).is_err_and(|e| e.lines().next().unwrap_or("").contains(why));
    let seed = (0..3000).find(|s| hit(*s));
    println!("{fault:?}: seed {seed:?}");
    assert!(seed.is_some(), "{fault:?} was not noticed");
}

#[test]
fn catches_a_purge_without_the_period() {
    caught(Fault::PurgeWithoutPeriod, "is gone");
}

#[test]
fn catches_a_delete_that_covers_unseen_versions() {
    caught(Fault::DeleteCoversUnseen, "is gone");
}

#[test]
fn catches_a_removal_without_confirmation() {
    caught(Fault::RemoveWithoutConfirmation, "is gone");
}

#[test]
fn catches_a_confirmation_while_removing() {
    caught(Fault::ConfirmWhileRemoving, "is gone");
}

#[test]
fn catches_retain() {
    caught(Fault::Retain, "is gone");
}

#[test]
fn catches_a_purge_on_stale_records() {
    caught(Fault::PurgeOnStaleRecords, "is gone");
}

#[test]
fn catches_refused_future_stamps() {
    caught(Fault::RefuseFutureStamps, "lists differ");
}
