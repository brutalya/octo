//! Node-side transfers: a device pulls a file straight from the holder (no browser relay),
//! streamed to a temp file with progress, cancellable, and failing with a reason.
#![cfg(unix)] // uses tests/fixtures/fake_cli.sh
use axum::Router;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use octo_core::{Config, Hub};
use octo_net::relay::{Relay, router};
use octo_server::node::{Node, NodeOpts};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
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

const B: &str = "XBOUNDARYX";

fn multipart(name: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "--{B}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(format!("\r\n--{B}--\r\n").as_bytes());
    out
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

    async fn raw(&self, uri: &str) -> (StatusCode, Vec<u8>) {
        let r = self.call("GET", uri, None).await;
        let s = r.status();
        (
            s,
            r.into_body().collect().await.unwrap().to_bytes().to_vec(),
        )
    }

    async fn upload_to(&self, uri: &str, name: &str, data: &[u8]) -> StatusCode {
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", format!("multipart/form-data; boundary={B}"))
            .body(Body::from(multipart(name, data)))
            .unwrap();
        let r = self.app.clone().oneshot(req).await.unwrap();
        r.status()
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

/// A TCP proxy before the relay whose connections can be cut and refused for a while.
struct Wire {
    url: String,
    up: tokio::sync::watch::Sender<bool>,
}

async fn wire(relay_url: &str) -> Wire {
    let to = relay_url
        .trim_start_matches("ws://")
        .trim_end_matches("/relay")
        .to_string();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/relay", l.local_addr().unwrap());
    let (up, state) = tokio::sync::watch::channel(true);
    tokio::spawn(async move {
        while let Ok((mut c, _)) = l.accept().await {
            let (to, mut state) = (to.clone(), state.clone());
            tokio::spawn(async move {
                if !*state.borrow() {
                    return;
                }
                let mut s = tokio::net::TcpStream::connect(to).await.unwrap();
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut c, &mut s) => {}
                    _ = state.wait_for(|up| !*up) => {}
                }
            });
        }
    });
    Wire { url, up }
}

/// Two paired devices; the first reaches the relay through a [`Wire`].
async fn two_wired(full: bool, resume_wait: Duration) -> (N, N, String, Wire) {
    let url = relay().await;
    let w = wire(&url).await;
    let opts = NodeOpts {
        connect_timeout: Duration::from_millis(1500),
        resume_wait,
        ..Default::default()
    };
    let a = start_with(&w.url, "alpha", opts).await;
    let b = start(&url, "beta").await;
    pair(&a, &b, full).await;
    let id_b = b.id().await;
    (a, b, id_b, w)
}

impl N {
    /// Waits until a transfer has moved some bytes, and returns how many.
    async fn moving(&self, id: &str) -> u64 {
        for _ in 0..1000 {
            let t = self.transfer(id).await;
            assert_eq!(t["reason"], Value::Null, "{t}");
            let done = t["bytes_done"].as_u64().unwrap_or(0);
            if done > 0 {
                return done;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("transfer {id} never moved");
    }
}

async fn two(full: bool) -> (N, N, String) {
    let url = relay().await;
    let a = start(&url, "alpha").await;
    let b = start(&url, "beta").await;
    pair(&a, &b, full).await;
    let id_b = b.id().await;
    (a, b, id_b)
}

fn sample(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 13 % 251) as u8).collect()
}

const BIG: usize = 60 * 1024 * 1024 + 11;

fn leftovers(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(root) else {
        return out;
    };
    for e in rd {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(leftovers(&p));
        } else if p
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains(".octo-part-")
            || p.extension().is_some_and(|x| x == "part")
        {
            out.push(p);
        }
    }
    out
}

