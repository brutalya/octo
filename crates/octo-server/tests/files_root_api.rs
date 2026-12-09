use axum::Router;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use octo_core::{Config, Hub};
use octo_server::{AppConfig, NativeFolders};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

fn hub_at(root: &Path) -> Arc<Hub> {
    let mut cfg = Config::new(Some(root.join("data")));
    cfg.claude_bin = root.join("no-such-claude");
    cfg.agy_bin = root.join("no-such-agy");
    cfg.claude_projects_dir = root.join("none");
    cfg.agy_dir = root.join("none");
    Arc::new(Hub::new(cfg, "test-node").unwrap())
}

fn app_with(root: &Path, folders: NativeFolders) -> Router {
    octo_server::app(
        hub_at(root),
        AppConfig {
            folders,
            ..Default::default()
        },
    )
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> Response<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(v) => {
            b = b.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    app.clone().oneshot(b.body(body).unwrap()).await.unwrap()
}

async fn json_of(r: Response<Body>) -> Value {
    serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

async fn ok_json(app: &Router, method: &str, uri: &str, body: Option<Value>) -> Value {
    let r = call(app, method, uri, body).await;
    let status = r.status();
    let v = json_of(r).await;
    assert_eq!(status, StatusCode::OK, "{method} {uri}: {v}");
    v
}

fn picked(root: &Path) -> PathBuf {
    let p = root.join("picked");
    fs::create_dir_all(&p).unwrap();
    p
}

const B: &str = "XBOUNDARYX";

/// Uploads `text` as the Public file `path` (`dir/name` or `name`).
async fn write_public(app: &Router, path: &str, text: &str) {
    let r = upload_public(app, path, text).await;
    assert!(r.status().is_success(), "{}", r.status());
}

async fn upload_public(app: &Router, path: &str, text: &str) -> Response<Body> {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let body = format!(
        "--{B}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n{text}\r\n--{B}--\r\n"
    );
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/files/public?path={dir}"))
        .header("content-type", format!("multipart/form-data; boundary={B}"))
        .body(Body::from(body))
        .unwrap();
    app.clone().oneshot(req).await.unwrap()
}

async fn public_names(app: &Router) -> Vec<String> {
    let v = ok_json(app, "GET", "/api/files/public", None).await;
    let mut names: Vec<String> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

async fn finished(app: &Router) -> Value {
    for _ in 0..500 {
        let v = ok_json(app, "GET", "/api/settings/files", None).await;
        if v["status"]["state"] != "moving" {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("move did not finish");
}

#[tokio::test]
async fn the_files_view_shows_the_public_folder_and_what_the_device_can_do() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with(tmp.path(), NativeFolders::default());
    let public = tmp.path().join("data").join("public");
    let v = ok_json(&app, "GET", "/api/settings/files", None).await;
    assert_eq!(v["public_dir"], public.to_string_lossy().as_ref());
    assert_eq!(v["can_pick"], false);
    assert_eq!(v["can_open"], false);
    assert_eq!(v["status"]["state"], "idle");
    let s = ok_json(&app, "GET", "/api/settings", None).await;
    assert_eq!(s["public_dir"], public.to_string_lossy().as_ref());
    // without a native picker or file manager these are refused
    let r = call(&app, "POST", "/api/settings/files/pick", None).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let r = call(&app, "POST", "/api/settings/files/open", None).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn native_pick_and_open_go_through_the_hooks() {
    let tmp = tempfile::tempdir().unwrap();
    let x = picked(tmp.path());
    let opened: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let seen = opened.clone();
    let pick_to = x.clone();
    let folders = NativeFolders {
        pick: Some(Arc::new(move || Ok(Some(pick_to.clone())))),
        open: Some(Arc::new(move |p: &Path| {
            seen.lock().unwrap().push(p.to_path_buf());
            Ok(())
        })),
    };
    let app = app_with(tmp.path(), folders);
    let v = ok_json(&app, "GET", "/api/settings/files", None).await;
    assert_eq!(
        (v["can_pick"].clone(), v["can_open"].clone()),
        (json!(true), json!(true))
    );
    let v = ok_json(&app, "POST", "/api/settings/files/pick", None).await;
    assert_eq!(v["path"], x.to_string_lossy().as_ref());
    ok_json(&app, "POST", "/api/settings/files/open", None).await;
    assert_eq!(
        *opened.lock().unwrap(),
        vec![tmp.path().join("data").join("public")]
    );
}

#[tokio::test]
async fn a_cancelled_or_failed_pick_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with(
        tmp.path(),
        NativeFolders {
            pick: Some(Arc::new(|| Ok(None))),
            open: None,
        },
    );
    let v = ok_json(&app, "POST", "/api/settings/files/pick", None).await;
    assert_eq!(v["path"], Value::Null);
    let app = app_with(
        tmp.path(),
        NativeFolders {
            pick: Some(Arc::new(|| Err("allow access to all files".into()))),
            open: None,
        },
    );
    let r = call(&app, "POST", "/api/settings/files/pick", None).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_of(r).await["error"], "allow access to all files");
}

#[tokio::test]
async fn check_refuses_bad_folders_with_clear_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with(tmp.path(), NativeFolders::default());
    let data = tmp.path().join("data");
    // `/`, or the drive root on Windows
    let root = tmp.path().ancestors().last().unwrap();
    #[cfg(unix)]
    let system = PathBuf::from("/etc");
    #[cfg(windows)]
    let system = PathBuf::from(std::env::var("SystemRoot").unwrap());
    for (path, msg) in [
        ("relative/dir".to_string(), "absolute"),
        (root.to_string_lossy().into_owned(), "system folder"),
        (system.to_string_lossy().into_owned(), "system folder"),
        (data.to_string_lossy().into_owned(), "Octo's data"),
        (
            tmp.path().join("missing").to_string_lossy().into_owned(),
            "does not exist",
        ),
    ] {
        let r = call(
            &app,
            "POST",
            "/api/settings/files/check",
            Some(json!({ "path": path })),
        )
        .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{path}");
        let e = json_of(r).await;
        assert!(e["error"].as_str().unwrap().contains(msg), "{path}: {e}");
    }
    // nothing was switched or created
    assert!(!tmp.path().join("missing").exists());
    let v = ok_json(&app, "GET", "/api/settings/files", None).await;
    assert_eq!(
        v["public_dir"],
        data.join("public").to_string_lossy().as_ref()
    );
}

#[tokio::test]
async fn check_counts_both_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with(tmp.path(), NativeFolders::default());
    let x = picked(tmp.path());
    write_public(&app, "a.txt", "alpha").await;
    let public = x.join("octo").join("public");
    fs::create_dir_all(&public).unwrap();
    fs::write(public.join("b.txt"), b"bb").unwrap();
    let v = ok_json(
        &app,
        "POST",
        "/api/settings/files/check",
        Some(json!({ "path": x })),
    )
    .await;
    assert_eq!(v["current"], json!({"files": 1, "bytes": 5}));
    assert_eq!(v["target"], json!({"files": 1, "bytes": 2}));
    assert_eq!(v["public_dir"], public.to_string_lossy().as_ref());
    assert!(v["display"].as_str().unwrap().ends_with("picked"));
}

#[tokio::test]
async fn an_unplugged_files_root_is_reported_and_not_recreated() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with(tmp.path(), NativeFolders::default());
    let x = picked(tmp.path());
    ok_json(
        &app,
        "POST",
        "/api/settings/files/root",
        Some(json!({ "path": x, "move": false })),
    )
    .await;
    write_public(&app, "a.txt", "a").await;
    fs::remove_dir_all(x.join("octo")).unwrap();
    for r in [
        call(&app, "GET", "/api/files/public", None).await,
        upload_public(&app, "d/b.txt", "b").await,
    ] {
        assert_eq!(r.status(), StatusCode::CONFLICT);
        assert_eq!(json_of(r).await["error"], "Public folder is not available");
    }
    assert!(!x.join("octo").exists());
}

