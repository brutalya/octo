//! Public on the file engine between real devices: real folders, a real relay.
#![cfg(unix)] // uses tests/fixtures/fake_cli.sh
use axum::Router;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use octo_core::{Config, Hub};
use octo_net::relay::{Relay, router};
use octo_server::node::{Node, NodeOpts};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

struct N {
    app: Router,
    hub: Arc<Hub>,
    _node: Arc<Node>,
    dir: tempfile::TempDir,
}

async fn relay() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = router(Relay::new(Default::default()).unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    format!("ws://{addr}/relay")
}

fn fake() -> PathBuf {
    PathBuf::from(format!(
        "{}/../../tests/fixtures/fake_cli.sh",
        env!("CARGO_MANIFEST_DIR")
    ))
}

async fn start(relay_url: &str, name: &str) -> N {
    let opts = NodeOpts {
        connect_timeout: Duration::from_millis(1500),
        ..Default::default()
    };
    start_with(relay_url, name, opts).await
}

async fn start_with(relay_url: &str, name: &str, opts: NodeOpts) -> N {
    let dir = tempfile::tempdir().unwrap();
    start_in(relay_url, name, opts, dir).await
}

async fn start_in(relay_url: &str, name: &str, opts: NodeOpts, dir: tempfile::TempDir) -> N {
    let cfg = Config {
        data_dir: dir.path().to_path_buf(),
        claude_bin: fake(),
        agy_bin: fake(),
        openrouter_base: String::new(),
        ..Config::new(None)
    };
    let node_id = octo_server::node::node_id(dir.path()).unwrap();
    let hub = Arc::new(Hub::new(cfg, &node_id).unwrap());
    let node = Node::start(hub.clone(), dir.path(), opts).unwrap();
    let app = octo_server::app(
        hub.clone(),
        octo_server::AppConfig {
            node: Some(node.clone()),
            ..Default::default()
        },
    );
    let n = N {
        app,
        hub,
        _node: node,
        dir,
    };
    let r = n
        .call(
            "PATCH",
            "/api/settings",
            Some(json!({"relay_url": relay_url, "node_name": name})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    n
}

impl N {
    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> Response<Body> {
        let mut b = Request::builder().method(method).uri(uri);
        let body = match body {
            Some(v) => {
                b = b.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        self.app
            .clone()
            .oneshot(b.body(body).unwrap())
            .await
            .unwrap()
    }

    async fn json(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let r = self.call(method, uri, body).await;
        let s = r.status();
        let b = r.into_body().collect().await.unwrap().to_bytes();
        (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
    }

    async fn id(&self) -> String {
        let (_, v) = self.json("GET", "/api/nodes", None).await;
        v.as_array()
            .unwrap()
            .iter()
            .find(|n| n["is_self"] == true)
            .unwrap()["node_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn pending(&self) {
        for _ in 0..100 {
            if self
                .call("GET", "/api/pairing/pending", None)
                .await
                .status()
                == StatusCode::OK
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no pending pairing");
    }

    async fn transfers(&self) -> Vec<Value> {
        let (s, v) = self.json("GET", "/api/transfers", None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v.as_array().unwrap().clone()
    }

    async fn transfer(&self, id: &str) -> Value {
        self.transfers()
            .await
            .into_iter()
            .find(|t| t["id"] == id)
            .unwrap_or(Value::Null)
    }

    /// Polls a transfer until it is no longer queued or running; returns every view seen.
    async fn settle(&self, id: &str) -> Vec<Value> {
        let mut seen = vec![];
        for _ in 0..1200 {
            let t = self.transfer(id).await;
            let state = t["state"].as_str().unwrap_or("").to_string();
            seen.push(t);
            if !matches!(state.as_str(), "queued" | "running") {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("transfer {id} never ended: {:?}", seen.last());
    }
}

async fn pair(a: &N, b: &N, full: bool) {
    let (s, inv) = a.json("POST", "/api/pairing/invite", None).await;
    assert_eq!(s, StatusCode::OK, "{inv}");
    let code = inv["code"].as_str().unwrap().to_string();
    let (s, _) = b
        .json(
            "POST",
            "/api/pairing/join",
            Some(json!({"code": code, "name": "beta"})),
        )
        .await;
    assert!(s.is_success());
    a.pending().await;
    b.pending().await;
    let r = a
        .call(
            "POST",
            "/api/pairing/confirm",
            Some(json!({"trust_private": full})),
        )
        .await;
    assert!(r.status().is_success());
    let r = b.call("POST", "/api/pairing/confirm", None).await;
    assert!(r.status().is_success());
    let id_b = b.id().await;
    for _ in 0..100 {
        let (_, v) = a.json("GET", "/api/nodes", None).await;
        if v.as_array()
            .unwrap()
            .iter()
            .any(|n| n["node_id"] == id_b.as_str() && n["online"] == true)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("peer never online");
}

impl N {
    fn at(&self, p: &str) -> PathBuf {
        self.hub.files().public_dir().join(p)
    }

    /// A program saves a file.
    fn put(&self, p: &str, text: &str) {
        let at = self.at(p);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    }

    fn text(&self, p: &str) -> Option<String> {
        std::fs::read_to_string(self.at(p)).ok()
    }

    async fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> Value {
        let (s, v) = self.json(method, uri, body).await;
        assert!(s.is_success(), "{method} {uri}: {s} {v}");
        v
    }

    async fn autosync(&self) {
        let on = json!({"public_sync": true});
        self.ok("PATCH", "/api/settings", Some(on)).await;
    }

    async fn entry(&self, p: &str) -> Value {
        let v = self.ok("GET", "/api/public", None).await;
        let l = v["entries"].as_array().unwrap();
        l.iter()
            .find(|e| e["path"] == p)
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// The version of a file once this device read it.
    async fn version(&self, p: &str) -> String {
        for _ in 0..200 {
            if let Some(v) = self.entry(p).await["version"].as_str() {
                return v.into();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "{p} has no version: {}",
            self.ok("GET", "/api/public", None).await
        );
    }

    async fn has_text(&self, p: &str, want: Option<&str>) {
        for _ in 0..400 {
            if self.text(p).as_deref() == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let l = self.ok("GET", "/api/public", None).await;
        panic!("{p} is {:?}, not {want:?}: {l}", self.text(p));
    }
}

impl N {
    async fn gone(&self, p: &str) {
        for _ in 0..200 {
            if !self.at(p).exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let l = self.ok("GET", "/api/public", None).await;
        panic!("{p} is still there: {l}");
    }
}

/// Waits until `f` is true of the entry `p` on `n`.
async fn until(n: &N, p: &str, f: impl Fn(&Value) -> bool) {
    for _ in 0..400 {
        if f(&n.entry(p).await) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{p} stays {}", n.entry(p).await);
}

async fn two(full: bool) -> (String, N, N) {
    let url = relay().await;
    let a = start(&url, "alpha").await;
    let b = start(&url, "beta").await;
    pair(&a, &b, full).await;
    (url, a, b)
}

#[tokio::test]
async fn changes_made_by_programs_reach_the_other_device() {
    let (_, a, b) = two(false).await;
    b.autosync().await;
    a.put("docs/n.txt", "one");
    b.has_text("docs/n.txt", Some("one")).await;
    // a guest changes files, too; renamed with its folder outside Octo
    b.put("docs/n.txt", "two!");
    until(&a, "docs/n.txt", |e| e["here"] == false).await;
    let v = a.version("docs/n.txt").await;
    let get = json!({"space": "public", "path": "docs/n.txt", "version": v});
    a.ok("POST", "/api/files/fetch", Some(get)).await;
    a.has_text("docs/n.txt", Some("two!")).await;
    std::fs::rename(b.at("docs"), b.at("papers")).unwrap();
    a.has_text("papers/n.txt", Some("two!")).await;
    a.gone("docs").await;

    // the version before
    let v = a
        .ok("GET", "/api/public/versions?path=papers/n.txt", None)
        .await;
    let v = v.as_array().unwrap();
    assert_eq!(v.len(), 2, "{v:?}");
    assert_eq!(
        (&v[0]["device"], &v[0]["left"]),
        (&json!("beta"), &Value::Null)
    );
    assert_eq!(v[1]["available"], true);
    let back = json!({"versions": [v[1]["version"]], "onto": {"path": "papers/n.txt", "version": v[0]["version"]}});
    a.ok("POST", "/api/public/restore", Some(back.clone()))
        .await;
    b.has_text("papers/n.txt", Some("one")).await;
    // what the user saw is no longer there
    let (s, _) = a.json("POST", "/api/public/restore", Some(back)).await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[tokio::test]
async fn delete_everywhere_reaches_a_device_that_was_away() {
    let (url, a, b) = two(true).await;
    b.autosync().await;
    a.put("d/x.txt", "x");
    a.put("d/y.txt", "y");
    a.put("stays.txt", "s");
    b.has_text("d/x.txt", Some("x")).await;
    b.has_text("d/y.txt", Some("y")).await;
    b.has_text("stays.txt", Some("s")).await;
    let N {
        app,
        hub,
        _node,
        dir,
    } = b;
    drop((app, _node, hub));
    a.ok("DELETE", "/api/public?path=d", None).await;
    assert!(!a.at("d").exists());
    let b = start_in(&url, "beta", NodeOpts::default(), dir).await;
    b.has_text("d/x.txt", None).await;
    b.has_text("d/y.txt", None).await;
    assert_eq!(b.text("stays.txt").as_deref(), Some("s"));
    assert_eq!(a.entry("d/x.txt").await, Value::Null);

    // one row for the folder, on both
    let l = b.ok("GET", "/api/public/deleted", None).await;
    assert_eq!(l.as_array().unwrap().len(), 1, "{l}");
    assert_eq!(
        (&l[0]["path"], &l[0]["files"], &l[0]["available"]),
        (&json!("d"), &json!(2), &json!(true))
    );
    let days = l[0]["left"].as_u64().unwrap() / 86_400_000;
    assert!((29..=30).contains(&days), "{l}");
    let all = json!({"versions": l[0]["versions"]});
    b.ok("POST", "/api/public/restore", Some(all)).await;
    b.has_text("d/x.txt", Some("x")).await;
    until(&a, "d/y.txt", |e| e["path"] == "d/y.txt").await;
}

#[tokio::test]
async fn first_start_with_files_on_both_keeps_all() {
    let url = relay().await;
    let a = start(&url, "alpha").await;
    let b = start(&url, "beta").await;
    for n in [&a, &b] {
        n.put("same.txt", "same");
        n.put(
            "differs.txt",
            if n.at("x") == a.at("x") {
                "alpha's"
            } else {
                "beta's"
            },
        );
        n.autosync().await;
    }
    pair(&a, &b, true).await;
    for _ in 0..200 {
        let texts = |n: &N| {
            let rd = std::fs::read_dir(n.at("")).unwrap();
            let mut t: Vec<String> = rd
                .filter_map(|e| std::fs::read_to_string(e.unwrap().path()).ok())
                .collect();
            t.sort();
            t
        };
        if texts(&a) == ["alpha's", "beta's", "same"] && texts(&a) == texts(&b) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{}", a.ok("GET", "/api/public", None).await);
}

#[tokio::test]
async fn a_storage_device_keeps_public_and_the_last_copy_stays() {
    let (url, a, b) = two(true).await;
    a.put("n.txt", "one");
    let v = a.version("n.txt").await;
    let remove = |v: &str| Some(json!({"path": "n.txt", "version": v}));
    let r = a.ok("POST", "/api/public/remove", remove(&v)).await;
    assert_eq!(r["kept"], 1, "nobody else has it");
    assert_eq!(a.text("n.txt").as_deref(), Some("one"));

    let id_b = b.id().await;
    let at = format!("/api/nodes/{id_b}/storage");
    a.ok("PATCH", &at, Some(json!({"public": true}))).await;
    b.has_text("n.txt", Some("one")).await;
    let view = format!("/api/public/storage/{id_b}");
    let mut s = Value::Null;
    for _ in 0..100 {
        s = a.ok("GET", &view, None).await;
        if s["done"] == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        (&s["on"], &s["done"], &s["total"]),
        (&json!(true), &json!(3), &json!(3)),
        "{s}"
    );
    assert!(s["free"].as_u64().unwrap() > 0);
    // the storage device itself cannot let go
    let (st, e) = b.json("POST", "/api/public/remove", remove(&v)).await;
    assert_eq!(
        (st, &e["error"]),
        (
            StatusCode::CONFLICT,
            &json!("this device keeps every Public file")
        )
    );
    let r = a.ok("POST", "/api/public/remove", remove(&v)).await;
    assert_eq!(r["kept"], 0);
    assert_eq!(a.text("n.txt"), None);
    let e = a.entry("n.txt").await;
    assert_eq!((&e["here"], &e["on"]), (&json!(false), &json!([id_b])));

    // a third device hears of it from any of them
    let c = start(&url, "gamma").await;
    pair(&a, &c, true).await;
    until(&c, "n.txt", |e| e["on"] == json!([id_b])).await;
    let v = c.ok("GET", &view, None).await;
    assert_eq!(v["on"], true);

    // off: the files stay as ordinary ones
    a.ok("PATCH", &at, Some(json!({"public": false}))).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(b.text("n.txt").as_deref(), Some("one"));
}

#[tokio::test]
async fn the_period_is_one_for_the_network_and_no_guest_decides_it() {
    let (_, a, b) = two(false).await;
    let set = |days: u32| Some(json!({"days": days}));
    let (s, _) = b.json("PUT", "/api/public/period", set(0)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = a.json("PUT", "/api/public/period", set(5)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    a.ok("PUT", "/api/public/period", set(90)).await;
    for _ in 0..100 {
        if b.ok("GET", "/api/public/period", None).await["days"] == 90 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(b.ok("GET", "/api/public/period", None).await["days"], 90);

    // a guest that says otherwise is not believed
    let id_a = a.id().await;
    let me = b.id().await;
    let lie = json!({"since": {"run": "", "upto": 0, "holdings": {}},
        "settings": {"period": {"value": 0, "ts": 1u64 << 50, "by": me}, "public": {}}});
    let uri = format!("/api/nodes/{id_a}/public-sync/changes");
    let (s, v) = b.json("POST", &uri, Some(lie)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(a.ok("GET", "/api/public/period", None).await["days"], 90);
}

#[tokio::test]
async fn what_a_member_can_ask_for() {
    let (_, a, b) = two(false).await;
    a.put("n.txt", "one");
    a.version("n.txt").await;
    let id_a = a.id().await;
    let at = |rest: &str| format!("/api/nodes/{id_a}/{rest}");
    // the UI's own routes are not for members
    for (m, uri) in [
        ("GET", "public"),
        ("DELETE", "public?path=n.txt"),
        ("PUT", "public/period"),
        ("GET", "public/deleted"),
    ] {
        let (s, _) = b.json(m, &at(uri), Some(json!({"days": 0}))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{m} {uri}");
    }
    // nobody asks in another device's name
    let ask = json!({"node": id_a, "hash": "0".repeat(64), "seq": 1, "refs": [], "rev": 1});
    let (s, _) = b.json("POST", &at("public-sync/confirm"), Some(ask)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // content only by a known hash, never by a path
    for blob in [
        "0".repeat(64),
        "..%2f..%2fkeys%2fnode.key".into(),
        "id".into(),
    ] {
        let (s, _) = b
            .json("GET", &at(&format!("public-sync/blob/{blob}")), None)
            .await;
        assert!(s.is_client_error(), "{blob}: {s}");
    }
    assert_eq!(a.text("n.txt").as_deref(), Some("one"));
}

#[tokio::test]
async fn a_version_moves_to_private_from_wherever_it_is() {
    let (_, a, b) = two(true).await;
    b.put("n.txt", "one");
    until(&a, "n.txt", |e| e["version"].is_string()).await;
    let v = a.version("n.txt").await;
    let req = json!({"space": "public", "path": "n.txt", "version": v, "to_space": "private"});
    let t = a.ok("POST", "/api/files/fetch", Some(req)).await;
    let id = t["id"].as_str().unwrap();
    let end = a.settle(id).await;
    assert_eq!(end.last().unwrap()["state"], "done", "{end:?}");
    let got = a
        .hub
        .files()
        .read(octo_core::storage::Space::Private, "n.txt");
    assert_eq!(got.unwrap(), b"one");
    assert_eq!(a.text("n.txt"), None, "Public did not come here for that");
}

#[tokio::test]
async fn get_of_content_that_is_here_under_another_name_is_done_at_once() {
    let (_, a, b) = two(false).await;
    a.put("mine.txt", "same");
    a.version("mine.txt").await;
    b.put("d/theirs.txt", "same");
    b.put("d/z.txt", "other");
    for p in ["d/theirs.txt", "d/z.txt"] {
        until(&a, p, |e| e["version"].is_string()).await;
        let get = json!({"space": "public", "path": p, "version": a.version(p).await});
        let t = a.ok("POST", "/api/files/fetch", Some(get.clone())).await;
        let end = a.settle(t["id"].as_str().unwrap()).await;
        assert_eq!(end.last().unwrap()["state"], "done", "{end:?}");
        // now it is there
        let (s, _) = a.json("POST", "/api/files/fetch", Some(get)).await;
        assert_eq!(s, StatusCode::CONFLICT);
    }
    assert_eq!(a.text("d/theirs.txt").as_deref(), Some("same"));
    assert_eq!(a.text("mine.txt").as_deref(), Some("same"));
}

#[tokio::test]
async fn leaving_while_the_folder_moves_forgets_the_files_of_the_others() {
    let (_, a, b) = two(false).await;
    a.put("mine.txt", "a");
    b.put("theirs.txt", "b");
    until(&a, "theirs.txt", |e| e["version"].is_string()).await;
    a.version("mine.txt").await;
    a.hub.files().set_public_moving(true);
    a.ok("POST", "/api/network/leave", None).await;
    a.hub.files().set_public_moving(false);
    assert_eq!(a.entry("theirs.txt").await, Value::Null);
    assert_eq!(a.entry("mine.txt").await["here"], true);
    let state = std::fs::read_to_string(a.dir.path().join("files/public.json")).unwrap();
    assert!(!state.contains("theirs.txt"));
}
