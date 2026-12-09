#![cfg(unix)] // uses tests/fixtures/fake_cli.sh
//! Private shared folders and files (docs/private-folders.md) between two or three nodes in
//! one process over a test relay.
use axum::Router;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use octo_core::files::private::content_hash;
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
    let n = boot(tempfile::tempdir().unwrap());
    let (s, _) = n
        .json(
            "PATCH",
            "/api/settings",
            Some(json!({"relay_url": relay_url, "node_name": name})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    n
}

/// Stops the node and returns its data directory (the device is offline).
fn stop(n: N) -> tempfile::TempDir {
    n.dir
}

/// A node on `dir` (settings, keys and shares as left there).
fn boot(dir: tempfile::TempDir) -> N {
    let cfg = Config {
        data_dir: dir.path().to_path_buf(),
        claude_bin: fake(),
        agy_bin: fake(),
        openrouter_base: String::new(),
        ..Config::new(None)
    };
    let id = octo_server::node::node_id(dir.path()).unwrap();
    let hub = Arc::new(Hub::new(cfg, &id).unwrap());
    let node = Node::start(
        hub.clone(),
        dir.path(),
        NodeOpts {
            connect_timeout: Duration::from_millis(1500),
            ..Default::default()
        },
    )
    .unwrap();
    let app = octo_server::app(
        hub,
        octo_server::AppConfig {
            node: Some(node.clone()),
            ..Default::default()
        },
    );
    N {
        app,
        _node: node,
        dir,
    }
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

    async fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> Value {
        let (s, v) = self.json(method, uri, body).await;
        assert!(s.is_success(), "{method} {uri}: {s} {v}");
        v
    }

    async fn raw(&self, method: &str, uri: &str) -> (StatusCode, Vec<u8>) {
        let r = self.call(method, uri, None).await;
        let s = r.status();
        (
            s,
            r.into_body().collect().await.unwrap().to_bytes().to_vec(),
        )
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

    /// Multipart POST of one file named after the last segment of `path`.
    async fn upload(&self, uri: &str, path: &str, data: &[u8]) -> Value {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let mut body = format!(
            "--XB\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n--XB--\r\n");
        let req = Request::builder()
            .method("POST")
            .uri(format!("{uri}?path={dir}"))
            .header("content-type", "multipart/form-data; boundary=XB")
            .body(Body::from(body))
            .unwrap();
        let r = self.app.clone().oneshot(req).await.unwrap();
        let s = r.status();
        let b = r.into_body().collect().await.unwrap().to_bytes();
        assert!(s.is_success(), "upload {uri} {path}: {s}");
        serde_json::from_slice(&b).unwrap_or(Value::Null)
    }

    async fn put_private(&self, path: &str, data: &[u8]) {
        self.upload("/api/files/private", path, data).await;
    }

    async fn read_private(&self, path: &str) -> Option<Vec<u8>> {
        let (s, b) = self
            .raw("GET", &format!("/api/files/private/content?path={path}"))
            .await;
        (s == StatusCode::OK).then_some(b)
    }

    async fn units(&self) -> Vec<Value> {
        self.ok("GET", "/api/shares", None)
            .await
            .as_array()
            .unwrap()
            .clone()
    }

    async fn files(&self, unit: &str) -> Vec<Value> {
        self.ok("GET", &format!("/api/shares/{unit}/files"), None)
            .await
            .as_array()
            .unwrap()
            .clone()
    }

    async fn content(&self, unit: &str, fid: &str) -> Option<Vec<u8>> {
        let (s, b) = self
            .raw("GET", &format!("/api/shares/{unit}/files/{fid}/content"))
            .await;
        (s == StatusCode::OK).then_some(b)
    }

    /// Unit key epoch stored here.
    fn epoch(&self, unit: &str) -> u64 {
        self.unit_key(unit)["epoch"].as_u64().unwrap_or(0)
    }

    /// Unit key stored here (read from the encrypted index, as the device would).
    fn unit_key(&self, unit: &str) -> Value {
        let key: [u8; 32] = std::fs::read(self.dir.path().join("keys/private.key"))
            .unwrap()
            .try_into()
            .unwrap();
        let ct = std::fs::read(
            self.dir
                .path()
                .join(format!("private/shares/{unit}/index.bin")),
        )
        .unwrap();
        let plain = octo_core::crypto::decrypt(
            &octo_core::crypto::Key::from_bytes(key),
            &ct,
            format!("octo-share-index-v1|{unit}").as_bytes(),
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&plain).unwrap();
        v["key"].clone()
    }
}

async fn pair_full(a: &N, b: &N) {
    let inv = a.ok("POST", "/api/pairing/invite", None).await;
    b.ok(
        "POST",
        "/api/pairing/join",
        Some(json!({"code": inv["code"], "name": "x"})),
    )
    .await;
    a.pending().await;
    b.pending().await;
    a.ok(
        "POST",
        "/api/pairing/confirm",
        Some(json!({"trust_private": true})),
    )
    .await;
    b.ok("POST", "/api/pairing/confirm", None).await;
    let id_b = b.id().await;
    wait_online(a, &id_b).await;
}

async fn wait_online(a: &N, id: &str) {
    for _ in 0..100 {
        let (_, v) = a.json("GET", "/api/nodes", None).await;
        if v.as_array()
            .unwrap()
            .iter()
            .any(|n| n["node_id"] == id && n["online"] == true)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("peer never online");
}

/// Polls `f` until it returns `Some`, for up to `secs` seconds.
async fn until<T, F, Fut>(secs: u64, what: &str, mut f: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let end = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(std::time::Instant::now() < end, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

fn find(l: &[Value], path: &str) -> Option<Value> {
    l.iter().find(|e| e["path"] == path).cloned()
}

async fn wait_unit(n: &N, unit: &str) -> Value {
    until(20, "unit arrives", || async {
        n.units().await.into_iter().find(|u| u["id"] == unit)
    })
    .await
}

async fn wait_no_unit(n: &N, unit: &str) {
    until(20, "unit gone", || async {
        n.units()
            .await
            .iter()
            .all(|u| u["id"] != unit)
            .then_some(())
    })
    .await
}

async fn wait_members(n: &N, unit: &str, want: &[&str]) {
    let mut want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
    want.sort();
    until(20, "members", || async {
        let u = n.units().await.into_iter().find(|u| u["id"] == unit)?;
        let mut got: Vec<String> = u["members"]
            .as_array()?
            .iter()
            .map(|m| m.as_str().unwrap_or("").to_string())
            .collect();
        got.sort();
        (got == want).then_some(())
    })
    .await
}

/// Waits until `path` is listed on `n` and `pred` holds for its entry.
async fn wait_file(n: &N, unit: &str, path: &str, pred: impl Fn(&Value) -> bool) -> Value {
    until(25, &format!("{path} listed as expected"), || async {
        find(&n.files(unit).await, path).filter(|e| pred(e))
    })
    .await
}

async fn wait_unlisted(n: &N, unit: &str, path: &str) {
    until(25, &format!("{path} unlisted"), || async {
        find(&n.files(unit).await, path).is_none().then_some(())
    })
    .await
}

/// a shares its Private folder `docs` (a.txt, sub/b.txt) with b. Returns (unit, a.txt's id).
async fn share_docs(a: &N, b: &N) -> (String, String) {
    a.put_private("docs/a.txt", b"hello").await;
    a.put_private("docs/sub/b.txt", b"two").await;
    let u = a
        .ok("POST", "/api/shares", Some(json!({"from_path": "docs"})))
        .await;
    let unit = u["id"].as_str().unwrap().to_string();
    let id_b = b.id().await;
    a.ok(
        "POST",
        &format!("/api/shares/{unit}/members"),
        Some(json!({"node_id": id_b})),
    )
    .await;
    wait_unit(b, &unit).await;
    let e = wait_file(b, &unit, "a.txt", |_| true).await;
    (unit, e["file_id"].as_str().unwrap().to_string())
}

async fn fetch(n: &N, unit: &str, fid: &str) {
    n.ok(
        "POST",
        &format!("/api/shares/{unit}/files/{fid}/fetch"),
        None,
    )
    .await;
}

async fn pair_two() -> (N, N) {
    let url = relay().await;
    let a = start(&url, "alpha").await;
    let b = start(&url, "beta").await;
    pair_full(&a, &b).await;
    (a, b)
}

async fn trio() -> (N, N, N) {
    let url = relay().await;
    let a = start(&url, "alpha").await;
    let b = start(&url, "beta").await;
    let c = start(&url, "gamma").await;
    pair_full(&a, &b).await;
    pair_full(&a, &c).await;
    let id_c = c.id().await;
    // b hears of c from a
    until(20, "b knows c", || async {
        let (_, v) = b.json("GET", "/api/nodes", None).await;
        v.as_array()
            .unwrap()
            .iter()
            .any(|n| n["node_id"] == id_c.as_str() && n["trust"] == "full")
            .then_some(())
    })
    .await;
    (a, b, c)
}

#[tokio::test]
async fn a_member_lists_without_holding_and_fetches_from_the_holder() {
    let (a, b) = pair_two().await;
    let (id_a, id_b) = (a.id().await, b.id().await);
    println!("[Step 1/4] a shares docs in place and adds b");
    let (unit, fid) = share_docs(&a, &b).await;
    let left = a.ok("GET", "/api/files/private", None).await;
    assert!(
        left.as_array().unwrap().is_empty(),
        "moved into the unit: {left}"
    );
    let u = wait_unit(&b, &unit).await;
    assert_eq!(u["kind"], "folder");
    assert_eq!(u["mount"], "docs");
    wait_members(&b, &unit, &[&id_a, &id_b]).await;
    println!("[Step 2/4] b lists without holding");
    let e = find(&b.files(&unit).await, "a.txt").unwrap();
    assert_eq!(e["here"], false);
    assert_eq!(e["holders"], json!([id_a]));
    assert_eq!(e["online"], true);
    assert_eq!(b.content(&unit, &fid).await, None);
    println!("[Step 3/4] b gets it directly from a; the hash matches");
    fetch(&b, &unit, &fid).await;
    assert_eq!(b.content(&unit, &fid).await.unwrap(), b"hello");
    let d = b
        .ok("GET", &format!("/api/shares/{unit}/files/{fid}"), None)
        .await;
    assert_eq!(d["versions"][0]["hash"], content_hash(b"hello"));
    assert_eq!(d["here"], d["versions"][0]["ver"]);
    println!("[Step 4/4] a sees b as a holder");
    wait_file(&a, &unit, "a.txt", |e| {
        e["holders"].as_array().is_some_and(|h| h.len() == 2)
    })
    .await;
}

#[tokio::test]
async fn a_single_file_is_shared_in_place() {
    let (a, b) = pair_two().await;
    let id_b = b.id().await;
    a.put_private("notes/n.txt", b"n").await;
    let u = a
        .ok(
            "POST",
            "/api/shares",
            Some(json!({"from_path": "notes/n.txt"})),
        )
        .await;
    assert_eq!(u["kind"], "file");
    assert_eq!(u["mount"], "notes");
    let unit = u["id"].as_str().unwrap();
    a.ok(
        "POST",
        &format!("/api/shares/{unit}/members"),
        Some(json!({"node_id": id_b})),
    )
    .await;
    let ub = wait_unit(&b, unit).await;
    assert_eq!(ub["mount"], "");
    let e = wait_file(&b, unit, "n.txt", |_| true).await;
    fetch(&b, unit, e["file_id"].as_str().unwrap()).await;
    assert_eq!(
        b.content(unit, e["file_id"].as_str().unwrap())
            .await
            .unwrap(),
        b"n"
    );
}

#[tokio::test]
async fn a_remote_edit_leaves_the_local_copy_untouched() {
    let (a, b) = pair_two().await;
    let (unit, fid) = share_docs(&a, &b).await;
    fetch(&b, &unit, &fid).await;
    let files = format!("/api/shares/{unit}/files");
    println!("[Step 1/4] a edits; b's copy is untouched and outdated");
    a.upload(&files, "a.txt", b"v2").await;
    let e = wait_file(&b, &unit, "a.txt", |e| !e["outdated"].is_null()).await;
    assert_eq!(e["outdated"]["renamed"], false);
    assert_eq!(b.content(&unit, &fid).await.unwrap(), b"hello");
    println!("[Step 2/4] Keep mine dismisses it");
    b.ok(
        "POST",
        &format!("{files}/{fid}/keep"),
        Some(json!({"ver": e["outdated"]["ver"]})),
    )
    .await;
    let e2 = find(&b.files(&unit).await, "a.txt").unwrap();
    assert!(e2["outdated"].is_null(), "{e2}");
    println!("[Step 3/4] a later version is outdated again; Save as copy");
    a.upload(&files, "a.txt", b"v3").await;
    let e3 = wait_file(&b, &unit, "a.txt", |e| !e["outdated"].is_null()).await;
    let ver = e3["outdated"]["ver"].clone();
    b.ok(
        "POST",
        &format!("{files}/{fid}/copy"),
        Some(json!({"ver": ver})),
    )
    .await;
    let copy = find(&b.files(&unit).await, "a (alpha).txt").expect("copy listed");
    assert_eq!(copy["here"], true);
    assert_eq!(
        b.content(&unit, copy["file_id"].as_str().unwrap())
            .await
            .unwrap(),
        b"v3"
    );
    assert_eq!(b.content(&unit, &fid).await.unwrap(), b"hello");
    println!("[Step 4/4] Update replaces the local copy");
    b.ok(
        "POST",
        &format!("{files}/{fid}/update"),
        Some(json!({"ver": ver})),
    )
    .await;
    assert_eq!(b.content(&unit, &fid).await.unwrap(), b"v3");
    assert!(find(&b.files(&unit).await, "a.txt").unwrap()["outdated"].is_null());
    // a's copy was never touched by b's actions either
    assert_eq!(a.content(&unit, &fid).await.unwrap(), b"v3");
}

#[tokio::test]
async fn a_remote_rename_is_pending_until_applied() {
    let (a, b) = pair_two().await;
    let (unit, fid) = share_docs(&a, &b).await;
    fetch(&b, &unit, &fid).await;
    a.ok(
        "PATCH",
        &format!("/api/shares/{unit}/files/{fid}"),
        Some(json!({"path": "renamed.txt"})),
    )
    .await;
    let e = wait_file(&b, &unit, "a.txt", |e| !e["outdated"].is_null()).await;
    assert_eq!(e["outdated"]["renamed"], true);
    assert_eq!(e["outdated"]["path"], "renamed.txt");
    b.ok(
        "POST",
        &format!("/api/shares/{unit}/files/{fid}/update"),
        Some(json!({"ver": e["outdated"]["ver"]})),
    )
    .await;
    let r = find(&b.files(&unit).await, "renamed.txt").expect("applied");
    assert!(r["outdated"].is_null());
    assert_eq!(b.content(&unit, &fid).await.unwrap(), b"hello");
}

#[tokio::test]
async fn delete_is_local_and_follows_the_listing_rule() {
    let (a, b) = pair_two().await;
    let (unit, fid) = share_docs(&a, &b).await;
    fetch(&b, &unit, &fid).await;
    println!("[Step 1/2] b deletes its copy: still listed, held by a");
    let (s, _) = b
        .json("DELETE", &format!("/api/shares/{unit}/files/{fid}"), None)
        .await;
    assert!(s.is_success());
    let e = find(&b.files(&unit).await, "a.txt").expect("still listed");
    assert_eq!(e["here"], false);
    assert_eq!(a.content(&unit, &fid).await.unwrap(), b"hello");
    println!("[Step 2/2] a deletes too: nobody holds it, it is gone");
    let (s, _) = a
        .json("DELETE", &format!("/api/shares/{unit}/files/{fid}"), None)
        .await;
    assert!(s.is_success());
    wait_unlisted(&a, &unit, "a.txt").await;
    wait_unlisted(&b, &unit, "a.txt").await;
}

#[tokio::test]
async fn removal_reaches_every_device_rotates_and_the_removed_keeps_its_files() {
    let (a, b, c) = trio().await;
    let (id_a, id_b, id_c) = (a.id().await, b.id().await, c.id().await);
    let (unit, fid) = share_docs(&a, &b).await;
    a.ok(
        "POST",
        &format!("/api/shares/{unit}/members"),
        Some(json!({"node_id": id_c})),
    )
    .await;
    wait_members(&c, &unit, &[&id_a, &id_b, &id_c]).await;
    wait_members(&b, &unit, &[&id_a, &id_b, &id_c]).await;
    fetch(&b, &unit, &fid).await;
    let e0 = c.epoch(&unit);
    println!("[Step 1/3] a removes b from the unit");
    let (s, _) = a
        .json(
            "DELETE",
            &format!("/api/shares/{unit}/members/{id_b}"),
            None,
        )
        .await;
    assert!(s.is_success());
    println!("[Step 2/3] b leaves it and keeps what it held");
    wait_no_unit(&b, &unit).await;
    assert_eq!(b.read_private("docs/a.txt").await.unwrap(), b"hello");
    assert_eq!(b.read_private("docs/sub/b.txt").await, None);
    let (s, _) = b
        .raw(
            "GET",
            &format!("/api/nodes/{id_a}/sync/shares/{unit}/manifest"),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    println!("[Step 3/3] c drops b and has the rotated key");
    wait_members(&c, &unit, &[&id_a, &id_c]).await;
    until(20, "new key on c", || async {
        (c.epoch(&unit) == e0 + 1).then_some(())
    })
    .await;
    assert_eq!(a.epoch(&unit), e0 + 1);
}

#[tokio::test]
async fn leaving_keeps_held_files_as_private_files() {
    let (a, b) = pair_two().await;
    let (id_a, _) = (a.id().await, b.id().await);
    let (unit, fid) = share_docs(&a, &b).await;
    fetch(&b, &unit, &fid).await;
    let (s, _) = b
        .json("POST", &format!("/api/shares/{unit}/leave"), None)
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert!(b.units().await.is_empty());
    assert_eq!(b.read_private("docs/a.txt").await.unwrap(), b"hello");
    wait_members(&a, &unit, &[&id_a]).await;
    wait_file(&a, &unit, "a.txt", |e| e["holders"] == json!([id_a])).await;
}

#[tokio::test]
async fn downgrade_to_public_removes_the_device_from_every_unit() {
    let (a, b, c) = trio().await;
    let (id_a, id_b, id_c) = (a.id().await, b.id().await, c.id().await);
    let (unit, fid) = share_docs(&a, &b).await;
    a.ok(
        "POST",
        &format!("/api/shares/{unit}/members"),
        Some(json!({"node_id": id_c})),
    )
    .await;
    wait_members(&c, &unit, &[&id_a, &id_b, &id_c]).await;
    wait_members(&b, &unit, &[&id_a, &id_b, &id_c]).await;
    fetch(&b, &unit, &fid).await;
    println!("[Step 1/3] a takes b out of Private");
    let (s, _) = a
        .json(
            "PATCH",
            &format!("/api/nodes/{id_b}/trust"),
            Some(json!({"trust": "public"})),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    wait_members(&a, &unit, &[&id_a, &id_c]).await;
    wait_members(&c, &unit, &[&id_a, &id_c]).await;
    println!("[Step 2/3] b is told and keeps what it held");
    wait_no_unit(&b, &unit).await;
    assert_eq!(b.read_private("docs/a.txt").await.unwrap(), b"hello");
    println!("[Step 3/3] taking b back into Private adds it to nothing");
    let (s, _) = a
        .json(
            "PATCH",
            &format!("/api/nodes/{id_b}/trust"),
            Some(json!({"trust": "full"})),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    wait_members(&a, &unit, &[&id_a, &id_c]).await;
    assert!(b.units().await.is_empty());
}

#[tokio::test]
async fn autosync_only_brings_files_not_held() {
    let (a, b) = pair_two().await;
    let (unit, fid) = share_docs(&a, &b).await;
    fetch(&b, &unit, &fid).await;
    let files = format!("/api/shares/{unit}/files");
    a.upload(&files, "a.txt", b"v2").await;
    a.upload(&files, "new.txt", b"new").await;
    wait_file(&b, &unit, "new.txt", |_| true).await;
    let u = b
        .ok(
            "PATCH",
            &format!("/api/shares/{unit}"),
            Some(json!({"autosync": true})),
        )
        .await;
    assert_eq!(u["autosync"], true);
    let n = wait_file(&b, &unit, "new.txt", |e| e["here"] == true).await;
    assert_eq!(
        b.content(&unit, n["file_id"].as_str().unwrap())
            .await
            .unwrap(),
        b"new"
    );
    wait_file(&b, &unit, "sub/b.txt", |e| e["here"] == true).await;
    // the held, outdated file is never replaced
    assert_eq!(b.content(&unit, &fid).await.unwrap(), b"hello");
    let e = find(&b.files(&unit).await, "a.txt").unwrap();
    assert!(!e["outdated"].is_null());
}

#[tokio::test]
async fn autosync_tries_a_failed_file_again_by_itself() {
    let (a, b) = pair_two().await;
    let (unit, _) = share_docs(&a, &b).await;
    let data = sample(3 * 1024 * 1024 + 5);
    a.upload(&format!("/api/shares/{unit}/files"), "mid.bin", &data)
        .await;
    wait_file(&b, &unit, "mid.bin", |_| true).await;
    println!("[Step 1/3] a cannot serve the file: b's first autosync of it fails");
    let blob = blob_file(a.dir.path(), &content_hash(&data)).expect("blob on a");
    let aside = a.dir.path().join("aside.bin");
    std::fs::rename(&blob, &aside).unwrap();
    b.ok(
        "PATCH",
        &format!("/api/shares/{unit}"),
        Some(json!({"autosync": true})),
    )
    .await;
    wait_file(&b, &unit, "sub/b.txt", |e| e["here"] == true).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        find(&b.files(&unit).await, "mid.bin").unwrap()["here"],
        false
    );
    println!("[Step 2/3] a can serve it again; nothing else happens");
    std::fs::rename(&aside, &blob).unwrap();
    println!("[Step 3/3] b gets it well before the next periodic run (60 s)");
    let e = wait_file(&b, &unit, "mid.bin", |e| e["here"] == true).await;
    assert!(
        b.content(&unit, e["file_id"].as_str().unwrap())
            .await
            .unwrap()
            == data
    );
}

#[tokio::test]
async fn an_offline_holder_is_listed_dimmed() {
    let (a, b) = pair_two().await;
    let (unit, _) = share_docs(&a, &b).await;
    assert_eq!(
        find(&b.files(&unit).await, "a.txt").unwrap()["online"],
        true
    );
    drop(a);
    let e = until(40, "holder offline", || async {
        find(&b.files(&unit).await, "a.txt").filter(|e| e["online"] == false)
    })
    .await;
    assert_eq!(e["here"], false);
}

#[tokio::test]
async fn the_old_private_sync_is_gone_and_shares_are_local_only() {
    let (a, b) = pair_two().await;
    let id_a = a.id().await;
    a.put_private("secret.txt", b"s").await;
    let (s, _) = a.raw("GET", "/api/sync/private/manifest").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = b
        .raw("GET", &format!("/api/nodes/{id_a}/sync/private/manifest"))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    for p in ["shares", "shares/aaaaaaaaaaaaaaaaaaaaaaaaaa/files"] {
        let (s, _) = b.raw("GET", &format!("/api/nodes/{id_a}/{p}")).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{p}");
    }
    tokio::time::sleep(Duration::from_millis(2000)).await;
    assert_eq!(b.read_private("secret.txt").await, None);
    let list = b.ok("GET", "/api/files/private", None).await;
    assert!(list.as_array().unwrap().is_empty());
}

/// Security review finding 2: a removes c while b removes d. The key a and b end with was
/// minted for the two of them only, after both removals.
#[tokio::test]
async fn concurrent_removals_end_with_a_key_for_the_remaining_members_only() {
    let url = relay().await;
    let (a, b, c, d) = (
        start(&url, "alpha").await,
        start(&url, "beta").await,
        start(&url, "gamma").await,
        start(&url, "delta").await,
    );
    pair_full(&a, &b).await;
    pair_full(&a, &c).await;
    pair_full(&a, &d).await;
    let (id_a, id_b, id_c, id_d) = (a.id().await, b.id().await, c.id().await, d.id().await);
    until(20, "b knows c and d", || async {
        let (_, v) = b.json("GET", "/api/nodes", None).await;
        let full = v
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["trust"] == "full")
            .count();
        (full == 3).then_some(())
    })
    .await;
    println!("[Step 1/3] a shares with b, c and d");
    let (unit, _) = share_docs(&a, &b).await;
    for id in [&id_c, &id_d] {
        a.ok(
            "POST",
            &format!("/api/shares/{unit}/members"),
            Some(json!({"node_id": id})),
        )
        .await;
    }
    let all = [id_a.as_str(), id_b.as_str(), id_c.as_str(), id_d.as_str()];
    for n in [&a, &b, &c, &d] {
        wait_members(n, &unit, &all).await;
    }
    until(20, "b has the key", || async {
        (b.epoch(&unit) == a.epoch(&unit)).then_some(())
    })
    .await;
    println!("[Step 2/3] a removes c while b removes d");
    let (uc, ud) = (
        format!("/api/shares/{unit}/members/{id_c}"),
        format!("/api/shares/{unit}/members/{id_d}"),
    );
    let (ra, rb) = tokio::join!(a.json("DELETE", &uc, None), b.json("DELETE", &ud, None));
    assert!(ra.0.is_success(), "{:?}", ra);
    assert!(rb.0.is_success(), "{:?}", rb);
    println!("[Step 3/3] a and b converge on one key for the two of them");
    let mut want = vec![id_a.clone(), id_b.clone()];
    want.sort();
    until(30, "one key for a and b only", || async {
        let (ka, kb) = (a.unit_key(&unit), b.unit_key(&unit));
        let mut m: Vec<String> = ka["members"]
            .as_array()?
            .iter()
            .map(|x| x.as_str().unwrap_or("").to_string())
            .collect();
        m.sort();
        (ka == kb && m == want).then_some(())
    })
    .await;
    wait_no_unit(&c, &unit).await;
    wait_no_unit(&d, &unit).await;
    wait_members(&a, &unit, &[&id_a, &id_b]).await;
    wait_members(&b, &unit, &[&id_a, &id_b]).await;
}

async fn add(n: &N, unit: &str, node: &str) {
    let (s, v) = n
        .json(
            "POST",
            &format!("/api/shares/{unit}/members"),
            Some(json!({"node_id": node})),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
}

/// #92 (testplan H12): c added by b, not by the creator a, gets every member and a's files,
/// also after c and then a restart.
#[tokio::test]
async fn a_member_added_by_a_non_creator_gets_every_member_and_file() {
    let (a, b, c) = trio().await;
    let (id_a, id_b, id_c) = (a.id().await, b.id().await, c.id().await);
    let all = [id_a.as_str(), id_b.as_str(), id_c.as_str()];
    let (unit, fid) = share_docs(&a, &b).await;
    println!("[Step 1/3] b adds c");
    add(&b, &unit, &id_c).await;
    for n in [&a, &b, &c] {
        wait_members(n, &unit, &all).await;
    }
    println!("[Step 2/3] c lists a's files and gets one from a");
    wait_file(&c, &unit, "sub/b.txt", |e| e["holders"] == json!([id_a])).await;
    fetch(&c, &unit, &fid).await;
    assert_eq!(c.content(&unit, &fid).await.unwrap(), b"hello");
    println!("[Step 3/3] c restarts, then a: still converged");
    let c = boot(stop(c));
    let a = boot(stop(a));
    for n in [&a, &c] {
        wait_members(n, &unit, &all).await;
    }
    let e = wait_file(&c, &unit, "sub/b.txt", |e| e["online"] == true).await;
    fetch(&c, &unit, e["file_id"].as_str().unwrap()).await;
    assert_eq!(
        c.content(&unit, e["file_id"].as_str().unwrap())
            .await
            .unwrap(),
        b"two"
    );
}

/// #92: b adds c while a (the creator) is offline; c works with b at once and gets a as a
/// member and its files when a is back.
#[tokio::test]
async fn a_member_added_while_the_creator_is_offline_gets_it_when_it_returns() {
    let (a, b, c) = trio().await;
    let (id_a, id_b, id_c) = (a.id().await, b.id().await, c.id().await);
    let (unit, fid) = share_docs(&a, &b).await;
    fetch(&b, &unit, &fid).await;
    println!("[Step 1/3] a goes offline; b adds c");
    let dir_a = stop(a);
    add(&b, &unit, &id_c).await;
    wait_members(&c, &unit, &[&id_b, &id_c]).await;
    println!("[Step 2/3] c gets b's copy while a is away");
    let e = wait_file(&c, &unit, "a.txt", |e| e["holders"] == json!([id_b])).await;
    fetch(&c, &unit, e["file_id"].as_str().unwrap()).await;
    assert_eq!(c.content(&unit, &fid).await.unwrap(), b"hello");
    println!("[Step 3/3] a returns: all three converge");
    let a = boot(dir_a);
    let all = [id_a.as_str(), id_b.as_str(), id_c.as_str()];
    for n in [&a, &b, &c] {
        wait_members(n, &unit, &all).await;
    }
    wait_file(&c, &unit, "sub/b.txt", |e| e["holders"] == json!([id_a])).await;
}

/// #97 and #99 (testplan H2, H3, H11, H21, F6): the share API answers as the spec says.
#[tokio::test]
async fn share_api_errors_follow_the_spec() {
    let (a, b) = pair_two().await;
    let id_a = a.id().await;
    let (unit, fid) = share_docs(&a, &b).await;
    println!("[Step 1/4] content not held here is a conflict");
    let (s, _) = b
        .json(
            "GET",
            &format!("/api/shares/{unit}/files/{fid}/content"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = b
        .json(
            "GET",
            &format!("/api/shares/{unit}/files/aaaaaaaaaaaaaaaaaaaaaaaaaa/content"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    println!("[Step 2/4] Get all of a folder counts its files, not the folder");
    let v = b
        .ok("POST", &format!("/api/shares/{unit}/fetch?path=sub"), None)
        .await;
    assert_eq!(v, json!({"fetched": 1}));
    println!("[Step 3/4] no nested shares, no blank names");
    a.put_private("outer/docs2/n.txt", b"n").await;
    a.ok(
        "POST",
        "/api/shares",
        Some(json!({"from_path": "outer/docs2"})),
    )
    .await;
    let (s, _) = a
        .json("POST", "/api/shares", Some(json!({"from_path": "outer"})))
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = a
        .json("POST", "/api/shares", Some(json!({"name": "   "})))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = a
        .json(
            "PATCH",
            &format!("/api/shares/{unit}"),
            Some(json!({"name": "   "})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(a.units().await.len(), 2);
    println!("[Step 4/4] the only holder is offline: a 502 that says so");
    drop(stop(a));
    let (s, v) = b
        .json(
            "POST",
            &format!("/api/shares/{unit}/files/{fid}/fetch"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::BAD_GATEWAY);
    let msg = v["error"].as_str().unwrap_or_default();
    assert!(msg.contains("online"), "{v}");
    let (s, v) = b
        .json("GET", &format!("/api/nodes/{id_a}/files/public"), None)
        .await;
    assert_eq!(s, StatusCode::BAD_GATEWAY);
    let msg = v["error"].as_str().unwrap_or_default();
    assert!(!msg.is_empty() && msg != "internal error", "{v}");
}

#[tokio::test]
async fn chat_node_fetches_missing_shared_and_public_files_and_denies_non_member() {
    let (a, b, c) = trio().await;
    let (id_a, id_b, id_c) = (a.id().await, b.id().await, c.id().await);
    let (unit, fid) = share_docs(&a, &b).await;

    // Beta does not hold a.txt yet; Gamma is NOT a member of the share unit.
    assert_eq!(b.content(&unit, &fid).await, None);

    // Non-member Gamma cannot trigger fetch on Alpha or Beta through the tunnel.
    let (s, _) = c
        .json(
            "POST",
            &format!("/api/nodes/{id_a}/shares/{unit}/files/{fid}/fetch"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = c
        .json(
            "POST",
            &format!("/api/nodes/{id_b}/shares/{unit}/files/{fid}/fetch"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Alpha triggers fetch on Beta through the node proxy -> Beta fetches directly from Alpha.
    let (s, _) = a
        .json(
            "POST",
            &format!("/api/nodes/{id_b}/shares/{unit}/files/{fid}/fetch"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(b.content(&unit, &fid).await.unwrap(), b"hello");

    // Public file on Gamma only: Alpha tells Beta to fetch it directly from Gamma.
    c.upload("/api/files/public", "gamma-only.txt", b"from-gamma")
        .await;
    let (s, _) = a
        .json(
            "POST",
            &format!("/api/nodes/{id_b}/files/public/fetch"),
            Some(json!({"path": "gamma-only.txt", "from": [id_c]})),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, raw) = b
        .raw("GET", "/api/files/public/content?path=gamma-only.txt")
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(raw, b"from-gamma");

    // When Gamma is offline, fetching a Gamma-only file on Beta returns 502.
    c.upload("/api/files/public", "offline-only.txt", b"gone")
        .await;
    drop(stop(c));
    let (s, _) = a
        .json(
            "POST",
            &format!("/api/nodes/{id_b}/files/public/fetch"),
            Some(json!({"path": "offline-only.txt", "from": [id_c]})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn non_member_full_device_cannot_read_shared_file_via_private_content_tunnel() {
    let (a, b, c) = trio().await;
    let (id_a, id_b) = (a.id().await, b.id().await);
    let (unit, fid) = share_docs(&a, &b).await;
    fetch(&b, &unit, &fid).await;

    // Gamma is `full` in the network, but NOT a member of `unit`.
    // Requesting /files/private/content?path=<shared file path> on member nodes must return 404,
    // never decrypting and serving the shared file.
    let (sa, ba) = c
        .raw(
            "GET",
            &format!("/api/nodes/{id_a}/files/private/content?path=docs/a.txt"),
        )
        .await;
    assert_eq!(sa, StatusCode::NOT_FOUND, "alpha leaked: {ba:?}");
    let (sb, bb) = c
        .raw(
            "GET",
            &format!("/api/nodes/{id_b}/files/private/content?path=docs/a.txt"),
        )
        .await;
    assert_eq!(sb, StatusCode::NOT_FOUND, "beta leaked: {bb:?}");
}

#[tokio::test]
async fn non_member_full_device_cannot_attach_unit_in_tunneled_thread_message() {
    let (a, b, c) = trio().await;
    let id_a = a.id().await;
    let (unit, fid) = share_docs(&a, &b).await;

    let thread = a
        .ok(
            "POST",
            "/api/threads",
            Some(json!({"provider": "ollama", "space": "private", "model": "m"})),
        )
        .await;
    let tid = thread["id"].as_str().unwrap();

    // Non-member Gamma posts a message with {space: private, unit, file_id} to Alpha's thread:
    // must be refused with 403 and nothing stored.
    let (s, v) = c
        .json(
            "POST",
            &format!("/api/nodes/{id_a}/threads/{tid}/messages"),
            Some(json!({
                "content": "leak it",
                "attachments": [{
                    "space": "private",
                    "path": "docs/a.txt",
                    "unit": unit,
                    "file_id": fid,
                }]
            })),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "expected 403, got {s} {v}");
    let msgs = a
        .ok("GET", &format!("/api/threads/{tid}/messages"), None)
        .await;
    assert!(
        msgs.as_array().unwrap().is_empty(),
        "stored message: {msgs}"
    );

    // Unparsable JSON body through the tunnel also fails closed with 403.
    let r = c
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/nodes/{id_a}/threads/{tid}/messages"))
                .header("content-type", "application/json")
                .body(Body::from("{not-json"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let msgs = a
        .ok("GET", &format!("/api/threads/{tid}/messages"), None)
        .await;
    assert!(msgs.as_array().unwrap().is_empty());

    // Effective member Beta posts the same shared attachment to Alpha's thread: accepted.
    let r = b
        .call(
            "POST",
            &format!("/api/nodes/{id_a}/threads/{tid}/messages"),
            Some(json!({
                "content": "read unit",
                "attachments": [{
                    "space": "private",
                    "path": "docs/a.txt",
                    "unit": unit,
                    "file_id": fid,
                }]
            })),
        )
        .await;
    let status = r.status();
    assert_eq!(status, StatusCode::OK);
    let _ = r.into_body().collect().await.unwrap();
    let msgs = a
        .ok("GET", &format!("/api/threads/{tid}/messages"), None)
        .await;
    assert!(
        msgs.as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "user" && m["content"] == "read unit"),
        "expected stored message, got {msgs}"
    );
}

// ---------------------------------------------------------------- large files (#151)

fn sample(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 13 % 251) as u8).collect()
}

/// Bigger than the old 50 MB cap on share files.
const BIG: usize = 60 * 1024 * 1024 + 11;

/// Files under `root` that a stopped transfer may leave behind.
fn leftovers(root: &std::path::Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(root) else {
        return out;
    };
    for e in rd {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(leftovers(&p));
        } else if p.to_string_lossy().contains(".octo-part-")
            || p.extension().is_some_and(|x| x == "part")
        {
            out.push(p);
        }
    }
    out
}

/// The blob file named `hash` somewhere under `root`.
fn blob_file(root: &std::path::Path, hash: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(root).ok()? {
        let p = e.ok()?.path();
        if p.is_dir() {
            if let Some(f) = blob_file(&p, hash) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|n| n == hash)
            && p.parent()
                .and_then(|d| d.file_name())
                .is_some_and(|d| d == "blobs")
        {
            return Some(p);
        }
    }
    None
}

#[tokio::test]
async fn a_file_over_50_mb_in_a_shared_folder_reaches_the_other_member() {
    let (a, b) = pair_two().await;
    let (unit, _) = share_docs(&a, &b).await;
    let data = sample(BIG);
    let hash = content_hash(&data);
    println!("[Step 1/3] a uploads {BIG} bytes into the shared folder");
    a.upload(&format!("/api/shares/{unit}/files"), "big.bin", &data)
        .await;
    let e = wait_file(&b, &unit, "big.bin", |_| true).await;
    assert_eq!(e["size"], BIG as u64);
    let fid = e["file_id"].as_str().unwrap().to_string();
    println!("[Step 2/3] b gets it from a in sealed segments");
    fetch(&b, &unit, &fid).await;
    let got = b.content(&unit, &fid).await.expect("content on b");
    assert_eq!(got.len(), BIG);
    assert_eq!(content_hash(&got), hash);
    println!("[Step 3/3] stored as a chunked blob; nothing left over");
    let blob = blob_file(b.dir.path(), &hash).expect("blob on b");
    let mut head = [0u8; 8];
    std::io::Read::read_exact(&mut std::fs::File::open(&blob).unwrap(), &mut head).unwrap();
    assert_eq!(&head, b"octoSTv2");
    assert!(leftovers(a.dir.path()).is_empty());
    assert!(leftovers(b.dir.path()).is_empty());
}

#[tokio::test]
async fn a_tampered_or_cut_share_blob_never_arrives() {
    let (a, b) = pair_two().await;
    let (unit, _) = share_docs(&a, &b).await;
    let data = sample(3 * 1024 * 1024 + 5);
    let hash = content_hash(&data);
    a.upload(&format!("/api/shares/{unit}/files"), "mid.bin", &data)
        .await;
    let e = wait_file(&b, &unit, "mid.bin", |_| true).await;
    let fid = e["file_id"].as_str().unwrap().to_string();
    let blob = blob_file(a.dir.path(), &hash).expect("blob on a");
    let good = std::fs::read(&blob).unwrap();
    let uri = format!("/api/shares/{unit}/files/{fid}/fetch");

    println!("[Step 1/3] a byte flipped in a's blob: b's Get fails");
    let mut bad = good.clone();
    let mid = bad.len() / 2;
    bad[mid] ^= 0x40;
    std::fs::write(&blob, &bad).unwrap();
    let (s, _) = b.json("POST", &uri, None).await;
    assert!(!s.is_success(), "tampered blob accepted: {s}");
    assert_eq!(b.content(&unit, &fid).await, None);

    println!("[Step 2/3] a's blob cut short: b's Get fails");
    std::fs::write(&blob, &good[..good.len() - 1000]).unwrap();
    let (s, _) = b.json("POST", &uri, None).await;
    assert!(!s.is_success(), "cut blob accepted: {s}");
    assert_eq!(b.content(&unit, &fid).await, None);
    assert!(blob_file(b.dir.path(), &hash).is_none());
    assert!(leftovers(b.dir.path()).is_empty());

    println!("[Step 3/3] the intact blob arrives");
    std::fs::write(&blob, &good).unwrap();
    fetch(&b, &unit, &fid).await;
    assert_eq!(b.content(&unit, &fid).await.unwrap(), data);
}
