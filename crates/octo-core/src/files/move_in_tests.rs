//! `tests/fixtures/old-private` was written by the last version with shared folders: own files,
//! a folder shared from `photos/Trip` and the shared file `work/shared.txt`.
use super::*;
use std::collections::BTreeSet;

const ME: &str = "aaaa";

fn key() -> Key {
    Key::from_bytes([7; 32])
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        let at = to.join(e.file_name());
        match e.path().is_dir() {
            true => copy(&e.path(), &at),
            false => drop(fs::copy(e.path(), at).unwrap()),
        }
    }
}

fn old() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/old-private");
    copy(&from, tmp.path());
    tmp
}

fn start(at: &Path) -> PrivateSpace {
    let sp = PrivateSpace::open(&at.join("space"), key(), ME).unwrap();
    move_in(&sp, at, &key(), ME);
    sp
}

fn all(sp: &PrivateSpace) -> Vec<(String, String)> {
    let l = sp.list().unwrap().into_iter();
    l.map(|l| {
        assert!(l.here, "{}", l.path);
        let mut text = String::new();
        if l.kind == FileKind::File {
            let mut o = sp.open_from(&l.path, |_, _| 0).unwrap();
            o.reader.read_to_string(&mut text).unwrap();
            assert_eq!(o.size, text.len() as u64);
        }
        (l.path, text)
    })
    .collect()
}

fn expected() -> Vec<(String, String)> {
    [
        ("Trip", ""),
        ("Trip/day1.txt", "first day, better"),
        ("Trip/deep", ""),
        ("Trip/deep/day2.txt", "second day"),
        ("Trip/old.txt", "from early days"),
        ("empty", ""),
        ("notes.txt", "my notes"),
        ("photos", ""),
        ("shared.txt", "one shared file"),
        ("work", ""),
        ("work/copy.txt", "the plan"),
        ("work/plan.txt", "the plan"),
    ]
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .to_vec()
}

/// Everything below `at` but the new space.
fn left(at: &Path) -> BTreeSet<String> {
    let l = fs::read_dir(at).unwrap().flatten();
    l.map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "space")
        .collect()
}

#[test]
fn own_files_and_shared_folders_join_the_list() {
    let tmp = old();
    let sp = start(tmp.path());
    assert_eq!(all(&sp), expected());
    assert_eq!(left(tmp.path()), BTreeSet::new());
    // once: a file deleted afterwards does not come back
    sp.delete("notes.txt", None).unwrap();
    drop(sp);
    let sp = start(tmp.path());
    assert!(!all(&sp).iter().any(|(p, _)| p == "notes.txt"));
}

#[test]
fn a_crash_before_the_state_is_written_changes_nothing() {
    let tmp = old();
    let before = left(tmp.path());
    // the contents were brought already, the state was not written
    start(tmp.path());
    let done = old();
    copy(
        &tmp.path().join("space/blobs"),
        &done.path().join("space/blobs"),
    );
    assert_eq!(left(done.path()), before);
    let sp = start(done.path());
    assert_eq!(all(&sp), expected());
    assert_eq!(left(done.path()), BTreeSet::new());
}

#[test]
fn a_crash_while_the_old_data_is_removed_is_finished() {
    let tmp = old();
    start(tmp.path());
    // the state is written, the old data still there
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/old-private");
    copy(&from, tmp.path());
    let sp = start(tmp.path());
    assert_eq!(all(&sp), expected());
    assert_eq!(left(tmp.path()), BTreeSet::new());
}

#[test]
fn what_cannot_be_read_keeps_the_old_data() {
    let tmp = old();
    let unit = fs::read_dir(tmp.path().join("shares")).unwrap().flatten();
    let blob = unit
        .map(|e| e.path().join("blobs").join(content_hash(b"second day")))
        .find(|p| p.is_file())
        .unwrap();
    let mut b = fs::read(&blob).unwrap();
    let last = b.len() - 1;
    b[last] ^= 1;
    fs::write(&blob, b).unwrap();
    for _ in 0..2 {
        let sp = start(tmp.path());
        let mut want = expected();
        want.retain(|(p, _)| p != "Trip/deep/day2.txt");
        assert_eq!(all(&sp), want);
        assert_eq!(left(tmp.path()), ["shares".to_string()].into());
        assert!(blob.is_file());
    }
}

#[test]
fn an_index_that_does_not_open_is_left_alone() {
    let tmp = old();
    let f = tmp.path().join("index.bin");
    fs::write(&f, b"not an index at all, but long enough to have a nonce").unwrap();
    let before = left(tmp.path());
    let sp = start(tmp.path());
    assert_eq!(all(&sp).len(), 6); // the shared ones
    let mut want = before;
    want.remove("shares");
    assert_eq!(left(tmp.path()), want);
}

