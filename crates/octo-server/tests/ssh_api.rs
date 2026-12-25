//! The SSH routes on this device, against a real SSH server.
#[path = "../../octo-ssh/tests/common/mod.rs"]
mod ssh;
mod web;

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
    for list in ["/api/ssh/suggestions", "/api/ssh/keys"] {
        let (st, v) = call(&app, "GET", list, None).await;
        assert!(st == StatusCode::OK && v.is_array(), "{list}: {v}");
    }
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

/// Adds the server to `app`, its key trusted.
async fn added(app: &Router, s: &ssh::TestServer, password: Option<&str>) -> String {
    let new = json!({
        "user": ssh::USER, "host": "127.0.0.1", "port": s.addr.port(), "host_key": s.fingerprint,
        "auth": {"kind": "password", "password": password},
    });
    let (st, h) = call(app, "POST", "/api/ssh/hosts", Some(new)).await;
    assert_eq!(st, StatusCode::CREATED, "{h}");
    h["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn a_terminal_is_opened_with_a_password_listed_renamed_and_closed() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path());
    let s = ssh::serve(ssh::new_key(), None, linux()).await;
    let host = added(&app, &s, None).await;
    let open = format!("/api/ssh/hosts/{host}/terminals");
    let size = json!({"cols": 80, "rows": 24, "name": "Terminal 1"});

    println!("[Step 1/4] the password is asked for, as for a check");
    let (st, v) = call(&app, "POST", &open, Some(size.clone())).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(
        v,
        json!({"state": "failed", "check": {"state": "needs_password"}})
    );
    let mut with = size.clone();
    with["secret"] = json!(ssh::PASSWORD);
    let (_, v) = call(&app, "POST", &open, Some(with.clone())).await;
    assert_eq!(
        (&v["state"], &v["name"]),
        (&json!("open"), &json!("Terminal 1")),
        "{v}"
    );
    let one = format!("/api/ssh/terminals/{}", v["id"].as_str().unwrap());

    println!("[Step 2/4] listed and renamed");
    let name = Some(json!({"name": "logs"}));
    assert_eq!(
        call(&app, "PATCH", &one, name).await.0,
        StatusCode::NO_CONTENT
    );
    let (_, l) = call(&app, "GET", "/api/ssh/terminals", None).await;
    assert_eq!(l[0]["name"], "logs");
    assert_eq!(
        (&l[0]["host_id"], &l[0]["ended"]),
        (&json!(host), &Value::Null)
    );

    println!("[Step 3/4] closed: every route says it is gone");
    assert_eq!(
        call(&app, "DELETE", &one, None).await.0,
        StatusCode::NO_CONTENT
    );
    for (m, uri, body) in [
        ("DELETE", one.clone(), None),
        ("GET", format!("{one}/output"), None),
        ("POST", format!("{one}/input"), Some(json!({"data": "x"}))),
        ("POST", format!("{one}/size"), Some(size)),
    ] {
        assert_eq!(
            call(&app, m, &uri, body).await.0,
            StatusCode::NOT_FOUND,
            "{m} {uri}"
        );
    }

    println!("[Step 4/4] renaming the host keeps its terminals; another user or removal ends them");
    let list = "/api/ssh/terminals";
    let url = format!("/api/ssh/hosts/{host}");
    call(&app, "POST", &open, Some(with.clone())).await;
    call(&app, "PATCH", &url, Some(json!({"name": "box"}))).await;
    assert_eq!(
        call(&app, "GET", list, None)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        1
    );
    call(&app, "PATCH", &url, Some(json!({"user": "bob"}))).await;
    assert_eq!(call(&app, "GET", list, None).await.1, json!([]));
    call(&app, "PATCH", &url, Some(json!({"user": ssh::USER}))).await;
    let (_, v) = call(&app, "POST", &open, Some(with)).await;
    assert_eq!(v["state"], "open", "{v}");
    call(&app, "DELETE", &url, None).await;
    assert_eq!(call(&app, "GET", list, None).await.1, json!([]));
}

#[tokio::test]
async fn the_node_stops_with_a_terminal_on_screen_and_leaves_no_connection() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path());
    let s = ssh::serve(ssh::new_key(), None, linux()).await;
    let host = added(&app, &s, Some(ssh::PASSWORD)).await;
    let size = json!({"cols": 80, "rows": 24});
    let (_, v) = call(
        &app,
        "POST",
        &format!("/api/ssh/hosts/{host}/terminals"),
        Some(size),
    )
    .await;
    let uri = format!("/api/ssh/terminals/{}/output", v["id"].as_str().unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    // A runtime of its own, gone after the server as in the real process.
    let node = std::thread::spawn(move || {
        let l = l.into_std().unwrap();
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(async move {
                let l = tokio::net::TcpListener::from_std(l).unwrap();
                octo_server::serve(l, app, async { drop(stopped.await) })
                    .await
                    .unwrap();
            });
    });
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
    c.write_all(format!("GET {uri} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut got = Vec::new();
    while !String::from_utf8_lossy(&got).contains("event: output") {
        assert!(c.read_buf(&mut got).await.unwrap() > 0);
    }
    stop.send(()).unwrap();
    let t = std::time::Instant::now();
    tokio::task::spawn_blocking(move || node.join().unwrap())
        .await
        .unwrap();
    assert!(
        t.elapsed() < std::time::Duration::from_secs(8),
        "the stream held the node"
    );
}

async fn open_port(app: &Router, host: &str, port: u16) -> Value {
    let body = json!({"host_id": host, "port": port});
    let (st, v) = call(app, "POST", "/api/windows/ports", Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

#[tokio::test]
async fn a_web_port_from_the_list_to_the_closed_tab() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path());
    let ss = "octo-ports\nLISTEN 0 5 127.0.0.1:3000 0.0.0.0:* users:((\"node\",pid=7,fd=1))\n";
    let s = ssh::serve(ssh::new_key(), None, ssh::Exec::Canned(vec![("sh -c", ss)])).await;
    let id = added(&app, &s, Some(ssh::PASSWORD)).await;

    println!("[Step 1/5] the ports of the server");
    let list = format!("/api/ssh/hosts/{id}/ports");
    let (_, v) = call(&app, "POST", &list, None).await;
    let node = json!([{"port": 3000, "process": "node"}]);
    assert_eq!(v, json!({"state": "ok", "ports": node}));

    println!("[Step 2/5] open: a page and a WebSocket through this device's own port");
    let port = web::serve("").await;
    let v = open_port(&app, &id, port).await;
    assert_eq!((&v["state"], &v["embeds"]), (&json!("open"), &json!(true)));
    let local = v["local"].as_u64().unwrap() as u16;
    assert_ne!(local, port, "the port was taken here");
    assert!(web::get(local, "/a?b=1").await.ends_with("page /a?b=1"));
    let mut ws = web::upgrade(local).await;
    web::echoes(&mut ws, "over the wire").await;
    assert_eq!(s.auths.load(std::sync::atomic::Ordering::SeqCst), 1);

    println!("[Step 3/5] a second tab has its own; pages that refuse frames are told");
    let framed = web::serve("X-Frame-Options: DENY\r\n").await;
    let v2 = open_port(&app, &id, framed).await;
    assert_eq!(v2["embeds"], json!(false));
    let local2 = v2["local"].as_u64().unwrap() as u16;

    println!("[Step 4/5] closing a tab closes its port and what was open on it");
    let one = format!("/api/windows/ports/{}", v["id"].as_str().unwrap());
    let keep = format!("{one}/keep");
    assert_eq!(
        call(&app, "POST", &keep, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&app, "DELETE", &one, None).await.0,
        StatusCode::NO_CONTENT
    );
    web::ends(ws).await;
    web::closed(local).await;
    assert_eq!(
        call(&app, "POST", &keep, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert!(web::get(local2, "/").await.ends_with("page /"));

    let two = format!("/api/windows/ports/{}", v2["id"].as_str().unwrap());
    let check = format!("{two}/check");
    let (_, v) = call(&app, "POST", &check, Some(json!({}))).await;
    assert_eq!(v, v2);
    // Opened again, as after a reload of Octo: the same one, so the page keeps its address.
    assert_eq!(open_port(&app, &id, framed).await, v2);

    println!("[Step 5/5] so does the end of the node");
    drop(app);
    web::closed(local2).await;
}

#[tokio::test]
async fn a_web_port_that_does_not_open_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path());
    let s = ssh::serve(ssh::new_key(), None, ssh::Exec::Canned(vec![])).await;
    let id = added(&app, &s, None).await;
    let port = web::serve("").await;

    let v = open_port(&app, &id, port).await;
    let asks = json!({"state": "failed", "check": {"state": "needs_password"}});
    assert_eq!(v, asks);
    let body = json!({"host_id": id, "port": port, "secret": ssh::PASSWORD});
    let (_, v) = call(&app, "POST", "/api/windows/ports", Some(body)).await;
    let local = v["local"].as_u64().unwrap() as u16;
    assert!(web::get(local, "/").await.ends_with("page /"));
    // The connection is there: nothing is asked again.
    assert_eq!(open_port(&app, &id, 1).await, json!({"state": "forbidden"}));
    let free = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nobody = free.local_addr().unwrap().port();
    drop(free);
    assert_eq!(
        open_port(&app, &id, nobody).await,
        json!({"state": "refused"})
    );

    let no_host = json!({"host_id": "nope", "port": 80});
    let (st, _) = call(&app, "POST", "/api/windows/ports", Some(no_host)).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    for bad in [
        json!({"host_id": "a/b", "port": 80}),
        json!({"host_id": id, "port": 0}),
    ] {
        let (st, _) = call(&app, "POST", "/api/windows/ports", Some(bad)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    // Removed: its open port leads nowhere.
    let url = format!("/api/ssh/hosts/{id}");
    assert_eq!(
        call(&app, "DELETE", &url, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(web::get(local, "/").await, "");
}
