//! The SSH routes on this device, against a real SSH server.
#[path = "../../octo-ssh/tests/common/mod.rs"]
mod ssh;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use octo_core::{Config, Hub};
use octo_server::AppConfig;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

fn app(root: &std::path::Path) -> Router {
    let mut cfg = Config::new(Some(root.to_path_buf()));
    cfg.claude_bin = root.join("no-such-claude");
    cfg.agy_bin = root.join("no-such-agy");
    octo_server::app(
        Arc::new(Hub::new(cfg, "selfnode").unwrap()),
        AppConfig::default(),
    )
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(v) => {
            b = b.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let r = app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let s = r.status();
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    (s, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn linux() -> ssh::Exec {
    ssh::Exec::Canned(vec![(
        "sh -c",
        "octo-probe\nos=Linux\narch=aarch64\ninstalled=1\nversion=octo-server 1.2.3\nrunning=1\n",
    )])
}

#[tokio::test]
async fn from_adding_a_server_to_a_changed_host_key() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path());
    let s = ssh::serve(ssh::new_key(), None, linux()).await;

    println!("[Step 1/5] add; the answer carries no password");
    let new = json!({
        "user": ssh::USER, "host": "127.0.0.1", "port": s.addr.port(),
        "auth": {"kind": "password", "password": ssh::PASSWORD},
    });
    let (st, h) = call(&app, "POST", "/api/ssh/hosts", Some(new)).await;
    assert_eq!(st, StatusCode::CREATED, "{h}");
    assert_eq!(h["auth"], json!({"kind": "password", "saved": true}));
    assert!(!h.to_string().contains(ssh::PASSWORD));
    let url = format!("/api/ssh/hosts/{}", h["id"].as_str().unwrap());
    let check = format!("{url}/check");
    let trust = format!("{url}/trust-key");

    println!("[Step 2/5] first connect shows the fingerprint");
    let (st, v) = call(&app, "POST", &check, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        v,
        json!({"state": "unknown_key", "fingerprint": s.fingerprint})
    );

    println!("[Step 3/5] trusted: signed in, node found");
    let body = json!({"fingerprint": s.fingerprint});
    assert_eq!(
        call(&app, "POST", &trust, Some(body)).await.0,
        StatusCode::OK
    );
    let (_, v) = call(&app, "POST", &check, None).await;
    assert_eq!(
        v,
        json!({"state": "ok", "os": "Linux", "arch": "aarch64",
               "octo_installed": true, "octo_running": true, "octo_version": "1.2.3"})
    );
    let wrong = Some(json!({"secret": "nope"}));
    let (_, v) = call(&app, "POST", &check, wrong).await;
    assert_eq!(v, json!({"state": "auth_failed"}));

    println!("[Step 4/5] the server comes back with another key: refused, nothing sent");
    let (addr, old) = (s.addr, s.fingerprint.clone());
    drop(s);
    let s = loop {
        // the port is free once the old listener's task is gone
        if tokio::net::TcpListener::bind(addr).await.is_ok() {
            break ssh::serve_at(addr, ssh::new_key(), None, linux()).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    let (_, v) = call(&app, "POST", &check, None).await;
    assert_eq!(
        v,
        json!({"state": "changed_key", "trusted": old, "fingerprint": s.fingerprint})
    );
    assert_eq!(s.auths.load(std::sync::atomic::Ordering::SeqCst), 0);

    println!("[Step 5/5] accepted only by naming the old key");
    let new = s.fingerprint.clone();
    let (st, _) = call(&app, "POST", &trust, Some(json!({"fingerprint": new}))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let both = json!({"fingerprint": new, "replaces": old});
    assert_eq!(
        call(&app, "POST", &trust, Some(both)).await.0,
        StatusCode::OK
    );
    assert_eq!(call(&app, "POST", &check, None).await.1["state"], "ok");

    assert_eq!(
        call(&app, "DELETE", &url, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(call(&app, "GET", "/api/ssh/hosts", None).await.1, json!([]));
    assert_eq!(
        call(&app, "POST", &check, None).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn bad_input_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path());
    let host = json!({"user": "ann", "host": "-x", "auth": {"kind": "password"}});
    let (st, v) = call(&app, "POST", "/api/ssh/hosts", Some(host)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    let ok = json!({"user": "ann", "host": "srv.example.com", "auth": {"kind": "password"}});
    let (_, h) = call(&app, "POST", "/api/ssh/hosts", Some(ok)).await;
    assert_eq!(h["port"], 22);
    let url = format!("/api/ssh/hosts/{}", h["id"].as_str().unwrap());
    let (st, v) = call(
        &app,
        "PATCH",
        &url,
        Some(json!({"name": "Build", "port": 2200})),
    )
    .await;
    assert_eq!(
        (st, &v["name"], &v["port"]),
        (StatusCode::OK, &json!("Build"), &json!(2200))
    );
    let (st, _) = call(&app, "GET", "/api/ssh/suggestions", None).await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn a_server_is_checked_before_it_is_added_and_nothing_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path());
    let s = ssh::serve(ssh::new_key(), None, linux()).await;
    let check = "/api/ssh/check";
    let mut draft = json!({
        "user": ssh::USER, "host": "127.0.0.1", "port": s.addr.port(),
        "auth": {"kind": "password"},
    });

    println!("[Step 1/4] the key is asked about first, then the password");
    let (st, v) = call(&app, "POST", check, Some(draft.clone())).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(
        v,
        json!({"state": "unknown_key", "fingerprint": s.fingerprint})
    );
    draft["host_key"] = json!(s.fingerprint);
    let (_, v) = call(&app, "POST", check, Some(draft.clone())).await;
    assert_eq!(v, json!({"state": "needs_password"}));

    println!("[Step 2/4] a wrong password, then the right one");
    draft["auth"]["password"] = json!("nope");
    let (_, v) = call(&app, "POST", check, Some(draft.clone())).await;
    assert_eq!(v, json!({"state": "auth_failed"}));
    draft["auth"]["password"] = json!(ssh::PASSWORD);
    let (_, v) = call(&app, "POST", check, Some(draft.clone())).await;
    assert_eq!(v["state"], "ok", "{v}");
    let mut with_secret = draft.clone();
    with_secret["auth"] = json!({"kind": "password"});
    with_secret["secret"] = json!(ssh::PASSWORD);
    let (_, v) = call(&app, "POST", check, Some(with_secret)).await;
    assert_eq!(v["state"], "ok", "{v}");

    println!("[Step 3/4] nothing was kept");
    assert_eq!(call(&app, "GET", "/api/ssh/hosts", None).await.1, json!([]));
    assert!(!dir.path().join("ssh.json").exists());

    println!("[Step 4/4] added as it was checked: no question about the key again");
    let (st, h) = call(&app, "POST", "/api/ssh/hosts", Some(draft.clone())).await;
    assert_eq!(st, StatusCode::CREATED, "{h}");
    let url = format!("/api/ssh/hosts/{}/check", h["id"].as_str().unwrap());
    assert_eq!(call(&app, "POST", &url, None).await.1["state"], "ok");

    draft["host_key"] = json!("SHA256:short");
    let (st, _) = call(&app, "POST", check, Some(draft.clone())).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    draft["host_key"] = Value::Null;
    draft["auth"] = json!({"kind": "key", "path": "relative/key"});
    let (st, _) = call(&app, "POST", check, Some(draft)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}
