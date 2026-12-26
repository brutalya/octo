//! Real folders, and devices that tell each other what they know.
use super::super::engine::DAY_MS;
use super::super::private::content_hash;
use super::*;

struct Dev {
    id: String,
    tmp: tempfile::TempDir,
    disk: PublicFiles,
    sp: Space,
    since: HashMap<String, Since>,
}

impl Dev {
    fn new(id: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("usb");
        fs::create_dir(&root).unwrap();
        let disk = PublicFiles::open_existing(&root).unwrap();
        let sp = Space::new(&tmp.path().join("data"), id);
        sp.set_device(&disk, &format!("dev {id}")).unwrap();
        Self {
            id: id.into(),
            tmp,
            disk,
            sp,
            since: HashMap::new(),
        }
    }

    fn at(&self, p: &str) -> PathBuf {
        self.disk.root().join(p)
    }

    /// A program saves a file.
    fn put(&self, p: &str, text: &str) {
        let at = self.at(p);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(at, text).unwrap();
    }

    fn text(&self, p: &str) -> Option<String> {
        fs::read_to_string(self.at(p)).ok()
    }

    fn scan(&self) {
        self.sp.scan(&self.disk, true, &|| false).unwrap();
    }

    fn write(&self, p: &str, text: &str) {
        self.sp
            .write(&self.disk, p, &mut text.as_bytes(), false)
            .unwrap();
    }

    fn list(&self) -> Vec<Line> {
        self.sp.list(&self.disk).unwrap()
    }

    /// `path`, or `(path)` when it is not on this device.
    fn names(&self) -> Vec<String> {
        let l = self.list().into_iter();
        l.map(|l| match l.here {
            true => l.path,
            false => format!("({})", l.path),
        })
        .collect()
    }

    fn on_disk(&self) -> Vec<String> {
        let (mut f, mut d) = (BTreeMap::new(), BTreeSet::new());
        walk(self.disk.root(), "", &mut f, &mut d, &mut BTreeSet::new()).unwrap();
        let mut out: Vec<String> = f.into_keys().chain(d).collect();
        out.sort();
        out
    }

    fn kept(&self) -> usize {
        let rd = fs::read_dir(self.at(KEPT_DIR)).unwrap();
        rd.filter(|e| {
            let n = e.as_ref().unwrap().file_name();
            crate::shares::is_hash(n.to_str().unwrap())
        })
        .count()
    }

    /// Octo starts again.
    fn restart(&mut self) {
        self.disk = PublicFiles::open_existing(self.disk.root()).unwrap();
        self.sp = Space::new(&self.tmp.path().join("data"), &self.id);
        self.since.clear();
    }

    fn versions(&self, p: &str) -> Vec<Old> {
        self.sp.versions(&self.disk, p).unwrap()
    }
}

