//! Updates of the program, with an updater made of closures.
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use octo_core::{Config, Hub};
use octo_server::AppConfig;
use octo_server::updates::{Release, Updater, Updates};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;
use tower::ServiceExt;

/// What the fake updater does and did.
struct Fake {
    found: Mutex<Result<Option<Release>, String>>,
    download: Mutex<Result<(), String>>,
    /// The download goes on when it gets a permit.
    go: Semaphore,
    installed: AtomicUsize,
    can_install: bool,
}

impl Fake {
    fn new(can_install: bool) -> Arc<Self> {
        Arc::new(Self {
            found: Mutex::new(Ok(Some(Release {
                version: "9.9.9".into(),
                page: "https://example.com/v9.9.9".into(),
            }))),
            download: Mutex::new(Ok(())),
            go: Semaphore::new(0),
            installed: AtomicUsize::new(0),
            can_install,
        })
    }

    fn updater(self: &Arc<Self>) -> Updater {
        let (c, d, i) = (self.clone(), self.clone(), self.clone());
        Updater {
            check: Arc::new(move || {
                let r = c.found.lock().unwrap().clone();
                Box::pin(async move { r })
            }),
            download: Arc::new(move |progress| {
                let d = d.clone();
                Box::pin(async move {
                    progress(40, Some(100));
                    d.go.acquire().await.unwrap().forget();
                    d.download.lock().unwrap().clone()
                })
            }),
            install: Arc::new(move || {
                i.installed.fetch_add(1, SeqCst);
                Box::pin(async { Err("no permission".to_string()) })
            }),
            restart: Arc::new(|| {}),
            can_install: self.can_install,
        }
    }
}

struct Octo {
    _dir: tempfile::TempDir,
    app: Router,
}

fn octo(fake: Option<&Arc<Fake>>) -> Octo {
    let dir = tempfile::tempdir().unwrap();
    let hub = Arc::new(Hub::new(Config::new(Some(dir.path().join("data"))), "test-node").unwrap());
    let updates = fake.map(|f| Updates::new(hub.clone(), f.updater()));
    let cfg = AppConfig {
        updates,
        ..Default::default()
    };
    Octo {
        app: octo_server::app(hub, cfg),
        _dir: dir,
    }
}

impl Octo {
    async fn call(&self, method: &str, uri: &str) -> (StatusCode, Value) {
        let req = Request::builder().method(method).uri(uri);
        let r = self
            .app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = r.status();
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn until(&self, state: &str) -> Value {
        for _ in 0..200 {
            let (_, v) = self.call("GET", "/api/update").await;
            if v["update"]["state"] == state {
                return v["update"].clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("never came to {state}");
    }
}

#[tokio::test]
async fn without_an_updater_there_is_nothing_to_show() {
    let o = octo(None);
    assert_eq!(
        o.call("GET", "/api/update").await,
        (StatusCode::OK, Value::Null)
    );
    assert_eq!(
        o.call("POST", "/api/update/start").await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_new_version_is_found_downloaded_and_installed() {
    let f = Fake::new(true);
    let o = octo(Some(&f));
    // nothing to start before a check
    assert_eq!(
        o.call("POST", "/api/update/start").await.0,
        StatusCode::CONFLICT
    );
    let (_, v) = o.call("POST", "/api/update/check").await;
    assert_eq!(v["version"], octo_server::version());
    assert_eq!(v["agents"], 0);
    assert_eq!(
        v["update"],
        json!({"state": "available", "next": "9.9.9", "page": "https://example.com/v9.9.9", "can_install": true})
    );
    assert_eq!(o.call("POST", "/api/update/start").await.0, StatusCode::OK);
    let mut d = o.until("downloading").await;
    while d["done"] == 0 {
        tokio::task::yield_now().await;
        d = o.until("downloading").await;
    }
    assert_eq!(
        d,
        json!({"state": "downloading", "next": "9.9.9", "done": 40, "total": 100})
    );
    // one at a time, and a check does not disturb it
    assert_eq!(
        o.call("POST", "/api/update/start").await.0,
        StatusCode::CONFLICT
    );
    let (_, v) = o.call("POST", "/api/update/check").await;
    assert_eq!(v["update"]["state"], "downloading");
    f.go.add_permits(1);
    assert_eq!(
        o.until("failed").await,
        json!({"state": "failed", "next": "9.9.9", "error": "no permission"})
    );
    assert_eq!(f.installed.load(SeqCst), 1);
}

#[tokio::test]
async fn a_damaged_download_is_not_installed_and_can_be_tried_again() {
    let f = Fake::new(true);
    *f.download.lock().unwrap() = Err("the download is damaged".into());
    let o = octo(Some(&f));
    o.call("POST", "/api/update/check").await;
    o.call("POST", "/api/update/start").await;
    f.go.add_permits(1);
    assert_eq!(o.until("failed").await["error"], "the download is damaged");
    assert_eq!(f.installed.load(SeqCst), 0);
    assert_eq!(o.call("POST", "/api/update/start").await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_download_can_be_cancelled() {
    let f = Fake::new(true);
    let o = octo(Some(&f));
    o.call("POST", "/api/update/check").await;
    for _ in 0..2 {
        o.call("POST", "/api/update/start").await;
        o.until("downloading").await;
        assert_eq!(
            o.call("POST", "/api/update/cancel").await.0,
            StatusCode::NO_CONTENT
        );
        o.until("available").await;
    }
    f.go.add_permits(1);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.installed.load(SeqCst), 0);
}

#[tokio::test]
async fn a_failed_check_says_why_and_an_old_copy_only_tells() {
    let f = Fake::new(false);
    let found = f.found.lock().unwrap().clone();
    *f.found.lock().unwrap() = Err("no connection".into());
    let o = octo(Some(&f));
    let (_, v) = o.call("POST", "/api/update/check").await;
    assert_eq!(
        v["update"],
        json!({"state": "failed", "next": null, "error": "no connection"})
    );
    *f.found.lock().unwrap() = found;
    let (_, v) = o.call("POST", "/api/update/check").await;
    assert_eq!(v["update"]["can_install"], false);
    // offline later: what was found is still shown
    *f.found.lock().unwrap() = Err("no connection".into());
    let (_, v) = o.call("POST", "/api/update/check").await;
    assert_eq!(v["update"]["state"], "available");
    assert_eq!(
        o.call("POST", "/api/update/start").await.0,
        StatusCode::CONFLICT
    );
    *f.found.lock().unwrap() = Ok(None);
    let (_, v) = o.call("POST", "/api/update/check").await;
    assert_eq!(v["update"], json!({"state": "current"}));
}