#[test]
fn a_name_from_another_device_cannot_leave_the_list() {
    let tmp = tempfile::tempdir().unwrap();
    let id = "a".repeat(26);
    let dir = tmp.path().join("shares").join(&id);
    fs::create_dir_all(&dir).unwrap();
    let h = content_hash(b"x");
    let json = format!(
        r#"{{"unit":{{"id":"{id}","kind":"folder","name":"../..","creator":"b","created_ts":1,"name_ver":{{"ts":1,"by":"b"}}}},
        "entries":[{{"file_id":"f","kind":"file","versions":[{{"ver":{{"ts":1,"by":"b"}},"parent":null,"path":"x","size":1,"modified":1,"hash":"{h}"}}]}}],
        "holdings":[{{"node_id":"{ME}","seq":1,"files":{{"f":{{"ts":1,"by":"b"}}}}}}]}}"#
    );
    let aad = format!("octo-share-index-v1|{id}");
    let ct = crate::crypto::encrypt(&key(), json.as_bytes(), aad.as_bytes()).unwrap();
    fs::write(dir.join("index.bin"), ct).unwrap();
    let sp = start(tmp.path());
    assert_eq!(all(&sp), vec![]);
    assert!(dir.join("index.bin").is_file());
}

#[test]
fn what_an_older_octo_adds_afterwards_is_taken_too() {
    let tmp = old();
    let sp = start(tmp.path());
    sp.delete("notes.txt", None).unwrap();
    drop(sp);
    write_old(
        tmp.path(),
        &[
            ("later.txt", "written by the older one"),
            ("notes.txt", "my notes"),
        ],
    );
    let l = all(&start(tmp.path()));
    assert!(l.contains(&("later.txt".into(), "written by the older one".into())));
    assert!(!l.iter().any(|(p, _)| p == "notes.txt"));
    assert_eq!(left(tmp.path()), BTreeSet::new());
}

/// Own files as the first version wrote them: in one piece, without hashes, with the mark of a
/// file deleted by the sync of that time.
fn write_old(at: &Path, files: &[(&str, &str)]) {
    let seal = |b: &[u8], aad: &[u8]| crate::crypto::encrypt(&key(), b, aad).unwrap();
    let mut l = vec![
        r#"{"id":"","path":"gone.txt","kind":"file","size":0,"created_at":1,"modified":1,"deleted":true}"#
            .to_string(),
    ];
    for (i, (path, text)) in files.iter().enumerate() {
        let (id, n) = (format!("{i:032x}"), text.len());
        fs::write(at.join(&id), seal(text.as_bytes(), id.as_bytes())).unwrap();
        l.push(format!(
            r#"{{"id":"{id}","path":"{path}","kind":"file","size":{n},"created_at":1,"modified":1}}"#
        ));
    }
    let index = format!(r#"{{"entries":[{}]}}"#, l.join(","));
    fs::write(at.join("index.bin"), seal(index.as_bytes(), INDEX_AAD)).unwrap();
}

#[test]
fn files_of_the_first_version_are_read() {
    let tmp = tempfile::tempdir().unwrap();
    write_old(tmp.path(), &[("a/old.txt", "old content")]);
    let sp = start(tmp.path());
    let want = [("a", ""), ("a/old.txt", "old content")];
    assert_eq!(all(&sp), want.map(|(a, b)| (a.into(), b.into())));
    assert_eq!(left(tmp.path()), BTreeSet::new());
    drop(sp);
    assert_eq!(all(&start(tmp.path())).len(), 2);
}

/// Another device that took over the same folder told of its files before this one could.
#[test]
fn what_another_device_told_of_is_taken_too() {
    let other = old();
    let theirs = start(other.path());
    theirs
        .write("notes.txt", &mut &b"newer"[..], false)
        .unwrap();
    theirs.delete("work/plan.txt", None).unwrap();
    let tmp = old();
    let sp = PrivateSpace::open(&tmp.path().join("space"), key(), ME).unwrap();
    let mut r = theirs.records().1;
    r.holdings.clear();
    let none = crate::files::engine::Storage::new("cccc");
    sp.merge_storage(&[(r, true)], &none, &|h| h.into(), &|| true)
        .unwrap();
    move_in(&sp, tmp.path(), &key(), ME);
    assert_eq!(left(tmp.path()), BTreeSet::new());
    let l = sp.list().unwrap();
    let here = |p: &str| l.iter().find(|x| x.path == p).map(|x| x.here);
    assert_eq!(here("Trip/day1.txt"), Some(true));
    assert_eq!(here("work/plan.txt"), None);
    for text in ["first day, better", "my notes", "the plan"] {
        assert!(sp.has(&content_hash(text.as_bytes())), "{text}");
    }
}