fn net_of(devs: &[&mut Dev], storage: &[&str], days: u64) {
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

fn tell(from: &Dev, to: &mut Dev) {
    loop {
        let mut since = to.since.get(&from.id).cloned().unwrap_or_default();
        since.holdings = to.sp.known(&to.disk).unwrap();
        let c = from.sp.since(&from.disk, &since).unwrap();
        // over the network
        let c: Changes = serde_json::from_slice(&serde_json::to_vec(&c).unwrap()).unwrap();
        since.run = c.run.clone();
        since.upto = c.upto;
        to.since.insert(from.id.clone(), since);
        let more = c.more;
        to.sp.merge(&to.disk, c, &|| true).unwrap();
        if !more {
            return;
        }
    }
}

/// Everyone tells everyone and fetches until nothing is missing.
fn sync(devs: &mut [&mut Dev]) {
    for _ in 0..3 {
        for i in 0..devs.len() {
            for j in 0..devs.len() {
                if i != j {
                    let (a, b) = devs.split_at_mut(i.max(j));
                    let (from, to) = match i < j {
                        true => (&*a[i], &mut *b[0]),
                        false => (&*b[0], &mut *a[j]),
                    };
                    tell(from, to);
                }
            }
        }
        for i in 0..devs.len() {
            for f in devs[i].sp.fetches(&devs[i].disk).unwrap() {
                fetch(devs, i, &f.hash);
            }
        }
    }
}

fn fetch(devs: &[&mut Dev], i: usize, hash: &str) {
    let has = |d: &&&mut Dev| d.id != devs[i].id && d.sp.has(&d.disk, hash).unwrap();
    let Some(from) = devs.iter().find(has) else {
        return;
    };
    // a program moved it a moment ago: after the next scan
    let Ok(p) = from.sp.content(&from.disk, hash) else {
        return;
    };
    let to = &devs[i];
    let mut f = fs::File::open(p).unwrap();
    to.sp.arrived(&to.disk, hash, &mut f).unwrap();
    to.sp.stored(&to.disk, &[hash.to_string()]).unwrap();
}

fn pair() -> (Dev, Dev) {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    net_of(&[&mut a, &mut b], &[], 30);
    b.sp.set_autosync(&b.disk, true).unwrap();
    a.sp.set_autosync(&a.disk, true).unwrap();
    (a, b)
}

#[test]
fn what_programs_do_reaches_other_devices() {
    let (mut a, mut b) = pair();
    a.put("n.txt", "one");
    a.put("d/x.txt", "x");
    fs::create_dir(a.at("empty")).unwrap();
    a.scan();
    sync(&mut [&mut a, &mut b]);
    assert_eq!(b.names(), ["d", "d/x.txt", "empty", "n.txt"]);
    assert_eq!(b.text("n.txt").unwrap(), "one");
    assert!(b.at("empty").is_dir());

    // edited there, moved with its folder here
    b.put("n.txt", "two!");
    b.scan();
    fs::rename(a.at("d"), a.at("e")).unwrap();
    a.scan();
    sync(&mut [&mut a, &mut b]);
    for d in [&a, &b] {
        assert_eq!(d.on_disk(), ["e", "e/x.txt", "empty", "n.txt"], "{}", d.id);
        assert_eq!(d.names(), ["e", "e/x.txt", "empty", "n.txt"]);
        assert_eq!(d.text("n.txt").unwrap(), "two!");
    }
    // the content before is there to go back to
    let v = b.versions("n.txt");
    assert_eq!(v.len(), 2);
    assert_eq!((v[0].left, v[0].by.as_str()), (None, "b"));
    assert!(v[1].left.is_some() && v[1].by == "a");
    fetch(&[&mut a, &mut b], 1, &v[1].hash);
    b.sp.restore(&b.disk, &[v[1].shown.clone()], Some(("n.txt", &v[0].shown)))
        .unwrap();
    sync(&mut [&mut a, &mut b]);
    assert_eq!(a.text("n.txt").unwrap(), "one");
}

#[test]
fn a_file_a_program_removes_stays_on_other_devices() {
    let (mut a, mut b) = pair();
    a.put("n.txt", "one");
    a.scan();
    sync(&mut [&mut a, &mut b]);
    fs::remove_file(b.at("n.txt")).unwrap();
    b.scan();
    sync(&mut [&mut a, &mut b]);
    assert_eq!(a.names(), ["n.txt"]);
    assert_eq!(b.names(), ["(n.txt)"]);
    assert!(b.on_disk().is_empty());
    // Get brings it
    let f = b.sp.get(&b.disk, "n.txt", None).unwrap();
    assert_eq!(f.len(), 1);
    sync(&mut [&mut a, &mut b]);
    assert_eq!(b.text("n.txt").unwrap(), "one");
}

#[test]
fn a_program_that_removes_and_makes_a_file_changes_it() {
    let (mut a, mut b) = pair();
    a.put("n.txt", "one");
    a.scan();
    fs::remove_file(a.at("n.txt")).unwrap();
    a.scan();
    // the last copy went: nothing to show
    assert!(a.names().is_empty());
    a.put("n.txt", "two!");
    a.scan();
    sync(&mut [&mut a, &mut b]);
    assert_eq!(b.names(), ["n.txt"]);
    assert_eq!(b.on_disk(), ["n.txt"]);
    // also after it was removed from this device
    fs::remove_file(b.at("n.txt")).unwrap();
    b.scan();
    b.put("n.txt", "three");
    b.scan();
    sync(&mut [&mut a, &mut b]);
    assert_eq!(a.names(), ["n.txt"]);
    assert_eq!(a.text("n.txt").unwrap(), "three");
    // the name of a file nobody has is free; of n.txt an earlier version is kept
    a.write("k.txt", "k");
    sync(&mut [&mut a, &mut b]);
    for d in [&a, &b] {
        fs::remove_file(d.at("n.txt")).unwrap();
        fs::remove_file(d.at("k.txt")).unwrap();
        d.scan();
    }
    sync(&mut [&mut a, &mut b]);
    a.write("m.txt", "m");
    assert!(a.sp.rename(&a.disk, "m.txt", None, "n.txt").is_err());
    a.sp.rename(&a.disk, "m.txt", None, "k.txt").unwrap();
    assert_eq!(a.names(), ["k.txt", "(n.txt)"]);
}

#[test]
fn after_leaving_a_network_only_what_is_here_is_known() {
    let (mut a, mut b) = pair();
    b.sp.set_autosync(&b.disk, false).unwrap();
    a.write("theirs.txt", "a");
    b.write("mine.txt", "b");
    sync(&mut [&mut a, &mut b]);
    b.sp.leave_network(&b.disk).unwrap();
    assert_eq!(b.names(), ["mine.txt"]);
    let c = b.sp.since(&b.disk, &Since::default()).unwrap();
    let all = serde_json::to_string(&c).unwrap();
    assert!(!all.contains("theirs") && !all.contains("\"a\""));
    b.scan();
    assert_eq!(b.on_disk(), ["mine.txt"]);
}

#[test]
fn delete_everywhere_and_restore() {
    let (mut a, mut b) = pair();
    a.write("d/x.txt", "x");
    a.write("d/y.txt", "y");
    sync(&mut [&mut a, &mut b]);
    b.sp.delete(&b.disk, "d", None).unwrap();
    sync(&mut [&mut a, &mut b]);
    for d in [&a, &b] {
        assert!(d.on_disk().is_empty(), "{:?}", d.on_disk());
        let del = d.sp.deleted(&d.disk).unwrap();
        assert_eq!(del.len(), 2);
        assert!(del.iter().all(|o| o.deleted.as_ref().unwrap().0 == "b"));
        let g = deleted_together(del);
        assert_eq!((g.len(), g[0].0.as_str(), g[0].1.len()), (1, "d", 2));
        assert_eq!(d.kept(), 2);
    }
    let all = a.sp.deleted(&a.disk).unwrap();
    let all: Vec<Ref> = all.into_iter().map(|o| o.shown).collect();
    a.sp.restore(&a.disk, &all, None).unwrap();
    sync(&mut [&mut a, &mut b]);
    for d in [&a, &b] {
        assert_eq!(d.on_disk(), ["d", "d/x.txt", "d/y.txt"]);
        assert_eq!(d.text("d/y.txt").unwrap(), "y");
        assert!(d.sp.deleted(&d.disk).unwrap().is_empty());
    }
}

#[test]
fn a_device_away_during_a_delete_does_not_bring_it_back() {
    let (mut a, mut b) = pair();
    a.write("n.txt", "one");
    a.write("m.txt", "m");
    sync(&mut [&mut a, &mut b]);
    a.sp.delete(&a.disk, "n.txt", None).unwrap();
    b.restart();
    net_of(&[&mut a, &mut b], &[], 30);
    b.scan();
    // edited while away: stays
    b.put("m.txt", "edited");
    a.sp.delete(&a.disk, "m.txt", None).unwrap();
    b.scan();
    sync(&mut [&mut a, &mut b]);
    for d in [&a, &b] {
        assert_eq!(d.names(), ["m.txt"]);
        assert_eq!(d.text("m.txt").unwrap(), "edited");
    }
}

#[test]
fn an_unplugged_folder_changes_nothing() {
    let (mut a, mut b) = pair();
    a.write("n.txt", "one");
    sync(&mut [&mut a, &mut b]);
    let away = b.tmp.path().join("away");
    let root = b.disk.root().to_path_buf();
    fs::rename(&root, &away).unwrap();
    b.scan();
    assert!(!b.sp.available(&b.disk).unwrap());
    assert!(matches!(
        b.sp.write(&b.disk, "x.txt", &mut &b"x"[..], false),
        Err(FilesError::Unavailable)
    ));
    // an empty mount point, then another folder there
    fs::create_dir(&root).unwrap();
    b.scan();
    assert!(!b.sp.available(&b.disk).unwrap());
    fs::write(root.join("other.txt"), "other").unwrap();
    b.scan();
    assert!(!b.sp.available(&b.disk).unwrap());
    // renamed elsewhere meanwhile
    a.sp.rename(&a.disk, "n.txt", None, "m.txt").unwrap();
    sync(&mut [&mut a, &mut b]);
    assert_eq!(a.names(), ["m.txt"]);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    fs::remove_dir_all(&root).unwrap();
    fs::rename(&away, &root).unwrap();
    b.scan();
    assert!(b.sp.available(&b.disk).unwrap());
    assert_eq!(b.on_disk(), ["m.txt"]);
    assert_eq!(b.names(), ["m.txt"]);
}

#[test]
fn a_folder_emptied_on_purpose_is_no_unplugged_drive() {
    let (mut a, mut b) = pair();
    a.write("n.txt", "one");
    sync(&mut [&mut a, &mut b]);
    fs::remove_file(b.at("n.txt")).unwrap();
    b.scan();
    assert!(b.sp.available(&b.disk).unwrap());
    assert_eq!(b.names(), ["(n.txt)"]);
    // only the mark is gone: files tell the folder
    fs::remove_dir_all(a.at(KEPT_DIR)).unwrap();
    a.scan();
    assert_eq!(a.names(), ["n.txt"]);
    assert!(a.at(KEPT_DIR).join(MARK).exists());
}

/// The folder in Octo's data directory is on no drive: without it, its files are gone from
/// this device only, and they are found again when it is put back.
#[test]
fn the_default_folder_moved_away_and_back() {
    let (mut a, mut b) = pair();
    let root = b.tmp.path().join("own");
    b.disk = PublicFiles::open(&root).unwrap();
    b.sp = Space::new(&b.tmp.path().join("own-data"), &b.id);
    b.sp.set_device(&b.disk, "dev b").unwrap();
    b.since.clear();
    a.since.clear();
    net_of(&[&mut a, &mut b], &[], 30);
    a.write("n.txt", "one");
    b.write("own.txt", "only on b");
    a.sp.set_autosync(&a.disk, false).unwrap();
    b.sp.set_autosync(&b.disk, true).unwrap();
    sync(&mut [&mut a, &mut b]);
    assert_eq!(a.names(), ["n.txt", "(own.txt)"]);
    let away = b.tmp.path().join("away");
    fs::rename(&root, &away).unwrap();
    b.scan();
    sync(&mut [&mut a, &mut b]);
    assert!(b.sp.available(&b.disk).unwrap());
    // n.txt counts as removed from b; own.txt is on no device now, so it is not listed
    assert_eq!(b.names(), ["(n.txt)"]);
    assert_eq!(a.names(), ["n.txt"]);
    assert_eq!(a.text("n.txt").unwrap(), "one");
    fs::remove_dir_all(&root).unwrap();
    fs::rename(&away, &root).unwrap();
    b.scan();
    sync(&mut [&mut a, &mut b]);
    assert_eq!(b.names(), ["n.txt", "own.txt"]);
    assert_eq!(b.text("own.txt").unwrap(), "only on b");
    assert_eq!(a.names(), ["n.txt", "(own.txt)"]);
}

#[test]
fn first_start_with_files_on_both() {
    let (mut a, mut b) = pair();
    for d in [&a, &b] {
        d.put("same.txt", "same");
        d.put("differs.txt", &format!("on {}", d.id));
        d.scan();
    }
    sync(&mut [&mut a, &mut b]);
    assert_eq!(a.names(), b.names());
    assert_eq!(a.names().len(), 3, "{:?}", a.names());
    assert_eq!(a.on_disk(), b.on_disk());
    let texts =
        |d: &Dev| -> BTreeSet<String> { d.on_disk().iter().map(|p| d.text(p).unwrap()).collect() };
    assert_eq!(texts(&a), ["on a", "on b", "same"].map(String::from).into());
    assert_eq!(texts(&a), texts(&b));
}

#[test]
fn names_other_systems_do_not_take() {
    let (mut a, mut b) = pair();
    *b.sp.rules.lock().unwrap() = Some(NameRules {
        ignores_case: true,
        reserved: true,
    });
    a.write("what?.txt", "1");
    a.write("A.txt", "2");
    a.write("a.txt", "3");
    a.write("d?/x.txt", "4");
    sync(&mut [&mut a, &mut b]);
    assert_eq!(b.names(), a.names());
    let there = b.on_disk();
    assert!(there.iter().all(|p| !p.contains('?')), "{there:?}");
    let low: BTreeSet<String> = there.iter().map(|p| p.to_lowercase()).collect();
    assert_eq!(low.len(), 5, "{there:?}");
    // an edit there keeps the name of the list
    let l = b.list().into_iter().find(|l| l.path == "d?/x.txt").unwrap();
    b.put(&l.local.unwrap(), "edited");
    b.scan();
    sync(&mut [&mut a, &mut b]);
    // this system may be one of those, too
    let on = |d: &Dev, p: &str| {
        let l = d.list().into_iter().find(|l| l.path == p).unwrap();
        d.text(&l.local.unwrap()).unwrap()
    };
    for d in [&a, &b] {
        assert_eq!(on(d, "d?/x.txt"), "edited");
        assert_eq!(on(d, "what?.txt"), "1");
        assert_eq!(on(d, "A.txt"), "2");
        assert_eq!(on(d, "a.txt"), "3");
    }
    assert_eq!(a.names().len(), 5, "{:?}", a.names());
    a.sp.rename(&a.disk, "what?.txt", None, "why?.txt").unwrap();
    assert_eq!(on(&a, "why?.txt"), "1");
}

/// Also where case does not count (Windows, macOS).
#[test]
fn a_rename_that_changes_only_the_case() {
    let (mut a, mut b) = pair();
    a.write("a.txt", "1");
    a.write("Docs/Sub/x.txt", "2");
    a.sp.mkdir(&a.disk, "Empty").unwrap();
    sync(&mut [&mut a, &mut b]);
    for (from, to) in [("a.txt", "A.txt"), ("Docs", "docs"), ("Empty", "empty")] {
        a.sp.rename(&a.disk, from, None, to).unwrap();
    }
    let want = ["A.txt", "docs", "docs/Sub", "docs/Sub/x.txt", "empty"];
    for _ in 0..2 {
        a.scan();
        b.scan();
        sync(&mut [&mut a, &mut b]);
        for d in [&a, &b] {
            assert_eq!(d.on_disk(), want);
            let mut files = d.names();
            files.retain(|p| p.ends_with(".txt") || p == "empty");
            assert_eq!(files, ["A.txt", "docs/Sub/x.txt", "empty"]);
            assert_eq!(d.text("A.txt").unwrap(), "1");
            assert_eq!(d.text("docs/Sub/x.txt").unwrap(), "2");
        }
    }
}

#[test]
fn removing_a_copy_needs_another_one() {
    let (mut a, mut b) = pair();
    a.write("n.txt", "one");
    sync(&mut [&mut a, &mut b]);
    let ask = |x: &Dev| match x.sp.remove(&x.disk, "n.txt", None).unwrap() {
        Removed::Ask(a) => a[0].clone(),
        r => panic!("{r:?}"),
    };
    let q = ask(&a);
    assert!(b.sp.confirm(&b.disk, &q).unwrap());
    let stay =
        a.sp.answered(&a.disk, &[(q.hash.clone(), q.seq, true)])
            .unwrap();
    assert_eq!(stay, 0);
    assert!(a.on_disk().is_empty());
    assert_eq!(a.names(), ["(n.txt)"]);
    // the last one stays
    sync(&mut [&mut a, &mut b]);
    let q = ask(&b);
    assert!(!a.sp.confirm(&a.disk, &q).unwrap());
    b.sp.answered(&b.disk, &[(q.hash, q.seq, false)]).unwrap();
    assert_eq!(b.text("n.txt").unwrap(), "one");
    // auto-sync does not bring a removed one back
    assert!(a.on_disk().is_empty());
}

#[test]
fn a_storage_device_keeps_everything() {
    let (mut a, mut s) = (Dev::new("a"), Dev::new("s"));
    net_of(&[&mut a, &mut s], &["s"], 30);
    a.write("n.txt", "one");
    a.write("n.txt", "two!");
    a.write("gone.txt", "gone");
    a.sp.delete(&a.disk, "gone.txt", None).unwrap();
    sync(&mut [&mut a, &mut s]);
    assert_eq!(s.on_disk(), ["n.txt"]);
    assert_eq!(s.kept(), 2);
    assert_eq!(a.sp.progress(&a.disk, "s").unwrap(), (11, 11));
    assert!(matches!(
        s.sp.remove(&s.disk, "n.txt", None),
        Err(FilesError::KeepsAll)
    ));
    // the old versions need not stay here, too
    for q in a.sp.upkeep(&a.disk).unwrap() {
        let yes = s.sp.confirm(&s.disk, &q).unwrap();
        a.sp.answered(&a.disk, &[(q.hash, q.seq, yes)]).unwrap();
    }
    assert_eq!(a.kept(), 0);
    // no longer a storage device: the files stay
    net_of(&[&mut a, &mut s], &[], 30);
    s.sp.upkeep(&s.disk).unwrap();
    s.scan();
    assert_eq!(s.on_disk(), ["n.txt"]);
}

#[test]
fn nothing_is_kept_with_a_period_of_zero() {
    let (mut a, mut b) = pair();
    net_of(&[&mut a, &mut b], &[], 0);
    a.write("n.txt", "one");
    sync(&mut [&mut a, &mut b]);
    a.sp.delete(&a.disk, "n.txt", None).unwrap();
    sync(&mut [&mut a, &mut b]);
    for _ in 0..2 {
        a.sp.upkeep(&a.disk).unwrap();
        b.sp.upkeep(&b.disk).unwrap();
        sync(&mut [&mut a, &mut b]);
    }
    assert_eq!((a.kept(), b.kept()), (0, 0));
    assert!(a.sp.deleted(&a.disk).unwrap().is_empty());
}

#[test]
fn a_crash_at_any_moment_loses_and_doubles_nothing() {
    let (mut a, mut b) = pair();
    a.write("n.txt", "one");
    a.write("m.txt", "m");
    sync(&mut [&mut a, &mut b]);
    let state = b.sp.file();
    let before = fs::read(&state).unwrap();
    // an update and a rename come in and are saved, but not what was done on the disk
    a.write("n.txt", "two!");
    a.sp.rename(&a.disk, "m.txt", None, "d/k.txt").unwrap();
    sync(&mut [&mut a, &mut b]);
    let after = fs::read(&state).unwrap();
    for saved in [before, after] {
        fs::write(&state, saved).unwrap();
        b.restart();
        net_of(&[&mut a, &mut b], &[], 30);
        b.scan();
        sync(&mut [&mut a, &mut b]);
        for d in [&a, &b] {
            assert_eq!(d.names(), ["d", "d/k.txt", "n.txt"], "{}", d.id);
            assert_eq!(d.on_disk(), ["d", "d/k.txt", "n.txt"]);
            assert_eq!(d.text("n.txt").unwrap(), "two!");
        }
    }
}

#[test]
fn quiet_rounds_write_nothing() {
    let a = Dev::new("a");
    a.put("d/n.txt", "one");
    a.scan();
    std::thread::sleep(QUIET);
    a.scan(); // reads a fresh file once more
    let time = || fs::metadata(a.sp.file()).unwrap().modified().unwrap();
    let before = time();
    a.scan();
    a.sp.upkeep(&a.disk).unwrap();
    assert_eq!(time(), before);
}

#[test]
fn a_state_that_cannot_be_read_is_not_started_anew() {
    let mut a = Dev::new("a");
    a.write("n.txt", "one");
    fs::write(a.sp.file(), "{").unwrap();
    a.restart();
    assert!(matches!(a.sp.list(&a.disk), Err(FilesError::Corrupt)));
    assert!(a.sp.scan(&a.disk, true, &|| false).is_err());
    assert_eq!(a.text("n.txt").unwrap(), "one");
    assert_eq!(fs::read_to_string(a.sp.file()).unwrap(), "{");
}

#[test]
fn paths_from_other_devices_do_not_reach_octos_own_files() {
    let (mut a, mut b) = pair();
    a.write("n.txt", "one");
    let r = a.list()[0].shown.clone().unwrap();
    a.sp.with(&a.disk, |w| {
        w.st.engine
            .rename("n.txt", Some(&r), &format!("{KEPT_DIR}/id"), now_ms())
            .unwrap();
        w.save()
    })
    .unwrap();
    let id = fs::read(b.at(KEPT_DIR).join(MARK)).ok();
    sync(&mut [&mut a, &mut b]);
    b.scan();
    let now = fs::read(b.at(KEPT_DIR).join(MARK)).unwrap();
    assert!(id.is_none_or(|i| i == now));
    assert_ne!(now, b"one");
}

#[test]
fn files_in_use_wait_and_are_shown_meanwhile() {
    let a = Dev::new("a");
    a.put("n.txt", "one");
    let s = a.sp.scan(&a.disk, false, &|| false).unwrap();
    assert_eq!(s.again, Some(QUIET));
    let l = a.list();
    assert!(l[0].here && l[0].shown.is_none());
    // an action on it does not wait
    a.sp.scan(&a.disk, true, &|| false).unwrap();
    assert!(a.list()[0].shown.is_some());
    // saved again a moment later: one version a minute
    std::thread::sleep(QUIET);
    a.put("n.txt", "two!");
    let old = SystemTime::now() - Duration::from_secs(10);
    let f = fs::File::options().write(true).open(a.at("n.txt")).unwrap();
    f.set_modified(old).unwrap();
    let s = a.sp.scan(&a.disk, false, &|| false).unwrap();
    assert_eq!(s.again, Some(VERSION_EVERY));
    // unless the user does something with it
    a.sp.rename(&a.disk, "n.txt", None, "m.txt").unwrap();
    assert_eq!(a.text("m.txt").unwrap(), "two!");
    assert_eq!(a.versions("m.txt").len(), 2);
}

#[test]
fn content_that_is_not_what_it_says_is_refused() {
    let a = Dev::new("a");
    a.write("x", "x");
    let h = content_hash(b"right");
    assert!(matches!(
        a.sp.arrived(&a.disk, &h, &mut &b"wrong"[..]),
        Err(FilesError::HashMismatch)
    ));
    assert!(
        a.sp.arrived(&a.disk, "../../x", &mut &b"wrong"[..])
            .is_err()
    );
    assert_eq!(a.kept(), 0);
}

#[test]
fn another_folder_without_the_files_removes_nothing() {
    let (mut a, mut b) = pair();
    a.write("n.txt", "one");
    sync(&mut [&mut a, &mut b]);
    let next = b.tmp.path().join("next");
    fs::create_dir(&next).unwrap();
    let old = b.at("n.txt");
    b.disk = PublicFiles::open_existing(&next).unwrap();
    b.sp.adopt(&b.disk, None).unwrap();
    b.scan();
    sync(&mut [&mut a, &mut b]);
    assert!(old.exists());
    assert_eq!(b.text("n.txt").unwrap(), "one");
    assert_eq!(a.names(), ["n.txt"]);
}

/// Programs, users, crashes and unplugged folders in any order: in the end the devices show
/// the same, on the disk as in the list, and no content is lost.
fn storm(seed: u64) {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut roll = move |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 33) as usize % n
    };
    const PATHS: [&str; 7] = ["a", "b.txt", "d/a", "d/b.txt", "e/f/a", "e/f", "d"];
    let mut devs = [Dev::new("a"), Dev::new("b"), Dev::new("c")];
    let [a, b, c] = &mut devs;
    net_of(&[a, b, c], &[], 30);
    for d in &devs {
        d.sp.set_autosync(&d.disk, true).unwrap();
    }
    let mut made: BTreeSet<String> = BTreeSet::new();
    let mut log = vec![];
    for n in 0..40u64 {
        let i = roll(3);
        let d = &mut devs[i];
        let p = PATHS[roll(PATHS.len())];
        let q = PATHS[roll(PATHS.len())];
        let text = format!("content {n}");
        let what = roll(12);
        log.push(format!("{n}: {i} does {what} {p} {q}"));
        match what {
            0 | 1 => {
                let mut src = text.as_bytes();
                if d.sp.write(&d.disk, p, &mut src, false).is_ok() {
                    made.insert(text);
                }
            }
            2 | 3 => {
                // a program: edits or makes, never over what Octo has not seen
                d.scan();
                let at = d.at(p);
                if let Some(t) = d.text(p) {
                    made.remove(&t); // overwritten by the program, perhaps the only copy
                }
                if !at.is_dir()
                    && fs::create_dir_all(at.parent().unwrap()).is_ok()
                    && fs::write(&at, &text).is_ok()
                {
                    // two changes within one tick of the clock look the same
                    let t = SystemTime::now() - Duration::from_secs(1000 - n);
                    let f = fs::File::options().write(true).open(&at).unwrap();
                    f.set_modified(t).unwrap();
                    made.insert(text);
                }
            }
            4 => {
                if !d.at(q).exists() && d.at(q).parent().unwrap().is_dir() {
                    let _ = fs::rename(d.at(p), d.at(q));
                }
            }
            5 => {
                d.scan();
                let _ = d.sp.rename(&d.disk, p, None, q);
            }
            6 => {
                d.scan();
                let _ = d.sp.delete(&d.disk, p, None);
            }
            7 => {
                if let Some(t) = d.text(p) {
                    fs::remove_file(d.at(p)).unwrap();
                    made.remove(&t); // perhaps the only copy
                }
            }
            8 => {
                // the state is older than the folder
                let old = fs::read(d.sp.file()).unwrap();
                d.scan();
                if roll(2) == 0 {
                    fs::write(d.sp.file(), old).unwrap();
                }
                d.restart();
                let [a, b, c] = &mut devs;
                net_of(&[a, b, c], &[], 30);
            }
            9 => {
                let away = d.tmp.path().join("away");
                fs::rename(d.disk.root(), &away).unwrap();
                fs::create_dir(d.disk.root()).unwrap();
                d.scan();
                fs::remove_dir_all(d.disk.root()).unwrap();
                fs::rename(&away, d.disk.root()).unwrap();
            }
            10 => {
                let [a, b, c] = &mut devs;
                let _ = c;
                sync(&mut [a, b]);
            }
            _ => {
                let [a, b, c] = &mut devs;
                let _ = a;
                sync(&mut [b, c]);
            }
        }
    }
    for _ in 0..3 {
        for d in &devs {
            d.scan();
        }
        let [a, b, c] = &mut devs;
        sync(&mut [a, b, c]);
    }
    let log = log.join("\n");
    let shown = |d: &Dev| -> Vec<(String, Option<Ref>)> {
        d.list().into_iter().map(|l| (l.path, l.shown)).collect()
    };
    let mut held = BTreeSet::new();
    for d in &devs {
        assert_eq!(shown(d), shown(&devs[0]), "seed {seed}: lists\n{log}");
        // while an update is on its way the disk has the version before
        let here = d.list().into_iter().filter(|l| l.local.is_some());
        let here: BTreeSet<String> = here.map(|l| l.path).collect();
        let files = d.on_disk().into_iter().filter(|p| d.at(p).is_file());
        assert_eq!(
            files.collect::<BTreeSet<_>>(),
            here,
            "seed {seed}: disk\n{log}"
        );
        d.sp.read(&d.disk, |st, _| {
            held.extend(st.engine.records().holdings[&d.id].files.clone());
        })
        .unwrap();
        for h in &held {
            if d.sp.has(&d.disk, h).unwrap() {
                let p = d.sp.content(&d.disk, h).expect("held");
                assert_eq!(content_hash(&fs::read(p).unwrap()), *h, "seed {seed}");
            }
        }
    }
    for t in made {
        assert!(
            held.contains(&content_hash(t.as_bytes())),
            "seed {seed}: {t} is lost\n{log}"
        );
    }
}