async fn fetch(a: &N, body: Value) -> String {
    let (s, v) = a.json("POST", "/api/files/fetch", Some(body)).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    v["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn a_file_over_50_mb_is_pulled_node_side_with_progress_reaching_the_total() {
    let (a, b, id_b) = two(false).await;
    let data = sample(BIG);
    assert_eq!(
        b.upload_to("/api/files/public?path=media", "big.bin", &data)
            .await,
        StatusCode::OK
    );
    let id = fetch(
        &a,
        json!({"space": "public", "path": "media/big.bin", "from": [id_b]}),
    )
    .await;
    let seen = a.settle(&id).await;
    let last = seen.last().unwrap();
    assert_eq!(last["state"], "done", "{last}");
    assert_eq!(last["total"], BIG as u64);
    assert_eq!(last["bytes_done"], BIG as u64);
    assert_eq!(last["path"], "media/big.bin");
    assert_eq!(last["space"], "public");
    assert_eq!(last["from"], id_b.as_str());
    assert_eq!(last["from_name"], "beta");
    // progress only goes up and never past the total
    let done: Vec<u64> = seen
        .iter()
        .map(|t| t["bytes_done"].as_u64().unwrap())
        .collect();
    assert!(done.windows(2).all(|w| w[0] <= w[1]), "{done:?}");
    assert!(done.iter().all(|d| *d <= BIG as u64));
    let (s, got) = a.raw("/api/files/public/content?path=media/big.bin").await;
    assert_eq!(s, StatusCode::OK);
    assert!(got == data, "the content arrives intact");
    assert_eq!(leftovers(a.dir.path()), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn move_to_private_pulls_a_public_file_into_the_private_space() {
    let (a, b, id_b) = two(false).await;
    let data = sample(300_000);
    b.upload_to("/api/files/public", "doc.pdf", &data).await;
    let id = fetch(
        &a,
        json!({"space": "public", "path": "doc.pdf", "from": [id_b],
               "to_space": "private", "to_path": "doc (2).pdf"}),
    )
    .await;
    let last = a.settle(&id).await.pop().unwrap();
    assert_eq!(last["state"], "done", "{last}");
    let (s, got) = a.raw("/api/files/private/content?path=doc%20(2).pdf").await;
    assert_eq!(s, StatusCode::OK);
    assert!(got == data);
    let (s, _) = a.raw("/api/files/public/content?path=doc.pdf").await;
    assert_eq!(s, StatusCode::NOT_FOUND, "nothing lands in Public");
}

#[tokio::test]
async fn a_public_file_here_moves_into_private_with_progress() {
    // Move to Private of a file this device holds: copied here, never through the browser.
    let (a, _b, _) = two(false).await;
    let id_a = a.id().await;
    let data = sample(BIG);
    a.upload_to("/api/files/public?path=media", "big.bin", &data)
        .await;
    let id = fetch(
        &a,
        json!({"space": "public", "path": "media/big.bin", "from": [id_a],
               "to_space": "private", "to_path": "media/big.bin"}),
    )
    .await;
    let last = a.settle(&id).await.pop().unwrap();
    assert_eq!(last["state"], "done", "{last}");
    assert_eq!(last["total"], BIG as u64);
    assert_eq!(last["bytes_done"], BIG as u64);
    assert_eq!(last["from"], id_a.as_str());
    let (s, got) = a.raw("/api/files/private/content?path=media/big.bin").await;
    assert_eq!(s, StatusCode::OK);
    assert!(got == data, "the content arrives intact");
    let (s, _) = a.raw("/api/files/public/content?path=media/big.bin").await;
    assert_eq!(s, StatusCode::OK, "the caller removes the Public copy");
    assert_eq!(leftovers(a.dir.path()), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn private_files_are_pulled_only_from_a_full_trust_device() {
    // b trusts a fully (it may read b's Private), but a holds b as a public device: a
    // never pulls Private data from it.
    let (a, b, id_b) = two(false).await;
    b.upload_to("/api/files/private", "secret.txt", b"secret")
        .await;
    let (s, v) = a
        .json(
            "POST",
            "/api/files/fetch",
            Some(json!({"space": "private", "path": "secret.txt", "from": [id_b]})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(a.transfers().await.is_empty());

    let (a, b, id_b) = two(true).await;
    b.upload_to("/api/files/private", "secret.txt", b"secret")
        .await;
    let id = fetch(
        &a,
        json!({"space": "private", "path": "secret.txt", "from": [id_b]}),
    )
    .await;
    assert_eq!(a.settle(&id).await.pop().unwrap()["state"], "done");
    let (_, got) = a.raw("/api/files/private/content?path=secret.txt").await;
    assert_eq!(got, b"secret");
}

#[tokio::test]
async fn private_files_never_land_in_public() {
    let (a, b, id_b) = two(true).await;
    let id_a = a.id().await;
    b.upload_to("/api/files/private", "secret.txt", b"secret")
        .await;
    a.upload_to("/api/files/private", "mine.txt", b"mine").await;
    for (path, from) in [("secret.txt", &id_b), ("mine.txt", &id_a)] {
        let (s, v) = a
            .json(
                "POST",
                "/api/files/fetch",
                Some(json!({"space": "private", "path": path, "from": [from],
                            "to_space": "public", "to_path": path})),
            )
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{path}: {v}");
        let (s, _) = a
            .raw(&format!("/api/files/public/content?path={path}"))
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
    }
    assert!(a.transfers().await.is_empty());
}

#[tokio::test]
async fn a_cut_transfer_goes_on_where_it_stopped() {
    for space in ["public", "private"] {
        let (a, b, id_b, w) = two_wired(true, Duration::from_secs(60)).await;
        let data = sample(BIG);
        let s = b
            .upload_to(&format!("/api/files/{space}"), "big.bin", &data)
            .await;
        assert!(s.is_success());
        let id = fetch(
            &a,
            json!({"space": space, "path": "big.bin", "from": [id_b]}),
        )
        .await;
        a.moving(&id).await;
        w.up.send_replace(false);
        tokio::time::sleep(Duration::from_secs(3)).await;
        let cut = a.transfer(&id).await;
        assert_eq!(cut["state"], "running", "it waits: {cut}");
        let before = cut["bytes_done"].as_u64().unwrap();
        assert!(before > 0 && before < BIG as u64, "cut on the way: {cut}");
        w.up.send_replace(true);
        let seen = a.settle(&id).await;
        assert_eq!(seen.last().unwrap()["state"], "done", "{:?}", seen.last());
        assert!(
            seen.iter()
                .all(|t| t["bytes_done"].as_u64().unwrap() >= before),
            "{space}: it never starts over"
        );
        let (_, got) = a
            .raw(&format!("/api/files/{space}/content?path=big.bin"))
            .await;
        assert!(got == data, "{space}: the file is whole");
        assert_eq!(leftovers(a.dir.path()), Vec::<PathBuf>::new());
    }
}

#[tokio::test]
async fn a_cut_transfer_never_joins_two_versions_of_a_file() {
    for space in ["private", "public"] {
        let (a, b, id_b, w) = two_wired(true, Duration::from_secs(60)).await;
        let uri = format!("/api/files/{space}");
        let old = sample(BIG);
        b.upload_to(&uri, "big.bin", &old).await;
        let id = fetch(
            &a,
            json!({"space": space, "path": "big.bin", "from": [id_b]}),
        )
        .await;
        a.moving(&id).await;
        w.up.send_replace(false);
        tokio::time::sleep(Duration::from_secs(1)).await;
        let r = b.call("DELETE", &format!("{uri}?path=big.bin"), None).await;
        assert!(r.status().is_success());
        let new = vec![7; BIG];
        assert!(b.upload_to(&uri, "big.bin", &new).await.is_success());
        w.up.send_replace(true);
        let last = a.settle(&id).await.pop().unwrap();
        let (s, got) = a.raw(&format!("{uri}/content?path=big.bin")).await;
        // the version asked for is still kept on beta, so it comes whole
        assert_eq!(last["state"], "done", "{space}: {last}");
        assert!(
            // listed, or not yet, but the new version was not asked for
            [StatusCode::NOT_FOUND, StatusCode::CONFLICT].contains(&s) || got == old || got == new,
            "{space}: {s} {} bytes {:?}",
            got.len(),
            String::from_utf8_lossy(&got[..got.len().min(200)])
        );
        assert_eq!(leftovers(a.dir.path()), Vec::<PathBuf>::new());
    }
}

#[tokio::test]
async fn a_transfer_waiting_for_its_holder_can_be_cancelled() {
    let (a, b, id_b, w) = two_wired(false, Duration::from_secs(60)).await;
    b.upload_to("/api/files/public", "big.bin", &sample(BIG))
        .await;
    let id = fetch(
        &a,
        json!({"space": "public", "path": "big.bin", "from": [id_b]}),
    )
    .await;
    a.moving(&id).await;
    w.up.send_replace(false);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let r = a
        .call("DELETE", &format!("/api/transfers/{id}"), None)
        .await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let last = tokio::time::timeout(Duration::from_secs(5), a.settle(&id))
        .await
        .expect("cancelled at once")
        .pop()
        .unwrap();
    assert_eq!(last["state"], "cancelled", "{last}");
    assert_eq!(leftovers(a.dir.path()), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn a_transfer_waiting_for_its_holder_gives_way_to_a_move_of_the_public_folder() {
    let (a, b, id_b, w) = two_wired(false, Duration::from_secs(60)).await;
    b.upload_to("/api/files/public", "big.bin", &sample(BIG))
        .await;
    let id = fetch(
        &a,
        json!({"space": "public", "path": "big.bin", "from": [id_b]}),
    )
    .await;
    a.moving(&id).await;
    w.up.send_replace(false);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let files = a.hub.files().clone();
    let frozen = tokio::task::spawn_blocking(move || files.set_public_moving(true));
    tokio::time::timeout(Duration::from_secs(5), frozen)
        .await
        .expect("the move does not wait for the holder")
        .unwrap();
    let last = a.settle(&id).await.pop().unwrap();
    assert_eq!(last["state"], "failed", "{last}");
}

#[tokio::test]
async fn a_holder_that_cannot_read_on_ends_the_transfer() {
    let (a, b, id_b, _w) = two_wired(true, Duration::from_secs(3)).await;
    b.upload_to("/api/files/private", "big.bin", &sample(BIG))
        .await;
    // One damaged byte in the middle of the encrypted file.
    let mut dirs = vec![b.dir.path().to_path_buf()];
    let mut blob = None;
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            if e.path().is_dir() {
                dirs.push(e.path());
            } else if e.metadata().unwrap().len() > BIG as u64 {
                blob = Some(e.path());
            }
        }
    }
    let blob = blob.expect("the encrypted file");
    let mut raw = std::fs::read(&blob).unwrap();
    raw[BIG / 2] ^= 1;
    std::fs::write(&blob, raw).unwrap();
    let id = fetch(
        &a,
        json!({"space": "private", "path": "big.bin", "from": [id_b]}),
    )
    .await;
    let last = tokio::time::timeout(Duration::from_secs(25), a.settle(&id))
        .await
        .expect("it does not ask for ever")
        .pop()
        .unwrap();
    assert_eq!(last["state"], "failed", "{last}");
    assert_eq!(leftovers(a.dir.path()), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn only_a_resume_of_the_same_version_gets_the_rest() {
    let (a, _b, _) = two(false).await;
    let data = sample(300_000);
    for space in ["public", "private"] {
        a.upload_to(&format!("/api/files/{space}"), "f.bin", &data)
            .await;
        let get = |range: Option<(&'static str, String)>| {
            let mut b = Request::builder().uri(format!("/api/files/{space}/content?path=f.bin"));
            if let Some((r, tag)) = range {
                b = b.header("range", r).header("if-range", tag);
            }
            a.app.clone().oneshot(b.body(Body::empty()).unwrap())
        };
        let tag = get(None).await.unwrap().headers()["etag"]
            .to_str()
            .unwrap()
            .to_string();
        let r = get(Some(("bytes=70001-", tag.clone()))).await.unwrap();
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.headers()["content-range"], "bytes 70001-299999/300000");
        assert_eq!(r.headers()["content-length"], "229999");
        let rest = r.into_body().collect().await.unwrap().to_bytes();
        assert!(rest[..] == data[70_001..], "{space}");
        for (range, tag) in [
            ("bytes=70001-", "\"other\"".to_string()),
            ("bytes=300000-", tag.clone()),
            ("bytes=1-5", tag),
        ] {
            let r = get(Some((range, tag))).await.unwrap();
            assert_eq!(r.status(), StatusCode::OK, "{range}");
            let all = r.into_body().collect().await.unwrap().to_bytes();
            assert!(all[..] == data[..], "{space} {range}");
        }
    }
}

#[tokio::test]
async fn an_interrupted_transfer_ends_failed_with_a_reason_and_leaves_nothing() {
    let (a, b, id_b, _wire) = two_wired(false, Duration::from_secs(1)).await;
    b.upload_to("/api/files/public", "big.bin", &sample(BIG))
        .await;
    let id = fetch(
        &a,
        json!({"space": "public", "path": "big.bin", "from": [id_b]}),
    )
    .await;
    // wait until bytes flow, then the holder goes away
    for _ in 0..400 {
        if a.transfer(&id).await["bytes_done"].as_u64().unwrap_or(0) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(b);
    let last = a.settle(&id).await.pop().unwrap();
    assert_eq!(last["state"], "failed", "{last}");
    let done = last["bytes_done"].as_u64().unwrap();
    assert!(done > 0 && done < BIG as u64, "{last}");
    assert_eq!(last["total"], BIG as u64);
    assert_eq!(last["reason"], "beta went offline", "{last}");
    let (s, _) = a.raw("/api/files/public/content?path=big.bin").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(
        leftovers(a.dir.path()).is_empty(),
        "the partial file is removed"
    );
}

#[tokio::test]
async fn a_transfer_can_be_cancelled() {
    let (a, b, id_b) = two(false).await;
    b.upload_to("/api/files/public", "big.bin", &sample(BIG))
        .await;
    let id = fetch(
        &a,
        json!({"space": "public", "path": "big.bin", "from": [id_b]}),
    )
    .await;
    let r = a
        .call("DELETE", &format!("/api/transfers/{id}"), None)
        .await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let last = a.settle(&id).await.pop().unwrap();
    assert_eq!(last["state"], "cancelled", "{last}");
    let (s, _) = a.raw("/api/files/public/content?path=big.bin").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(leftovers(a.dir.path()), Vec::<PathBuf>::new());
    let r = a.call("DELETE", "/api/transfers/nope", None).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn transfers_run_one_at_a_time_and_the_rest_wait() {
    let (a, b, id_b) = two(false).await;
    for n in ["one.bin", "two.bin", "three.bin"] {
        b.upload_to("/api/files/public", n, &sample(5 * 1024 * 1024))
            .await;
    }
    let mut ids = vec![];
    for n in ["one.bin", "two.bin", "three.bin"] {
        ids.push(fetch(&a, json!({"space": "public", "path": n, "from": [id_b]})).await);
    }
    let states: Vec<String> = a
        .transfers()
        .await
        .iter()
        .map(|t| t["state"].as_str().unwrap().to_string())
        .collect();
    assert!(
        states.iter().filter(|s| *s == "running").count() <= 1,
        "{states:?}"
    );
    for id in &ids {
        assert_eq!(a.settle(id).await.pop().unwrap()["state"], "done");
    }
}

#[tokio::test]
async fn a_file_already_here_or_from_nowhere_is_refused() {
    let (a, b, id_b) = two(false).await;
    a.upload_to("/api/files/public", "here.txt", b"mine").await;
    b.upload_to("/api/files/public", "here.txt", b"theirs")
        .await;
    let (s, _) = a
        .json(
            "POST",
            "/api/files/fetch",
            Some(json!({"space": "public", "path": "here.txt", "from": [id_b]})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = a
        .json(
            "POST",
            "/api/files/fetch",
            Some(json!({"space": "public", "path": "../x", "from": [id_b]})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // a missing file on the holder fails with the holder's answer
    let id = fetch(
        &a,
        json!({"space": "public", "path": "missing.txt", "from": [id_b]}),
    )
    .await;
    let last = a.settle(&id).await.pop().unwrap();
    assert_eq!(last["state"], "failed");
    assert_eq!(last["reason"], "not found on beta", "{last}");
}

#[tokio::test]
async fn an_upload_over_50_mb_streams_through_the_tunnel() {
    let (a, b, id_b) = two(false).await;
    let data = sample(BIG);
    let s = a
        .upload_to(&format!("/api/nodes/{id_b}/files/public"), "via.bin", &data)
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, got) = b.raw("/api/files/public/content?path=via.bin").await;
    assert_eq!(s, StatusCode::OK);
    assert!(got == data);
    // and back through the tunnel, with its length
    let r = a
        .call(
            "GET",
            &format!("/api/nodes/{id_b}/files/public/content?path=via.bin"),
            None,
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let got = r.into_body().collect().await.unwrap().to_bytes();
    assert!(got == data);
}

#[tokio::test]
async fn a_holder_without_the_file_is_skipped_for_the_next_one() {
    // beta answers 404; this device has it, so the transfer goes on and lands.
    let (a, _b, id_b) = two(false).await;
    let id_a = a.id().await;
    a.upload_to("/api/files/public", "doc.txt", b"here").await;
    let id = fetch(
        &a,
        json!({"space": "public", "path": "doc.txt", "from": [id_b, id_a],
               "to_space": "private", "to_path": "doc.txt"}),
    )
    .await;
    let last = a.settle(&id).await.pop().unwrap();
    assert_eq!(last["state"], "done", "{last}");
    assert_eq!(last["from"], id_a.as_str());
    let (_, got) = a.raw("/api/files/private/content?path=doc.txt").await;
    assert_eq!(got, b"here");
}

#[tokio::test]
async fn an_upload_through_the_tunnel_waits_for_a_slow_answer() {
    // The answer comes only once the target has stored the file (fsync of a large file can
    // take long); that wait is not bounded by the short answer timeout of other requests.
    let url = relay().await;
    let opts = NodeOpts {
        connect_timeout: Duration::from_millis(1500),
        answer_timeout: Duration::from_millis(1),
        ..Default::default()
    };
    let a = start_with(&url, "alpha", opts).await;
    let b = start(&url, "beta").await;
    pair(&a, &b, true).await;
    let id_b = b.id().await;
    let data = sample(8 * 1024 * 1024);
    for name in ["one.bin", "two.bin"] {
        let s = a
            .upload_to(&format!("/api/nodes/{id_b}/files/private"), name, &data)
            .await;
        assert_eq!(s, StatusCode::OK, "{name}");
        let (_, got) = b
            .raw(&format!("/api/files/private/content?path={name}"))
            .await;
        assert!(got == data, "{name}");
    }
}

#[tokio::test]
async fn a_transfer_into_public_during_a_move_fails_with_the_move_as_reason() {
    eprintln!("[Step 1/3] alpha's Public folder is moving: a new pull into Public is refused");
    let (a, b, id_b) = two(false).await;
    b.upload_to("/api/files/public", "big.bin", &sample(BIG))
        .await;
    a.hub.files().set_public_moving(true);
    let (s, v) = a
        .json(
            "POST",
            "/api/files/fetch",
            Some(json!({"space": "public", "path": "big.bin", "from": [id_b]})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"], "Public folder is moving");
    assert!(a.transfers().await.is_empty());
    a.hub.files().set_public_moving(false);

    eprintln!("[Step 2/3] a pull already running when a move starts ends failed, saying why");
    let id = fetch(
        &a,
        json!({"space": "public", "path": "big.bin", "from": [id_b]}),
    )
    .await;
    for _ in 0..400 {
        if a.transfer(&id).await["bytes_done"].as_u64().unwrap_or(0) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let files = a.hub.files().clone();
    tokio::task::spawn_blocking(move || files.set_public_moving(true))
        .await
        .unwrap();
    let last = a.settle(&id).await.pop().unwrap();
    assert_eq!(last["state"], "failed", "{last}");
    assert_eq!(last["reason"], "Public folder is moving", "{last}");

    eprintln!("[Step 3/3] nothing of it is left in the folder being moved");
    a.hub.files().set_public_moving(false);
    let (s, _) = a.raw("/api/files/public/content?path=big.bin").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(leftovers(a.dir.path()), Vec::<PathBuf>::new());
}
