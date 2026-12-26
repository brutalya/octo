use octo_core::files::root::{MoveState, MoveStatus};
use octo_core::providers::ProviderKind;
use octo_core::storage::{Approval, Space};
use octo_core::{Config, CoreError, Hub};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn hub_at(root: &Path) -> Arc<Hub> {
    let mut cfg = Config::new(Some(root.join("data")));
    cfg.claude_bin = root.join("no-such-claude");
    cfg.agy_bin = root.join("no-such-agy");
    cfg.claude_projects_dir = root.join("none");
    cfg.agy_dir = root.join("none");
    Arc::new(Hub::new(cfg, "test-node").unwrap())
}

fn picked(root: &Path) -> PathBuf {
    let p = root.join("picked");
    fs::create_dir_all(&p).unwrap();
    p
}

fn cli_thread(hub: &Hub, cwd: Option<&str>) -> octo_core::storage::Thread {
    hub.create_thread_in(
        ProviderKind::Claude,
        Space::Public,
        Approval::Confirm,
        None,
        cwd,
    )
    .unwrap()
}

async fn finished(hub: &Hub) -> MoveStatus {
    for _ in 0..500 {
        let s = hub.files_move_status();
        if s.state != MoveState::Moving {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("move did not finish");
}

#[test]
fn without_the_setting_public_stays_in_the_data_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub_at(tmp.path());
    let public = tmp.path().join("data").join("public");
    assert_eq!(hub.files().public_dir(), public);
    assert_eq!(hub.settings().public_dir, public.to_string_lossy());
}

#[tokio::test]
async fn leave_files_switches_now_and_keeps_old_files_where_they_are() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub_at(tmp.path());
    let x = picked(tmp.path());
    hub.files().write(Space::Public, "old.txt", b"old").unwrap();
    let old_public = hub.files().public_dir();
    let s = hub.set_files_root(&x, false).unwrap();
    assert_eq!(s.state, MoveState::Done);
    let new_public = x.join("octo").join("public");
    assert!(new_public.is_dir());
    assert_eq!(hub.files().public_dir(), new_public);
    assert_eq!(hub.settings().public_dir, new_public.to_string_lossy());
    // list and write see the new folder at once
    assert!(hub.files().list(Space::Public).unwrap().is_empty());
    hub.files().write(Space::Public, "new.txt", b"n").unwrap();
    assert!(new_public.join("new.txt").is_file());
    assert_eq!(fs::read(old_public.join("old.txt")).unwrap(), b"old");
    // new CLI threads start in the new folder
    let t = cli_thread(&hub, None);
    assert_eq!(t.cwd.as_deref(), Some(&*new_public.to_string_lossy()));
}

#[tokio::test]
async fn the_setting_survives_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let x = picked(tmp.path());
    {
        let hub = hub_at(tmp.path());
        hub.set_files_root(&x, false).unwrap();
    }
    let hub = hub_at(tmp.path());
    assert_eq!(hub.files().public_dir(), x.join("octo").join("public"));
}

#[test]
fn a_missing_files_root_falls_back_to_the_default_at_start() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let gone = tmp.path().join("unplugged").join("octo");
    fs::write(
        data.join("settings.json"),
        serde_json::json!({ "files_root": gone }).to_string(),
    )
    .unwrap();
    let hub = hub_at(tmp.path());
    assert_eq!(hub.files().public_dir(), data.join("public"));
    assert!(!gone.exists());
}