#[test]
fn a_change_within_the_same_tick_is_found_later() {
    let a = Dev::new("a");
    let t = SystemTime::now();
    for text in ["one", "two"] {
        a.put("n.txt", text);
        let f = fs::File::options().write(true).open(a.at("n.txt")).unwrap();
        f.set_modified(t).unwrap();
        a.scan();
    }
    assert_eq!(
        a.list()[0]
            .shown
            .as_ref()
            .map(|r| a.sp.version(&a.disk, r).unwrap().unwrap().0),
        Some(content_hash(b"two"))
    );
}

#[test]
fn storms() {
    let n = std::env::var("STORMS").ok().and_then(|s| s.parse().ok());
    // seeds that failed once, then new ones
    for seed in [80].into_iter().chain(0..n.unwrap_or(40)) {
        storm(seed);
    }
}

#[test]
#[ignore = "a measurement"]
fn time_with_20000_files() {
    let a = Dev::new("a");
    for i in 0..20_000 {
        a.put(&format!("d{}/f{i}.txt", i % 1000), &i.to_string());
    }
    let time = |what: &str, f: &dyn Fn()| {
        let t = Instant::now();
        f();
        println!("{what}: {:?}", t.elapsed());
    };
    time("first scan", &|| a.scan());
    time("scan again", &|| a.scan());
    time("list", &|| drop(a.list()));
    time("write", &|| a.write("new.txt", "new"));
    time("upkeep", &|| drop(a.sp.upkeep(&a.disk).unwrap()));
}

