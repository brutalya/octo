use octo_core::files::root::{
    Renamed, RootError, Tally, check, copy_verified, display_path, move_tree, move_tree_copying,
    prepare, tally,
};
use std::fs;
use std::path::{Path, PathBuf};

struct Env {
    _tmp: tempfile::TempDir,
    data: PathBuf,
    public: PathBuf,
    base: PathBuf,
}

/// A data dir with its default Public folder, and an empty folder to pick.
fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let public = data.join("public");
    let base = tmp.path().join("picked");
    fs::create_dir_all(&public).unwrap();
    fs::create_dir_all(&base).unwrap();
    Env {
        data,
        public,
        base,
        _tmp: tmp,
    }
}

fn write(p: &Path, data: &[u8]) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

fn err(r: Result<impl std::fmt::Debug, RootError>) -> String {
    r.unwrap_err().to_string()
}

#[test]
fn check_uses_an_octo_folder_inside_the_picked_one_and_counts_both_sides() {
    let e = env();
    write(&e.public.join("a.txt"), b"12345");
    write(&e.public.join("d/b.txt"), b"123");
    write(&e.public.join(".octo-part-x"), b"partial upload");
    write(&e.base.join("octo/public/c.txt"), b"1");
    let c = check(&e.base, &e.data, &e.public, None).unwrap();
    assert_eq!(c.root, e.base.join("octo"));
    assert_eq!(c.public_dir, e.base.join("octo").join("public"));
    assert_eq!(c.current, Tally { files: 2, bytes: 8 });
    assert_eq!(c.target, Tally { files: 1, bytes: 1 });
}

#[test]
fn check_of_an_empty_pick_has_an_empty_target_and_creates_nothing() {
    let e = env();
    let c = check(&e.base, &e.data, &e.public, None).unwrap();
    assert_eq!(c.target, Tally::default());
    assert!(!e.base.join("octo").exists());
}

#[test]
fn check_refuses_relative_missing_and_file_paths() {
    let e = env();
    assert!(err(check(Path::new("rel/dir"), &e.data, &e.public, None)).contains("absolute"));
    assert!(err(check(&e.base.join("nope"), &e.data, &e.public, None)).contains("does not exist"));
    write(&e.base.join("f"), b"x");
    assert!(err(check(&e.base.join("f"), &e.data, &e.public, None)).contains("not a folder"));
}

#[test]
fn check_refuses_the_file_system_root_and_system_folders() {
    let e = env();
    // `/`, or the drive root (`C:\`) on Windows
    let root = e.base.ancestors().last().unwrap();
    assert!(err(check(root, &e.data, &e.public, None)).contains("system folder"));
    #[cfg(unix)]
    let system = [PathBuf::from("/etc"), PathBuf::from("/usr/share")];
    #[cfg(windows)]
    let system = [
        PathBuf::from(std::env::var("SystemRoot").unwrap()),
        PathBuf::from(std::env::var("ProgramFiles").unwrap()),
        PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32"),
    ];
    for p in system {
        assert!(
            err(check(&p, &e.data, &e.public, None)).contains("system folder"),
            "{}",
            p.display()
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_drive_roots_and_system_folders_are_system() {
    use octo_core::files::root::is_system;
    for p in [
        r"C:\",
        r"D:\",
        r"C:\Windows",
        r"c:\windows\system32",
        r"C:\Program Files",
        r"C:\Program Files (x86)\App",
        r"C:\ProgramData",
        r"\\?\C:\",
        r"\\?\C:\Windows",
    ] {
        assert!(is_system(Path::new(p)), "{p}");
    }
    assert!(!is_system(Path::new(r"C:\Users\u\Sync")));
    assert!(!is_system(Path::new(r"D:\Windows stuff")));
}

#[cfg(unix)]
#[test]
fn check_refuses_symlinks() {
    let e = env();
    let real = e.base.join("real");
    fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, e.base.join("link")).unwrap();
    assert!(err(check(&e.base.join("link"), &e.data, &e.public, None)).contains("link"));
    // a link where Octo's own folder would be
    std::os::unix::fs::symlink(&real, real.join("octo")).unwrap();
    assert!(err(check(&real, &e.data, &e.public, None)).contains("link"));
}

#[test]
fn check_refuses_octo_data_and_folders_around_it() {
    let e = env();
    assert!(err(check(&e.data, &e.data, &e.public, None)).contains("Octo's data"));
    fs::create_dir_all(e.data.join("private")).unwrap();
    assert!(err(check(&e.data.join("private"), &e.data, &e.public, None)).contains("Octo's data"));
    // `<parent>/octo` would be the data dir itself (as on Linux: ~/.local/share/octo)
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("octo");
    fs::create_dir_all(data.join("public")).unwrap();
    assert!(err(check(tmp.path(), &data, &data.join("public"), None)).contains("Octo's data"));
}

#[test]
fn check_refuses_the_current_public_folder_and_folders_inside_it() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let x = tmp.path().join("x");
    let current = x.join("octo").join("public");
    fs::create_dir_all(&current).unwrap();
    assert!(err(check(&x, &data, &current, None)).contains("already"));
    fs::create_dir_all(current.join("sub")).unwrap();
    assert!(err(check(&current.join("sub"), &data, &current, None)).contains("inside"));
}

#[test]
fn check_refuses_a_folder_whose_octo_folder_would_hold_the_current_public_one() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let x = tmp.path().join("x");
    // the current Public folder lives in `x/octo/public/old`, the new one would contain it
    let current = x.join("octo").join("public").join("old");
    fs::create_dir_all(&current).unwrap();
    assert!(err(check(&x, &data, &current, None)).contains("inside"));
}