#[tokio::test]
async fn move_files_moves_everything_and_rewrites_thread_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub_at(tmp.path());
    let x = picked(tmp.path());
    let files = hub.files().clone();
    files.write(Space::Public, "a.txt", b"alpha").unwrap();
    files
        .write(Space::Public, "proj/src/main.rs", b"fn main(){}")
        .unwrap();
    let old_public = files.public_dir();
    let new_public = x.join("octo").join("public");
    fs::create_dir_all(&new_public).unwrap();
    fs::write(new_public.join("a.txt"), b"already there").unwrap();
    let in_public = cli_thread(&hub, None);
    let in_proj = cli_thread(&hub, Some(&old_public.join("proj").to_string_lossy()));
    let elsewhere_dir = tmp.path().join("elsewhere");
    fs::create_dir_all(&elsewhere_dir).unwrap();
    let elsewhere = cli_thread(&hub, Some(&elsewhere_dir.to_string_lossy()));

    let c = hub.check_files_root(&x).unwrap();
    assert_eq!(c.current.files, 2);
    assert_eq!(c.target.files, 1);
    let s = hub.set_files_root(&x, true).unwrap();
    assert_eq!(s.state, MoveState::Moving);
    let s = finished(&hub).await;
    assert_eq!(s.state, MoveState::Done, "{s:?}");
    assert_eq!((s.done, s.total), (2, 2));

    assert_eq!(hub.files().public_dir(), new_public);
    assert_eq!(fs::read(new_public.join("a (2).txt")).unwrap(), b"alpha");
    assert_eq!(
        fs::read(new_public.join("a.txt")).unwrap(),
        b"already there"
    );
    assert!(new_public.join("proj/src/main.rs").is_file());
    assert!(!old_public.join("a.txt").exists());
    let cwd = |id: &str| {
        hub.list_threads()
            .unwrap()
            .into_iter()
            .find(|t| t.id == id)
            .unwrap()
            .cwd
            .unwrap()
    };
    assert_eq!(cwd(&in_public.id), new_public.to_string_lossy());
    assert_eq!(cwd(&in_proj.id), new_public.join("proj").to_string_lossy());
    assert_eq!(cwd(&elsewhere.id), elsewhere_dir.to_string_lossy());
}

#[tokio::test]
async fn a_thread_in_a_folder_kept_under_a_new_name_follows_it() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub_at(tmp.path());
    let x = picked(tmp.path());
    hub.files()
        .write(Space::Public, "proj/sub/main.rs", b"m")
        .unwrap();
    hub.files().write(Space::Public, "other/o", b"o").unwrap();
    let old_public = hub.files().public_dir();
    let new_public = x.join("octo").join("public");
    fs::create_dir_all(&new_public).unwrap();
    // a file where the folder would go: the folder becomes `proj (2)`
    fs::write(new_public.join("proj"), b"a file").unwrap();
    let in_proj = cli_thread(&hub, Some(&old_public.join("proj").to_string_lossy()));
    let in_sub = cli_thread(&hub, Some(&old_public.join("proj/sub").to_string_lossy()));
    let in_other = cli_thread(&hub, Some(&old_public.join("other").to_string_lossy()));
    hub.set_files_root(&x, true).unwrap();
    assert_eq!(finished(&hub).await.state, MoveState::Done);
    let cwd = |id: &str| {
        hub.list_threads()
            .unwrap()
            .into_iter()
            .find(|t| t.id == id)
            .unwrap()
            .cwd
            .unwrap()
    };
    let proj2 = new_public.join("proj (2)");
    assert!(proj2.join("sub/main.rs").is_file());
    assert_eq!(cwd(&in_proj.id), proj2.to_string_lossy());
    assert_eq!(cwd(&in_sub.id), proj2.join("sub").to_string_lossy());
    assert_eq!(
        cwd(&in_other.id),
        new_public.join("other").to_string_lossy()
    );
}

#[test]
fn claude_project_folders_are_named_after_the_working_folder() {
    use octo_core::import::claude::project_dir_name;
    assert_eq!(
        project_dir_name(Path::new("/home/u/.local/share/octo/public/proj (2)")),
        "-home-u--local-share-octo-public-proj--2-"
    );
    // like Claude Code (JavaScript strings): one dash per UTF-16 unit
    assert_eq!(project_dir_name(Path::new("/a/é/😀")), "-a-----");
}