/// Still being saved when the folder was read, then deleted in Octo before the next look.
#[test]
fn a_file_deleted_before_it_was_read_is_not_listed() {
    let d = Dev::new("a");
    d.put("d/n.txt", "x");
    d.sp.scan(&d.disk, false, &|| false).unwrap();
    let l = d.list();
    let n = l.iter().find(|l| l.path == "d/n.txt").unwrap();
    assert!(n.here && n.shown.is_none(), "{n:?}");
    d.sp.delete(&d.disk, "d/n.txt", None).unwrap();
    assert_eq!(d.names(), ["d"]);
}

#[test]
fn a_folder_a_program_renames_leaves_nothing_behind() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    net_of(&[&mut a, &mut b], &[], 30);
    for d in [&a, &b] {
        d.sp.set_autosync(&d.disk, true).unwrap();
    }
    // seen before the file is in it
    fs::create_dir(a.at("docs")).unwrap();
    a.scan();
    a.put("docs/n.txt", "one");
    a.scan();
    sync(&mut [&mut a, &mut b]);
    b.put("docs/n.txt", "two!");
    b.scan();
    sync(&mut [&mut a, &mut b]);
    fs::rename(b.at("docs"), b.at("papers")).unwrap();
    b.scan();
    sync(&mut [&mut a, &mut b]);
    for d in [&a, &b] {
        assert_eq!(d.on_disk(), ["papers", "papers/n.txt"], "{}", d.id);
        assert_eq!(d.names(), ["papers", "papers/n.txt"], "{}", d.id);
    }
}