#[cfg(unix)]
#[test]
fn check_refuses_a_folder_it_cannot_write() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    let ro = e.base.join("ro");
    fs::create_dir_all(&ro).unwrap();
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    // root can write anyway; then the refusal cannot be observed
    let writable = fs::write(ro.join("probe"), b"").is_ok();
    let r = check(&ro, &e.data, &e.public, None);
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
    if !writable {
        assert!(err(r).contains("cannot write"));
    }
}

#[test]
fn display_path_shortens_the_home_folder() {
    let home = Path::new("/home/someone");
    assert_eq!(
        display_path(Path::new("/home/someone/Documents"), Some(home)),
        format!("~{}Documents", std::path::MAIN_SEPARATOR)
    );
    assert_eq!(display_path(Path::new("/home/someone"), Some(home)), "~");
    assert_eq!(
        display_path(Path::new("/srv/files"), Some(home)),
        "/srv/files"
    );
    assert_eq!(
        display_path(Path::new("/home/someoneelse"), Some(home)),
        "/home/someoneelse"
    );
}

#[test]
fn prepare_creates_the_public_folder_and_is_idempotent() {
    let e = env();
    let c = check(&e.base, &e.data, &e.public, None).unwrap();
    prepare(&c.root).unwrap();
    assert!(e.base.join("octo/public").is_dir());
    prepare(&c.root).unwrap();
}

#[test]
fn tally_skips_partial_uploads_and_counts_nothing_for_a_missing_folder() {
    let e = env();
    write(&e.public.join("a"), b"abc");
    write(&e.public.join("d/.octo-part-1"), b"zzzz");
    assert_eq!(tally(&e.public).unwrap(), Tally { files: 1, bytes: 3 });
    assert_eq!(tally(&e.base.join("missing")).unwrap(), Tally::default());
}

type Mover = fn(&Path, &Path, &mut dyn FnMut(u64, u64)) -> Result<Renamed, RootError>;

fn moved_layout(mover: Mover) {
    let e = env();
    let to = e.base.join("octo/public");
    write(&e.public.join("a.txt"), b"alpha");
    write(&e.public.join("docs/b.md"), b"beta");
    write(&e.public.join("docs/deep/c"), b"gamma");
    write(&e.public.join("noext"), b"one");
    write(&e.public.join(".octo-part-up"), b"half");
    fs::create_dir_all(e.public.join("empty")).unwrap();
    // clashes: same names already in the new folder
    write(&to.join("a.txt"), b"other");
    write(&to.join("docs/b.md"), b"other b");
    write(&to.join("noext"), b"other n");
    let mut seen = vec![];
    mover(&e.public, &to, &mut |done, total| seen.push((done, total))).unwrap();
    let read = |p: &str| fs::read(to.join(p)).unwrap();
    assert_eq!(read("a.txt"), b"other");
    assert_eq!(read("a (2).txt"), b"alpha");
    assert_eq!(read("docs/b.md"), b"other b");
    assert_eq!(read("docs/b (2).md"), b"beta");
    assert_eq!(read("docs/deep/c"), b"gamma");
    assert_eq!(read("noext"), b"other n");
    assert_eq!(read("noext (2)"), b"one");
    assert!(to.join("empty").is_dir());
    assert!(!to.join(".octo-part-up").exists());
    // the source keeps only what is not moved (partial uploads); emptied folders are gone
    assert!(!e.public.join("a.txt").exists());
    assert!(!e.public.join("docs").exists());
    assert!(e.public.join(".octo-part-up").exists());
    assert_eq!(seen.last(), Some(&(4, 4)));
    assert_eq!(seen.first(), Some(&(0, 4)));
}

#[test]
fn move_renames_files_and_keeps_clashes_as_numbered_copies() {
    moved_layout(move_tree);
}

#[test]
fn move_across_file_systems_copies_verifies_and_removes_the_source() {
    moved_layout(move_tree_copying);
}

#[test]
fn a_third_clash_gets_the_next_free_number() {
    let e = env();
    let to = e.base.join("octo/public");
    write(&e.public.join("r.txt"), b"new");
    write(&to.join("r.txt"), b"1");
    write(&to.join("r (2).txt"), b"2");
    move_tree(&e.public, &to, &mut |_, _| {}).unwrap();
    assert_eq!(fs::read(to.join("r (3).txt")).unwrap(), b"new");
}