#[tokio::test]
async fn leave_files_switches_live_and_keeps_the_old_files() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with(tmp.path(), NativeFolders::default());
    let x = picked(tmp.path());
    let old_public = tmp.path().join("data").join("public");
    write_public(&app, "old.txt", "old").await;
    let v = ok_json(
        &app,
        "POST",
        "/api/settings/files/root",
        Some(json!({ "path": x, "move": false })),
    )
    .await;
    assert_eq!(v["state"], "done");
    let new_public = x.join("octo").join("public");
    let v = ok_json(&app, "GET", "/api/settings/files", None).await;
    assert_eq!(v["public_dir"], new_public.to_string_lossy().as_ref());
    assert!(public_names(&app).await.is_empty());
    write_public(&app, "new.txt", "new").await;
    assert!(new_public.join("new.txt").is_file());
    assert_eq!(fs::read(old_public.join("old.txt")).unwrap(), b"old");
    // a new CLI thread starts in the new folder
    let t = ok_json(
        &app,
        "POST",
        "/api/threads",
        Some(json!({ "provider": "claude", "space": "public" })),
    )
    .await;
    assert_eq!(t["cwd"], new_public.to_string_lossy().as_ref());
}

#[tokio::test]
async fn move_files_reports_progress_and_keeps_clashing_names() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with(tmp.path(), NativeFolders::default());
    let x = picked(tmp.path());
    write_public(&app, "a.txt", "alpha").await;
    write_public(&app, "docs/b.txt", "beta").await;
    let new_public = x.join("octo").join("public");
    fs::create_dir_all(&new_public).unwrap();
    fs::write(new_public.join("a.txt"), b"theirs").unwrap();
    let v = ok_json(
        &app,
        "POST",
        "/api/settings/files/root",
        Some(json!({ "path": x, "move": true })),
    )
    .await;
    assert_eq!(v["state"], "moving");
    assert_eq!(v["total"], 2);
    let v = finished(&app).await;
    assert_eq!(v["status"]["state"], "done", "{v}");
    assert_eq!(
        (v["status"]["done"].clone(), v["status"]["total"].clone()),
        (json!(2), json!(2))
    );
    assert_eq!(v["public_dir"], new_public.to_string_lossy().as_ref());
    assert_eq!(
        public_names(&app).await,
        vec!["a (2).txt", "a.txt", "docs", "docs/b.txt"]
    );
    assert_eq!(fs::read(new_public.join("a (2).txt")).unwrap(), b"alpha");
    assert!(!tmp.path().join("data/public/a.txt").exists());
}