/// The user renames a folder while the disk is being looked at.
#[test]
fn a_look_that_started_before_a_rename_does_not_bring_the_folder_back() {
    let a = Dev::new("a");
    a.put("docs/n.txt", "one");
    a.scan();
    a.put("z.txt", "z");
    let once = std::cell::Cell::new(true);
    let during = || {
        if once.replace(false) {
            a.sp.rename(&a.disk, "docs", None, "papers").unwrap();
        }
        false
    };
    a.sp.scan(&a.disk, true, &during).unwrap();
    assert!(!once.get());
    assert_eq!(a.names(), ["papers", "papers/n.txt", "z.txt"]);
    assert_eq!(a.on_disk(), ["papers", "papers/n.txt", "z.txt"]);
}

#[test]
fn a_folder_with_a_file_still_being_saved_is_not_an_empty_one() {
    let a = Dev::new("a");
    a.put("docs/n.txt", "one");
    a.sp.scan(&a.disk, false, &|| false).unwrap();
    fs::rename(a.at("docs"), a.at("papers")).unwrap();
    a.scan();
    assert_eq!(a.names(), ["papers", "papers/n.txt"]);
}

/// Something of another device comes in before Octo looks at the disk again.
#[test]
fn a_folder_a_program_renamed_is_not_made_again() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    net_of(&[&mut a, &mut b], &[], 30);
    fs::create_dir(a.at("empty")).unwrap();
    fs::create_dir(a.at("docs")).unwrap();
    a.scan();
    a.put("docs/n.txt", "one");
    a.scan();
    fs::rename(a.at("docs"), a.at("papers")).unwrap();
    fs::remove_dir(a.at("empty")).unwrap();
    b.write("z.txt", "z");
    sync(&mut [&mut a, &mut b]);
    assert!(!a.at("docs").exists() && !a.at("empty").exists());
    a.scan();
    sync(&mut [&mut a, &mut b]);
    assert_eq!(a.on_disk(), ["papers", "papers/n.txt"]);
    assert_eq!(b.names(), ["empty", "papers", "(papers/n.txt)", "z.txt"]);
}

