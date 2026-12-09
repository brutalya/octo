use octo_core::files::FilesError;
use octo_core::files::public::PublicFiles;

#[test]
fn files_are_plain_on_disk() {
    let d = tempfile::tempdir().unwrap();
    let s = PublicFiles::open(d.path()).unwrap();
    s.write("notes/a.txt", b"plain").unwrap();
    assert_eq!(
        std::fs::read(d.path().join("notes/a.txt")).unwrap(),
        b"plain"
    );
}

#[cfg(unix)]
#[test]
fn symlinks_cannot_escape_the_root() {
    let d = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), b"s3cret").unwrap();
    let root = d.path().join("pub");
    let s = PublicFiles::open(&root).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.txt"), root.join("flink")).unwrap();
    assert!(matches!(
        s.read("link/secret.txt"),
        Err(FilesError::Path(_))
    ));
    assert!(matches!(s.read("flink"), Err(FilesError::Path(_))));
    assert!(matches!(
        s.write("link/new.txt", b"x"),
        Err(FilesError::Path(_))
    ));
    assert!(!outside.path().join("new.txt").exists());
    assert!(matches!(s.delete("flink"), Err(FilesError::Path(_))));
    assert!(s.list().unwrap().is_empty(), "symlinks are not listed");
}

#[cfg(unix)]
#[test]
fn non_utf8_names_are_skipped_in_listing() {
    use std::os::unix::ffi::OsStrExt;
    let d = tempfile::tempdir().unwrap();
    let s = PublicFiles::open(d.path()).unwrap();
    s.write("ok.txt", b"x").unwrap();
    let bad = std::ffi::OsStr::from_bytes(b"bad-\xff-name");
    if std::fs::write(d.path().join(bad), b"y").is_err() {
        return; // the filesystem rejects non-UTF-8 names (e.g. APFS), nothing to skip
    }
    let names: Vec<String> = s.list().unwrap().into_iter().map(|e| e.path).collect();
    assert_eq!(names, vec!["ok.txt"]);
}

#[test]
fn size_comes_from_metadata() {
    let d = tempfile::tempdir().unwrap();
    let s = PublicFiles::open(d.path()).unwrap();
    s.write("a.txt", b"12345").unwrap();
    s.mkdir("dir").unwrap();
    assert_eq!(s.size("a.txt").unwrap(), 5);
    assert!(s.size("dir").is_err());
    assert!(s.size("missing").is_err());
}

#[test]
fn temp_files_of_a_move_are_never_listed() {
    let d = tempfile::tempdir().unwrap();
    let s = PublicFiles::open(d.path()).unwrap();
    s.write("a.txt", b"a").unwrap();
    std::fs::write(d.path().join(".octo-part-move-1"), b"half").unwrap();
    std::fs::create_dir_all(d.path().join("d")).unwrap();
    std::fs::write(d.path().join("d/.octo-part-move-2"), b"half").unwrap();
    let paths: Vec<_> = s.list().unwrap().into_iter().map(|e| e.path).collect();
    assert_eq!(paths, vec!["a.txt", "d"]);
}

