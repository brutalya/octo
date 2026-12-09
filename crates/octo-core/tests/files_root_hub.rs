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
async fn refusals_reach_the_caller_as_files_root_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub_at(tmp.path());
    let e = hub.check_files_root(Path::new("relative")).unwrap_err();
    assert!(matches!(e, CoreError::FilesRoot(_)), "{e:?}");
    let e = hub.set_files_root(Path::new("/"), true).unwrap_err();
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
