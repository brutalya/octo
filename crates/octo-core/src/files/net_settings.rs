//! What the network decided about files: how long deleted files and replaced versions are kept,
//! and which devices store Public. Every device has the same: the newest decision wins.
use super::FilesError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

/// Periods to choose from, in days.
pub const PERIODS: [u32; 4] = [0, 7, 30, 90];
const DEFAULT_PERIOD: u32 = 30;
/// Room for the next decision above any stamp taken.
const MAX_TS: u64 = 1 << 52;
/// More devices than a network has.
const MAX_DEVICES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Decision<T> {
    value: T,
    ts: u64,
    by: String,
}

impl<T> Decision<T> {
    fn newer(&self, than: Option<&Self>) -> bool {
        than.is_none_or(|x| (self.ts, &self.by) > (x.ts, &x.by))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetSettings {
    #[serde(default)]
    period: Option<Decision<u32>>,
    /// Devices whose storage of Public was turned on or off.
    #[serde(default)]
    public: BTreeMap<String, Decision<bool>>,
}

fn next<T>(old: Option<&Decision<T>>, value: T, by: &str, now: u64) -> Decision<T> {
    let above = old.map_or(0, |o| o.ts + 1);
    Decision {
        value,
        ts: now.min(MAX_TS - 1).max(above),
        by: by.into(),
    }
}

impl NetSettings {
    pub fn period_days(&self) -> u32 {
        self.period.as_ref().map_or(DEFAULT_PERIOD, |p| p.value)
    }

    pub fn stores_public(&self, node: &str) -> bool {
        self.public.get(node).is_some_and(|d| d.value)
    }

    pub fn set_period(&mut self, days: u32, by: &str, now: u64) -> Result<(), FilesError> {
        if !PERIODS.contains(&days) {
            return Err(FilesError::Invalid);
        }
        if self.period_days() != days {
            self.period = Some(next(self.period.as_ref(), days, by, now));
        }
        Ok(())
    }

    pub fn set_public(&mut self, node: &str, on: bool, by: &str, now: u64) {
        if self.stores_public(node) != on {
            let d = next(self.public.get(node), on, by, now);
            self.public.insert(node.into(), d);
        }
    }

    /// This device left the network. The period stays, so that nothing is lost at once, but any
    /// decision of the next network goes before it.
    pub fn leave(&mut self) {
        self.public.clear();
        if let Some(p) = &mut self.period {
            p.ts = 0;
        }
    }

    /// Takes the newer decisions of another device; whether there were any. The caller checked
    /// that it may decide.
    pub fn merge(&mut self, other: &Self) -> bool {
        let fits = |ts: u64, by: &str| ts < MAX_TS && crate::shares::valid_node(by);
        let mut changed = false;
        if let Some(p) = &other.period
            && PERIODS.contains(&p.value)
            && fits(p.ts, &p.by)
            && p.newer(self.period.as_ref())
        {
            self.period = Some(p.clone());
            changed = true;
        }
        for (node, d) in &other.public {
            let room = self.public.len() < MAX_DEVICES || self.public.contains_key(node);
            if crate::shares::valid_node(node)
                && fits(d.ts, &d.by)
                && d.newer(self.public.get(node))
                && room
            {
                self.public.insert(node.clone(), d.clone());
                changed = true;
            }
        }
        changed
    }
}

/// [`NetSettings`] in a file.
pub struct NetSettingsFile(PathBuf);

impl NetSettingsFile {
    pub fn new(data: &Path) -> Self {
        Self(data.join("files").join("network.json"))
    }

    pub fn load(&self) -> Result<NetSettings, FilesError> {
        match std::fs::read(&self.0) {
            Ok(b) => serde_json::from_slice(&b).map_err(|_| FilesError::Corrupt),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(NetSettings::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, s: &NetSettings) -> Result<(), FilesError> {
        let tmp = self.0.with_extension("json.tmp");
        if let Some(d) = self.0.parent() {
            std::fs::create_dir_all(d)?;
        }
        let json = serde_json::to_vec(s).map_err(|_| FilesError::Serialize)?;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &self.0)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn the_newest_decision_wins_in_any_order() {
        let (mut a, mut b) = (NetSettings::default(), NetSettings::default());
        assert_eq!(a.period_days(), 30);
        a.set_period(7, A, 100).unwrap();
        a.set_public(B, true, A, 100);
        b.set_period(90, B, 200).unwrap();
        let (a0, b0) = (a.clone(), b.clone());
        assert!(a.merge(&b0) && b.merge(&a0));
        assert_eq!(a, b);
        assert_eq!((a.period_days(), a.stores_public(B)), (90, true));
        assert!(!a.merge(&b0), "nothing new");
        // what was decided in a network left does not go before the next one's
        let mut c = NetSettings::default();
        c.set_period(0, A, 1 << 50).unwrap();
        c.leave();
        assert_eq!(c.period_days(), 0);
        assert!(c.merge(&a));
        assert_eq!(c.period_days(), 90);
        // a clock that is behind still decides
        a.set_public(B, false, A, 5);
        assert!(b.merge(&a));
        assert!(!b.stores_public(B));
    }

    #[test]
    fn nonsense_is_not_taken() {
        let mut a = NetSettings::default();
        assert!(a.set_period(1, A, 1).is_err());
        let bad = |s: String| serde_json::from_str::<NetSettings>(&s).unwrap();
        for s in [
            format!(r#"{{"period":{{"value":3,"ts":1,"by":"{A}"}}}}"#),
            format!(r#"{{"period":{{"value":7,"ts":{},"by":"{A}"}}}}"#, u64::MAX),
            format!(r#"{{"public":{{"../x":{{"value":true,"ts":1,"by":"{A}"}}}}}}"#),
        ] {
            assert!(!a.merge(&bad(s)));
        }
        assert_eq!(a, NetSettings::default());
    }

    #[test]
    fn it_is_saved() {
        let d = tempfile::tempdir().unwrap();
        let f = NetSettingsFile::new(d.path());
        let mut s = f.load().unwrap();
        s.set_public(A, true, B, 1);
        f.save(&s).unwrap();
        assert_eq!(f.load().unwrap(), s);
    }
}
