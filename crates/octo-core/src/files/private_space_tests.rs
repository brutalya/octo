//! Devices with Private access that tell each other what they know, on real folders.
use super::super::engine::DAY_MS;
use super::super::private::content_hash;
use super::*;
use std::collections::HashMap;

struct Dev {
    id: String,
    tmp: tempfile::TempDir,
    sp: PrivateSpace,
    since: HashMap<String, Since>,
}

fn key() -> Key {
    Key::from_bytes([7; 32])
}

impl Dev {
    fn new(id: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let sp = PrivateSpace::open(tmp.path(), key(), id).unwrap();
        sp.set_device(&format!("dev {id}")).unwrap();
        Self {
            id: id.into(),
            tmp,
            sp,
            since: HashMap::new(),
        }
    }

    fn restart(&mut self) {
        self.sp = PrivateSpace::open(self.tmp.path(), key(), &self.id).unwrap();
        self.since.clear();
    }

    fn write(&self, p: &str, text: &str) {
        self.sp.write(p, &mut text.as_bytes(), false).unwrap();
    }

    fn text(&self, p: &str) -> Result<String, FilesError> {
        let mut out = String::new();
        self.sp
            .open_from(p, |_, _| 0)?
            .reader
            .read_to_string(&mut out)?;
        Ok(out)
    }

    /// `path`, or `(path)` when it is not on this device.
    fn names(&self) -> Vec<String> {
        let l = self.sp.list().unwrap().into_iter();
        l.map(|l| match l.here {
            true => l.path,
            false => format!("({})", l.path),
        })
        .collect()
    }

    fn blobs(&self) -> usize {
        fs::read_dir(self.tmp.path().join("blobs")).unwrap().count()
    }
}

fn net_of(devs: &[&Dev], storage: &[&str], days: u64) {
    let all: BTreeSet<String> = devs.iter().map(|d| d.id.clone()).collect();
    for d in devs {
        d.sp.set_net(Net {
            members: all.clone(),
            online: all.clone(),
            storage: storage.iter().map(|s| s.to_string()).collect(),
            period_ms: days * DAY_MS,
        });
    }
}

/// `to` asks `from` what changed, and fetches what it should have.
fn pull(to: &mut Dev, from: &Dev) {
    let mut s = to.since.remove(&from.id).unwrap_or_default();
    loop {
        s.holdings = to.sp.known();
        let c = from.sp.since(&s).unwrap();
        (s.run, s.upto) = (c.run.clone(), c.upto);
        let more = c.more;
        to.sp.merge(c, &|| true).unwrap();
        if !more {
            break;
        }
    }
    to.since.insert(from.id.clone(), s);
    fetch(to, from, to.sp.fetches());
}

fn fetch(to: &Dev, from: &Dev, l: Vec<Fetch>) {
    for f in l.into_iter().filter(|f| f.from.contains(&from.id)) {
        let (_, mut r) = from.sp.content(&f.hash).unwrap();
        to.sp.arrived(&f.hash, &mut r).unwrap();
        to.sp.stored(std::slice::from_ref(&f.hash)).unwrap();
    }
}

#[test]
fn a_file_is_listed_elsewhere_and_comes_with_get() {
    let (a, mut b) = (Dev::new("a"), Dev::new("b"));
    net_of(&[&a, &b], &[], 30);
    a.write("docs/plan.txt", "one");
    pull(&mut b, &a);
    assert_eq!(b.names(), ["(docs)", "(docs/plan.txt)"]);
    assert!(matches!(b.text("docs/plan.txt"), Err(FilesError::NotHere)));
    fetch(&b, &a, b.sp.get("docs", None).unwrap());
    assert_eq!(b.names(), ["docs", "docs/plan.txt"]);
    assert_eq!(b.text("docs/plan.txt").unwrap(), "one");
    // a new version comes to a device that has the file
    a.write("docs/plan.txt", "two");
    pull(&mut b, &a);
    assert_eq!(b.text("docs/plan.txt").unwrap(), "two");
    assert_eq!(b.sp.versions("docs/plan.txt").unwrap().len(), 2);
}