/// `claude --resume` looks the session up under the working folder: a moved thread's
/// session is there under its new folder too.
#[tokio::test]
async fn a_moved_claude_thread_can_resume_its_session() {
    use octo_core::import::claude::project_dir_name;
    let tmp = tempfile::tempdir().unwrap();
    let projects = tmp.path().join("projects");
    let hub = {
        let mut cfg = Config::new(Some(tmp.path().join("data")));
        cfg.claude_bin = tmp.path().join("no-such-claude");
        cfg.agy_bin = tmp.path().join("no-such-agy");
        cfg.claude_projects_dir = projects.clone();
        cfg.agy_dir = tmp.path().join("none");
        Arc::new(Hub::new(cfg, "test-node").unwrap())
    };
    let x = picked(tmp.path());
    hub.files().write(Space::Public, "proj/f", b"f").unwrap();
    let old_cwd = hub.files().public_dir().join("proj");
    let t = cli_thread(&hub, Some(&old_cwd.to_string_lossy()));
    let quiet = cli_thread(&hub, Some(&old_cwd.to_string_lossy()));
    octo_core::storage::Storage::open(&tmp.path().join("data").join("octo.db"))
        .unwrap()
        .set_external_session(&t.id, "sess-1")
        .unwrap();
    let old_dir = projects.join(project_dir_name(&old_cwd));
    fs::create_dir_all(&old_dir).unwrap();
    fs::write(old_dir.join("sess-1.jsonl"), b"{\"type\":\"user\"}\n").unwrap();

    hub.set_files_root(&x, true).unwrap();
    assert_eq!(finished(&hub).await.state, MoveState::Done);
    let new_cwd = x.join("octo").join("public").join("proj");
    let new_dir = projects.join(project_dir_name(&new_cwd));
    assert_eq!(
        fs::read(new_dir.join("sess-1.jsonl")).unwrap(),
        b"{\"type\":\"user\"}\n"
    );
    // the old copy stays; a thread without a session adds nothing
    assert!(old_dir.join("sess-1.jsonl").is_file());
    assert_eq!(fs::read_dir(&new_dir).unwrap().count(), 1);
    assert!(quiet.external_session_id.is_none());
}

#[tokio::test]
async fn a_failed_move_keeps_the_setting_on_the_old_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub_at(tmp.path());
    let x = picked(tmp.path());
    hub.files().write(Space::Public, "a.txt", b"a").unwrap();
    hub.check_files_root(&x).unwrap();
    // the new Public folder cannot be created: a file is where it would go
    fs::create_dir_all(x.join("octo")).unwrap();
    fs::write(x.join("octo").join("public"), b"in the way").unwrap();
    let r = hub.set_files_root(&x, true);
    assert!(r.is_err());
    assert_eq!(
        hub.files().public_dir(),
        tmp.path().join("data").join("public")
    );
    assert!(hub.settings().public_dir.ends_with("public"));
}

#[tokio::test]
async fn an_unplugged_files_root_fails_instead_of_filling_the_system_disk() {
    use octo_core::files::FilesError;
    let tmp = tempfile::tempdir().unwrap();
    let x = picked(tmp.path());
    let gone = || x.join("octo");
    {
        let hub = hub_at(tmp.path());
        hub.set_files_root(&x, false).unwrap();
        hub.files().write(Space::Public, "a.txt", b"a").unwrap();
        fs::remove_dir_all(gone()).unwrap();
        let e = hub.files().list(Space::Public).unwrap_err();
        assert!(matches!(e, FilesError::Unavailable), "{e:?}");
        let e = hub
            .files()
            .write(Space::Public, "d/b.txt", b"b")
            .unwrap_err();
        assert!(matches!(e, FilesError::Unavailable), "{e:?}");
        assert!(!gone().exists());
    }
    // plugged back in before a restart: used again
    fs::create_dir_all(gone().join("public")).unwrap();
    let hub = hub_at(tmp.path());
    assert_eq!(hub.files().public_dir(), gone().join("public"));
    fs::remove_dir_all(gone()).unwrap();
    assert!(hub.files().write(Space::Public, "c.txt", b"c").is_err());
    assert!(!gone().exists());
}