/// A program removes the only copy of the newest version while another device has the one before.
#[test]
fn a_file_with_only_an_earlier_version_left_is_listed_by_all() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    net_of(&[&mut a, &mut b], &[], 30);
    a.write("n.txt", "one");
    sync(&mut [&mut a, &mut b]);
    b.sp.get(&b.disk, "n.txt", None).unwrap();
    sync(&mut [&mut a, &mut b]);
    a.write("n.txt", "two!");
    // the content before is the one b has
    let kept = a.disk.root().join(KEPT_DIR).join(content_hash(b"one"));
    assert!(kept.exists());
    fs::remove_file(a.at("n.txt")).unwrap();
    a.scan();
    let l = |d: &Dev| {
        d.list()
            .into_iter()
            .map(|l| (l.path, l.here, l.holders))
            .collect::<Vec<_>>()
    };
    sync(&mut [&mut a, &mut b]);
    let want = vec![("n.txt".to_string(), false, vec![])];
    assert_eq!((l(&a), l(&b)), (want.clone(), want));
    let old = b.versions("n.txt");
    b.sp.restore(
        &b.disk,
        &[old[1].shown.clone()],
        Some(("n.txt", &old[0].shown)),
    )
    .unwrap();
    sync(&mut [&mut a, &mut b]);
    assert_eq!(b.text("n.txt").unwrap(), "one");
    assert!(l(&b)[0].1);
}