/// A chosen files folder on a drive that is unplugged: nothing is created in its place.
#[test]
fn a_chosen_folder_that_is_gone_fails_and_is_never_recreated() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("drive").join("public");
    assert!(matches!(
        PublicFiles::open_existing(&root),
        Err(FilesError::Unavailable)
    ));
    assert!(!root.exists());
    std::fs::create_dir_all(&root).unwrap();
    let s = PublicFiles::open_existing(&root).unwrap();
    s.write("a/b.txt", b"x").unwrap();
    s.write("c.txt", b"c").unwrap();
    std::fs::remove_dir_all(d.path().join("drive")).unwrap();
    let gone = |r: Result<(), FilesError>| matches!(r, Err(FilesError::Unavailable));
    assert!(matches!(s.list(), Err(FilesError::Unavailable)));
    assert!(gone(s.write("a/b.txt", b"y").map(|_| ())));
    assert!(gone(s.write("top.txt", b"y").map(|_| ())));
    assert!(gone(s.write_from("top.txt", &mut &b"y"[..]).map(|_| ())));
    assert!(gone(
        s.write_new_from("new.txt", &mut &b"y"[..]).map(|_| ())
    ));
    assert!(gone(s.mkdir("new")));
    assert!(gone(s.rename("c.txt", "d/e.txt")));
    assert!(gone(s.delete("c.txt")));
    assert!(matches!(s.read("c.txt"), Err(FilesError::Unavailable)));
    assert!(matches!(s.size("c.txt"), Err(FilesError::Unavailable)));
    assert!(!d.path().join("drive").exists());
    // back again: works as before
    std::fs::create_dir_all(&root).unwrap();
    s.write("a/b.txt", b"z").unwrap();
    assert_eq!(s.list().unwrap().len(), 2);
}

/// The default folder (`<data>/public`) may be created again.
#[test]
fn a_folder_that_is_gone_lists_as_empty() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("public");
    let s = PublicFiles::open(&root).unwrap();
    s.write("a/b.txt", b"x").unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(s.list().unwrap(), vec![]);
}

/// A move empties and removes folders while the UI lists them: a listing never fails.
#[test]
fn listing_while_folders_vanish_never_fails() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let d = tempfile::tempdir().unwrap();
    let s = Arc::new(PublicFiles::open(d.path()).unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let churn = {
        let (root, stop) = (d.path().to_path_buf(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                for i in 0..20 {
                    let dir = root.join(format!("d{i}/e/f"));
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(dir.join("x"), b"x").unwrap();
                }
                for i in 0..20 {
                    std::fs::remove_dir_all(root.join(format!("d{i}"))).unwrap();
                }
            }
        })
    };
    let mut failures = vec![];
    for _ in 0..2000 {
        if let Err(e) = s.list() {
            failures.push(e.to_string());
        }
    }
    stop.store(true, Ordering::SeqCst);
    churn.join().unwrap();
    assert!(
        failures.is_empty(),
        "{} failed, e.g. {}",
        failures.len(),
        failures[0]
    );
}

/// Free space is asked of a chosen folder that is gone without making it again.
#[test]
fn free_space_of_a_gone_chosen_folder_is_unavailable() {
    use octo_core::files::Files;
    use octo_core::storage::Space;
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("drive").join("public");
    std::fs::create_dir_all(&root).unwrap();
    let files = Files::open_with_public(
        &d.path().join("data"),
        PublicFiles::open_existing(&root).unwrap(),
        "test-node",
    );
    assert!(files.free_space(Space::Public).is_ok());
    std::fs::remove_dir_all(d.path().join("drive")).unwrap();
    assert!(matches!(
        files.free_space(Space::Public),
        Err(FilesError::Unavailable)
    ));
    assert!(matches!(
        files.ensure_space(Space::Public, 1),
        Err(FilesError::Unavailable)
    ));
    assert!(!d.path().join("drive").exists());
}

/// Writes of both kinds and moves share one temp prefix, so every listing hides them all.
#[test]
fn write_temps_and_move_temps_share_one_hidden_prefix() {
    assert!(
        format!("{}move-1", octo_core::files::root::PART_PREFIX)
            .starts_with(octo_core::files::public::PART_PREFIX)
    );
    let d = tempfile::tempdir().unwrap();
    let s = PublicFiles::open(d.path()).unwrap();
    s.write("a.txt", b"a").unwrap();
    std::fs::write(d.path().join(".octo-part-0123abcd"), b"half").unwrap();
    std::fs::write(d.path().join(".octo-part-move-1"), b"half").unwrap();
    let paths: Vec<_> = s.list().unwrap().into_iter().map(|e| e.path).collect();
    assert_eq!(paths, vec!["a.txt"]);
}