#[test]
fn a_folder_clashing_with_a_file_is_kept_under_a_new_name() {
    let e = env();
    let to = e.base.join("octo/public");
    write(&e.public.join("x/inner"), b"in");
    write(&to.join("x"), b"a file");
    move_tree(&e.public, &to, &mut |_, _| {}).unwrap();
    assert_eq!(fs::read(to.join("x")).unwrap(), b"a file");
    assert_eq!(fs::read(to.join("x (2)/inner")).unwrap(), b"in");
}

#[test]
fn a_move_reports_folders_kept_under_a_new_name() {
    let e = env();
    let to = e.base.join("octo/public");
    write(&e.public.join("a/b/f"), b"f");
    write(&e.public.join("c/g"), b"g");
    write(&e.public.join("x/y/h"), b"h");
    // `a` merges into an existing folder, whose file `b` pushes the folder `b` aside;
    // `x` clashes with a file and `x (2)` is taken
    write(&to.join("a/b"), b"file b");
    write(&to.join("x"), b"file x");
    fs::create_dir_all(to.join("x (2)")).unwrap();
    let r = move_tree(&e.public, &to, &mut |_, _| {}).unwrap();
    assert_eq!(fs::read(to.join("a/b (2)/f")).unwrap(), b"f");
    assert_eq!(fs::read(to.join("x (3)/y/h")).unwrap(), b"h");
    let p = |s: &str| PathBuf::from(s);
    assert_eq!(
        r,
        Renamed(vec![(p("a/b"), p("a/b (2)")), (p("x"), p("x (3)"))])
    );
    assert_eq!(r.place(Path::new("a")), p("a"));
    assert_eq!(r.place(Path::new("a/b")), p("a/b (2)"));
    assert_eq!(r.place(Path::new("a/b/deep")), p("a/b (2)/deep"));
    assert_eq!(r.place(Path::new("x/y")), p("x (3)/y"));
    assert_eq!(r.place(Path::new("xy")), p("xy"));
    assert_eq!(r.place(Path::new("c")), p("c"));
    assert_eq!(r.place(Path::new("")), p(""));
}

#[cfg(unix)]
#[test]
fn move_never_follows_symlinks() {
    let e = env();
    let outside = e.base.join("outside");
    write(&outside.join("secret"), b"s");
    std::os::unix::fs::symlink(&outside, e.public.join("dirlink")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret"), e.public.join("filelink")).unwrap();
    let to = e.base.join("octo/public");
    move_tree(&e.public, &to, &mut |_, _| {}).unwrap();
    assert!(fs::symlink_metadata(to.join("dirlink")).is_err());
    assert!(fs::symlink_metadata(to.join("filelink")).is_err());
    assert_eq!(fs::read(outside.join("secret")).unwrap(), b"s");
}

#[test]
fn copy_verified_keeps_content_and_modified_time() {
    let e = env();
    let src = e.public.join("f.bin");
    let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    write(&src, &data);
    let when = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    fs::File::options()
        .write(true)
        .open(&src)
        .unwrap()
        .set_modified(when)
        .unwrap();
    let dst = e.base.join("f.bin");
    copy_verified(&src, &dst).unwrap();
    assert_eq!(fs::read(&dst).unwrap(), data);
    assert_eq!(fs::metadata(&dst).unwrap().modified().unwrap(), when);
    // no temp file is left next to it
    let names: Vec<_> = fs::read_dir(&e.base)
        .unwrap()
        .map(|d| d.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("f.bin")]);
}

#[test]
fn a_move_clears_temp_files_an_interrupted_move_left_in_the_target() {
    let e = env();
    let to = e.base.join("octo/public");
    write(&e.public.join("a"), b"a");
    write(&to.join(".octo-part-move-old"), b"half");
    write(&to.join("d/.octo-part-move-old2"), b"half");
    write(&to.join("d/keep"), b"k");
    move_tree_copying(&e.public, &to, &mut |_, _| {}).unwrap();
    assert!(!to.join(".octo-part-move-old").exists());
    assert!(!to.join("d/.octo-part-move-old2").exists());
    assert_eq!(fs::read(to.join("d/keep")).unwrap(), b"k");
    assert_eq!(fs::read(to.join("a")).unwrap(), b"a");
}

#[cfg(unix)]
#[test]
fn a_copying_move_keeps_file_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    let to = e.base.join("octo/public");
    write(&e.public.join("run.sh"), b"#!/bin/sh\n");
    write(&e.public.join("d/notes"), b"n");
    fs::set_permissions(e.public.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(e.public.join("d/notes"), fs::Permissions::from_mode(0o640)).unwrap();
    move_tree_copying(&e.public, &to, &mut |_, _| {}).unwrap();
    let mode = |p: &str| fs::metadata(to.join(p)).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode("run.sh"), 0o755);
    assert_eq!(mode("d/notes"), 0o640);
}

#[test]
fn system_trees_cover_macos_var_and_the_root_home() {
    use octo_core::files::root::is_system;
    for p in [
        "/private/var/log/x",
        "/private/var/lib",
        "/private/var/db/y",
        "/private/var/cache",
        "/root",
        "/root/work",
    ] {
        assert!(is_system(Path::new(p)), "{p}");
    }
    assert!(!is_system(Path::new("/private/var/folders-of-mine")));
    assert!(!is_system(Path::new("/rooted")));
}