#[test]
fn nothing_readable_is_on_the_disk() {
    let a = Dev::new("a");
    net_of(&[&a], &[], 30);
    a.write("salary/december.txt", "secret words");
    let h = content_hash(b"secret words");
    let mut todo = vec![a.tmp.path().to_path_buf()];
    let mut files = 0;
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(d).unwrap().flatten() {
            assert!(!e.file_name().to_string_lossy().contains(&h));
            if e.path().is_dir() {
                todo.push(e.path());
                continue;
            }
            files += 1;
            let b = fs::read(e.path()).unwrap();
            for w in ["secret", "salary", "december", &h[..]] {
                assert!(!b.windows(w.len()).any(|x| x == w.as_bytes()), "{w}");
            }
        }
    }
    assert_eq!(files, 2); // the state and one content
}

#[test]
fn everything_is_there_after_a_restart_and_leftovers_are_not() {
    let mut a = Dev::new("a");
    net_of(&[&a], &[], 30);
    a.write("x", "one");
    a.write("x", "two");
    a.sp.mkdir("empty").unwrap();
    // cut off: a half written content, and a whole one no state mentions
    let blobs = a.tmp.path().join("blobs");
    fs::write(blobs.join(format!("{}.part", "a".repeat(32))), "half").unwrap();
    fs::write(blobs.join("b".repeat(32)), "whole").unwrap();
    fs::write(a.tmp.path().join("state.bin.tmp"), "half").unwrap();
    a.restart();
    net_of(&[&a], &[], 30);
    assert_eq!(a.names(), ["empty", "x"]);
    assert_eq!(a.text("x").unwrap(), "two");
    assert_eq!(a.blobs(), 2);
}

#[test]
fn a_state_that_does_not_open_is_never_started_anew() {
    let a = Dev::new("a");
    a.write("x", "one");
    let f = a.tmp.path().join("state.bin");
    let mut b = fs::read(&f).unwrap();
    let last = b.len() - 1;
    b[last] ^= 1;
    fs::write(&f, &b).unwrap();
    assert!(PrivateSpace::open(a.tmp.path(), key(), "a").is_err());
    assert_eq!(fs::read(&f).unwrap(), b);
    assert_eq!(a.blobs(), 1);
}

#[test]
fn content_that_went_missing_counts_as_not_here() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    net_of(&[&a, &b], &[], 30);
    a.write("x", "one");
    pull(&mut b, &a);
    fetch(&b, &a, b.sp.get("x", None).unwrap());
    pull(&mut a, &b);
    for e in fs::read_dir(a.tmp.path().join("blobs")).unwrap().flatten() {
        fs::remove_file(e.path()).unwrap();
    }
    a.restart();
    net_of(&[&a, &b], &[], 30);
    assert_eq!(a.names(), ["(x)"]);
    // the device goes on working
    a.write("y", "two");
    fetch(&a, &b, a.sp.get("x", None).unwrap());
    assert_eq!(a.text("x").unwrap(), "one");
}

#[test]
fn deleted_everywhere_comes_back_only_by_restore() {
    let (a, mut b) = (Dev::new("a"), Dev::new("b"));
    net_of(&[&a, &b], &[], 30);
    a.write("d/x", "one");
    pull(&mut b, &a);
    let shown = b.sp.shown("d/x").unwrap();
    b.sp.delete("d/x", Some(&shown)).unwrap();
    let mut a = a;
    pull(&mut a, &b);
    assert_eq!(a.names(), ["d"]);
    let gone = a.sp.deleted();
    assert_eq!(gone.len(), 1);
    a.sp.restore(&[gone[0].shown.clone()], None).unwrap();
    assert_eq!(a.text("d/x").unwrap(), "one");
}