/// A program put a link into the folder: nothing behind it is Octo's.
#[cfg(unix)]
#[test]
fn actions_do_not_go_through_links() {
    let (mut a, mut b) = pair();
    let out = a.tmp.path().join("work");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(&out, a.at("link")).unwrap();
    a.scan();
    let p = "link/secret.txt";
    assert!(a.sp.delete(&a.disk, p, None).is_err());
    assert!(a.sp.delete_empty(&a.disk, p).is_err());
    assert!(a.sp.rename(&a.disk, p, None, "mine.txt").is_err());
    assert!(a.sp.remove(&a.disk, p, None).is_err());
    // a folder with known files and an empty one, replaced by a link
    a.put("d/n.txt", "one");
    fs::create_dir(a.at("d/e")).unwrap();
    a.scan();
    fs::rename(a.at("d"), a.tmp.path().join("before")).unwrap();
    fs::write(out.join("n.txt"), "theirs").unwrap();
    fs::create_dir(out.join("e")).unwrap();
    std::os::unix::fs::symlink(&out, a.at("d")).unwrap();
    let _ = a.sp.delete(&a.disk, "d/n.txt", None);
    let _ = a.sp.delete(&a.disk, "d", None);
    a.scan();
    sync(&mut [&mut a, &mut b]);
    let text = |n: &str| fs::read_to_string(out.join(n)).unwrap();
    assert_eq!(
        (text("secret.txt"), text("n.txt")),
        ("secret".into(), "theirs".into())
    );
    assert!(out.join("e").is_dir());
    for t in ["secret", "theirs"] {
        assert!(a.sp.content(&a.disk, &content_hash(t.as_bytes())).is_err());
    }
}

#[test]
fn kept_content_has_no_path() {
    let a = Dev::new("a");
    a.write("n.txt", "one");
    a.sp.delete(&a.disk, "n.txt", None).unwrap();
    let h = content_hash(b"one");
    for dir in [KEPT_DIR, ".Octo-Versions"] {
        let p = format!("{dir}/{h}");
        assert!(a.sp.delete(&a.disk, &p, None).is_err());
        assert!(a.sp.rename(&a.disk, &p, None, "mine.txt").is_err());
        assert!(a.sp.remove(&a.disk, &p, None).is_err());
    }
    assert_eq!(fs::read(a.at(KEPT_DIR).join(&h)).unwrap(), b"one");
    // names Windows takes for the same folder
    for dir in [
        "OCTO-V~1",
        "octo-v~2",
        "OC1A2B~1",
        ".octo-versions.",
        ".octo-versions ",
    ] {
        let p = format!("{dir}/x");
        let r = a.sp.write(&a.disk, &p, &mut &b"x"[..], false);
        assert!(r.is_err(), "{dir}");
    }
}

#[test]
fn what_arrives_replaces_wrong_content_under_its_name() {
    let a = Dev::new("a");
    a.write("x", "x");
    let h = content_hash(b"right");
    let at = a.at(KEPT_DIR).join(&h);
    fs::write(&at, "wrong").unwrap();
    a.sp.arrived(&a.disk, &h, &mut &b"right"[..]).unwrap();
    assert_eq!(fs::read(at).unwrap(), b"right");
}

#[test]
fn a_deleted_file_is_kept_when_its_twin_was_just_edited() {
    let a = Dev::new("a");
    a.write("a.txt", "same");
    a.write("b.txt", "same");
    a.put("b.txt", "other text");
    a.sp.delete(&a.disk, "a.txt", None).unwrap();
    a.scan();
    let h = content_hash(b"same");
    let p = a.sp.content(&a.disk, &h).unwrap();
    assert_eq!(fs::read(p).unwrap(), b"same");
}