#[tokio::test]
async fn public_threads_do_not_start_runs_while_the_public_folder_moves() {
    use octo_core::files::FilesError;
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub_at(tmp.path());
    let t = cli_thread(&hub, None);
    octo_core::storage::Storage::open(&tmp.path().join("data").join("octo.db"))
        .unwrap()
        .set_external_session(&t.id, "sess-1")
        .unwrap();
    hub.files().set_public_moving(true);
    let moving = |e: CoreError| {
        assert!(matches!(e, CoreError::Files(FilesError::Moving)), "{e:?}");
        assert_eq!(e.to_string(), "Public folder is moving");
    };
    moving(hub.send_message(&t.id, "hi", &[]).await.unwrap_err());
    moving(hub.context_breakdown(&t.id).await.unwrap_err());
    assert!(!hub.is_running(&t.id));
    hub.files().set_public_moving(false);
    // afterwards the run starts (and fails here only because there is no CLI)
    let e = hub.send_message(&t.id, "hi", &[]).await.err();
    assert!(
        !matches!(e, Some(CoreError::Files(FilesError::Moving))),
        "{e:?}"
    );
}

#[tokio::test]
async fn refusals_reach_the_caller_as_files_root_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub_at(tmp.path());
    let e = hub.check_files_root(Path::new("relative")).unwrap_err();
    assert!(matches!(e, CoreError::FilesRoot(_)), "{e:?}");
    // `/`, or the drive root on Windows
    let root = tmp.path().ancestors().last().unwrap();
    let e = hub.set_files_root(root, true).unwrap_err();
    assert!(e.to_string().contains("system folder"));
}

#[tokio::test]
async fn threads_left_in_the_old_default_folder_still_run_there() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub_at(tmp.path());
    let x = picked(tmp.path());
    let old = hub.files().public_dir();
    hub.set_files_root(&x, false).unwrap();
    // `<data>/public` holds only Public files: a thread may still name it
    cli_thread(&hub, Some(&old.to_string_lossy()));
}

#[test]
fn a_moving_public_folder_refuses_changes_but_still_reads() {
    use octo_core::files::{Files, FilesError};
    let tmp = tempfile::tempdir().unwrap();
    let files = Files::open(tmp.path(), "test-node").unwrap();
    files.write(Space::Public, "a.txt", b"alpha").unwrap();
    files.set_public_moving(true);
    assert!(files.public_moving());
    let moving = |r: Result<(), FilesError>| {
        let e = r.unwrap_err();
        assert!(matches!(e, FilesError::Moving), "{e:?}");
        assert_eq!(e.to_string(), "Public folder is moving");
    };
    moving(files.write(Space::Public, "b.txt", b"beta").map(|_| ()));
    moving(files.mkdir(Space::Public, "dir"));
    moving(files.rename(Space::Public, "a.txt", "c.txt"));
    moving(files.delete(Space::Public, "a.txt"));
    assert_eq!(files.read(Space::Public, "a.txt").unwrap(), b"alpha");
    assert_eq!(files.list(Space::Public).unwrap().len(), 1);
    // the Private space is not part of the move
    files.write(Space::Private, "p.txt", b"secret").unwrap();
    files.set_public_moving(false);
    files.write(Space::Public, "b.txt", b"beta").unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn public_changes_work_again_after_a_move_ends() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub_at(tmp.path());
    let files = hub.files().clone();
    files.write(Space::Public, "a.txt", b"alpha").unwrap();
    hub.set_files_root(&picked(tmp.path()), true).unwrap();
    assert_eq!(finished(&hub).await.state, MoveState::Done);
    assert!(!files.public_moving());
    files.write(Space::Public, "b.txt", b"beta").unwrap();

    // a move that fails half way unfreezes the folder too
    let old = files.public_dir();
    files.write(Space::Public, "locked/x", b"x").unwrap();
    fs::set_permissions(old.join("locked"), fs::Permissions::from_mode(0o500)).unwrap();
    let other = tmp.path().join("other");
    fs::create_dir_all(&other).unwrap();
    hub.set_files_root(&other, true).unwrap();
    let s = finished(&hub).await;
    fs::set_permissions(old.join("locked"), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(s.state, MoveState::Failed, "{s:?}");
    assert!(!files.public_moving());
    files.write(Space::Public, "c.txt", b"gamma").unwrap();
}

#[test]
fn saving_other_settings_reports_the_public_folder_in_use() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub_at(tmp.path());
    let v = hub
        .update_settings(octo_core::settings::SettingsPatch::default())
        .unwrap();
    assert_eq!(v.public_dir, hub.files().public_dir().to_string_lossy());
}