#[test]
fn a_deleted_file_is_off_the_disk_after_the_period() {
    let a = Dev::new("a");
    net_of(&[&a], &[], 0);
    a.write("x", "one");
    a.sp.delete("x", None).unwrap();
    a.sp.upkeep().unwrap();
    assert_eq!(a.blobs(), 0);
}

#[test]
fn the_last_copy_stays() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    net_of(&[&a, &b], &[], 30);
    a.write("x", "one");
    pull(&mut b, &a);
    let Removed::Ask(asks) = a.sp.remove("x", None).unwrap() else {
        panic!("removed the last copy");
    };
    assert!(!b.sp.confirm(&asks[0]).unwrap());
    let no = [(asks[0].hash.clone(), asks[0].seq, false)];
    assert_eq!(a.sp.answered(&no).unwrap(), 1);
    assert_eq!(a.text("x").unwrap(), "one");
    // with a second copy it goes
    fetch(&b, &a, b.sp.get("x", None).unwrap());
    pull(&mut a, &b);
    let Removed::Ask(asks) = a.sp.remove("x", None).unwrap() else {
        panic!("nobody was asked");
    };
    pull(&mut b, &a);
    assert!(b.sp.confirm(&asks[0]).unwrap());
    let yes = [(asks[0].hash.clone(), asks[0].seq, true)];
    assert_eq!(a.sp.answered(&yes).unwrap(), 0);
    assert_eq!((a.names(), a.blobs()), (vec!["(x)".to_string()], 0));
}

#[test]
fn both_changes_made_apart_stay() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    net_of(&[&a, &b], &[], 30);
    a.write("x.txt", "one");
    pull(&mut b, &a);
    fetch(&b, &a, b.sp.get("x.txt", None).unwrap());
    a.write("x.txt", "from a");
    b.write("x.txt", "from b");
    pull(&mut a, &b);
    pull(&mut b, &a);
    let names =
        |d: &Dev| -> Vec<String> { d.sp.list().unwrap().into_iter().map(|l| l.path).collect() };
    assert_eq!(names(&a), names(&b));
    assert_eq!(names(&a).len(), 2);
}

#[test]
fn wrong_content_is_refused_and_leaves_nothing() {
    let a = Dev::new("a");
    let h = content_hash(b"right");
    let r = a.sp.arrived(&h, &mut &b"wrong"[..]);
    assert!(matches!(r, Err(FilesError::HashMismatch)));
    assert_eq!(a.blobs(), 0);
    assert!(a.sp.arrived("../x", &mut &b"wrong"[..]).is_err());
}

#[test]
fn nothing_comes_in_after_leaving() {
    let (a, b) = (Dev::new("a"), Dev::new("b"));
    net_of(&[&a, &b], &[], 30);
    a.write("x", "one");
    b.write("mine", "two");
    let c = a.sp.since(&Since::default()).unwrap();
    b.sp.merge(c.clone(), &|| true).unwrap();
    b.sp.leave_network().unwrap();
    assert!(b.sp.merge(c, &|| false).is_err());
    assert_eq!(b.names(), ["mine"]);
}

#[test]
fn write_new_does_not_replace_and_folders_are_respected() {
    let a = Dev::new("a");
    net_of(&[&a], &[], 30);
    a.write("d/x", "one");
    let w = |p: &str, new| a.sp.write(p, &mut &b"two"[..], new).map(|_| ());
    assert!(matches!(w("d/x", true), Err(FilesError::Exists)));
    assert!(matches!(w("d", false), Err(FilesError::IsDir)));
    assert!(matches!(w("d/x/y", false), Err(FilesError::NotDir)));
    assert!(w("../out", false).is_err());
    assert_eq!(a.blobs(), 1);
    a.sp.rename("d", None, "e").unwrap();
    assert_eq!(a.names(), ["e", "e/x"]);
    assert!(a.sp.rename("e", None, "e/in").is_err());
}