#[test]
fn a_move_beside_a_file_of_that_name_keeps_them_apart() {
    let mut a = Dev::new("a");
    a.write("report.txt", "ours");
    a.write("d/x.txt", "x");
    let next = a.tmp.path().join("next");
    fs::create_dir(&next).unwrap();
    fs::write(next.join("report.txt"), "theirs, longer").unwrap();
    let old = a.disk.root().to_path_buf();
    let renamed = super::super::root::move_tree(&old, &next, &mut |_, _| {}).unwrap();
    a.disk = PublicFiles::open_existing(&next).unwrap();
    a.sp.adopt(&a.disk, Some(&renamed)).unwrap();
    a.scan();
    a.scan();
    let l = a.list();
    let line = |p: &str| l.iter().find(|x| x.path == p).unwrap();
    let hash = |x: &Line| {
        let r = x.shown.as_ref().unwrap();
        a.sp.version(&a.disk, r).unwrap().unwrap().0
    };
    // ours keeps its name, and the other file is no version of it
    assert_eq!(hash(line("report.txt")), content_hash(b"ours"));
    assert_eq!(a.versions("report.txt").len(), 1);
    assert_eq!(
        l.iter().filter(|x| x.kind == FileKind::File).count(),
        3,
        "{l:?}"
    );
    let all: BTreeSet<_> = a.on_disk().into_iter().filter_map(|p| a.text(&p)).collect();
    assert!(all.contains("ours") && all.contains("theirs, longer"));
}

#[cfg(unix)]
fn mode(p: &Path, m: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_written_holds_up_nothing_else() {
    let (mut a, mut b) = pair();
    a.write("b/one.txt", "1");
    sync(&mut [&mut a, &mut b]);
    mode(&b.at("b"), 0o555);
    if fs::write(b.at("b/probe"), "").is_ok() {
        return; // root writes anywhere
    }
    a.write("b/two.txt", "2");
    a.write("c.txt", "3");
    a.sp.delete(&a.disk, "b/one.txt", None).unwrap();
    sync(&mut [&mut a, &mut b]);
    assert_eq!(b.text("c.txt").unwrap(), "3");
    b.write("mine.txt", "4");
    mode(&b.at("b"), 0o755);
    b.scan();
    b.sp.upkeep(&b.disk).unwrap();
    assert_eq!(b.on_disk(), ["b", "b/two.txt", "c.txt", "mine.txt"]);
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_read_holds_up_nothing_else() {
    let a = Dev::new("a");
    a.put("shut/in/n.txt", "1");
    fs::create_dir(a.at("shut/empty")).unwrap();
    a.scan();
    let before = a.names();
    mode(&a.at("shut"), 0);
    if fs::read_dir(a.at("shut")).is_ok() {
        return; // root reads anything
    }
    a.put("new.txt", "2");
    a.scan();
    let now = a.names();
    mode(&a.at("shut"), 0o755);
    let mut want = before.clone();
    want.push("new.txt".into());
    want.sort();
    let mut now = now;
    now.sort();
    assert_eq!(now, want);
    a.scan();
    assert_eq!(a.text("shut/in/n.txt").unwrap(), "1");
}

#[cfg(unix)]
#[test]
fn a_link_in_the_way_does_not_keep_the_devices_busy() {
    let (mut a, mut b) = pair();
    let out = b.tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    std::os::unix::fs::symlink(&out, b.at("n.txt")).unwrap();
    std::os::unix::fs::symlink(&out, b.at("d")).unwrap();
    a.write("n.txt", "one");
    a.write("d/x.txt", "x");
    sync(&mut [&mut a, &mut b]);
    b.scan();
    let mut told = b.sp.changes();
    told.mark_unchanged();
    let s = b.sp.scan(&b.disk, true, &|| false).unwrap();
    assert_eq!(s.again, None);
    b.sp.upkeep(&b.disk).unwrap();
    assert!(!told.has_changed().unwrap());
    assert_eq!(fs::read_dir(out).unwrap().count(), 0);
}

#[test]
fn a_folder_comes_back_under_its_name_and_alone() {
    // ids are random: the order they come in must not matter
    for _ in 0..8 {
        let a = Dev::new("a");
        a.sp.mkdir(&a.disk, "docs").unwrap();
        a.sp.mkdir(&a.disk, "docs/in").unwrap();
        a.write("docs/in/a.txt", "a");
        a.write("notes.txt", "n");
        let before = a.names();
        a.sp.delete(&a.disk, "docs", None).unwrap();
        a.sp.delete(&a.disk, "notes.txt", None).unwrap();
        let g = deleted_together(a.sp.deleted(&a.disk).unwrap());
        let names: Vec<&str> = g.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(names, ["notes.txt", "docs"]);
        for (_, all) in &g {
            let what: Vec<Ref> = all.iter().map(|o| o.shown.clone()).collect();
            a.sp.restore(&a.disk, &what, None).unwrap();
        }
        assert_eq!(a.names(), before);
    }
}

/// Two contents under one stamp, after a device was restored from a copy.
#[test]
fn a_replaced_version_is_told() {
    let a = Dev::new("a");
    a.write("n.txt", "one");
    let first = a.sp.since(&a.disk, &Since::default()).unwrap();
    let mut other = first.clone();
    other.holdings.clear();
    for v in other
        .records
        .entries
        .values_mut()
        .flat_map(|e| &mut e.versions)
    {
        v.hash = "f".repeat(64);
    }
    a.sp.merge(&a.disk, other, &|| true).unwrap();
    let s = Since {
        run: first.run,
        upto: first.upto,
        ..Default::default()
    };
    let next = a.sp.since(&a.disk, &s).unwrap();
    assert_eq!(next.records.entries.len(), 1);
}

#[test]
fn nothing_of_a_device_that_is_no_member_comes_in() {
    let (a, b) = (Dev::new("a"), Dev::new("b"));
    a.write("n.txt", "one");
    let c = a.sp.since(&a.disk, &Since::default()).unwrap();
    assert!(b.sp.merge(&b.disk, c, &|| false).is_err());
    assert!(b.names().is_empty());
}