/// Streamed writes (uploads, transfers, sync) follow the freeze like any other change, and
/// one already running when a move starts ends with "Public folder is moving" instead of
/// holding the move up or landing in the folder being moved.
#[test]
fn streamed_public_writes_respect_a_move() {
    use octo_core::files::{Files, FilesError};
    use std::io::Read;
    use std::sync::mpsc;
    let tmp = tempfile::tempdir().unwrap();
    let files = Arc::new(Files::open(tmp.path(), "test-node").unwrap());
    files.set_public_moving(true);
    let moving = |r: Result<octo_core::files::FileEntry, FilesError>| {
        let e = r.unwrap_err();
        assert!(matches!(e, FilesError::Moving), "{e:?}");
    };
    moving(files.write_from(Space::Public, "a.txt", &mut &b"a"[..]));
    moving(files.write_new_from(Space::Public, "a.txt", &mut &b"a"[..]));
    files
        .write_from(Space::Private, "p.txt", &mut &b"p"[..])
        .unwrap();
    files.set_public_moving(false);

    /// Hands out one chunk per message; ends when the sender is dropped.
    struct Slow(mpsc::Receiver<Vec<u8>>);
    impl Read for Slow {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.0.recv() {
                Ok(c) => {
                    buf[..c.len()].copy_from_slice(&c);
                    Ok(c.len())
                }
                Err(_) => Ok(0),
            }
        }
    }
    let (chunks, rx) = mpsc::channel::<Vec<u8>>();
    let f = files.clone();
    let writer = std::thread::spawn(move || f.write_from(Space::Public, "big.bin", &mut Slow(rx)));
    chunks.send(vec![1; 1024]).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    // the move starts while the upload is half way; it must not wait for the upload to end
    let (done_tx, done_rx) = mpsc::channel();
    let f = files.clone();
    std::thread::spawn(move || {
        f.set_public_moving(true);
        let _ = done_tx.send(());
    });
    while !files.public_moving() {
        std::thread::sleep(Duration::from_millis(10));
    }
    // the read the upload is already waiting in ends with the next chunk
    let _ = chunks.send(vec![2; 1024]);
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the move waited for a running upload");
    moving(writer.join().unwrap());
    drop(chunks);
    // nothing of the upload, in Octo's own folder neither
    let kept = files.public_dir().join(".octo-versions");
    let left: Vec<_> = fs::read_dir(files.public_dir())
        .unwrap()
        .chain(fs::read_dir(kept).unwrap())
        .map(|e| e.unwrap().file_name())
        .filter(|n| n != ".octo-versions" && n != "id")
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// The files of the drive are not in the folder that stood in for it: nobody removed them.
#[tokio::test]
async fn a_move_away_from_the_stand_in_removes_nothing_of_the_missing_drive() {
    let tmp = tempfile::tempdir().unwrap();
    let x = picked(tmp.path());
    {
        let hub = hub_at(tmp.path());
        hub.set_files_root(&x, false).unwrap();
        let f = hub.files();
        f.public_do(|s, d| s.set_autosync(d, true)).unwrap();
        f.public_do(|s, d| s.write(d, "n.txt", &mut &b"one"[..], false))
            .unwrap();
    }
    fs::rename(&x, tmp.path().join("away")).unwrap();
    let hub = hub_at(tmp.path());
    assert!(hub.files().public_stands_in());
    let y = tmp.path().join("other");
    fs::create_dir(&y).unwrap();
    hub.set_files_root(&y, true).unwrap();
    assert_eq!(finished(&hub).await.state, MoveState::Done);
    hub.files()
        .public_do(|s, d| s.scan(d, true, &|| false))
        .unwrap();
    // still wanted here, as soon as some device has it
    let f = hub.files().public_do(|s, d| s.fetches(d)).unwrap();
    assert_eq!(f.len(), 1);
}