#[tokio::test]
async fn the_same_folder_twice_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with(tmp.path(), NativeFolders::default());
    let x = picked(tmp.path());
    let body = json!({ "path": x, "move": false });
    ok_json(&app, "POST", "/api/settings/files/root", Some(body.clone())).await;
    let r = call(&app, "POST", "/api/settings/files/root", Some(body)).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert!(
        json_of(r).await["error"]
            .as_str()
            .unwrap()
            .contains("already the Public folder")
    );
}

#[tokio::test]
async fn public_changes_during_a_move_are_refused_and_nothing_is_lost() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with(tmp.path(), NativeFolders::default());
    let x = picked(tmp.path());
    let old_public = tmp.path().join("data").join("public");
    // enough files that the move is still running when the next requests arrive
    const N: usize = 4000;
    for i in 0..N {
        fs::write(old_public.join(format!("f{i:04}.txt")), b"x").unwrap();
    }
    let v = ok_json(
        &app,
        "POST",
        "/api/settings/files/root",
        Some(json!({ "path": x, "move": true })),
    )
    .await;
    assert_eq!(v["state"], "moving");

    let r = upload_public(&app, "late.txt", "late").await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(json_of(r).await["error"], "Public folder is moving");
    let r = call(&app, "POST", "/api/files/public/dir?path=late-dir", None).await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(json_of(r).await["error"], "Public folder is moving");
    // the refusals came while the move was still running
    let v = ok_json(&app, "GET", "/api/settings/files", None).await;
    assert_eq!(v["status"]["state"], "moving", "{v}");

    let v = finished(&app).await;
    assert_eq!(v["status"]["state"], "done", "{v}");
    let names = public_names(&app).await;
    assert_eq!(names.len(), N);
    assert!(!names.iter().any(|n| n.starts_with("late")));
    assert_eq!(fs::read_dir(&old_public).unwrap().count(), 0);
    // writable again
    write_public(&app, "late.txt", "late").await;
    assert_eq!(public_names(&app).await.len(), N + 1);
}
