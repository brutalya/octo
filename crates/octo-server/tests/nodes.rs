#![cfg(unix)] // uses tests/fixtures/fake_cli.sh
#[path = "../../octo-ssh/tests/common/mod.rs"]
mod ssh;
mod web;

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
    token: Option<String>,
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

/// A pairing peer that vanished is given up after this in tests (production: one minute).
const PAIR_GRACE: Duration = Duration::from_secs(3);

async fn start(relay_url: &str, name: &str, token: Option<&str>, seed: Option<&str>) -> N {
    let opts = NodeOpts {
        pair_grace: PAIR_GRACE,
        ..Default::default()
    };
    start_opts(relay_url, name, token, seed, opts).await
}

async fn start_opts(
    relay_url: &str,
    name: &str,
    token: Option<&str>,
    seed: Option<&str>,
    opts: NodeOpts,
) -> N {
    let dir = tempfile::tempdir().unwrap();
    if let Some(m) = seed {
        std::fs::write(dir.path().join("membership.json"), m).unwrap();
    }
    let cfg = Config {
        data_dir: dir.path().to_path_buf(),
        claude_bin: fake(),
        agy_bin: fake(),
        openrouter_base: String::new(),
        ..Config::new(None)
    };
    let node_id = octo_server::node::node_id(dir.path()).unwrap();
    let hub = Arc::new(Hub::new(cfg, &node_id).unwrap());
    let node = Node::start(
        hub.clone(),
        dir.path(),
        NodeOpts {
            connect_timeout: Duration::from_millis(1500),
            ..opts
        },
    )
    .unwrap();
    let app = octo_server::app(
        hub.clone(),
        octo_server::AppConfig {
            node: Some(node.clone()),
            token: token.map(str::to_string),
            ..Default::default()
        },
    );
    let n = N {
        app,
        hub,
        _node: node,
        dir,
        token: token.map(str::to_string),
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
        if let Some(t) = &self.token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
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

    async fn pending(&self) -> Value {
        for _ in 0..100 {
            let (s, v) = self.json("GET", "/api/pairing/pending", None).await;
            if s == StatusCode::OK {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no pending pairing");
    }
}

/// Runs the pairing a -> b through the API; `trust` is the host's choice (None = no body).
async fn pair_nodes(a: &N, b: &N, trust: Option<bool>) {
    pair_nodes_agents(a, b, trust, None, None).await;
}

/// Like [`pair_nodes`]; `host_agents` / `join_agents` are the `allow_agents` each side sends.
async fn pair_nodes_agents(
    a: &N,
    b: &N,
    trust: Option<bool>,
    host_agents: Option<bool>,
    join_agents: Option<bool>,
) {
    let (s, inv) = a.json("POST", "/api/pairing/invite", None).await;
    assert_eq!(s, StatusCode::OK, "{inv}");
    assert!(inv["expires_at"].as_u64().unwrap() > 0);
    let code = inv["code"].as_str().unwrap().to_string();
    // The joiner introduces itself with its own name, as the UI does.
    let name = b.json("GET", "/api/settings", None).await.1["node_name"].clone();
    let (s, _) = b
        .json(
            "POST",
            "/api/pairing/join",
            Some(json!({"code": code, "name": name})),
        )
        .await;
    assert!(s.is_success());
    let (pa, pb) = (a.pending().await, b.pending().await);
    assert_eq!(pa["sas"], pb["sas"]);
    assert_eq!(pa["sas"].as_str().unwrap().len(), 6);
    assert_eq!(pa["peer_name"], name);
    // Busy while a pairing is in flight.
    let (s, _) = a.json("POST", "/api/pairing/invite", None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let mut body = serde_json::Map::new();
    if let Some(t) = trust {
        body.insert("trust_private".into(), json!(t));
    }
    if let Some(g) = host_agents {
        body.insert("allow_agents".into(), json!(g));
    }
    let body = (!body.is_empty()).then_some(Value::Object(body));
    assert!(
        a.call("POST", "/api/pairing/confirm", body)
            .await
            .status()
            .is_success()
    );
    let body = join_agents.map(|g| json!({"allow_agents": g}));
    assert!(
        b.call("POST", "/api/pairing/confirm", body)
            .await
            .status()
            .is_success()
    );
}

async fn wait_online(a: &N, id: &str) {
    for _ in 0..100 {
        let (_, v) = a.json("GET", "/api/nodes", None).await;
        let v = v.as_array().unwrap().clone();
        if v.iter().any(|n| n["node_id"] == id && n["online"] == true) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("peer never online");
}

/// Pairs b into a's network through the API. Returns (a, b).
async fn paired(tok_a: Option<&str>, tok_b: Option<&str>) -> (N, N, String) {
    paired_trust(tok_a, tok_b, None).await
}

async fn paired_trust(
    tok_a: Option<&str>,
    tok_b: Option<&str>,
    trust: Option<bool>,
) -> (N, N, String) {
    let url = relay().await;
    let a = start(&url, "alpha", tok_a, None).await;
    let b = start(&url, "beta", tok_b, None).await;
    pair_nodes(&a, &b, trust).await;
    let id_b = b.id().await;
    wait_online(&a, &id_b).await;
    (a, b, id_b)
}

#[tokio::test]
async fn pairing_via_api_and_nodes_list() {
    let (a, b, id_b) = paired(None, None).await;
    let id_a = a.id().await;
    let (_, v) = b.json("GET", "/api/nodes", None).await;
    let v = v.as_array().unwrap();
    assert_eq!(v.len(), 2);
    let peer = v.iter().find(|n| n["node_id"] == id_a.as_str()).unwrap();
    assert_eq!(peer["name"], "alpha");
    assert_eq!(peer["is_self"], false);
    let (_, v) = a.json("GET", "/api/nodes", None).await;
    let peer = v
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["node_id"] == id_b.as_str())
        .unwrap()
        .clone();
    assert_eq!(peer["name"], "beta");
    // No pending pairing any more.
    let (s, _) = a.json("GET", "/api/pairing/pending", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    for f in ["membership.json", "keys/node.key"] {
        assert!(a.dir.path().join(f).exists(), "{f}");
    }
}

#[tokio::test]
async fn reject_ends_pairing() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    let (_, inv) = a.json("POST", "/api/pairing/invite", None).await;
    b.json(
        "POST",
        "/api/pairing/join",
        Some(json!({"code": inv["code"], "name": "beta"})),
    )
    .await;
    a.pending().await;
    assert!(
        a.call("POST", "/api/pairing/reject", None)
            .await
            .status()
            .is_success()
    );
    let (s, _) = a.json("GET", "/api/pairing/pending", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, v) = a.json("GET", "/api/nodes", None).await;
    assert_eq!(v.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn tunneled_get_threads_without_forwarding_token() {
    let (a, b, id_b) = paired(Some("ta"), Some("tb")).await;
    allow_agents(&b, &a).await;
    // b's own token is required locally...
    let r = Request::builder()
        .uri("/api/threads")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        b.app.clone().oneshot(r).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let (s, t) = b
        .json(
            "POST",
            "/api/threads",
            Some(json!({"provider": "claude", "space": "public"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    // ...but not through the tunnel (tunnel identity is the auth); a's token is not forwarded.
    let (s, v) = a
        .json("GET", &format!("/api/nodes/{id_b}/threads"), None)
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_eq!(v[0]["id"], t["id"]);
    // a's own list is empty.
    let (_, mine) = a.json("GET", "/api/threads", None).await;
    assert_eq!(mine.as_array().unwrap().len(), 0);
    // Query string and POST body survive.
    let (s, q) = a
        .json(
            "GET",
            &format!("/api/nodes/{id_b}/import/claude/sessions?q=zzz"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{q}");
    let (s, _) = a
        .json(
            "POST",
            &format!("/api/nodes/{id_b}/threads"),
            Some(json!({"provider": "claude", "space": "public"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let (_, v) = b.json("GET", "/api/threads", None).await;
    assert_eq!(v.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn tunneled_sse_streams_incrementally() {
    let (a, b, id_b) = paired(None, None).await;
    allow_agents(&b, &a).await;
    let (_, t) = b
        .json(
            "POST",
            "/api/threads",
            Some(json!({"provider": "claude", "space": "public"})),
        )
        .await;
    let tid = t["id"].as_str().unwrap();
    let mut r = a
        .call(
            "POST",
            &format!("/api/nodes/{id_b}/threads/{tid}/messages"),
            Some(json!({"content": "SLOW"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-type"], "text/event-stream");
    // The fake CLI emits one line and then hangs: this frame must arrive before the run ends.
    let frame = tokio::time::timeout(Duration::from_secs(5), r.body_mut().frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut body = String::from_utf8_lossy(frame.data_ref().unwrap()).to_string();
    assert!(body.contains("event:"), "{body}");
    // Cancel through the tunnel; the stream then finishes.
    let (s, _) = a
        .json(
            "POST",
            &format!("/api/nodes/{id_b}/threads/{tid}/cancel"),
            None,
        )
        .await;
    assert!(s.is_success());
    body += &String::from_utf8_lossy(
        &tokio::time::timeout(Duration::from_secs(10), r.into_body().collect())
            .await
            .unwrap()
            .unwrap()
            .to_bytes(),
    );
    assert!(body.contains("event: session"), "{body}");
}

#[tokio::test]
async fn run_state_through_the_tunnel_outlives_the_stream() {
    let (a, b, id_b) = paired(None, None).await;
    allow_agents(&b, &a).await;
    let (_, t) = b
        .json(
            "POST",
            "/api/threads",
            Some(json!({"provider": "claude", "space": "public"})),
        )
        .await;
    let tid = t["id"].as_str().unwrap();
    let run = format!("/api/nodes/{id_b}/threads/{tid}/run");
    eprintln!("[Step 1/3] a starts a slow run on b, then drops its stream (app in background)");
    let mut r = a
        .call(
            "POST",
            &format!("/api/nodes/{id_b}/threads/{tid}/messages"),
            Some(json!({"content": "SLOW"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(5), r.body_mut().frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    drop(r);
    eprintln!("[Step 2/3] a asks b for the run state: still running on b");
    let (s, v) = a.json("GET", &run, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!({"running": true}));
    eprintln!("[Step 3/3] cancelled through the tunnel: not running");
    a.json(
        "POST",
        &format!("/api/nodes/{id_b}/threads/{tid}/cancel"),
        None,
    )
    .await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let (_, v) = a.json("GET", &run, None).await;
        if v == json!({"running": false}) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "still running: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn tunneled_sse_ends_with_an_error_when_the_peer_goes_offline() {
    let (a, b, id_b) = paired(None, None).await;
    allow_agents(&b, &a).await;
    let (_, t) = b
        .json(
            "POST",
            "/api/threads",
            Some(json!({"provider": "claude", "space": "public"})),
        )
        .await;
    let tid = t["id"].as_str().unwrap();
    eprintln!("[Step 1/3] a starts a slow run on b through the tunnel");
    let mut r = a
        .call(
            "POST",
            &format!("/api/nodes/{id_b}/threads/{tid}/messages"),
            Some(json!({"content": "SLOW"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let frame = tokio::time::timeout(Duration::from_secs(5), r.body_mut().frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(frame.data_ref().is_some());
    eprintln!("[Step 2/3] b stops; a keeps polling the device list like the UI");
    drop(b);
    let started = std::time::Instant::now();
    let poll = async {
        loop {
            let _ = a.json("GET", "/api/nodes", None).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let rest = tokio::select! {
        r = tokio::time::timeout(Duration::from_secs(30), r.into_body().collect()) => r,
        _ = poll => unreachable!(),
    };
    let took = started.elapsed();
    eprintln!("[Step 3/3] stream ended after {took:?}");
    let body = rest
        .expect("stream still open after 30 s")
        .expect("stream ended with a transport error instead of an error event")
        .to_bytes();
    let body = String::from_utf8_lossy(&body);
    assert!(took < Duration::from_secs(20), "took {took:?}");
    assert!(body.contains("event: error"), "{body}");
    // Same shape as an agent error event: the web shows "<device> is offline".
    assert!(
        body.contains(r#"data: {"type":"error","message":"node unreachable"}"#),
        "{body}"
    );
}

#[tokio::test]
async fn tunneled_sse_ends_with_an_error_when_the_peer_goes_offline_without_polling() {
    let (a, b, id_b) = paired(None, None).await;
    allow_agents(&b, &a).await;
    let (_, t) = b
        .json(
            "POST",
            "/api/threads",
            Some(json!({"provider": "claude", "space": "public"})),
        )
        .await;
    let tid = t["id"].as_str().unwrap();
    eprintln!("[Step 1/3] a starts a slow run on b through the tunnel");
    let mut r = a
        .call(
            "POST",
            &format!("/api/nodes/{id_b}/threads/{tid}/messages"),
            Some(json!({"content": "SLOW"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let frame = tokio::time::timeout(Duration::from_secs(5), r.body_mut().frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(frame.data_ref().is_some());
    eprintln!("[Step 2/3] b stops; nothing asks a for the device list");
    drop(b);
    let started = std::time::Instant::now();
    let rest = tokio::time::timeout(Duration::from_secs(30), r.into_body().collect()).await;
    let took = started.elapsed();
    eprintln!("[Step 3/3] stream ended after {took:?}");
    let body = rest
        .expect("stream still open after 30 s")
        .expect("stream ended with a transport error instead of an error event")
        .to_bytes();
    let body = String::from_utf8_lossy(&body);
    assert!(took < Duration::from_secs(20), "took {took:?}");
    assert!(
        body.contains(r#"data: {"type":"error","message":"node unreachable"}"#),
        "{body}"
    );
}

/// Seconds until `watcher` lists `peer` with `online == want`, asking every `every` like the UI.
async fn time_until_online_is(watcher: &N, peer: &str, want: bool, every: Duration) -> Duration {
    let t = std::time::Instant::now();
    loop {
        let (_, v) = watcher.json("GET", "/api/nodes", None).await;
        let now = v
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["node_id"] == peer)
            .map(|n| n["online"] == true);
        if now == Some(want) || t.elapsed() > Duration::from_secs(40) {
            return t.elapsed();
        }
        tokio::time::sleep(every).await;
    }
}

#[tokio::test]
async fn stopped_peer_is_offline_within_15s_while_the_ui_polls() {
    // a hosts b and c; b stops right after a's and c's lists saw it online, and both keep
    // asking for the list at the web UI's pace (every 5 s).
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    let c = start(&url, "gamma", None, None).await;
    pair_nodes(&a, &b, Some(true)).await;
    let id_b = b.id().await;
    wait_online(&a, &id_b).await;
    pair_nodes(&a, &c, Some(true)).await;
    wait_online(&c, &id_b).await;
    wait_online(&a, &id_b).await;
    println!("[Step 1/3] b stops just after a fresh successful ping");
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(b);
    println!("[Step 2/3] a and c poll the device list every 5 s");
    let every = Duration::from_secs(5);
    let (on_a, on_c) = tokio::join!(
        time_until_online_is(&a, &id_b, false, every),
        time_until_online_is(&c, &id_b, false, every),
    );
    println!("[Step 3/3] offline on a after {on_a:?}, on c after {on_c:?}");
    // Polls land at 0, 5, 10, 15 s: the one at 15 s (plus the time the calls take) must
    // already see the verdict.
    let limit = Duration::from_secs(16);
    assert!(on_a < limit, "a: {on_a:?}");
    assert!(on_c < limit, "c: {on_c:?}");
}

#[tokio::test]
async fn stopped_peer_is_offline_within_15s_after_a_quiet_period() {
    // Nothing asks a for the list: b stops, and the first call comes 12 s later (the UI was
    // closed and opens again). That call, or the next ones, must say offline < 15 s after the
    // stop (testplan R1): the verdict cannot wait for a caller to start the pings.
    let (a, b, id_b) = paired(None, None).await;
    wait_online(&a, &id_b).await;
    println!("[Step 1/3] b stops while nothing polls a");
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(b);
    let stop = std::time::Instant::now();
    tokio::time::sleep(Duration::from_secs(12)).await;
    println!("[Step 2/3] the UI opens on a and polls every second");
    let offline_at = loop {
        let t = std::time::Instant::now();
        let (_, v) = a.json("GET", "/api/nodes", None).await;
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "list took {:?}",
            t.elapsed()
        );
        let online = v
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["node_id"] == id_b.as_str())
            .map(|n| n["online"] == true);
        if online == Some(false) || stop.elapsed() > Duration::from_secs(40) {
            break stop.elapsed();
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    println!("[Step 3/3] offline on a {offline_at:?} after the stop");
    assert!(offline_at < Duration::from_secs(15), "{offline_at:?}");
}

#[tokio::test]
async fn non_member_and_unknown_nodes_rejected() {
    let (a, b, _id_b) = paired(None, None).await;
    let id_a = a.id().await;
    // Unknown node id.
    let (s, _) = a
        .json("GET", "/api/nodes/aaaaaaaaaaaaaaaaaaaaaaaaaa/threads", None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = a.json("GET", "/api/nodes/!!/threads", None).await;
    assert!(s.is_client_error());
    // c knows a (copy of b's membership: a's pubkey + network key) but a does not know c.
    let seed = std::fs::read_to_string(b.dir.path().join("membership.json")).unwrap();
    let url = relay_of(&a).await;
    let c = start(&url, "gamma", None, Some(&seed)).await;
    let (s, v) = c
        .json("GET", &format!("/api/nodes/{id_a}/threads"), None)
        .await;
    assert!(s.is_server_error(), "{s} {v}");
    let (_, list) = c.json("GET", "/api/nodes", None).await;
    let peer = list
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["node_id"] == id_a.as_str())
        .unwrap()
        .clone();
    assert_eq!(peer["online"], false);
}

#[tokio::test]
async fn nodes_list_never_waits_for_a_peer_that_does_not_answer() {
    let (a, b, _id_b) = paired(None, None).await;
    let id_a = a.id().await;
    // c knows a, a does not know c: every probe c sends to a hangs until a timeout.
    let seed = std::fs::read_to_string(b.dir.path().join("membership.json")).unwrap();
    let url = relay_of(&a).await;
    let c = start(&url, "gamma", None, Some(&seed)).await;
    eprintln!("[Step 1/3] list while the peer never answers");
    let t = std::time::Instant::now();
    let (_, list) = c.json("GET", "/api/nodes", None).await;
    let took = t.elapsed();
    eprintln!("[Step 2/3] answered in {took:?}");
    assert!(
        took < Duration::from_millis(400),
        "list blocked on pings: {took:?}"
    );
    eprintln!("[Step 3/3] unknown peers are listed, offline");
    let peer = list
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["node_id"] == id_a.as_str())
        .expect("peer listed");
    assert_eq!(peer["online"], false);
}

async fn relay_of(n: &N) -> String {
    let (_, s) = n.json("GET", "/api/settings", None).await;
    s["relay_url"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn re_forwarding_is_rejected() {
    let (a, b, id_b) = paired(None, None).await;
    let id_a = a.id().await;
    // b receives /api/nodes/<a>/threads through the tunnel: it must not forward again.
    let (s, v) = a
        .json(
            "GET",
            &format!("/api/nodes/{id_b}/nodes/{id_a}/threads"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let (s, _) = a
        .json("GET", &format!("/api/nodes/{id_b}/nodes"), None)
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = a
        .json("POST", &format!("/api/nodes/{id_b}/pairing/invite"), None)
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = a
        .json("GET", &format!("/api/nodes/{id_b}/../nodes"), None)
        .await;
    assert!(s.is_client_error());
    // Nothing leaked into b's pairing state.
    let (s, _) = b.json("GET", "/api/pairing/pending", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn private_policy_enforced_on_target() {
    let (a, b, id_b) = paired(None, None).await;
    let (s, v) = a
        .json(
            "POST",
            &format!("/api/nodes/{id_b}/threads"),
            Some(json!({"provider": "claude", "space": "private"})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let (_, v) = b.json("GET", "/api/threads", None).await;
    assert_eq!(v.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn forwarding_to_self_is_local_and_not_reforwardable() {
    let (a, _b, _) = paired(None, None).await;
    let id_a = a.id().await;
    let (s, v) = a
        .json("GET", &format!("/api/nodes/{id_a}/threads"), None)
        .await;
    assert_eq!(s, StatusCode::OK);
    assert!(v.as_array().unwrap().is_empty());
    let (s, _) = a
        .json("GET", &format!("/api/nodes/{id_a}/nodes"), None)
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn tunnel_allow_list_denies_everything_else() {
    let (a, b, id_b) = paired(None, None).await;
    let denied: [(&str, &str, Option<Value>); 6] = [
        ("PATCH", "settings", Some(json!({"node_name": "evil"}))),
        ("GET", "settings", None),
        ("GET", "pairing/pending", None),
        (
            "POST",
            "pairing/join",
            Some(json!({"code": "x", "name": "y"})),
        ),
        ("GET", "nodes", None),
        ("GET", "unknown", None),
    ];
    for (m, p, body) in denied {
        let (s, v) = a.json(m, &format!("/api/nodes/{id_b}/{p}"), body).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{m} {p}: {v}");
    }
    for p in ["threads/../settings", "threads/%2e%2e/settings"] {
        let (s, _) = a.json("GET", &format!("/api/nodes/{id_b}/{p}"), None).await;
        assert!(s.is_client_error(), "{p}: {s}");
    }
    // Nothing changed on b.
    let (_, s) = b.json("GET", "/api/settings", None).await;
    assert_ne!(s["node_name"], "evil");
    // The allow-listed classes still work.
    for p in ["threads", "providers", "files/public"] {
        let (s, v) = a.json("GET", &format!("/api/nodes/{id_b}/{p}"), None).await;
        assert!(s.is_success(), "{p}: {s} {v}");
    }
}

// ---------------------------------------------------------------- trust levels

async fn mk_thread(n: &N, space: &str) -> String {
    let (s, t) = n
        .json(
            "POST",
            "/api/threads",
            Some(json!({"provider": "ollama", "space": space, "model": "m"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{t}");
    t["id"].as_str().unwrap().to_string()
}

fn trust_of(list: &Value, id: &str) -> Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|n| n["node_id"] == id)
        .unwrap()["trust"]
        .clone()
}

#[tokio::test]
async fn public_trust_cannot_reach_private_data() {
    // Default: the host did not tick "trust private"; b sees a as public.
    let (a, b, id_b) = paired(None, None).await;
    let id_a = a.id().await;
    let (_, la) = a.json("GET", "/api/nodes", None).await;
    assert_eq!(trust_of(&la, &id_b), "public");
    let (_, lb) = b.json("GET", "/api/nodes", None).await;
    assert_eq!(trust_of(&lb, &id_a), "public");
    let (pubt, privt) = (
        mk_thread(&b, "public").await,
        mk_thread(&b, "private").await,
    );
    let base = format!("/api/nodes/{id_b}");
    // List is filtered.
    let (s, v) = a.json("GET", &format!("{base}/threads"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let ids: Vec<_> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].clone())
        .collect();
    assert_eq!(ids, [json!(pubt)]);
    // Everything addressing the private thread is 403.
    for (m, p, body) in [
        ("GET", format!("threads/{privt}/messages"), None),
        (
            "POST",
            format!("threads/{privt}/messages"),
            Some(json!({"content": "hi"})),
        ),
        ("POST", format!("threads/{privt}/cancel"), None),
        (
            "PATCH",
            format!("threads/{privt}"),
            Some(json!({"approval": "auto"})),
        ),
        ("DELETE", format!("threads/{privt}"), None),
        ("GET", "files/private".into(), None),
        ("GET", "files/private/content?path=x".into(), None),
        (
            "POST",
            "threads".into(),
            Some(json!({"provider": "ollama", "space": "private", "model": "m"})),
        ),
        (
            "POST",
            format!("threads/{pubt}/messages"),
            Some(json!({"content": "x", "attachments": [{"space": "private", "path": "p"}]})),
        ),
    ] {
        let (s, v) = a.json(m, &format!("{base}/{p}"), body).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{m} {p}: {v}");
    }
    // Nothing happened to the private thread; public stuff works.
    let (_, mine) = b.json("GET", "/api/threads", None).await;
    assert_eq!(mine.as_array().unwrap().len(), 2);
    let (s, _) = a
        .json("GET", &format!("{base}/threads/{pubt}/messages"), None)
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = a.json("GET", &format!("{base}/files/public"), None).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn full_trust_reaches_private_and_trust_is_changeable() {
    let (a, b, id_b) = paired_trust(None, None, Some(true)).await;
    let id_a = a.id().await;
    let (_, la) = a.json("GET", "/api/nodes", None).await;
    assert_eq!(trust_of(&la, &id_b), "full");
    let privt = mk_thread(&b, "private").await;
    let base = format!("/api/nodes/{id_b}");
    let (_, v) = a.json("GET", &format!("{base}/threads"), None).await;
    assert_eq!(v.as_array().unwrap().len(), 1);
    let (s, _) = a
        .json("GET", &format!("{base}/threads/{privt}/messages"), None)
        .await;
    assert_eq!(s, StatusCode::OK);
    // b took a for full as well (it received the private key); b downgrades a locally.
    let (_, lb) = b.json("GET", "/api/nodes", None).await;
    assert_eq!(trust_of(&lb, &id_a), "full");
    let (s, _) = b
        .json(
            "PATCH",
            &format!("/api/nodes/{id_a}/trust"),
            Some(json!({"trust": "public"})),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = a
        .json("GET", &format!("{base}/threads/{privt}/messages"), None)
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (_, v) = a.json("GET", &format!("{base}/threads"), None).await;
    assert!(v.as_array().unwrap().is_empty());
    // And upgrades it again.
    b.json(
        "PATCH",
        &format!("/api/nodes/{id_a}/trust"),
        Some(json!({"trust": "full"})),
    )
    .await;
    let (s, _) = a
        .json("GET", &format!("{base}/threads/{privt}/messages"), None)
        .await;
    assert_eq!(s, StatusCode::OK);
    // Bad input.
    let (s, _) = b
        .json(
            "PATCH",
            &format!("/api/nodes/{id_a}/trust"),
            Some(json!({"trust": "root"})),
        )
        .await;
    assert!(s.is_client_error());
    let (s, _) = b
        .json(
            "PATCH",
            "/api/nodes/aaaaaaaaaaaaaaaaaaaaaaaaaa/trust",
            Some(json!({"trust": "full"})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// The retired membership private key is never written.
fn assert_no_private_key(n: &N) {
    let v: Value =
        serde_json::from_slice(&std::fs::read(n.dir.path().join("membership.json")).unwrap())
            .unwrap();
    for k in ["private_key", "private_epoch", "private_minted"] {
        assert!(v.get(k).is_none(), "{k} in membership.json");
    }
}

/// a hosts b and c, both full. Returns (a, b, c, id_b, id_c).
async fn trio() -> (N, N, N, String, String) {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    let c = start(&url, "gamma", None, None).await;
    pair_nodes(&a, &b, Some(true)).await;
    let id_b = b.id().await;
    wait_online(&a, &id_b).await;
    pair_nodes(&a, &c, Some(true)).await;
    let id_c = c.id().await;
    wait_online(&a, &id_c).await;
    // b learns about c from a's announcement.
    for _ in 0..100 {
        let (_, v) = b.json("GET", "/api/nodes", None).await;
        if v.as_array().unwrap().len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (_, v) = b.json("GET", "/api/nodes", None).await;
    assert_eq!(trust_of(&v, &id_c), "full");
    (a, b, c, id_b, id_c)
}

#[tokio::test]
async fn removing_a_member_is_local_only_and_rotates_no_network_key() {
    let (a, b, c, id_b, id_c) = trio().await;
    // Not tunnelable.
    for (m, p) in [
        ("PATCH", format!("/api/nodes/{id_b}/nodes/{id_c}/trust")),
        ("DELETE", format!("/api/nodes/{id_b}/nodes/{id_c}")),
    ] {
        let (s, _) = a.json(m, &p, Some(json!({"trust": "public"}))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{m} {p}");
    }
    let (s, _) = a
        .json("DELETE", "/api/nodes/aaaaaaaaaaaaaaaaaaaaaaaaaa", None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = a.json("DELETE", &format!("/api/nodes/{id_c}"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v) = a.json("GET", "/api/nodes", None).await;
    assert_eq!(v.as_array().unwrap().len(), 2);
    // There is no membership private key to rotate or send.
    wait_trust(&b, &id_c, Value::Null).await;
    assert_no_private_key(&a);
    assert_no_private_key(&b);
    drop(c);
    // Cannot talk to the removed node any more.
    let (s, _) = a
        .json("GET", &format!("/api/nodes/{id_c}/threads"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn pins_are_local_and_go_when_their_device_leaves_the_network() {
    let (a, b, id_b) = paired(None, None).await;
    let id_a = a.id().await;
    let pins = json!([
        {"device_id": id_a, "kind": "chat", "ref": "t1", "title": "Mine", "place": "device"},
        {"device_id": id_b, "kind": "chat", "ref": "t2", "title": "Theirs", "place": "pinned"},
        {"device_id": id_b, "kind": "port", "ref": "h1/3000", "title": ":3000", "place": "device"},
    ]);
    let (s, v) = a.json("PUT", "/api/windows/pins", Some(pins.clone())).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v, pins);
    // A member cannot read or change them through the tunnel.
    for m in ["GET", "PUT"] {
        let (s, _) = b
            .json(
                m,
                &format!("/api/nodes/{id_a}/windows/pins"),
                Some(json!([])),
            )
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{m}");
    }
    let (s, _) = a.json("DELETE", &format!("/api/nodes/{id_b}"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v) = a.json("GET", "/api/windows/pins", None).await;
    assert_eq!(v, json!([pins[0]]));
}

// ---------------------------------------------------------------- Private files

const MULTIPART_B: &str = "XBOUNDARYX";

async fn put_private(n: &N, path: &str, data: &[u8]) {
    put(n, "private", path, data).await
}

async fn put(n: &N, space: &str, path: &str, data: &[u8]) {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let mut body = format!(
        "--{MULTIPART_B}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{MULTIPART_B}--\r\n").as_bytes());
    let mut b = Request::builder()
        .method("POST")
        .uri(format!("/api/files/{space}?path={dir}"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={MULTIPART_B}"),
        );
    if let Some(t) = &n.token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    let r = n
        .app
        .clone()
        .oneshot(b.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
}

async fn raw(n: &N, method: &str, uri: &str) -> (StatusCode, Vec<u8>) {
    let r = n.call(method, uri, None).await;
    let s = r.status();
    (
        s,
        r.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
}

/// Stops the node and returns its data dir, to start it again with `restart`.
fn take_offline(n: N) -> tempfile::TempDir {
    n.dir
}

async fn restart(dir: tempfile::TempDir) -> N {
    restart_opts(
        dir,
        NodeOpts {
            connect_timeout: Duration::from_millis(1500),
            ..Default::default()
        },
    )
    .await
}

async fn restart_opts(dir: tempfile::TempDir, opts: NodeOpts) -> N {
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
    N {
        app,
        hub,
        _node: node,
        dir,
        token: None,
    }
}

#[tokio::test]
async fn peer_that_comes_online_later_is_redialled_before_connect_timeout() {
    // Public trust: no sync run makes the returning peer dial on its own.
    let (a, b, id_b) = paired_trust(None, None, Some(false)).await;
    let (dir_a, dir_b) = (take_offline(a), take_offline(b));
    let long = Duration::from_secs(20);
    let a = restart_opts(
        dir_a,
        NodeOpts {
            connect_timeout: long,
            ..Default::default()
        },
    )
    .await;
    // The list pings b: its first session frame reaches the relay while b is not on it.
    let (s, _) = a.json("GET", "/api/nodes", None).await;
    assert_eq!(s, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(800)).await;
    let _b = restart(dir_b).await;
    let t = std::time::Instant::now();
    loop {
        let (_, v) = a.json("GET", "/api/nodes", None).await;
        if v.as_array()
            .unwrap()
            .iter()
            .any(|n| n["node_id"] == id_b && n["online"] == true)
        {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(6),
            "peer still offline after {:?} (connect_timeout {long:?})",
            t.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn public_member_gets_403_and_no_private_files() {
    // a hosts b (full) and c (public).
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    let c = start(&url, "gamma", None, None).await;
    pair_nodes(&a, &b, Some(true)).await;
    let id_b = b.id().await;
    wait_online(&a, &id_b).await;
    pair_nodes(&a, &c, Some(false)).await;
    let (id_a, id_c) = (a.id().await, c.id().await);
    wait_online(&a, &id_c).await;
    for p in [
        format!("/api/nodes/{id_a}/sync/private/manifest"),
        format!("/api/nodes/{id_a}/sync/private/blob/{}", "0".repeat(64)),
    ] {
        let (s, _) = raw(&c, "GET", &p).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "c -> a {p}");
    }
    for p in [
        format!("/api/nodes/{id_c}/sync/private/manifest"),
        format!("/api/nodes/{id_c}/sync/private/blob/{}", "0".repeat(64)),
    ] {
        let (s, _) = raw(&a, "GET", &p).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "a -> c {p}");
    }
    put_private(&a, "secret.txt", b"s").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (s, list) = c.json("GET", "/api/files/private", None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(list.as_array().unwrap().is_empty(), "{list}");
    drop(b);
}

/// `target` lets `member` run CLI agents through the tunnel.
async fn allow_agents(target: &N, member: &N) {
    let id = member.id().await;
    let (s, _) = target
        .json(
            "PATCH",
            &format!("/api/nodes/{id}/agents"),
            Some(json!({"agents": true})),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
}

async fn wait_member(n: &N, id: &str) {
    for _ in 0..100 {
        let (_, v) = n.json("GET", "/api/nodes", None).await;
        if v.as_array().unwrap().iter().any(|x| x["node_id"] == id) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("member never appeared");
}

fn agents_of(list: &Value, id: &str) -> Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|n| n["node_id"] == id)
        .unwrap()["agents"]
        .clone()
}

#[tokio::test]
async fn agents_permission_gates_cli_use_through_the_tunnel() {
    // b is the target; a is a (public-trust) member of b. Default: agents off.
    let (a, b, id_b) = paired(None, None).await;
    let id_a = a.id().await;
    let (_, lb) = b.json("GET", "/api/nodes", None).await;
    assert_eq!(agents_of(&lb, &id_a), false);
    assert_eq!(agents_of(&lb, &b.id().await), Value::Null);
    let base = format!("/api/nodes/{id_b}");
    let http_thread = mk_thread(&b, "public").await;
    let (s, cli) = b
        .json(
            "POST",
            "/api/threads",
            Some(json!({"provider": "claude", "space": "public"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{cli}");
    let cli = cli["id"].as_str().unwrap().to_string();
    let denied = [
        (
            "POST",
            "threads".to_string(),
            Some(json!({"provider": "claude", "space": "public"})),
        ),
        (
            "POST",
            "threads".into(),
            Some(json!({"provider": "antigravity", "space": "public"})),
        ),
        (
            "POST",
            "threads".into(),
            Some(
                json!({"provider": "ollama", "space": "public", "model": "m", "approval": "confirm"}),
            ),
        ),
        (
            "POST",
            "threads".into(),
            Some(json!({"provider": "ollama", "space": "public", "model": "m", "cwd": "/tmp"})),
        ),
        (
            "POST",
            format!("threads/{cli}/messages"),
            Some(json!({"content": "hi"})),
        ),
        (
            "PATCH",
            format!("threads/{cli}"),
            Some(json!({"approval": "auto"})),
        ),
        (
            "PATCH",
            format!("threads/{http_thread}"),
            Some(json!({"approval": "confirm"})),
        ),
        ("GET", "import/claude/sessions".into(), None),
        (
            "POST",
            "import/claude".into(),
            Some(json!({"external_id": "x"})),
        ),
    ];
    for (m, p, body) in &denied {
        let (s, v) = a.json(m, &format!("{base}/{p}"), body.clone()).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{m} {p}: {v}");
    }
    // HTTP providers stay available.
    let (s, v) = a
        .json(
            "POST",
            &format!("{base}/threads"),
            Some(json!({"provider": "ollama", "space": "public", "model": "m"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // Local-only API; turning it on opens the CLI routes.
    let (s, _) = b
        .json(
            "PATCH",
            &format!("/api/nodes/{id_a}/agents"),
            Some(json!({"agents": true})),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, lb) = b.json("GET", "/api/nodes", None).await;
    assert_eq!(agents_of(&lb, &id_a), true);
    for (m, p, body) in &denied[..2] {
        let (s, v) = a.json(m, &format!("{base}/{p}"), body.clone()).await;
        assert!(s.is_success(), "{m} {p}: {s} {v}");
    }
    let (s, _) = a
        .json("GET", &format!("{base}/import/claude/sessions"), None)
        .await;
    assert_ne!(s, StatusCode::FORBIDDEN);
    // The other side never learns this opinion.
    let (_, la) = a.json("GET", "/api/nodes", None).await;
    assert_eq!(agents_of(&la, &id_b), false);
    let (s, _) = b
        .json(
            "PATCH",
            "/api/nodes/aaaaaaaaaaaaaaaaaaaaaaaaaa/agents",
            Some(json!({"agents": true})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn pairing_confirm_carries_allow_agents_on_both_sides() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    // b hosts c later: only a device in Private (full) may add devices.
    pair_nodes_agents(&a, &b, Some(true), Some(true), Some(false)).await;
    let (id_a, id_b) = (a.id().await, b.id().await);
    wait_online(&a, &id_b).await;
    wait_member(&b, &id_a).await;
    let (_, la) = a.json("GET", "/api/nodes", None).await;
    let (_, lb) = b.json("GET", "/api/nodes", None).await;
    assert_eq!(agents_of(&la, &id_b), true, "host allowed the joiner");
    assert_eq!(
        agents_of(&lb, &id_a),
        false,
        "joiner did not allow the host"
    );
    let c = start(&url, "gamma", None, None).await;
    pair_nodes_agents(&b, &c, Some(false), None, Some(true)).await;
    let id_c = c.id().await;
    let id_b2 = b.id().await;
    wait_member(&c, &id_b2).await;
    let _ = id_c;
    let (_, lc) = c.json("GET", "/api/nodes", None).await;
    assert_eq!(agents_of(&lc, &id_b), true, "joiner allowed the host");
}

#[tokio::test]
async fn thread_lookup_failure_denies_tunnel_callers_and_hides_details() {
    let (a, b, id_b) = paired(None, None).await;
    // Break b's thread store; `cancel` itself never touches it, so only the policy lookup fails.
    let db = rusqlite::Connection::open(b.dir.path().join("octo.db")).unwrap();
    db.execute_batch("DROP TABLE threads;").unwrap();
    let (s, v) = a
        .json(
            "POST",
            &format!("/api/nodes/{id_b}/threads/t1/cancel"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
    assert!(
        !v.to_string().contains("threads"),
        "no internals leaked: {v}"
    );
    // The local caller is not affected by the lookup (cancel is always 204).
    let (s, _) = b.json("POST", "/api/threads/t1/cancel", None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn pairing_does_not_overwrite_changes_made_while_it_runs() {
    let (a, _b, id_b) = paired(None, None).await;
    let url = relay_of(&a).await;
    let c = start(&url, "gamma", None, None).await;
    let (_, inv) = a.json("POST", "/api/pairing/invite", None).await;
    c.json(
        "POST",
        "/api/pairing/join",
        Some(json!({"code": inv["code"], "name": "gamma"})),
    )
    .await;
    a.pending().await;
    c.pending().await;
    // The host decides first; the exchange then waits for the joiner's confirmation.
    assert!(
        a.call("POST", "/api/pairing/confirm", None)
            .await
            .status()
            .is_success()
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (s, _) = a
        .json(
            "PATCH",
            &format!("/api/nodes/{id_b}/trust"),
            Some(json!({"trust": "full"})),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert!(
        c.call("POST", "/api/pairing/confirm", None)
            .await
            .status()
            .is_success()
    );
    let id_c = c.id().await;
    wait_online(&a, &id_c).await;
    let (_, la) = a.json("GET", "/api/nodes", None).await;
    assert_eq!(trust_of(&la, &id_b), "full", "{la}");
    assert_eq!(la.as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn oversized_forward_json_body_is_413() {
    // file uploads stream through without a cap; other bodies (JSON) keep a limit
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let id = a.id().await;
    let big = vec![b'x'; 52 * 1024 * 1024];
    let r = a
        .app
        .clone()
        .oneshot(
            Request::post(format!("/api/nodes/{id}/threads"))
                .body(Body::from(big))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

async fn private_relay(secret: &str) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = router(Relay::with_secret(Default::default(), Some(secret.into())).unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    format!("ws://{addr}/relay")
}

#[tokio::test]
async fn relay_check_reports_a_wrong_key_and_accepts_the_right_one() {
    let url = private_relay("s3cret").await;
    let n = start(&url, "alpha", None, None).await;
    // [1/3] configured URL lacks the key
    let (s, v) = n.json("POST", "/api/relay/check", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["error"], "relay key missing or wrong", "{v}");
    // [2/3] an unsaved URL can be checked before saving it
    let keyed = format!("{url}?key=s3cret");
    let (_, v) = n
        .json(
            "POST",
            "/api/relay/check",
            Some(json!({"relay_url": keyed})),
        )
        .await;
    assert_eq!(v["ok"], true, "{v}");
    assert!(v["error"].is_null(), "{v}");
    // [3/3] not a relay URL
    let (s, _) = n
        .json(
            "POST",
            "/api/relay/check",
            Some(json!({"relay_url": "http://x"})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn relay_status_follows_the_link() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    // No members yet: configured, but no link is kept open.
    let (s, v) = a.json("GET", "/api/relay", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        v,
        json!({"configured": true, "active": false, "online": false, "error": null})
    );
    let b = start(&url, "beta", None, None).await;
    pair_nodes(&a, &b, None).await;
    let id_b = b.id().await;
    wait_online(&a, &id_b).await;
    let (_, v) = a.json("GET", "/api/relay", None).await;
    assert_eq!(v["active"], true, "{v}");
    assert_eq!(v["online"], true, "{v}");
}

#[tokio::test]
async fn relay_routes_are_not_reachable_through_the_tunnel() {
    let (a, _b, id_b) = paired(None, None).await;
    let r = a
        .call("GET", &format!("/api/nodes/{id_b}/relay"), None)
        .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
}

/// The code carries the relay (address and key): a joiner with no relay configured keeps it,
/// so after pairing it reaches the network without typing the relay in.
#[tokio::test]
async fn joiner_keeps_the_relay_from_the_code() {
    println!("[Step 1/3] host with a relay, joiner with none");
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start("", "beta", None, None).await;
    let (_, s) = b.json("GET", "/api/settings", None).await;
    assert_eq!(s["relay_url"], Value::Null);

    println!("[Step 2/3] pair with the host's code");
    pair_nodes(&a, &b, None).await;

    println!("[Step 3/3] joiner saved the relay and both see each other online");
    let mut saved = Value::Null;
    for _ in 0..100 {
        saved = b.json("GET", "/api/settings", None).await.1["relay_url"].clone();
        if saved != Value::Null {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(saved, url.as_str());
    let (id_a, id_b) = (a.id().await, b.id().await);
    wait_online(&a, &id_b).await;
    wait_online(&b, &id_a).await;
}

/// Leaving Settings must not lose a running invite: the code can be fetched again, and
/// pressing Add device again returns the same code instead of "busy".
#[tokio::test]
async fn running_invite_can_be_shown_again() {
    println!("[Step 1/3] idle node has no pairing");
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let (s, v) = a.json("GET", "/api/pairing", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!({"stage": "idle", "invite": null, "error": null}));

    println!("[Step 2/3] invite, then read it back and invite again");
    let (_, inv) = a.json("POST", "/api/pairing/invite", None).await;
    let (_, v) = a.json("GET", "/api/pairing", None).await;
    assert_eq!(v["stage"], "inviting");
    assert_eq!(v["invite"], inv);
    let (s, again) = a.json("POST", "/api/pairing/invite", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(again, inv);

    println!("[Step 3/3] cancel frees the slot; the next invite is a new code");
    let s = a.call("POST", "/api/pairing/cancel", None).await.status();
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v) = a.json("GET", "/api/pairing", None).await;
    assert_eq!(v, json!({"stage": "idle", "invite": null, "error": null}));
    let (s, next) = a.json("POST", "/api/pairing/invite", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_ne!(next["code"], inv["code"]);
}

/// A cancelled code is dead: a device joining with it never gets to the numbers.
#[tokio::test]
async fn cancelled_code_cannot_be_used() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    let (_, inv) = a.json("POST", "/api/pairing/invite", None).await;
    assert!(
        a.call("POST", "/api/pairing/cancel", None)
            .await
            .status()
            .is_success()
    );
    let code = inv["code"].as_str().unwrap();
    let _ = b
        .json(
            "POST",
            "/api/pairing/join",
            Some(json!({"code": code, "name": "beta"})),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (s, _) = a.json("GET", "/api/pairing/pending", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = b.json("GET", "/api/pairing/pending", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// Cancel also ends a join that is still connecting, and is harmless when idle.
#[tokio::test]
async fn cancel_ends_a_join_and_is_idempotent() {
    let url = relay().await;
    let b = start(&url, "beta", None, None).await;
    assert_eq!(
        b.call("POST", "/api/pairing/cancel", None).await.status(),
        StatusCode::NO_CONTENT
    );
    let dead = format!("{url}#{}", "A".repeat(52));
    let _ = b
        .json(
            "POST",
            "/api/pairing/join",
            Some(json!({"code": dead, "name": "beta"})),
        )
        .await;
    assert!(
        b.call("POST", "/api/pairing/cancel", None)
            .await
            .status()
            .is_success()
    );
    let (_, v) = b.json("GET", "/api/pairing", None).await;
    assert_eq!(v["stage"], "idle");
}

async fn network(n: &N) -> Value {
    let (s, v) = n.json("GET", "/api/network", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v
}

/// A device is in a network once it has a relay (created) or members (joined). The name
/// defaults to the relay host and can be set per device.
#[tokio::test]
async fn network_view_and_create() {
    println!("[Step 1/4] a fresh device is in no network");
    let url = relay().await;
    let a = start("", "alpha", None, None).await;
    assert_eq!(
        network(&a).await,
        json!({"joined": false, "name": null, "relay_host": null, "devices": 1, "removed_by": null, "guest": false})
    );

    println!("[Step 2/4] a bad relay code is refused and changes nothing");
    let (s, _) = a
        .json(
            "POST",
            "/api/network/create",
            Some(json!({"relay_url": "http://x", "name": "Home"})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(network(&a).await["joined"], false);

    println!("[Step 3/4] create with the relay code and a name");
    let (s, v) = a
        .json(
            "POST",
            "/api/network/create",
            Some(json!({"relay_url": url, "name": " Home "})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        v,
        json!({"joined": true, "name": "Home", "relay_host": "127.0.0.1", "devices": 1, "removed_by": null, "guest": false})
    );
    assert_eq!(relay_of(&a).await, url);

    println!("[Step 4/4] an empty name falls back to the relay host");
    let (s, _) = a
        .json("PATCH", "/api/settings", Some(json!({"network_name": ""})))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(network(&a).await["name"], "127.0.0.1");
}

/// A device already paired with others must leave first: creating, or joining another
/// network (which used to be dropped silently after both sides confirmed), is refused.
#[tokio::test]
async fn in_a_network_create_and_join_are_refused() {
    println!("[Step 1/3] a and b share a network; c is alone on another relay");
    let (a, _b, _) = paired(None, None).await;
    assert_eq!(network(&a).await["devices"], 2);
    let other = relay().await;
    let c = start(&other, "gamma", None, None).await;

    println!("[Step 2/3] create on a is refused");
    let (s, v) = a
        .json(
            "POST",
            "/api/network/create",
            Some(json!({"relay_url": other, "name": "Work"})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");

    println!("[Step 3/3] joining c's network is refused up front, c's code stays usable");
    let (_, inv) = c.json("POST", "/api/pairing/invite", None).await;
    let (s, v) = a
        .json(
            "POST",
            "/api/pairing/join",
            Some(json!({"code": inv["code"], "name": "alpha"})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(a.json("GET", "/api/pairing", None).await.1["stage"], "idle");
    assert_eq!(
        c.json("GET", "/api/pairing", None).await.1["stage"],
        "inviting"
    );
}

/// Leave forgets the members, the relay and the name; the device can then join another
/// network with a code.
#[tokio::test]
async fn leave_then_join_another_network() {
    println!("[Step 1/3] a and b share a network");
    let (a, _b, id_b) = paired(None, None).await;
    let (_, s) = a
        .json(
            "PATCH",
            "/api/settings",
            Some(json!({"network_name": "Home"})),
        )
        .await;
    assert_eq!(s["network_name"], "Home");

    println!("[Step 2/3] a leaves");
    assert_eq!(
        a.call("POST", "/api/network/leave", None).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        network(&a).await,
        json!({"joined": false, "name": null, "relay_host": null, "devices": 1, "removed_by": null, "guest": false})
    );
    let (_, nodes) = a.json("GET", "/api/nodes", None).await;
    assert!(
        nodes
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n["node_id"] != id_b)
    );

    println!("[Step 3/3] a joins c's network with c's code");
    let other = relay().await;
    let c = start(&other, "gamma", None, None).await;
    pair_nodes(&c, &a, None).await;
    let id_a = a.id().await;
    wait_online(&c, &id_a).await;
    assert_eq!(relay_of(&a).await, other);
    assert_eq!(network(&a).await["devices"], 2);
}

/// The network name travels with the welcome: a device that joins shows the host's name, not
/// the relay host. Without a name on the host the joiner falls back to the relay host too.
#[tokio::test]
async fn joiner_takes_the_network_name() {
    println!("[Step 1/2] host named the network, joiner adopts it");
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let (s, _) = a
        .json(
            "PATCH",
            "/api/settings",
            Some(json!({"network_name": "Home"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let b = start("", "beta", None, None).await;
    pair_nodes(&a, &b, None).await;
    let mut name = Value::Null;
    for _ in 0..100 {
        name = network(&b).await["name"].clone();
        if name == "Home" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(name, "Home");

    println!("[Step 2/2] host without a name: the joiner shows the relay host");
    let c = start(&url, "gamma", None, None).await;
    let d = start("", "delta", None, None).await;
    pair_nodes(&c, &d, None).await;
    let id_c = c.id().await;
    wait_online(&d, &id_c).await;
    assert_eq!(network(&d).await["name"], "127.0.0.1");
}

/// A device can ask a member what it may do there: run agents (the member's own switch for
/// this device) and use private files (full trust). Locally the answer is always yes.
#[tokio::test]
async fn access_tells_what_the_caller_may_do() {
    println!("[Step 1/3] locally everything is allowed");
    let (a, b, id_b) = paired(None, None).await;
    let (s, v) = a.json("GET", "/api/access", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!({"agents": true, "private_files": true}));

    println!("[Step 2/3] b has not allowed agents for a, and trusts it as public");
    let (s, v) = a
        .json("GET", &format!("/api/nodes/{id_b}/access"), None)
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v, json!({"agents": false, "private_files": false}));

    println!("[Step 3/3] b allows agents for a, a takes b into Private");
    let id_a = a.id().await;
    let (s, _) = b
        .json(
            "PATCH",
            &format!("/api/nodes/{id_a}/agents"),
            Some(json!({"agents": true})),
        )
        .await;
    assert!(s.is_success());
    // b is a guest and serves no Private (network v2 rule 2): a takes it into Private.
    set_trust(&a, &id_b, "full").await;
    assert!(guest_within(&b, false, Duration::from_secs(5)).await);
    let (_, v) = a
        .json("GET", &format!("/api/nodes/{id_b}/access"), None)
        .await;
    assert_eq!(v, json!({"agents": true, "private_files": true}));
}

/// A relay whose queue towards a node is tiny slows the sender instead of dropping frames:
/// a large upload through the tunnel arrives whole and the session is never reset.
#[tokio::test]
async fn a_relay_with_a_tiny_queue_carries_a_large_upload_whole() {
    println!("[Step 1/3] relay that queues only 2 frames per connection");
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let limits = octo_net::relay::RelayLimits {
        queue: 2,
        ..Default::default()
    };
    let app = router(Relay::new(limits).unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    let url = format!("ws://{addr}/relay");
    let a = start_opts(&url, "alpha", None, None, NodeOpts::default()).await;
    let b = start_opts(&url, "beta", None, None, NodeOpts::default()).await;
    pair_nodes(&a, &b, None).await;
    let id_b = b.id().await;
    wait_online(&a, &id_b).await;

    println!("[Step 2/3] upload 24 MB to b through the tunnel");
    let data: Vec<u8> = (0..24u32 << 20).map(|i| (i % 251) as u8).collect();
    let boundary = "XB";
    let mut body = format!(
        "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"big.bin\"\r\ncontent-type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(&data);
    body.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/nodes/{id_b}/files/public?path="))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let r = a.app.clone().oneshot(req).await.unwrap();
    let status = r.status();
    let text = r.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&text));

    println!("[Step 3/3] the file on b is whole, and a can still reach b");
    let got = read_public(&b, "big.bin").await.expect("saved on b");
    assert!(got == data, "{} of {} bytes", got.len(), data.len());
    let (s, _) = a
        .json("GET", &format!("/api/nodes/{id_b}/files/public"), None)
        .await;
    assert_eq!(s, StatusCode::OK);
}

/// On a very slow link a ping waits behind the data of a transfer for longer than it may take.
/// The peer is not gone as long as that data arrives: no reset, the file comes whole.
#[tokio::test]
async fn a_transfer_on_a_very_slow_link_does_not_end_the_session() {
    println!("[Step 1/2] a relay that carries 40 KB/s: one 256 KiB window takes over 6 s");
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let limits = octo_net::relay::RelayLimits {
        bytes_per_sec: 40_000.0,
        byte_burst: 60_000.0,
        ..Default::default()
    };
    let app = router(Relay::new(limits).unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    let url = format!("ws://{addr}/relay");
    let a = start_opts(&url, "alpha", None, None, NodeOpts::default()).await;
    let b = start_opts(&url, "beta", None, None, NodeOpts::default()).await;
    pair_nodes(&a, &b, None).await;
    let id_b = b.id().await;
    wait_online(&a, &id_b).await;
    let data = "0123456789abcdef".repeat(50_000);
    put(&b, "public", "slow.txt", data.as_bytes()).await;

    println!("[Step 2/2] 800 KB arrive whole, b stays online meanwhile");
    let uri = format!("/api/nodes/{id_b}/files/public/content?path=slow.txt");
    let download = raw(&a, "GET", &uri);
    let watch = async {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let (_, v) = a.json("GET", "/api/nodes", None).await;
            let on = v
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n["node_id"] == id_b.as_str() && n["online"] == true);
            assert!(on, "b is reported offline while its data arrives");
        }
    };
    tokio::select! {
        (s, got) = download => {
            assert_eq!(s, StatusCode::OK);
            assert_eq!(got.len(), data.len(), "whole");
        }
        () = watch => {}
    }
}

async fn read_public(n: &N, path: &str) -> Option<Vec<u8>> {
    let (s, b) = raw(n, "GET", &format!("/api/files/public/content?path={path}")).await;
    (s == StatusCode::OK).then_some(b)
}

#[tokio::test]
async fn public_autosync_brings_missing_files_and_keeps_local_ones() {
    eprintln!("[Step 1/3] alpha has two public files; beta has its own copy of one path");
    let (a, b, _) = paired_trust(None, None, Some(false)).await;
    put(&a, "public", "docs/new.txt", b"from alpha").await;
    put(&a, "public", "same.txt", b"alpha version").await;
    put(&b, "public", "same.txt", b"beta version").await;
    let (s, v) = b.json("GET", "/api/settings", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["public_sync"], false, "off by default");

    eprintln!("[Step 2/3] beta turns auto-sync on");
    let (s, v) = b
        .json("PATCH", "/api/settings", Some(json!({"public_sync": true})))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["public_sync"], true);

    eprintln!("[Step 3/3] the missing file arrives; beta's own file is not overwritten");
    for _ in 0..150 {
        if read_public(&b, "docs/new.txt").await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        read_public(&b, "docs/new.txt").await.as_deref(),
        Some(&b"from alpha"[..])
    );
    // Two files that happened to have one name: both stay.
    assert_eq!(
        read_public(&b, "same%20(beta).txt").await.as_deref(),
        Some(&b"beta version"[..])
    );
    assert_eq!(
        read_public(&a, "same.txt").await.as_deref(),
        Some(&b"alpha version"[..])
    );
    // Alpha did not ask for it: nothing of beta's comes to alpha.
    put(&b, "public", "only-beta.txt", b"b").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(read_public(&a, "only-beta.txt").await, None);
}

#[tokio::test]
async fn public_autosync_pauses_while_the_public_folder_moves() {
    eprintln!("[Step 1/3] alpha has a public file; beta's Public folder is moving");
    let (a, b, _) = paired_trust(None, None, Some(false)).await;
    put(&a, "public", "new.txt", b"from alpha").await;
    b.hub.files().set_public_moving(true);

    eprintln!("[Step 2/3] beta turns auto-sync on: nothing lands while the move runs");
    let (s, v) = b
        .json("PATCH", "/api/settings", Some(json!({"public_sync": true})))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    tokio::time::sleep(Duration::from_millis(3000)).await;
    assert_eq!(read_public(&b, "new.txt").await, None);
    let (s, v) = b
        .json(
            "POST",
            "/api/files/public/fetch",
            Some(json!({"path": "new.txt"})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"], "Public folder is moving");

    eprintln!("[Step 3/3] the move ends: the next pull brings the file");
    b.hub.files().set_public_moving(false);
    for sync in [false, true] {
        let (s, _) = b
            .json("PATCH", "/api/settings", Some(json!({"public_sync": sync})))
            .await;
        assert_eq!(s, StatusCode::OK);
    }
    for _ in 0..150 {
        if read_public(&b, "new.txt").await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        read_public(&b, "new.txt").await.as_deref(),
        Some(&b"from alpha"[..])
    );
}

#[tokio::test]
async fn wake_is_local_and_keeps_a_working_link() {
    eprintln!("[Step 1/2] two paired devices; the UI says it is back in front");
    let (a, b, id_b) = paired(None, None).await;
    let (s, _) = raw(&a, "POST", "/api/network/wake").await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    eprintln!("[Step 2/2] the link is still good afterwards; and wake is not reachable remotely");
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let (s, v) = a.json("GET", "/api/nodes", None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        v.as_array()
            .unwrap()
            .iter()
            .any(|n| n["node_id"] == id_b.as_str() && n["online"] == true),
        "{v}"
    );
    let id_a = a.id().await;
    let (s, _) = raw(&b, "POST", &format!("/api/nodes/{id_a}/network/wake")).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

// ---------------------------------------------------------------- pairing failures (#69, #70)

/// Waits until the pairing on `n` ended; returns `GET /api/pairing`.
async fn pairing_ended(n: &N) -> Value {
    for _ in 0..400 {
        let (_, v) = n.json("GET", "/api/pairing", None).await;
        if v["stage"] == "idle" {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("pairing never ended");
}

fn member_count(n: &N) -> usize {
    let Ok(raw) = std::fs::read(n.dir.path().join("membership.json")) else {
        return 0;
    };
    let v: Value = serde_json::from_slice(&raw).unwrap();
    v["members"].as_array().map_or(0, Vec::len)
}

async fn node_count(n: &N) -> usize {
    n.json("GET", "/api/nodes", None)
        .await
        .1
        .as_array()
        .unwrap()
        .len()
}

/// Invite on `a`, join on `b`; returns the code once both show the numbers.
async fn to_confirm(a: &N, b: &N) -> String {
    let (_, inv) = a.json("POST", "/api/pairing/invite", None).await;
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
    code
}

async fn post_ok(n: &N, uri: &str, body: Option<Value>) {
    let s = n.call("POST", uri, body).await.status();
    assert!(s.is_success(), "{uri}: {s}");
}

async fn join_with(n: &N, code: &Value) {
    let (s, v) = n
        .json(
            "POST",
            "/api/pairing/join",
            Some(json!({"code": code, "name": "other"})),
        )
        .await;
    assert!(s.is_success(), "{v}");
}

fn err(v: &Value) -> &str {
    v["error"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn joiner_sees_the_host_name_in_the_numbers_card() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    to_confirm(&a, &b).await;
    assert_eq!(b.pending().await["peer_name"], "alpha");
    assert_eq!(a.pending().await["peer_name"], "beta");
}

/// #69: the joiner dies after its confirm; the host confirms. Nothing is stored anywhere.
#[tokio::test]
async fn joiner_gone_after_its_confirm_leaves_nothing_on_the_host() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    println!("[Step 1/3] both see the numbers, the joiner confirms and is stopped");
    to_confirm(&a, &b).await;
    post_ok(&b, "/api/pairing/confirm", None).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(b);
    println!("[Step 2/3] the host confirms");
    let body = json!({"trust_private": true, "allow_agents": true});
    post_ok(&a, "/api/pairing/confirm", Some(body)).await;
    println!("[Step 3/3] the host reports a failure and has no new member");
    let v = pairing_ended(&a).await;
    assert!(!err(&v).is_empty(), "{v}");
    assert_eq!(member_count(&a), 0);
    assert_eq!(node_count(&a).await, 1);
}

/// The host confirms first; the joiner disappears before deciding.
#[tokio::test]
async fn joiner_gone_after_the_host_confirm_leaves_nothing_on_the_host() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    to_confirm(&a, &b).await;
    post_ok(&a, "/api/pairing/confirm", None).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(b);
    let v = pairing_ended(&a).await;
    assert_eq!(err(&v), octo_net::pairing::PEER_GONE, "{v}");
    assert_eq!(member_count(&a), 0);
}

#[tokio::test]
async fn joiner_reject_ends_the_host_confirm_with_an_error() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    to_confirm(&a, &b).await;
    post_ok(&b, "/api/pairing/reject", None).await;
    let v = pairing_ended(&a).await;
    assert_eq!(err(&v), octo_net::pairing::REJECTED, "{v}");
    // The side that rejected has nothing to report.
    let v = pairing_ended(&b).await;
    assert_eq!(v["error"], Value::Null, "{v}");
}

#[tokio::test]
async fn host_reject_before_the_joiner_confirms_ends_the_joiner_confirm() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    to_confirm(&a, &b).await;
    post_ok(&a, "/api/pairing/reject", None).await;
    let v = pairing_ended(&b).await;
    assert_eq!(err(&v), octo_net::pairing::REJECTED, "{v}");
    assert_eq!(member_count(&b), 0);
}

#[tokio::test]
async fn host_reject_after_the_joiner_confirmed_is_reported_to_the_joiner() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    to_confirm(&a, &b).await;
    post_ok(&b, "/api/pairing/confirm", None).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    post_ok(&a, "/api/pairing/reject", None).await;
    let v = pairing_ended(&b).await;
    assert_eq!(err(&v), octo_net::pairing::REJECTED, "{v}");
    assert_eq!(member_count(&a), 0);
    assert_eq!(member_count(&b), 0);
}

#[tokio::test]
async fn cancelled_or_used_code_is_reported_to_the_joiner() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    println!("[Step 1/3] a cancelled code");
    let (_, inv) = a.json("POST", "/api/pairing/invite", None).await;
    post_ok(&a, "/api/pairing/cancel", None).await;
    join_with(&b, &inv["code"]).await;
    let v = pairing_ended(&b).await;
    assert_eq!(err(&v), octo_net::pairing::CODE_GONE, "{v}");
    println!("[Step 2/3] the next pairing succeeds and clears the old error");
    pair_nodes(&a, &b, None).await;
    assert_eq!(pairing_ended(&b).await["error"], Value::Null);
    assert_eq!(pairing_ended(&a).await["error"], Value::Null);
    println!("[Step 3/3] the used code fails on another device");
    let c = start(&url, "gamma", None, None).await;
    let (_, used) = {
        // pair_nodes does not expose its code: run one more invite and use it twice.
        let d = start(&url, "delta", None, None).await;
        let code = to_confirm(&a, &d).await;
        post_ok(&a, "/api/pairing/confirm", None).await;
        post_ok(&d, "/api/pairing/confirm", None).await;
        assert_eq!(pairing_ended(&a).await["error"], Value::Null);
        assert_eq!(pairing_ended(&d).await["error"], Value::Null);
        (d, json!(code))
    };
    join_with(&c, &used).await;
    let v = pairing_ended(&c).await;
    assert_eq!(err(&v), octo_net::pairing::CODE_GONE, "{v}");
}

#[tokio::test]
async fn unreachable_relay_in_the_code_fails_fast() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    let (_, inv) = a.json("POST", "/api/pairing/invite", None).await;
    let tok = inv["code"]
        .as_str()
        .unwrap()
        .rsplit_once('#')
        .unwrap()
        .1
        .to_string();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = l.local_addr().unwrap();
    drop(l);
    let t0 = std::time::Instant::now();
    join_with(&b, &json!(format!("ws://{dead}/relay#{tok}"))).await;
    let v = pairing_ended(&b).await;
    assert!(err(&v).starts_with("Relay unreachable"), "{v}");
    assert!(t0.elapsed() < Duration::from_secs(12));
}

#[tokio::test]
async fn second_joiner_on_one_code_gets_an_error() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    let c = start(&url, "gamma", None, None).await;
    let code = to_confirm(&a, &b).await;
    join_with(&c, &json!(code)).await;
    let v = pairing_ended(&c).await;
    assert_eq!(err(&v), octo_net::pairing::TAKEN, "{v}");
    // The winner's pairing goes on.
    assert_eq!(
        a.json("GET", "/api/pairing", None).await.1["stage"],
        "confirm"
    );
}

// ---------------------------------------------------------------- #112: joiner away a while

/// TCP proxy in front of the relay that cuts one device off: `cut` closes its connections and
/// refuses new ones until `restore` (a phone app sent to the background).
struct CutProxy {
    url: String,
    blocked: Arc<std::sync::atomic::AtomicBool>,
    cuts: tokio::sync::watch::Sender<u64>,
    task: tokio::task::JoinHandle<()>,
}

impl CutProxy {
    async fn start(relay_url: &str) -> Self {
        let target: std::net::SocketAddr = relay_url
            .trim_start_matches("ws://")
            .trim_end_matches("/relay")
            .parse()
            .unwrap();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/relay", l.local_addr().unwrap());
        let blocked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (cuts, _) = tokio::sync::watch::channel(0u64);
        let (b, c) = (blocked.clone(), cuts.clone());
        let task = tokio::spawn(async move {
            while let Ok((mut inbound, _)) = l.accept().await {
                if b.load(std::sync::atomic::Ordering::SeqCst) {
                    continue;
                }
                let mut cut = c.subscribe();
                tokio::spawn(async move {
                    let Ok(mut out) = tokio::net::TcpStream::connect(target).await else {
                        return;
                    };
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut inbound, &mut out) => {}
                        _ = cut.changed() => {}
                    }
                });
            }
        });
        Self {
            url,
            blocked,
            cuts,
            task,
        }
    }

    fn cut(&self) {
        self.blocked
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.cuts.send_modify(|n| *n += 1);
    }

    fn restore(&self) {
        self.blocked
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for CutProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn stage(n: &N) -> Value {
    n.json("GET", "/api/pairing", None).await.1["stage"].clone()
}

/// #112: the joiner confirms and its relay link is cut (the app went to the background) while
/// the host confirms. Back within the grace, the pairing completes on both sides.
#[tokio::test]
async fn joiner_cut_off_after_its_confirm_resumes_and_pairs() {
    let url = relay().await;
    let proxy = CutProxy::start(&url).await;
    let opts = NodeOpts {
        pair_grace: Duration::from_secs(15),
        ..Default::default()
    };
    let a = start_opts(&url, "alpha", None, None, opts.clone()).await;
    let b = start_opts(&url, "beta", None, None, opts).await;
    println!("[Step 1/4] the joiner uses the code through a proxy it can be cut off by");
    let (_, inv) = a.json("POST", "/api/pairing/invite", None).await;
    let code = inv["code"].as_str().unwrap().replacen(&url, &proxy.url, 1);
    join_with(&b, &json!(code)).await;
    a.pending().await;
    b.pending().await;
    println!("[Step 2/4] the joiner confirms and is cut off; the host confirms meanwhile");
    post_ok(&b, "/api/pairing/confirm", None).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    proxy.cut();
    post_ok(
        &a,
        "/api/pairing/confirm",
        Some(json!({"trust_private": true})),
    )
    .await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(stage(&a).await, "finishing");
    assert_eq!(stage(&b).await, "finishing");
    println!("[Step 3/4] the joiner is back (and its app wakes the node)");
    proxy.restore();
    post_ok(&b, "/api/network/wake", None).await;
    println!("[Step 4/4] both list each other, no error");
    let v = pairing_ended(&a).await;
    assert_eq!(v["error"], Value::Null, "{v}");
    let v = pairing_ended(&b).await;
    assert_eq!(v["error"], Value::Null, "{v}");
    assert_eq!(member_count(&a), 1);
    assert_eq!(member_count(&b), 1);
}

/// With the grace, a peer that just disappears is waited for; one whose user cancels says so
/// at once instead.
#[tokio::test]
async fn cancel_while_confirming_reaches_the_other_side_at_once() {
    let url = relay().await;
    let opts = NodeOpts {
        pair_grace: Duration::from_secs(60),
        ..Default::default()
    };
    let a = start_opts(&url, "alpha", None, None, opts.clone()).await;
    let b = start_opts(&url, "beta", None, None, opts).await;
    to_confirm(&a, &b).await;
    println!("[Step 1/2] the host cancels while both see the numbers");
    let t0 = std::time::Instant::now();
    post_ok(&a, "/api/pairing/cancel", None).await;
    println!("[Step 2/2] the joiner hears it at once");
    let v = pairing_ended(&b).await;
    assert_eq!(err(&v), octo_net::pairing::REJECTED, "{v}");
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert_eq!(member_count(&a), 0);
    assert_eq!(member_count(&b), 0);
    assert_eq!(pairing_ended(&a).await["error"], Value::Null);
}

// ---------------------------------------------------------------- network-wide trust (#78)

/// Trust `n` grants member `id`, or `Null` when `id` is not a member there.
async fn trust_at(n: &N, id: &str) -> Value {
    let (_, v) = n.json("GET", "/api/nodes", None).await;
    v.as_array()
        .unwrap()
        .iter()
        .find(|x| x["node_id"] == id)
        .map(|x| x["trust"].clone())
        .unwrap_or(Value::Null)
}

/// Polls until `n` grants `id` the trust `want` (`Null` = not a member).
async fn wait_trust(n: &N, id: &str, want: Value) {
    for _ in 0..150 {
        if trust_at(n, id).await == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{id}: expected {want}, got {}", trust_at(n, id).await);
}

async fn set_trust(n: &N, id: &str, trust: &str) {
    let (s, v) = n
        .json(
            "PATCH",
            &format!("/api/nodes/{id}/trust"),
            Some(json!({"trust": trust})),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
}

/// Polls until `n` left its network because another device removed it.
async fn wait_removed(n: &N, by: &str) {
    for _ in 0..150 {
        let v = network(n).await;
        if v["removed_by"] == by {
            assert_eq!(v["joined"], false, "{v}");
            assert_eq!(node_count(n).await, 1);
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("never told it was removed: {}", network(n).await);
}

/// The membership file of a stopped node, edited in place.
fn edit_membership(dir: &tempfile::TempDir, f: impl FnOnce(&mut Value)) {
    let p = dir.path().join("membership.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    f(&mut v);
    std::fs::write(&p, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
}

#[tokio::test]
async fn downgrade_on_one_device_applies_on_every_full_member() {
    let (a, b, c, id_b, id_c) = trio().await;
    let id_a = a.id().await;
    // c reads b's Private first, which opens the c-b session the refusal is checked on. The
    // first dial may outlast the test's connect timeout under load (502, #139), so it is
    // retried; the refusal below is not.
    println!("[Step 1/3] c, still full, reads b's Private files");
    let p = format!("/api/nodes/{id_b}/files/private");
    let mut s = StatusCode::BAD_GATEWAY;
    for _ in 0..20 {
        s = raw(&c, "GET", &p).await.0;
        if s != StatusCode::BAD_GATEWAY {
            break;
        }
    }
    assert_eq!(s, StatusCode::OK, "c -> b before the downgrade");
    println!("[Step 2/3] a takes c out of Private; b follows");
    set_trust(&a, &id_c, "public").await;
    wait_trust(&b, &id_c, json!("public")).await;
    assert_eq!(trust_at(&b, &id_a).await, "full");
    println!("[Step 3/3] b stops serving Private data to c");
    for p in [
        format!("/api/nodes/{id_b}/sync/shares/aaaaaaaaaaaaaaaaaaaaaaaaaa/manifest"),
        format!("/api/nodes/{id_b}/files/private"),
    ] {
        let (s, _) = raw(&c, "GET", &p).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "c -> b {p}");
    }
}

#[tokio::test]
async fn removal_reaches_every_member_and_the_removed_device_is_told() {
    let (a, b, c, _id_b, id_c) = trio().await;
    println!("[Step 1/3] a removes c while c is online");
    let (s, _) = a.json("DELETE", &format!("/api/nodes/{id_c}"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    println!("[Step 2/3] b drops c");
    wait_trust(&b, &id_c, Value::Null).await;
    println!("[Step 3/3] c is told by whom and leaves the network");
    wait_removed(&c, "alpha").await;
    let (s, _) = c.json("POST", "/api/network/dismiss", None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(network(&c).await["removed_by"], Value::Null);
}

#[tokio::test]
async fn removed_device_offline_learns_it_from_a_tombstone_on_reconnect() {
    let (a, b, c, id_b, id_c) = trio().await;
    let id_a = a.id().await;
    println!("[Step 1/4] c is offline when a removes it");
    let dir_c = take_offline(c);
    let (s, _) = a.json("DELETE", &format!("/api/nodes/{id_c}"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    wait_trust(&b, &id_c, Value::Null).await;
    println!("[Step 2/4] a goes away; b restarts (the tombstone is on disk)");
    drop(a);
    let b = restart(take_offline(b)).await;
    println!("[Step 3/4] c comes back and only b is there to answer");
    let c = restart(dir_c).await;
    wait_removed(&c, "alpha").await;
    println!("[Step 4/4] b still has no c, c has no members");
    assert_eq!(trust_at(&b, &id_c).await, Value::Null);
    assert_eq!(trust_at(&c, &id_a).await, Value::Null);
    assert_eq!(trust_at(&c, &id_b).await, Value::Null);
}

#[tokio::test]
async fn offline_member_catches_up_on_trust() {
    let (a, b, c, id_b, id_c) = trio().await;
    println!("[Step 1/3] b is offline while a downgrades c");
    let dir_b = take_offline(b);
    set_trust(&a, &id_c, "public").await;
    println!("[Step 2/3] b comes back");
    let b = restart(dir_b).await;
    wait_online(&a, &id_b).await;
    println!("[Step 3/3] b has c as public");
    wait_trust(&b, &id_c, json!("public")).await;
    drop(c);
}

/// a hosts b (full) and c (public). Returns (a, b, c, id_b, id_c).
async fn trio_with_guest() -> (N, N, N, String, String) {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    let c = start(&url, "gamma", None, None).await;
    pair_nodes(&a, &b, Some(true)).await;
    let id_b = b.id().await;
    wait_online(&a, &id_b).await;
    pair_nodes(&a, &c, Some(false)).await;
    let id_c = c.id().await;
    wait_online(&a, &id_c).await;
    wait_member(&b, &id_c).await;
    (a, b, c, id_b, id_c)
}

#[tokio::test]
async fn public_device_cannot_change_anyones_trust() {
    let (a, b, c, id_b, id_c) = trio_with_guest().await;
    let id_a = a.id().await;
    // A guest is refused (403) before anything is recorded, also on its own side.
    let refused = |id: String, trust: &'static str| {
        let c = &c;
        async move {
            let (s, _) = c
                .json(
                    "PATCH",
                    &format!("/api/nodes/{id}/trust"),
                    Some(json!({"trust": trust})),
                )
                .await;
            assert_eq!(s, StatusCode::FORBIDDEN);
        }
    };
    println!("[Step 1/3] c tries to mark a and b as full, then to downgrade b");
    refused(id_a.clone(), "full").await;
    refused(id_b.clone(), "full").await;
    refused(id_b.clone(), "public").await;
    wait_online(&c, &id_a).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    println!("[Step 2/3] nobody else follows c");
    assert_eq!(trust_at(&a, &id_b).await, "full");
    assert_eq!(trust_at(&a, &id_c).await, "public");
    assert_eq!(trust_at(&b, &id_c).await, "public");
    assert_no_private_key(&a);
    println!("[Step 3/3] no device can raise itself");
    refused(id_c.clone(), "full").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(trust_at(&a, &id_c).await, "public");
    assert_eq!(trust_at(&b, &id_c).await, "public");
}

#[tokio::test]
async fn a_guest_knows_who_manages_and_changes_no_one() {
    // #162 (network v2 rule 5): a guest decides nothing about other devices (not even in its
    // own copy, where it would stop hearing the device it demoted), and it follows the managing
    // devices' decisions, so one that is raised by a device it saw taken out of Private and
    // back still takes it.
    let (a, b, c, id_b, id_c) = trio_with_guest().await;
    let id_a = a.id().await;
    wait_online(&c, &id_a).await;
    println!("[Step 1/4] a guest shows nobody with Private access");
    assert_eq!(trust_at(&c, &id_a).await, "public");
    println!("[Step 2/4] a takes b out of Private and back, then b raises c");
    set_trust(&a, &id_b, "public").await;
    assert!(guest_within(&b, true, Duration::from_secs(5)).await);
    set_trust(&a, &id_b, "full").await;
    assert!(guest_within(&b, false, Duration::from_secs(5)).await);
    // a told c at the same moment it told b.
    tokio::time::sleep(Duration::from_millis(500)).await;
    set_trust(&b, &id_c, "full").await;
    assert!(guest_within(&c, false, Duration::from_secs(5)).await);
    assert_eq!(trust_at(&c, &id_b).await, "full");
    println!("[Step 3/4] a makes c a guest again");
    set_trust(&a, &id_c, "public").await;
    assert!(guest_within(&c, true, Duration::from_secs(5)).await);
    println!("[Step 4/4] c may neither mark a or b as public nor remove them");
    for id in [&id_a, &id_b] {
        let (s, _) = c
            .json(
                "PATCH",
                &format!("/api/nodes/{id}/trust"),
                Some(json!({"trust": "public"})),
            )
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = c.json("DELETE", &format!("/api/nodes/{id}"), None).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }
    assert!(!guest_within(&b, true, Duration::from_secs(3)).await);
    assert_eq!(trust_at(&a, &id_b).await, "full");
    let (s, _) = a.json("DELETE", &format!("/api/nodes/{id_c}"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    wait_removed(&c, "alpha").await;
}

#[tokio::test]
async fn a_removed_guest_is_told() {
    let (a, _b, c, _id_b, id_c) = trio_with_guest().await;
    let (s, _) = a.json("DELETE", &format!("/api/nodes/{id_c}"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    wait_removed(&c, "alpha").await;
}

#[tokio::test]
async fn last_change_wins_and_an_older_one_is_ignored() {
    let (a, b, c, id_b, id_c) = trio().await;
    let id_a = a.id().await;
    println!("[Step 1/4] a downgrades c, then b takes c back into Private");
    set_trust(&a, &id_c, "public").await;
    wait_trust(&b, &id_c, json!("public")).await;
    set_trust(&b, &id_c, "full").await;
    wait_trust(&a, &id_c, json!("full")).await;
    println!("[Step 2/4] b is restored from an old copy that still has a's older decision");
    let dir_b = take_offline(b);
    edit_membership(&dir_b, |v| {
        for m in v["members"].as_array_mut().unwrap() {
            if m["node_id"] == id_c.as_str() {
                m["trust"] = json!("public");
                m["private"] = json!("none");
            }
        }
        for ch in v["changes"].as_array_mut().unwrap() {
            if ch["node_id"] == id_c.as_str() {
                ch["state"] = json!("public");
                ch["ts"] = json!(1);
                ch["by"] = json!(id_a);
            }
        }
    });
    let b = restart(dir_b).await;
    wait_online(&a, &id_b).await;
    println!("[Step 3/4] a ignores the stale decision and b takes the newer one");
    wait_trust(&b, &id_c, json!("full")).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(trust_at(&a, &id_c).await, "full");
    println!("[Step 4/4] c is full everywhere");
    assert_eq!(trust_at(&b, &id_c).await, "full");
    drop(c);
}

/// Polls `n` for up to `within` until it grants `id` the trust `want`.
async fn trust_within(n: &N, id: &str, want: Value, within: Duration) -> bool {
    let end = std::time::Instant::now() + within;
    while std::time::Instant::now() < end {
        if trust_at(n, id).await == want {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// Polls `n` for up to `within` until `GET /api/network` says `guest == want`.
async fn guest_within(n: &N, want: bool, within: Duration) -> bool {
    let end = std::time::Instant::now() + within;
    while std::time::Instant::now() < end {
        if network(n).await["guest"] == want {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
async fn a_downgraded_device_is_told_and_cannot_add_devices() {
    // #93 (testplan S3): b takes a out of Private. a is told within seconds, refuses to invite
    // (so c cannot join through a guest and nothing is one-sided), and can invite again once
    // it is back in Private.
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    let c = start(&url, "gamma", None, None).await;
    pair_nodes(&a, &b, Some(true)).await;
    let (id_a, id_b) = (a.id().await, b.id().await);
    wait_online(&a, &id_b).await;
    assert_eq!(network(&a).await["guest"], false);
    println!("[Step 1/4] b takes a out of Private; a knows within 5 s");
    set_trust(&b, &id_a, "public").await;
    assert!(guest_within(&a, true, Duration::from_secs(5)).await);
    assert_eq!(network(&b).await["guest"], false);
    println!("[Step 2/4] a cannot invite: c cannot join through it");
    let (s, v) = a.json("POST", "/api/pairing/invite", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(err(&v).contains("Mine"), "{v}");
    println!("[Step 3/4] no one-sided state: a and b list each other only, c is alone");
    assert_eq!(node_count(&a).await, 2);
    assert_eq!(node_count(&b).await, 2);
    assert_eq!(node_count(&c).await, 1);
    println!("[Step 4/4] b takes a back into Private: a can invite again");
    set_trust(&b, &id_a, "full").await;
    assert!(guest_within(&a, false, Duration::from_secs(5)).await);
    pair_nodes(&a, &c, Some(true)).await;
    let id_c = c.id().await;
    wait_online(&a, &id_c).await;
    wait_trust(&b, &id_c, json!("full")).await;
}

#[tokio::test]
async fn a_device_joined_as_a_guest_cannot_add_devices() {
    let (_a, b, _id_b) = paired_trust(None, None, Some(false)).await;
    assert_eq!(network(&b).await["guest"], true);
    let (s, _) = b.json("POST", "/api/pairing/invite", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_guest_joiner_raised_to_full_can_add_devices_without_pairing_again() {
    // b joined as a guest, so it has a as `public`; a's decision about b itself is still
    // taken (its own state only gates what b offers).
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    pair_nodes(&a, &b, Some(false)).await;
    let id_b = b.id().await;
    wait_online(&a, &id_b).await;
    assert_eq!(network(&b).await["guest"], true);
    println!("[Step 1/2] a raises b to full; b knows within 5 s");
    set_trust(&a, &id_b, "full").await;
    assert!(guest_within(&b, false, Duration::from_secs(5)).await);
    println!("[Step 2/2] b can invite");
    let (s, v) = b.json("POST", "/api/pairing/invite", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    post_ok(&b, "/api/pairing/cancel", None).await;
}

#[tokio::test]
async fn a_re_paired_device_has_its_new_trust_on_every_member_within_seconds() {
    // #94 (testplan S5): c kept b's old `public` while its session with a stayed up.
    let (a, b, c, id_b, id_c) = trio().await;
    println!("[Step 1/3] a takes b out of Private; c follows");
    set_trust(&a, &id_b, "public").await;
    wait_trust(&c, &id_b, json!("public")).await;
    println!("[Step 2/3] b leaves and a pairs it again as full");
    let r = b.call("POST", "/api/network/leave", None).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    pair_nodes(&a, &b, Some(true)).await;
    wait_online(&a, &id_b).await;
    println!("[Step 3/3] c has b as full within 5 s, b has c as full");
    assert!(
        trust_within(&c, &id_b, json!("full"), Duration::from_secs(5)).await,
        "c still has b as {}",
        trust_at(&c, &id_b).await
    );
    wait_trust(&b, &id_c, json!("full")).await;
    wait_online(&c, &id_b).await;
}

#[tokio::test]
async fn devices_with_the_same_name_are_told_apart() {
    // #100: two devices with one name. Where both appear (the device list, the numbers card)
    // each carries a short id.
    let url = relay().await;
    let a = start(&url, "octo", None, None).await;
    let b = start(&url, "octo", None, None).await;
    let (id_a, id_b) = (a.id().await, b.id().await);
    let tag = |id: &str| format!("octo ({})", &id[..4]);
    println!("[Step 1/3] the numbers card names the other device with its id on both sides");
    let (_, inv) = a.json("POST", "/api/pairing/invite", None).await;
    let (s, v) = b
        .json(
            "POST",
            "/api/pairing/join",
            Some(json!({"code": inv["code"], "name": "octo"})),
        )
        .await;
    assert!(s.is_success(), "{v}");
    let (pa, pb) = (a.pending().await, b.pending().await);
    assert_eq!(pa["peer_name"], tag(&id_b), "{pa}");
    assert_eq!(pb["peer_name"], tag(&id_a), "{pb}");
    println!("[Step 2/3] paired: each list shows both with their ids");
    post_ok(
        &a,
        "/api/pairing/confirm",
        Some(json!({"trust_private": true})),
    )
    .await;
    post_ok(&b, "/api/pairing/confirm", None).await;
    wait_online(&a, &id_b).await;
    for n in [&a, &b] {
        assert_eq!(name_at(n, &id_a).await, tag(&id_a).as_str());
        assert_eq!(name_at(n, &id_b).await, tag(&id_b).as_str());
    }
    println!("[Step 3/3] once b is renamed, no id is shown any more");
    let (s, _) = b
        .json(
            "PATCH",
            "/api/settings",
            Some(json!({"node_name": "Laptop"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    wait_name(&a, &id_b, "Laptop").await;
    assert_eq!(name_at(&a, &id_a).await, "octo");
}

/// Name `n` shows for member `id` (`Null` when not a member).
async fn name_at(n: &N, id: &str) -> Value {
    let (_, v) = n.json("GET", "/api/nodes", None).await;
    v.as_array()
        .unwrap()
        .iter()
        .find(|x| x["node_id"] == id)
        .map(|x| x["name"].clone())
        .unwrap_or(Value::Null)
}

async fn wait_name(n: &N, id: &str, want: &str) {
    for _ in 0..150 {
        if name_at(n, id).await == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{id}: expected name {want}, got {}", name_at(n, id).await);
}

#[tokio::test]
async fn a_rename_reaches_every_member_also_one_that_was_offline() {
    let (a, b, c, id_b, id_c) = trio().await;
    println!("[Step 1/3] c goes offline, b renames itself");
    let dir_c = take_offline(c);
    let (s, v) = b
        .json(
            "PATCH",
            "/api/settings",
            Some(json!({"node_name": "bravo"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    println!("[Step 2/3] a shows the new name");
    wait_name(&a, &id_b, "bravo").await;
    println!("[Step 3/3] c learns it when it is back");
    let c = restart(dir_c).await;
    wait_online(&b, &id_c).await;
    wait_name(&c, &id_b, "bravo").await;
    assert_eq!(name_at(&c, &a.id().await).await, "alpha");
}

#[tokio::test]
async fn a_device_renamed_and_paired_again_has_its_new_name_on_every_member() {
    // #150: a phone renamed, then paired again, kept its old name on the other devices.
    let (a, b, c, id_b, _id_c) = trio().await;
    println!("[Step 1/3] b leaves the network and is renamed");
    let r = b.call("POST", "/api/network/leave", None).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let (s, v) = b
        .json(
            "PATCH",
            "/api/settings",
            Some(json!({"node_name": "bravo"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    println!("[Step 2/3] a pairs b again");
    pair_nodes(&a, &b, Some(true)).await;
    wait_online(&a, &id_b).await;
    println!("[Step 3/3] a and c show the new name");
    wait_name(&a, &id_b, "bravo").await;
    wait_name(&c, &id_b, "bravo").await;
}

#[tokio::test]
async fn a_guest_rename_is_taken_too() {
    let (a, b, c, _id_b, id_c) = trio_with_guest().await;
    let (s, _) = c
        .json("PATCH", "/api/settings", Some(json!({"node_name": "vps"})))
        .await;
    assert_eq!(s, StatusCode::OK);
    wait_name(&a, &id_c, "vps").await;
    drop(b);
}

#[tokio::test]
async fn a_member_offline_while_another_device_joined_learns_it_on_reconnect() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    pair_nodes(&a, &b, Some(true)).await;
    let id_b = b.id().await;
    wait_online(&a, &id_b).await;
    println!("[Step 1/3] b is offline while a pairs c");
    let dir_b = take_offline(b);
    let c = start(&url, "gamma", None, None).await;
    pair_nodes(&a, &c, Some(true)).await;
    let id_c = c.id().await;
    wait_member(&a, &id_c).await;
    println!("[Step 2/3] a restarts (its queued announcement is gone), then b comes back");
    let a = restart(take_offline(a)).await;
    let b = restart(dir_b).await;
    wait_online(&a, &id_b).await;
    println!("[Step 3/3] b has c, with the trust a gave it");
    wait_trust(&b, &id_c, json!("full")).await;
    drop(c);
}

// ---------------------------------------------------------------- recovery phrase, master key

/// The id of the master key `n` holds, or `Null`.
async fn master_at(n: &N) -> Value {
    let (s, v) = n.json("GET", "/api/recovery", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v["key"]["id"].clone()
}

/// Polls until `n` holds the master key `want` (`Null` = none).
async fn wait_master(n: &N, want: &Value) {
    for _ in 0..150 {
        if master_at(n).await == *want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("master key: expected {want}, got {}", master_at(n).await);
}

/// New words from `n`, saved nowhere yet.
async fn draft(n: &N) -> Vec<String> {
    let (s, v) = n.json("POST", "/api/recovery/phrase/draft", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let words: Vec<String> = v["words"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(words.len(), 12);
    words
}

fn words_body(words: &[String]) -> Value {
    json!({ "words": words.join(" ") })
}

/// Makes the phrase in two steps, as the UI does: the words, then saving them.
async fn new_phrase(n: &N) -> (Vec<String>, Value) {
    let words = draft(n).await;
    let (s, v) = n
        .json("POST", "/api/recovery/phrase", Some(words_body(&words)))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    (words, v["id"].clone())
}

/// Whether any file under `dir` contains `needle`.
fn any_file_contains(dir: &std::path::Path, needle: &[u8]) -> bool {
    std::fs::read_dir(dir).unwrap().flatten().any(|e| {
        let p = e.path();
        if p.is_dir() {
            any_file_contains(&p, needle)
        } else {
            std::fs::read(&p)
                .map(|b| b.windows(needle.len()).any(|w| w == needle))
                .unwrap_or(false)
        }
    })
}

#[tokio::test]
async fn a_new_phrase_gives_the_master_key_to_full_devices_only() {
    let (a, b, c, _id_b, _id_c) = trio_with_guest().await;
    println!("[Step 1/4] a makes the recovery phrase, once");
    assert_eq!(master_at(&a).await, Value::Null);
    let (words, id) = new_phrase(&a).await;
    assert_eq!(master_at(&a).await, id);
    let other = draft(&a).await;
    let (s, _) = a
        .json("POST", "/api/recovery/phrase", Some(words_body(&other)))
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    println!("[Step 2/4] the phrase is nowhere on disk");
    let three = words[..3].join(" ");
    assert!(!any_file_contains(a.dir.path(), three.as_bytes()));
    println!("[Step 3/4] the full device b gets the key, the guest c does not");
    wait_master(&b, &id).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(master_at(&c).await, Value::Null);
    println!("[Step 4/4] a guest makes no phrase");
    let (s, _) = c.json("POST", "/api/recovery/phrase/draft", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = c
        .json("POST", "/api/recovery/phrase", Some(words_body(&words)))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_full_device_without_the_key_yet_cannot_make_a_second_phrase() {
    let (a, b, _c, _id_b, _id_c) = trio_with_guest().await;
    let (_, id) = new_phrase(&a).await;
    wait_master(&b, &id).await;
    let want = recovery_at(&b).await;
    let a_id = a.id().await;
    println!("[Step 1/2] b, alone, knows of the phrase but has lost the key it got");
    let _a = take_offline(a);
    let dir = take_offline(b);
    std::fs::remove_file(dir.path().join("keys").join("master.key")).unwrap();
    let b = restart(dir).await;
    assert_eq!(master_at(&b).await, Value::Null);
    assert_eq!(recovery_at(&b).await, want);
    let (_, v) = b.json("GET", "/api/recovery", None).await;
    assert_eq!(v["made"]["by"], json!(a_id), "{v}");
    assert!(v["made"]["ts"].as_u64().is_some(), "{v}");
    println!("[Step 2/2] a new phrase there would void the words written down: refused");
    let words = draft(&b).await;
    let (s, v) = b
        .json("POST", "/api/recovery/phrase", Some(words_body(&words)))
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(master_at(&b).await, Value::Null);
    assert_eq!(recovery_at(&b).await, want);
}

#[tokio::test]
async fn a_phrase_is_saved_only_when_the_words_shown_last_come_back() {
    let (a, b, _c, _id_b, _id_c) = trio_with_guest().await;
    println!("[Step 1/5] words alone save nothing and are nowhere on disk");
    let first = draft(&a).await;
    assert_eq!(master_at(&a).await, Value::Null);
    assert!(!any_file_contains(
        a.dir.path(),
        first[..3].join(" ").as_bytes()
    ));
    println!("[Step 2/5] only the words shown last are taken");
    let last = draft(&a).await;
    let (s, v) = a
        .json("POST", "/api/recovery/phrase", Some(words_body(&first)))
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    let chosen = octo_core::recovery::Phrase::generate().unwrap().words();
    let chosen: Vec<String> = chosen.iter().map(|w| w.to_string()).collect();
    let (s, _) = a
        .json("POST", "/api/recovery/phrase", Some(words_body(&chosen)))
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = a
        .json(
            "POST",
            "/api/recovery/phrase",
            Some(json!({ "words": "not a phrase" })),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(master_at(&a).await, Value::Null);
    println!("[Step 3/5] the words shown last make the key");
    let (s, v) = a
        .json("POST", "/api/recovery/phrase", Some(words_body(&last)))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["id"], master_of(&last));
    assert_eq!(master_at(&a).await, master_of(&last));
    wait_master(&b, &master_of(&last)).await;
    println!("[Step 4/5] sending them again (the answer was lost) changes nothing");
    let (s, v) = a
        .json("POST", "/api/recovery/phrase", Some(words_body(&last)))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["id"], master_of(&last));
    println!("[Step 5/5] a replacement goes the same way and repeats the same way");
    let next = draft(&a).await;
    let (s, v) = a
        .json(
            "POST",
            "/api/recovery/phrase/replace",
            Some(words_body(&next)),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["id"], master_of(&next));
    let (s, v) = a
        .json(
            "POST",
            "/api/recovery/phrase/replace",
            Some(words_body(&next)),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["id"], master_of(&next));
    wait_master(&b, &master_of(&next)).await;
}

#[tokio::test]
async fn the_master_key_follows_access_to_private() {
    let (a, b, c, id_b, id_c) = trio_with_guest().await;
    let (_, id) = new_phrase(&a).await;
    wait_master(&b, &id).await;
    println!("[Step 1/3] c is raised to full and gets the key");
    set_trust(&a, &id_c, "full").await;
    wait_master(&c, &id).await;
    println!("[Step 2/3] b is taken out of Private and forgets it");
    set_trust(&a, &id_b, "public").await;
    wait_master(&b, &Value::Null).await;
    println!("[Step 3/3] c is removed from the network and forgets it");
    let (s, _) = a.json("DELETE", &format!("/api/nodes/{id_c}"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    wait_removed(&c, "alpha").await;
    assert_eq!(master_at(&c).await, Value::Null);
}

#[tokio::test]
async fn a_device_paired_after_the_phrase_gets_the_key_only_when_full() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    let c = start(&url, "gamma", None, None).await;
    println!("[Step 1/2] a device alone makes the phrase");
    let (_, id) = new_phrase(&a).await;
    println!("[Step 2/2] b joins as full, c as a guest");
    pair_nodes(&a, &b, Some(true)).await;
    wait_online(&a, &b.id().await).await;
    pair_nodes(&a, &c, Some(false)).await;
    wait_master(&b, &id).await;
    let id_c = c.id().await;
    wait_online(&a, &id_c).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(master_at(&c).await, Value::Null);
}

async fn set_private(n: &N, id: &str, private: &str) -> StatusCode {
    let (s, _) = n
        .json(
            "PATCH",
            &format!("/api/nodes/{id}/private"),
            Some(json!({"private": private})),
        )
        .await;
    s
}

/// Polls until `n` lists member `id` with Private access `want`.
async fn wait_private(n: &N, id: &str, want: &str) {
    for _ in 0..100 {
        let (_, v) = n.json("GET", "/api/nodes", None).await;
        let found = v
            .as_array()
            .and_then(|l| l.iter().find(|x| x["node_id"] == id))
            .map(|x| x["private"].clone());
        if found == Some(json!(want)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{id} never became `{want}` Private");
}

#[tokio::test]
async fn a_storing_device_is_set_network_wide_and_gets_no_key() {
    let (a, b, c, id_b, id_c) = trio_with_guest().await;
    let (_, id) = new_phrase(&a).await;
    wait_master(&b, &id).await;
    println!("[Step 1/4] a makes c a store; every full device sees it");
    assert_eq!(
        set_private(&a, &id_c, "stores").await,
        StatusCode::NO_CONTENT
    );
    wait_private(&a, &id_c, "stores").await;
    wait_private(&b, &id_c, "stores").await;
    println!("[Step 2/4] c is a guest and holds no key");
    let (_, net) = c.json("GET", "/api/network", None).await;
    assert_eq!(net["guest"], json!(true), "{net}");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(master_at(&c).await, Value::Null);
    println!("[Step 3/4] a store decides nothing");
    assert_eq!(set_private(&c, &id_b, "none").await, StatusCode::FORBIDDEN);
    assert_eq!(
        set_private(&a, &id_b, "everything").await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    println!("[Step 4/4] a full device made a store forgets the key");
    assert_eq!(
        set_private(&a, &id_b, "stores").await,
        StatusCode::NO_CONTENT
    );
    wait_master(&b, &Value::Null).await;
}

/// The public recovery key `n` knows (hex), or `Null`.
async fn recovery_at(n: &N) -> Value {
    let (s, v) = n.json("GET", "/api/recovery", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v["recovery"].clone()
}

/// Polls until `n` knows the recovery key `want`.
async fn wait_recovery(n: &N, want: &Value) {
    for _ in 0..150 {
        if recovery_at(n).await == *want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "recovery key: expected {want}, got {}",
        recovery_at(n).await
    );
}

/// The public recovery key the phrase `words` gives, in hex.
fn recovery_of(words: &[String]) -> Value {
    let p = octo_core::recovery::Phrase::parse(&words.join(" ")).unwrap();
    let hex: String = p
        .recovery()
        .public()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    json!(hex)
}

#[tokio::test]
async fn every_member_learns_the_recovery_key_and_only_full_ones_the_master_key() {
    let (a, b, c, _id_b, id_c) = trio_with_guest().await;
    println!("[Step 1/3] c stores Private before there is a phrase");
    assert_eq!(
        set_private(&a, &id_c, "stores").await,
        StatusCode::NO_CONTENT
    );
    wait_private(&b, &id_c, "stores").await;
    assert_eq!(recovery_at(&c).await, Value::Null);
    println!("[Step 2/3] a makes the phrase: its recovery key is the phrase's");
    let (words, id) = new_phrase(&a).await;
    let want = recovery_of(&words);
    assert_eq!(recovery_at(&a).await, want);
    println!("[Step 3/3] the full device b and the store c learn it, c gets no master key");
    wait_recovery(&b, &want).await;
    wait_recovery(&c, &want).await;
    wait_master(&b, &id).await;
    assert_eq!(master_at(&c).await, Value::Null);
}

#[tokio::test]
async fn a_device_paired_after_the_phrase_learns_the_recovery_key() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let c = start(&url, "gamma", None, None).await;
    let (words, _) = new_phrase(&a).await;
    pair_nodes(&a, &c, Some(false)).await;
    wait_recovery(&c, &recovery_of(&words)).await;
    assert_eq!(master_at(&c).await, Value::Null);
}

#[tokio::test]
async fn a_device_with_an_older_master_key_knows_its_recovery_key_after_a_restart() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let (words, _) = new_phrase(&a).await;
    println!("[Step 1/2] a membership file from before the recovery key");
    let dir = take_offline(a);
    let path = dir.path().join("membership.json");
    let mut m: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    m.as_object_mut().unwrap().remove("recovery");
    std::fs::write(&path, serde_json::to_vec(&m).unwrap()).unwrap();
    println!("[Step 2/2] the restarted device derives it from the master key it holds");
    let a = restart(dir).await;
    assert_eq!(recovery_at(&a).await, recovery_of(&words));
}

async fn replace_phrase(n: &N) -> (Vec<String>, Value) {
    let words = draft(n).await;
    let (s, v) = n
        .json(
            "POST",
            "/api/recovery/phrase/replace",
            Some(words_body(&words)),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    (words, v["id"].clone())
}

/// The master key id the phrase `words` gives.
fn master_of(words: &[String]) -> Value {
    let p = octo_core::recovery::Phrase::parse(&words.join(" ")).unwrap();
    json!(p.master_key().id())
}

#[tokio::test]
async fn a_new_phrase_replaces_the_old_one_on_every_member() {
    let (a, b, c, _id_b, _id_c) = trio_with_guest().await;
    println!("[Step 1/5] nothing to replace before there is a phrase");
    let early = draft(&a).await;
    let (s, _) = a
        .json(
            "POST",
            "/api/recovery/phrase/replace",
            Some(words_body(&early)),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (old_words, old_id) = new_phrase(&a).await;
    wait_master(&b, &old_id).await;
    wait_recovery(&c, &recovery_of(&old_words)).await;
    println!("[Step 2/5] a replaces it: new words, new key, new recovery key");
    let (words, id) = replace_phrase(&a).await;
    assert_ne!(words, old_words);
    assert_ne!(id, old_id);
    assert_eq!(id, master_of(&words));
    assert_eq!(master_at(&a).await, id);
    assert_eq!(recovery_at(&a).await, recovery_of(&words));
    println!("[Step 3/5] the full device b and the guest c follow");
    wait_master(&b, &id).await;
    wait_recovery(&b, &recovery_of(&words)).await;
    wait_recovery(&c, &recovery_of(&words)).await;
    assert_eq!(master_at(&c).await, Value::Null);
    println!("[Step 4/5] replaced twice in a row, the last one wins everywhere");
    let (_, _) = replace_phrase(&a).await;
    let (last_words, last_id) = replace_phrase(&a).await;
    wait_master(&b, &last_id).await;
    wait_recovery(&c, &recovery_of(&last_words)).await;
    assert_eq!(master_at(&a).await, last_id);
    println!("[Step 5/5] a guest replaces nothing");
    let (s, _) = c
        .json(
            "POST",
            "/api/recovery/phrase/replace",
            Some(words_body(&last_words)),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_phrase_replaced_on_another_device_is_followed_there_too() {
    let (a, b, _c, _id_b, _id_c) = trio_with_guest().await;
    let (_, old_id) = new_phrase(&a).await;
    wait_master(&b, &old_id).await;
    println!("[Step 1/1] b replaces the phrase a made: a takes b's key");
    let (words, id) = replace_phrase(&b).await;
    wait_master(&a, &id).await;
    wait_recovery(&a, &recovery_of(&words)).await;
}

#[tokio::test]
async fn a_member_offline_while_the_phrase_is_replaced_catches_up() {
    let (a, b, c, id_b, _id_c) = trio_with_guest().await;
    let (_, old_id) = new_phrase(&a).await;
    wait_master(&b, &old_id).await;
    println!("[Step 1/2] b is offline while a replaces the phrase");
    let dir_b = take_offline(b);
    let (words, id) = replace_phrase(&a).await;
    wait_recovery(&c, &recovery_of(&words)).await;
    println!("[Step 2/2] b comes back with the old key and takes the new one");
    let b = restart(dir_b).await;
    wait_online(&a, &id_b).await;
    wait_master(&b, &id).await;
    wait_recovery(&b, &recovery_of(&words)).await;
    println!("[Final] b's old key did not come back to a or c");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(master_at(&a).await, id);
    assert_eq!(recovery_at(&c).await, recovery_of(&words));
}

#[tokio::test]
async fn the_vault_is_sealed_again_under_a_new_phrase() {
    use octo_core::storage::Space;
    let (a, b, c, _id_b, id_c) = trio_with_vaults(Duration::from_secs(3600)).await;
    let id_a = a.id().await;
    a.hub
        .files()
        .write(Space::Private, "note.txt", b"VAULT-AFTER-ROTATION")
        .unwrap();
    let (old_words, id) = new_phrase(&a).await;
    wait_master(&b, &id).await;
    assert_eq!(
        set_private(&a, &id_c, "stores").await,
        StatusCode::NO_CONTENT
    );
    wait_vault(&c, &id_a, &old_words, |i| i.entries.len() == 1).await;
    println!("[Step 1/1] after a new phrase the vault opens with it, without waiting a round");
    let (words, _) = replace_phrase(&a).await;
    let keys = octo_core::vault::VaultKeys::from_master(
        &octo_core::recovery::Phrase::parse(&words.join(" "))
            .unwrap()
            .master_key(),
    );
    let store = octo_core::vault::VaultStore::new(&c.dir.path().join("vault"));
    for _ in 0..150 {
        if let Ok(Some(sealed)) = store.index(&id_a)
            && let Ok(idx) = keys.open_index(&id_a, &sealed)
        {
            let e = &idx.entries[0];
            assert_eq!(
                vault_plain(&c, &id_a, &words, &e.blob),
                b"VAULT-AFTER-ROTATION"
            );
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the vault on c never opened with the new phrase");
}

/// a and b full, c public; every device pushes its vault every `vault_every`.
async fn trio_with_vaults(vault_every: Duration) -> (N, N, N, String, String) {
    let url = relay().await;
    let opts = || NodeOpts {
        pair_grace: PAIR_GRACE,
        vault_every,
        vault_retry: Duration::from_millis(300),
        ..Default::default()
    };
    let a = start_opts(&url, "alpha", None, None, opts()).await;
    let b = start_opts(&url, "beta", None, None, opts()).await;
    let c = start_opts(&url, "gamma", None, None, opts()).await;
    pair_nodes(&a, &b, Some(true)).await;
    let id_b = b.id().await;
    wait_online(&a, &id_b).await;
    pair_nodes(&a, &c, Some(false)).await;
    let id_c = c.id().await;
    wait_online(&a, &id_c).await;
    wait_member(&b, &id_c).await;
    (a, b, c, id_b, id_c)
}

/// The index `owner` keeps in `keeper`'s vault, opened with the phrase; polls until `done`.
async fn wait_vault(
    keeper: &N,
    owner: &str,
    words: &[String],
    done: impl Fn(&octo_core::vault::VaultIndex) -> bool,
) -> octo_core::vault::VaultIndex {
    let phrase = octo_core::recovery::Phrase::parse(&words.join(" ")).unwrap();
    let keys = octo_core::vault::VaultKeys::from_master(&phrase.master_key());
    let store = octo_core::vault::VaultStore::new(&keeper.dir.path().join("vault"));
    let mut last = None;
    // Ends as soon as it is there; the limit leaves room for megabytes on a busy machine.
    for _ in 0..450 {
        if let Ok(Some(sealed)) = store.index(owner) {
            let idx = keys.open_index(owner, &sealed).unwrap();
            if done(&idx) {
                return idx;
            }
            last = Some(idx);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("vault of {owner}: never as expected, last {last:?}");
}

fn vault_plain(keeper: &N, owner: &str, words: &[String], blob: &str) -> Vec<u8> {
    use std::io::Read;
    let phrase = octo_core::recovery::Phrase::parse(&words.join(" ")).unwrap();
    let keys = octo_core::vault::VaultKeys::from_master(&phrase.master_key());
    let store = octo_core::vault::VaultStore::new(&keeper.dir.path().join("vault"));
    let mut out = Vec::new();
    keys.open_blob(blob, store.open_blob(owner, blob).unwrap())
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

#[tokio::test]
async fn a_storing_device_keeps_sealed_copies_of_private() {
    use octo_core::storage::Space;
    let (a, b, c, id_b, id_c) = trio_with_vaults(Duration::from_millis(300)).await;
    let id_a = a.id().await;
    a.hub
        .files()
        .write(Space::Private, "diary/secret-name.txt", b"TOP-SECRET-VAULT")
        .unwrap();
    a.hub
        .files()
        .write(Space::Private, "gone.txt", b"bye")
        .unwrap();
    let (words, id) = new_phrase(&a).await;
    wait_master(&b, &id).await;
    println!("[Step 1/5] c made a store gets a's Private, sealed");
    assert_eq!(
        set_private(&a, &id_c, "stores").await,
        StatusCode::NO_CONTENT
    );
    let idx = wait_vault(&c, &id_a, &words, |i| i.entries.len() == 3).await;
    let secret = idx
        .entries
        .iter()
        .find(|e| e.path == "diary/secret-name.txt")
        .unwrap();
    assert_eq!(
        vault_plain(&c, &id_a, &words, &secret.blob),
        b"TOP-SECRET-VAULT"
    );
    println!("[Step 2/5] c holds no plaintext names or content, and no key");
    assert!(!any_file_contains(c.dir.path(), b"secret-name"));
    assert!(!any_file_contains(c.dir.path(), b"TOP-SECRET-VAULT"));
    assert_eq!(master_at(&c).await, Value::Null);
    println!("[Step 3/5] b keeps its own (empty) vault on c");
    wait_vault(&c, &id_b, &words, |i| i.entries.is_empty()).await;
    println!("[Step 4/5] a deleted file is marked in the index, and its content stays");
    let gone = idx
        .entries
        .iter()
        .find(|e| e.path == "gone.txt")
        .unwrap()
        .blob
        .clone();
    a.hub.files().delete(Space::Private, "gone.txt").unwrap();
    let idx = wait_vault(&c, &id_a, &words, |i| i.entries.len() == 2).await;
    assert_eq!(idx.gone.len(), 1);
    assert_eq!(idx.gone[0].entry.path, "gone.txt");
    assert_eq!(vault_plain(&c, &id_a, &words, &gone), b"bye");
    println!("[Step 5/5] c no longer a store: what it holds stays");
    assert_eq!(set_private(&a, &id_c, "none").await, StatusCode::NO_CONTENT);
    wait_own_storage(&c, false).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(vault_plain(&c, &id_a, &words, &gone), b"bye");
}

/// Turns the storage of member `id` on or off, as `n` decides.
async fn set_storage(n: &N, id: &str, on: bool) -> StatusCode {
    let uri = format!("/api/nodes/{id}/storage");
    n.json("PATCH", &uri, Some(json!({"private": on}))).await.0
}

/// Polls until `n` knows whether it stores Private itself.
async fn wait_own_storage(n: &N, want: bool) {
    for _ in 0..150 {
        let (_, v) = n.json("GET", "/api/nodes", None).await;
        let own = v
            .as_array()
            .and_then(|l| l.iter().find(|x| x["is_self"] == json!(true)));
        if own.is_some_and(|x| x["stores"] == json!(want)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("own storage never became {want}");
}

/// The storage of `keeper` as `n` shows it; polls until `done`.
async fn wait_storage(n: &N, keeper: &str, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    for _ in 0..200 {
        let (s, v) = n
            .json("GET", &format!("/api/vault/{keeper}/storage"), None)
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        if done(&v) {
            return v;
        }
        last = v;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("storage never {what}: {last}");
}

/// The row of `owner` in a storage view.
fn row<'a>(v: &'a Value, owner: &str) -> &'a Value {
    v["owners"]
        .as_array()
        .and_then(|l| l.iter().find(|o| o["node_id"] == json!(owner)))
        .unwrap_or(&Value::Null)
}

/// The blob files `keeper` holds for `owner`, with the time each was written.
fn blob_times(keeper: &N, owner: &str) -> Vec<(String, std::time::SystemTime)> {
    let dir = keeper.dir.path().join("vault").join(owner).join("blobs");
    let Ok(rd) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut out: Vec<_> = rd
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e))
        .filter(|(n, _)| !n.starts_with("tmp-"))
        .filter_map(|(n, e)| Some((n, e.metadata().ok()?.modified().ok()?)))
        .collect();
    out.sort();
    out
}

/// 400 kB that differ for every `i`.
fn chunk(i: u32) -> Vec<u8> {
    (0..400_000u32)
        .map(|j| ((i * 31 + j) % 251) as u8)
        .collect()
}

/// a and b full with a phrase, c a guest; vaults go out only after a change, on connect or
/// when woken (the timer never comes).
async fn trio_with_phrase() -> (N, N, N, String, String, Vec<String>) {
    let (a, b, c, id_b, id_c) = trio_with_vaults(Duration::from_secs(3600)).await;
    let (words, id) = new_phrase(&a).await;
    wait_master(&b, &id).await;
    (a, b, c, id_b, id_c, words)
}

#[tokio::test]
async fn access_and_storage_in_any_order_keep_what_is_stored() {
    use octo_core::storage::Space;
    let (a, _b, c, _id_b, id_c, words) = trio_with_phrase().await;
    let id_a = a.id().await;
    a.hub
        .files()
        .write(Space::Private, "kept.txt", b"kept")
        .unwrap();
    assert_eq!(set_storage(&a, &id_c, true).await, StatusCode::NO_CONTENT);
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 1).await;
    let before = blob_times(&c, &id_a);
    assert_eq!(before.len(), 1);

    println!("[Step 1/4] full access next to storage: c is no guest and goes on storing");
    let access = |level: &'static str| {
        let (a, uri) = (&a, format!("/api/nodes/{id_c}/trust"));
        async move { a.json("PATCH", &uri, Some(json!({"trust": level}))).await.0 }
    };
    assert_eq!(access("full").await, StatusCode::NO_CONTENT);
    wait_private(&a, &id_c, "full").await;
    let mut guest = Value::Null;
    for _ in 0..100 {
        guest = c.json("GET", "/api/network", None).await.1["guest"].clone();
        if guest == json!(false) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(guest, json!(false));
    wait_own_storage(&c, true).await;
    a.hub
        .files()
        .write(Space::Private, "second.txt", b"2")
        .unwrap();
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 2).await;

    println!("[Step 2/4] storage off, then access off: everything stays");
    assert_eq!(set_storage(&a, &id_c, false).await, StatusCode::NO_CONTENT);
    wait_own_storage(&c, false).await;
    assert_eq!(access("public").await, StatusCode::NO_CONTENT);
    wait_private(&a, &id_c, "none").await;
    let held = blob_times(&c, &id_a);
    assert_eq!(held.len(), 2);
    assert!(held.contains(&before[0]), "written once, never again");

    println!("[Step 3/4] what changes meanwhile does not go out");
    a.hub
        .files()
        .write(Space::Private, "third.txt", b"3")
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1800)).await;
    assert_eq!(blob_times(&c, &id_a), held);

    println!("[Step 4/4] storage on again sends only what is missing");
    assert_eq!(set_storage(&a, &id_c, true).await, StatusCode::NO_CONTENT);
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 3).await;
    let after = blob_times(&c, &id_a);
    assert_eq!(after.len(), 3);
    assert!(held.iter().all(|b| after.contains(b)), "sent again");
}

#[tokio::test]
async fn a_change_goes_out_at_once_to_every_storage_device() {
    use octo_core::storage::Space;
    let (a, b, c, id_b, id_c, words) = trio_with_phrase().await;
    let id_a = a.id().await;
    println!("[Step 1/3] the guest c and the full device b both store");
    for id in [&id_b, &id_c] {
        assert_eq!(set_storage(&a, id, true).await, StatusCode::NO_CONTENT);
    }
    wait_own_storage(&b, true).await;
    wait_own_storage(&c, true).await;
    let none = |i: &octo_core::vault::VaultIndex| i.entries.is_empty();
    wait_vault(&b, &id_a, &words, none).await;
    wait_vault(&c, &id_a, &words, none).await;
    println!("[Step 2/3] a file of a reaches both without waiting for a round");
    let t = tokio::time::Instant::now();
    a.hub
        .files()
        .write(Space::Private, "new.txt", b"new")
        .unwrap();
    let ib = wait_vault(&b, &id_a, &words, |i| i.entries.len() == 1).await;
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 1).await;
    assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
    assert_eq!(vault_plain(&b, &id_a, &words, &ib.entries[0].blob), b"new");
    println!("[Extra] whoever is asked, both keep the same files of a, by content");
    let mut digests = vec![];
    for id in [&id_b, &id_c] {
        let (s, v) = a.json("GET", &format!("/api/vault/{id}"), None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let of_a = v["owners"].as_array().unwrap().iter();
        let of_a = of_a.clone().find(|o| o["owner"] == json!(id_a)).unwrap();
        digests.push(of_a["digest"].as_str().unwrap().to_string());
    }
    assert_eq!(digests[0], digests[1]);
    println!("[Step 3/3] b, full itself, stores its own on c");
    b.hub
        .files()
        .write(Space::Private, "of-b.txt", b"b")
        .unwrap();
    wait_vault(&c, &id_b, &words, |i| i.entries.len() == 1).await;
    println!("[Extra] with one storage device away the other still gets every change");
    let _gone = take_offline(c);
    a.hub.files().write(Space::Private, "2.txt", b"2").unwrap();
    wait_vault(&b, &id_a, &words, |i| i.entries.len() == 2).await;
}

#[tokio::test]
async fn a_cut_upload_goes_on_with_what_is_missing() {
    use octo_core::storage::Space;
    let (a, _b, c, _id_b, id_c, words) = trio_with_phrase().await;
    let id_a = a.id().await;
    for i in 0..40 {
        a.hub
            .files()
            .write(Space::Private, &format!("f{i:02}.bin"), &chunk(i))
            .unwrap();
    }
    assert_eq!(set_storage(&a, &id_c, true).await, StatusCode::NO_CONTENT);
    println!("[Step 1/3] c goes away in the middle");
    let mut held = vec![];
    for _ in 0..1000 {
        held = blob_times(&c, &id_a);
        if held.len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(held.len() >= 3 && held.len() < 40, "{}", held.len());
    let dir = take_offline(c);
    println!("[Step 2/3] a tells that it waits for c, and how far it got");
    let v = wait_storage(&a, &id_c, "waited", |v| {
        row(v, &id_a)["state"] == json!("waiting")
    })
    .await;
    let r = row(&v, &id_a);
    assert_eq!(r["reason"], json!("offline"), "{v}");
    assert_eq!(r["bytes_total"], json!(40 * 400_000), "{v}");
    assert_eq!(v["reachable"], json!(false), "{v}");
    println!("[Step 3/3] c is back: the rest comes, nothing is sent twice");
    let c = restart(dir).await;
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 40).await;
    let after = blob_times(&c, &id_a);
    assert_eq!(after.len(), 40);
    assert!(held.iter().all(|b| after.contains(b)), "a blob sent again");
}

#[tokio::test]
async fn a_full_disk_is_told_and_the_upload_goes_on_when_there_is_room() {
    use octo_core::storage::Space;
    let (a, b, c, _id_b, id_c, words) = trio_with_phrase().await;
    let id_a = a.id().await;
    a.hub
        .files()
        .write(Space::Private, "big.bin", &chunk(1))
        .unwrap();
    println!("[Step 1/3] c must keep more free than its disk has");
    let dir = take_offline(c);
    let full = NodeOpts {
        storage_reserve: u64::MAX,
        ..Default::default()
    };
    let c = restart_opts(dir, full).await;
    wait_online(&a, &id_c).await;
    assert_eq!(set_storage(&a, &id_c, true).await, StatusCode::NO_CONTENT);
    let v = wait_storage(&a, &id_c, "was full", |v| {
        row(v, &id_a)["reason"] == json!("no_space")
    })
    .await;
    assert_eq!(row(&v, &id_a)["state"], json!("waiting"), "{v}");
    assert_eq!(row(&v, &id_a)["bytes_done"], json!(0), "{v}");
    assert!(blob_times(&c, &id_a).is_empty());
    println!("[Step 2/3] room again: the file arrives by itself");
    let c = restart(take_offline(c)).await;
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 1).await;
    println!("[Step 3/3] both a and b see a up to date, with the space used");
    for n in [&a, &b] {
        let v = wait_storage(n, &id_c, "up to date", |v| {
            row(v, &id_a)["state"] == json!("up_to_date")
        })
        .await;
        let r = row(&v, &id_a);
        assert_eq!(r["name"], json!("alpha"), "{v}");
        assert_eq!(r["bytes_done"], json!(400_000), "{v}");
        assert_eq!(r["bytes_total"], json!(400_000), "{v}");
        assert!(r["up_to_date_at"].as_u64().unwrap() > 0, "{v}");
        assert!(v["used"].as_u64().unwrap() > 400_000, "{v}");
        assert!(v["free"].as_u64().unwrap() > 0, "{v}");
        assert_eq!(v["on"], json!(true), "{v}");
    }
}

#[tokio::test]
async fn a_deleted_file_comes_back_from_storage_even_when_storage_is_off() {
    use octo_core::storage::Space;
    let (a, b, c, _id_b, id_c, words) = trio_with_phrase().await;
    let id_a = a.id().await;
    let fa = a.hub.files();
    fa.write(Space::Private, "docs/lost.txt", b"precious")
        .unwrap();
    fa.write(Space::Private, "changed.txt", b"first").unwrap();
    fa.write(Space::Private, "name.txt", b"renamed only")
        .unwrap();
    assert_eq!(set_storage(&a, &id_c, true).await, StatusCode::NO_CONTENT);
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 4).await;
    println!("[Step 1/4] one deleted, one replaced, one renamed");
    fa.delete(Space::Private, "docs/lost.txt").unwrap();
    fa.write(Space::Private, "changed.txt", b"second").unwrap();
    fa.rename(Space::Private, "name.txt", "other.txt").unwrap();
    wait_vault(&c, &id_a, &words, |i| i.gone.len() == 2).await;
    println!("[Step 2/4] after a restart of a the marks are still there");
    let a = restart(take_offline(a)).await;
    a.hub.files().write(Space::Private, "x.txt", b"x").unwrap();
    wait_vault(&c, &id_a, &words, |i| {
        i.gone.len() == 2 && i.entries.iter().any(|e| e.path == "x.txt")
    })
    .await;
    println!("[Step 3/4] storage off: the list can still be read, by b too");
    wait_online(&a, &id_c).await;
    assert_eq!(set_storage(&a, &id_c, false).await, StatusCode::NO_CONTENT);
    wait_own_storage(&c, false).await;
    let uri = format!("/api/vault/{id_c}/removed?owner={id_a}");
    let (s, v) = b.json("GET", &uri, None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let files = v["files"].as_array().unwrap();
    let paths: Vec<_> = files.iter().map(|f| f["path"].clone()).collect();
    assert_eq!(paths, vec![json!("changed.txt"), json!("docs/lost.txt")]);
    let lost = &files[1];
    assert_eq!(lost["size"], json!(8), "{v}");
    assert!(lost["removed_at"].as_u64().unwrap() > 0, "{v}");
    println!("[Step 4/4] a gets the deleted file back, and only it");
    let pick = json!({"owner": id_a, "removed": [{"path": lost["path"], "blob": lost["blob"]}]});
    let uri = format!("/api/vault/{id_c}/restore");
    let (s, v) = a.json("POST", &uri, Some(pick)).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    let v = wait_restore_ends(&a).await;
    assert_eq!(counts(&v), (1, 0, 0), "{v}");
    let fa = a.hub.files();
    assert_eq!(
        fa.read(Space::Private, "docs/lost.txt").unwrap(),
        b"precious"
    );
    assert_eq!(fa.read(Space::Private, "changed.txt").unwrap(), b"second");
}

#[tokio::test]
async fn an_older_device_that_sends_its_list_deletes_nothing() {
    use octo_core::storage::Space;
    let (a, _b, c, _id_b, id_c, words) = trio_with_phrase().await;
    let id_a = a.id().await;
    a.hub
        .files()
        .write(Space::Private, "kept.txt", b"kept")
        .unwrap();
    assert_eq!(set_storage(&a, &id_c, true).await, StatusCode::NO_CONTENT);
    let idx = wait_vault(&c, &id_a, &words, |i| i.entries.len() == 1).await;
    let uri = format!("/api/nodes/{id_c}/sync/vault/retain");
    let (s, _) = a.json("POST", &uri, Some(json!({"blobs": []}))).await;
    assert_eq!(
        s,
        StatusCode::NO_CONTENT,
        "it is answered as it expects, or it would send everything again"
    );
    assert_eq!(
        vault_plain(&c, &id_a, &words, &idx.entries[0].blob),
        b"kept"
    );
}

#[tokio::test]
async fn stored_files_are_deleted_only_by_their_own_request() {
    use octo_core::storage::Space;
    let (a, b, c, id_b, id_c, words) = trio_with_phrase().await;
    let id_a = a.id().await;
    a.hub
        .files()
        .write(Space::Private, "kept.txt", b"kept")
        .unwrap();
    assert_eq!(set_storage(&a, &id_c, true).await, StatusCode::NO_CONTENT);
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 1).await;
    let vault = c.dir.path().join("vault");
    let uri = format!("/api/vault/{id_c}/stored");
    println!("[Step 1/4] not while c stores");
    let (s, v) = a.json("DELETE", &uri, None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    let (s, v) = c.json("DELETE", &uri, None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    println!("[Step 2/4] not by a device without access");
    assert_eq!(set_storage(&a, &id_c, false).await, StatusCode::NO_CONTENT);
    wait_own_storage(&c, false).await;
    assert_eq!(set_private(&a, &id_b, "none").await, StatusCode::NO_CONTENT);
    let mut s = StatusCode::OK;
    for _ in 0..100 {
        s = b.json("DELETE", &uri, None).await.0;
        if s == StatusCode::FORBIDDEN {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(set_storage(&c, &id_a, true).await, StatusCode::FORBIDDEN);
    println!("[Step 3/4] refused, so it is all there");
    assert!(vault.join(&id_a).join("index").is_file());
    println!("[Step 4/4] asked by a: gone");
    let (s, v) = a.json("DELETE", &uri, None).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
    assert!(!vault.exists());
    println!("[Extra] on again: everything is sent anew, and stays when c leaves the network");
    assert_eq!(set_storage(&a, &id_c, true).await, StatusCode::NO_CONTENT);
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 1).await;
    let (s, _) = c.json("POST", "/api/network/leave", None).await;
    assert!(s.is_success());
    assert!(vault.join(&id_a).join("index").is_file());
    println!("[Extra] where nobody else can reach it, c sees and deletes it itself");
    let (s, v) = c
        .json("GET", &format!("/api/vault/{id_c}/storage"), None)
        .await;
    assert_eq!((s, &v["on"]), (StatusCode::OK, &json!(false)), "{v}");
    assert!(v["used"].as_u64().unwrap() > 0, "{v}");
    let (s, v) = c.json("DELETE", &uri, None).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
    assert!(!vault.exists());
}

#[tokio::test]
async fn a_storage_device_that_lost_its_files_gets_them_again() {
    use octo_core::storage::Space;
    let (a, _b, c, _id_b, id_c, words) = trio_with_phrase().await;
    let id_a = a.id().await;
    let fa = a.hub.files();
    fa.write(Space::Private, "one.txt", b"one").unwrap();
    fa.write(Space::Private, "two.txt", b"two").unwrap();
    assert_eq!(set_storage(&a, &id_c, true).await, StatusCode::NO_CONTENT);
    let idx = wait_vault(&c, &id_a, &words, |i| i.entries.len() == 2).await;
    println!("[Step 1/2] a file is lost while c runs, and a changes another one");
    let vault = c.dir.path().join("vault").join(&id_a);
    std::fs::remove_file(vault.join("blobs").join(&idx.entries[0].blob)).unwrap();
    fa.write(Space::Private, "three.txt", b"three").unwrap();
    let idx = wait_vault(&c, &id_a, &words, |i| i.entries.len() == 3).await;
    for e in &idx.entries {
        vault_plain(&c, &id_a, &words, &e.blob);
    }
    println!("[Step 2/2] all of it is lost while c is away, and nothing changes on a");
    let dir = take_offline(c);
    std::fs::remove_dir_all(&vault).unwrap();
    let blobs = vault.join("blobs");
    std::fs::create_dir_all(&blobs).unwrap();
    std::fs::write(blobs.join("tmp-cut"), b"half").unwrap();
    let c = restart(dir).await;
    assert!(!blobs.join("tmp-cut").exists(), "left by a crash");
    let idx = wait_vault(&c, &id_a, &words, |i| i.entries.len() == 3).await;
    for e in &idx.entries {
        vault_plain(&c, &id_a, &words, &e.blob);
    }
}

#[tokio::test]
async fn a_new_phrase_right_after_a_change_marks_nothing_as_removed() {
    use octo_core::storage::Space;
    let (a, _b, c, _id_b, id_c, words) = trio_with_phrase().await;
    let id_a = a.id().await;
    let fa = a.hub.files();
    fa.write(Space::Private, "one.txt", b"one").unwrap();
    assert_eq!(set_storage(&a, &id_c, true).await, StatusCode::NO_CONTENT);
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 1).await;
    fa.write(Space::Private, "two.txt", b"two").unwrap();
    let (words, _) = replace_phrase(&a).await;
    let keys = octo_core::vault::VaultKeys::from_master(
        &octo_core::recovery::Phrase::parse(&words.join(" "))
            .unwrap()
            .master_key(),
    );
    let store = octo_core::vault::VaultStore::new(&c.dir.path().join("vault"));
    for _ in 0..150 {
        if let Ok(Some(sealed)) = store.index(&id_a)
            && let Ok(idx) = keys.open_index(&id_a, &sealed)
            && idx.entries.len() == 2
        {
            assert!(idx.gone.is_empty(), "{:?}", idx.gone);
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the vault never came under the new phrase");
}

#[tokio::test]
async fn a_push_that_fails_is_tried_again_soon() {
    use octo_core::storage::Space;
    // The interval never comes in this test: only a retry can fill c.
    let (a, b, c, _id_b, id_c) = trio_with_vaults(Duration::from_secs(3600)).await;
    let id_a = a.id().await;
    a.hub
        .files()
        .write(Space::Private, "kept.txt", b"kept")
        .unwrap();
    let (words, id) = new_phrase(&a).await;
    wait_master(&b, &id).await;
    println!("[Step 1/2] c is offline when a makes it a store: the push fails");
    let dir_c = take_offline(c);
    assert_eq!(
        set_private(&a, &id_c, "stores").await,
        StatusCode::NO_CONTENT
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    println!("[Step 2/2] c comes back, hears it stores and gets the vault");
    let c = restart(dir_c).await;
    wait_online(&a, &id_c).await;
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 1).await;
}

/// `n` asks device `at` which blobs it lacks; the status.
async fn vault_missing(n: &N, at: &str) -> StatusCode {
    let uri = format!("/api/nodes/{at}/sync/vault/missing");
    n.json("POST", &uri, Some(json!({"blobs": []}))).await.0
}

#[tokio::test]
async fn only_managing_full_devices_fill_a_vault() {
    let (a, b, c, id_b, id_c) = trio_with_vaults(Duration::from_secs(3600)).await;
    let id_a = a.id().await;
    println!("[Step 1/4] a device that does not store takes no uploads");
    assert_eq!(vault_missing(&a, &id_b).await, StatusCode::CONFLICT);
    println!("[Step 2/4] a store takes them from a managing full device");
    assert_eq!(
        set_private(&a, &id_c, "stores").await,
        StatusCode::NO_CONTENT
    );
    wait_private(&b, &id_c, "stores").await;
    for _ in 0..50 {
        if vault_missing(&a, &id_c).await == StatusCode::OK {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(vault_missing(&a, &id_c).await, StatusCode::OK);
    println!("[Step 3/4] the store itself fills nobody's vault");
    assert_eq!(vault_missing(&c, &id_a).await, StatusCode::FORBIDDEN);
    println!("[Step 4/4] a device taken out of Private is refused by the store");
    assert_eq!(set_private(&a, &id_b, "none").await, StatusCode::NO_CONTENT);
    for _ in 0..50 {
        if vault_missing(&b, &id_c).await == StatusCode::FORBIDDEN {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the store kept taking vault requests from a public device");
}

#[tokio::test]
async fn a_full_device_restores_private_from_a_store() {
    use octo_core::storage::Space;
    let (a, b, c, id_b, id_c) = trio_with_vaults(Duration::from_millis(300)).await;
    let id_a = a.id().await;
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let fa = a.hub.files();
    fa.write(Space::Private, "diary/secret.txt", b"TOP-SECRET-RESTORE")
        .unwrap();
    fa.write(Space::Private, "big.bin", &big).unwrap();
    fa.write(Space::Private, "mine.txt", b"from a").unwrap();
    fa.mkdir(Space::Private, "empty").unwrap();
    let (words, id) = new_phrase(&a).await;
    wait_master(&b, &id).await;
    assert_eq!(
        set_private(&a, &id_c, "stores").await,
        StatusCode::NO_CONTENT
    );
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 5).await;

    println!("[Step 1/5] b lists the vaults c keeps, opened with the network's key");
    let (s, v) = b.json("GET", &format!("/api/vault/{id_c}"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let owners = v["owners"].as_array().unwrap();
    let of_a = owners.iter().find(|o| o["owner"] == json!(id_a)).unwrap();
    assert_eq!(of_a["name"], json!("alpha"));
    assert_eq!(of_a["files"], json!(3));
    assert_eq!(of_a["bytes"], json!(big.len() + 18 + 6));

    println!("[Step 2/5] b restores a's Private; its own file at the same path is kept");
    let fb = b.hub.files();
    fb.write(Space::Private, "mine.txt", b"b's own").unwrap();
    let uri = format!("/api/vault/{id_c}/restore");
    let v = restore_vault(&b, &id_c, &id_a).await;
    assert_eq!(counts(&v), (2, 1, 0), "{v}");
    assert_eq!(
        (v["files_done"].clone(), v["files"].clone()),
        (json!(3), json!(3))
    );
    assert_eq!(v["bytes_done"], v["bytes"]);
    assert_eq!(
        fb.read(Space::Private, "diary/secret.txt").unwrap(),
        b"TOP-SECRET-RESTORE"
    );
    assert_eq!(fb.read(Space::Private, "big.bin").unwrap(), big);
    assert_eq!(fb.read(Space::Private, "mine.txt").unwrap(), b"b's own");
    let listed = fb.list(Space::Private).unwrap();
    assert!(listed.iter().any(|e| e.path == "empty"));

    println!("[Step 3/5] restoring again changes nothing");
    let v = restore_vault(&b, &id_c, &id_a).await;
    assert_eq!(counts(&v), (0, 3, 0), "{v}");

    println!("[Step 4/5] an owner c keeps nothing for, and a device that is no store");
    // (b is full too, so c keeps b's own, empty vault: ask for a device that is nowhere.)
    let nobody = "a".repeat(26);
    let (s, _) = b.json("POST", &uri, Some(json!({"owner": nobody}))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    for bad in ["", "../x", "A"] {
        let (s, _) = b.json("POST", &uri, Some(json!({"owner": bad}))).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "owner {bad:?}");
    }
    let (s, v) = b.json("GET", &format!("/api/vault/{id_a}"), None).await;
    assert_eq!((s, v), (StatusCode::OK, json!({"owners": []})));

    println!("[Step 5/5] the store itself, and b taken out of Private, may not restore");
    let (s, _) = c.json("GET", &format!("/api/vault/{id_c}"), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(set_private(&a, &id_b, "none").await, StatusCode::NO_CONTENT);
    let mut refused = false;
    for _ in 0..100 {
        let (s, _) = b.json("POST", &uri, Some(json!({"owner": id_a}))).await;
        if s == StatusCode::FORBIDDEN {
            refused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(refused, "b restored after it left Private");
}

#[tokio::test]
async fn a_restore_refuses_what_the_store_changed() {
    use octo_core::storage::Space;
    let (a, b, c, _id_b, id_c) = trio_with_vaults(Duration::from_millis(300)).await;
    let id_a = a.id().await;
    let fa = a.hub.files();
    fa.write(Space::Private, "one.txt", b"first file").unwrap();
    fa.write(Space::Private, "two.txt", b"second file").unwrap();
    let (words, id) = new_phrase(&a).await;
    wait_master(&b, &id).await;
    assert_eq!(
        set_private(&a, &id_c, "stores").await,
        StatusCode::NO_CONTENT
    );
    let idx = wait_vault(&c, &id_a, &words, |i| i.entries.len() == 2).await;
    println!("[Step 1/2] c flips a byte of one blob and swaps the other for a copy of the first");
    let blobs = c.dir.path().join("vault").join(&id_a).join("blobs");
    let (one, two) = (&idx.entries[0].blob, &idx.entries[1].blob);
    let mut bytes = std::fs::read(blobs.join(one)).unwrap();
    let copy = bytes.clone();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    std::fs::write(blobs.join(one), &bytes).unwrap();
    std::fs::write(blobs.join(two), &copy).unwrap();
    println!("[Step 2/2] b restores neither, and keeps no partial file");
    let v = restore_vault(&b, &id_c, &id_a).await;
    assert_eq!(counts(&v), (0, 0, 2), "{v}");
    assert!(b.hub.files().list(Space::Private).unwrap().is_empty());
}

/// Starts a restore of `owner`'s vault on `keeper` and waits until it ends; its last status.
async fn restore_vault(n: &N, keeper: &str, owner: &str) -> Value {
    let uri = format!("/api/vault/{keeper}/restore");
    let (s, v) = n.json("POST", &uri, Some(json!({"owner": owner}))).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    wait_restore_ends(n).await
}

async fn wait_restore_ends(n: &N) -> Value {
    for _ in 0..300 {
        let (s, v) = n.json("GET", "/api/vault/restore", None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        if v["state"] != json!("running") {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the restore never ended");
}

fn counts(v: &Value) -> (u64, u64, u64) {
    let n = |k: &str| v[k].as_u64().unwrap_or(u64::MAX);
    (n("restored"), n("skipped"), n("failed"))
}

#[tokio::test]
async fn a_restore_reports_progress_and_can_be_cancelled() {
    use octo_core::storage::Space;
    let (a, b, c, id_b, id_c) = trio_with_vaults(Duration::from_millis(300)).await;
    let id_a = a.id().await;
    let fa = a.hub.files();
    let body = |i: u32| -> Vec<u8> {
        (0..400_000u32)
            .map(|j| ((i * 31 + j) % 251) as u8)
            .collect()
    };
    for i in 0..30 {
        fa.write(Space::Private, &format!("f{i:02}.bin"), &body(i))
            .unwrap();
    }
    let (words, id) = new_phrase(&a).await;
    wait_master(&b, &id).await;
    assert_eq!(
        set_private(&a, &id_c, "stores").await,
        StatusCode::NO_CONTENT
    );
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 30).await;
    let _ = id_b;

    println!("[Step 1/4] no restore yet");
    let (s, v) = b.json("GET", "/api/vault/restore", None).await;
    assert_eq!((s, v), (StatusCode::OK, Value::Null));

    println!("[Step 2/4] a restore starts at once and tells how much is ahead");
    let uri = format!("/api/vault/{id_c}/restore");
    let (s, v) = b.json("POST", &uri, Some(json!({"owner": id_a}))).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    assert_eq!(v["state"], json!("running"));
    assert_eq!(v["keeper"], json!(id_c));
    assert_eq!(v["owner"], json!(id_a));
    assert_eq!(v["files"], json!(30));
    assert_eq!(v["bytes"], json!(30 * 400_000));
    let (s, v) = b.json("POST", &uri, Some(json!({"owner": id_a}))).await;
    assert_eq!(s, StatusCode::CONFLICT, "a second restore while one runs");
    assert_eq!(v["error"], json!("a restore is already running"));

    let mut moving = false;
    for _ in 0..200 {
        let (_, v) = b.json("GET", "/api/vault/restore", None).await;
        let done = v["bytes_done"].as_u64().unwrap();
        if done > 0 {
            assert!(done < 30 * 400_000, "{v}");
            moving = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(moving, "bytes_done never moved");

    println!("[Step 3/4] cancelled: it stops, and leaves no partial file");
    let (s, _) = b.json("DELETE", "/api/vault/restore", None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let v = wait_restore_ends(&b).await;
    assert_eq!(v["state"], json!("cancelled"), "{v}");
    let (done, _, _) = counts(&v);
    assert!(done < 30, "{v}");
    let fb = b.hub.files();
    let kept = fb.list(Space::Private).unwrap();
    assert_eq!(kept.len() as u64, done, "{kept:?}");
    for e in &kept {
        let i: u32 = e.path[1..3].parse().unwrap();
        assert_eq!(
            fb.read(Space::Private, &e.path).unwrap(),
            body(i),
            "{}",
            e.path
        );
    }

    println!("[Step 4/4] run again: the rest comes, what is here is kept");
    let v = restore_vault(&b, &id_c, &id_a).await;
    assert_eq!(v["state"], json!("done"), "{v}");
    assert_eq!(counts(&v), (30 - done, done, 0), "{v}");
    assert_eq!(v["bytes_done"], json!(30 * 400_000));
    assert_eq!(v["error"], Value::Null);
    assert_eq!(fb.list(Space::Private).unwrap().len(), 30);
}

#[tokio::test]
async fn a_restore_stops_with_the_reason_when_the_device_leaves_private() {
    use octo_core::storage::Space;
    let (a, b, c, id_b, id_c) = trio_with_vaults(Duration::from_millis(300)).await;
    let id_a = a.id().await;
    let fa = a.hub.files();
    let body: Vec<u8> = (0..400_000u32).map(|j| (j % 251) as u8).collect();
    for i in 0..30 {
        let mut one = body.clone();
        one[0] = i as u8;
        fa.write(Space::Private, &format!("f{i:02}.bin"), &one)
            .unwrap();
    }
    let (words, id) = new_phrase(&a).await;
    wait_master(&b, &id).await;
    assert_eq!(
        set_private(&a, &id_c, "stores").await,
        StatusCode::NO_CONTENT
    );
    wait_vault(&c, &id_a, &words, |i| i.entries.len() == 30).await;
    let uri = format!("/api/vault/{id_c}/restore");
    let (s, v) = b.json("POST", &uri, Some(json!({"owner": id_a}))).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    assert_eq!(set_private(&a, &id_b, "none").await, StatusCode::NO_CONTENT);
    let v = wait_restore_ends(&b).await;
    assert_eq!(v["state"], json!("failed"), "{v}");
    assert_eq!(v["status"], json!(403), "{v}");
    assert!(v["error"].as_str().is_some_and(|e| !e.is_empty()), "{v}");
    assert!(v["files_done"].as_u64().unwrap() < 30, "{v}");
}

// ---------------------------------------------------------------- recovery join

/// A fresh device that only knows the relay: it gives up a recovery after 3 s here.
async fn start_recovering(url: &str) -> N {
    let opts = NodeOpts {
        pair_grace: PAIR_GRACE,
        recover_wait: Duration::from_secs(3),
        ..Default::default()
    };
    start_opts(url, "delta", None, None, opts).await
}

async fn join_by_phrase(n: &N, url: &str, words: &str) -> (StatusCode, Value) {
    n.json(
        "POST",
        "/api/recovery/join",
        Some(json!({"relay_url": url, "words": words, "name": "delta"})),
    )
    .await
}

/// Polls until `n` answers for the network's recovery phrase (`want`) or not.
async fn wait_listens(n: &N, want: bool) {
    for _ in 0..150 {
        let (_, v) = n.json("GET", "/api/recovery", None).await;
        if v["listens"] == json!(want) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("listens never became {want}");
}

fn ids(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["node_id"].as_str().unwrap().to_owned())
        .collect();
    out.sort();
    out
}

#[tokio::test]
async fn a_device_gets_back_in_with_the_phrase_through_a_full_member() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    pair_nodes(&a, &b, Some(true)).await;
    let (id_a, id_b) = (a.id().await, b.id().await);
    wait_online(&a, &id_b).await;
    println!("[Step 1/4] a makes the phrase; both full devices answer for it");
    let (words, id) = new_phrase(&a).await;
    wait_master(&b, &id).await;
    wait_listens(&a, true).await;
    wait_listens(&b, true).await;
    println!("[Step 2/4] a fresh device types the words and gets in");
    let d = start_recovering(&url).await;
    let id_d = d.id().await;
    let (s, v) = join_by_phrase(&d, &url, &words.join(" ")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // The key from the words is dated as the phrase was made, so no older key outranks it.
    let (_, held_a) = a.json("GET", "/api/recovery", None).await;
    let (_, held_d) = d.json("GET", "/api/recovery", None).await;
    assert_eq!(held_d["key"], held_a["key"]);
    println!("[Step 3/4] both members see it as full, it sees both");
    wait_private(&a, &id_d, "full").await;
    wait_private(&b, &id_d, "full").await;
    let (_, nodes) = d.json("GET", "/api/nodes", None).await;
    let mut want = vec![id_a.clone(), id_b.clone(), id_d.clone()];
    want.sort();
    assert_eq!(ids(&nodes), want);
    println!("[Step 4/4] it holds the master key and knows the recovery key");
    wait_master(&d, &id).await;
    assert_eq!(recovery_at(&d).await, recovery_of(&words));
    wait_listens(&d, true).await;
}

#[tokio::test]
async fn the_name_given_with_the_words_is_the_device_name() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    pair_nodes(&a, &b, Some(true)).await;
    let id_b = b.id().await;
    wait_online(&a, &id_b).await;
    let (words, _) = new_phrase(&a).await;
    wait_listens(&a, true).await;
    // The fresh device was named "delta" before; the join names it "echo".
    let d = start_recovering(&url).await;
    let id_d = d.id().await;
    let (s, v) = d
        .json(
            "POST",
            "/api/recovery/join",
            Some(json!({"relay_url": url, "words": words.join(" "), "name": "echo"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, set) = d.json("GET", "/api/settings", None).await;
    assert_eq!(set["node_name"], json!("echo"));
    wait_private(&a, &id_d, "full").await;
    wait_online(&a, &id_d).await;
    // Once sessions are open the device announces its own name: it must stay "echo".
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (_, nodes) = a.json("GET", "/api/nodes", None).await;
    let name = nodes
        .as_array()
        .and_then(|l| l.iter().find(|x| x["node_id"] == id_d.as_str()))
        .map(|x| x["name"].clone());
    assert_eq!(name, Some(json!("echo")), "{nodes}");
}

#[tokio::test]
async fn without_a_name_an_unnamed_device_takes_its_suggested_name() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    pair_nodes(&a, &b, Some(true)).await;
    let (words, _) = new_phrase(&a).await;
    wait_listens(&a, true).await;
    let opts = NodeOpts {
        pair_grace: PAIR_GRACE,
        recover_wait: Duration::from_secs(3),
        ..Default::default()
    };
    // Never named: the UI would prefill the suggestion.
    let d = start_opts(&url, "", None, None, opts).await;
    let (_, set) = d.json("GET", "/api/settings", None).await;
    assert_eq!(set["node_name"], Value::Null);
    let suggested = set["suggested_name"].clone();
    let (s, v) = d
        .json(
            "POST",
            "/api/recovery/join",
            Some(json!({"relay_url": url, "words": words.join(" ")})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, set) = d.json("GET", "/api/settings", None).await;
    assert_eq!(set["node_name"], suggested);
}

#[tokio::test]
async fn a_device_gets_back_in_through_a_store_while_no_full_device_is_online() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let c = start(&url, "gamma", None, None).await;
    pair_nodes(&a, &c, Some(false)).await;
    let id_c = c.id().await;
    wait_online(&a, &id_c).await;
    assert_eq!(
        set_private(&a, &id_c, "stores").await,
        StatusCode::NO_CONTENT
    );
    wait_private(&a, &id_c, "stores").await;
    println!("[Step 1/4] a makes the phrase; the store c answers for it too");
    let (words, id) = new_phrase(&a).await;
    wait_recovery(&c, &recovery_of(&words)).await;
    wait_listens(&c, true).await;
    assert_eq!(master_at(&c).await, Value::Null);
    println!("[Step 2/4] a is gone; a fresh device gets in through c");
    let dir_a = take_offline(a);
    let d = start_recovering(&url).await;
    let id_d = d.id().await;
    let (s, v) = join_by_phrase(&d, &url, &words.join(" ")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // The answer names the device it came in through: the store, still a guest to d, whose
    // copies d may list (and restore) before any full device says what c is.
    assert_eq!(v["via"], json!(id_c), "{v}");
    // Asked the way the UI asks: until the session to c is up.
    let mut got = (StatusCode::BAD_GATEWAY, Value::Null);
    for _ in 0..300 {
        got = d.json("GET", &format!("/api/vault/{id_c}"), None).await;
        if got.0 == StatusCode::OK {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(got.0, StatusCode::OK, "{}", got.1);
    // A guest lists every member without Private: c only shows that d is in.
    let (_, nodes) = c.json("GET", "/api/nodes", None).await;
    assert!(ids(&nodes).contains(&id_d), "{nodes}");
    println!("[Step 3/4] the master key comes from the words themselves");
    assert_eq!(master_at(&d).await, id);
    assert_eq!(recovery_at(&d).await, recovery_of(&words));
    println!("[Step 4/4] a, back, learns the device from c");
    let a = restart(dir_a).await;
    wait_private(&a, &id_d, "full").await;
}

#[tokio::test]
async fn a_guest_does_not_answer_for_the_phrase() {
    let (a, _b, c, _id_b, _id_c) = trio_with_guest().await;
    let (words, _) = new_phrase(&a).await;
    wait_recovery(&c, &recovery_of(&words)).await;
    wait_listens(&a, true).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    wait_listens(&c, false).await;
}

#[tokio::test]
async fn other_words_get_nowhere_and_leave_the_device_alone() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    pair_nodes(&a, &b, Some(true)).await;
    new_phrase(&a).await;
    wait_listens(&a, true).await;
    let d = start_recovering(&url).await;
    println!("[Step 1/3] words that are no phrase");
    let (s, _) = join_by_phrase(&d, &url, "not a phrase at all").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    println!("[Step 2/3] another network's phrase: nobody answers");
    let other = octo_core::recovery::Phrase::generate().unwrap();
    let (s, v) = join_by_phrase(&d, &url, &other.words().join(" ")).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
    let (_, nodes) = d.json("GET", "/api/nodes", None).await;
    assert_eq!(nodes.as_array().unwrap().len(), 1);
    assert_eq!(recovery_at(&d).await, Value::Null);
    println!("[Step 3/3] a device in a network does not recover into another");
    let (s, _) = join_by_phrase(&b, &url, &other.words().join(" ")).await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[tokio::test]
async fn the_old_words_get_nowhere_after_a_new_phrase() {
    let url = relay().await;
    let a = start(&url, "alpha", None, None).await;
    let b = start(&url, "beta", None, None).await;
    pair_nodes(&a, &b, Some(true)).await;
    let (old, _) = new_phrase(&a).await;
    let (_, id) = replace_phrase(&a).await;
    wait_master(&b, &id).await;
    wait_listens(&a, true).await;
    wait_listens(&b, true).await;
    let d = start_recovering(&url).await;
    let (s, v) = join_by_phrase(&d, &url, &old.join(" ")).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
    assert_eq!(recovery_at(&d).await, Value::Null);
}

/// A TCP proxy in front of the relay that holds everything the relay sends to a device for
/// `delay` (order kept): a slow relay path.
async fn slow_relay(relay_url: &str, delay: Duration) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let target: std::net::SocketAddr = relay_url
        .trim_start_matches("ws://")
        .trim_end_matches("/relay")
        .parse()
        .unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((inbound, _)) = l.accept().await {
            tokio::spawn(async move {
                let Ok(out) = tokio::net::TcpStream::connect(target).await else {
                    return;
                };
                let (mut ci, mut co) = inbound.into_split();
                let (mut ri, mut ro) = out.into_split();
                let (tx, mut rx) =
                    tokio::sync::mpsc::unbounded_channel::<(tokio::time::Instant, Vec<u8>)>();
                let down_read = async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    while let Ok(n @ 1..) = ri.read(&mut buf).await {
                        let due = tokio::time::Instant::now() + delay;
                        if tx.send((due, buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                };
                let down_write = async move {
                    while let Some((due, b)) = rx.recv().await {
                        tokio::time::sleep_until(due).await;
                        if co.write_all(&b).await.is_err() {
                            return;
                        }
                    }
                };
                let up = async move {
                    let _ = tokio::io::copy(&mut ci, &mut ro).await;
                };
                tokio::select! {
                    _ = async { tokio::join!(down_read, down_write) } => {}
                    _ = up => {}
                }
            });
        }
    });
    format!("ws://{addr}/relay")
}

async fn threads_of(n: &N, peer: &str) -> StatusCode {
    n.json("GET", &format!("/api/nodes/{peer}/threads"), None)
        .await
        .0
}

/// Asks `peer` for its threads again and again until it answers or `deadline` passes.
async fn asks_until_ok(n: &N, peer: &str, deadline: tokio::time::Instant) -> bool {
    while tokio::time::Instant::now() < deadline {
        if threads_of(n, peer).await == StatusCode::OK {
            return true;
        }
    }
    false
}

/// Both devices want a session at once over a relay so slow that the answer to a msg1 comes
/// back after the dialler's retry timer fired (one way 2.2 s: past the 2 s crossing window,
/// a round trip past the 3 s retry, still under the 5 s liveness ping). The retries resend the
/// pending msg1 instead of replacing it, so one session forms with matching keys and requests
/// go through both ways.
#[tokio::test]
async fn crossing_dials_over_a_slow_relay_end_in_one_working_session() {
    let (a, b, id_b) = paired(None, None).await;
    let id_a = a.id().await;
    allow_agents(&a, &b).await;
    allow_agents(&b, &a).await;
    let slow = slow_relay(&relay_of(&a).await, Duration::from_millis(2200)).await;
    for n in [&a, &b] {
        let r = n
            .call("PATCH", "/api/settings", Some(json!({"relay_url": slow})))
            .await;
        assert_eq!(r.status(), StatusCode::OK);
    }
    // Each side keeps asking until it gets through, so each keeps dialling: the dials cross.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let (ok_a, ok_b) = tokio::join!(
        asks_until_ok(&a, &id_b, deadline),
        asks_until_ok(&b, &id_a, deadline)
    );
    assert!(
        ok_a && ok_b,
        "no working session over the slow relay (a->b {ok_a}, b->a {ok_b})"
    );
    // Once up, it stays up: requests both ways succeed again.
    let (sa, sb) = tokio::join!(threads_of(&a, &id_b), threads_of(&b, &id_a));
    assert_eq!((sa, sb), (StatusCode::OK, StatusCode::OK));
}

// ---------------------------------------------------------------- SSH hosts

#[tokio::test]
async fn ssh_hosts_of_another_device_need_full_private_access() {
    let (a, b, id_b) = paired_trust(None, None, Some(true)).await;
    let id_a = a.id().await;
    let base = format!("/api/nodes/{id_b}/ssh");
    let new = json!({"user": "ann", "host": "127.0.0.1", "port": 1,
                     "auth": {"kind": "password", "password": "hunter2-plain"}});

    println!("[Step 1/3] a full device adds and checks a host of b; it is kept on b only");
    let (s, h) = a
        .json("POST", &format!("{base}/hosts"), Some(new.clone()))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{h}");
    let id = h["id"].as_str().unwrap().to_string();
    let check = format!("{base}/hosts/{id}/check");
    let (s, v) = a.json("POST", &check, None).await;
    assert_eq!(
        (s, &v["state"]),
        (StatusCode::OK, &json!("unreachable")),
        "{v}"
    );
    assert_eq!(b.json("GET", "/api/ssh/hosts", None).await.1, json!([h]));
    assert_eq!(a.json("GET", "/api/ssh/hosts", None).await.1, json!([]));

    println!("[Step 2/3] b takes a out of Private, but lets it run agents");
    let trust = format!("/api/nodes/{id_a}/trust");
    let (s, _) = b
        .json("PATCH", &trust, Some(json!({"trust": "public"})))
        .await;
    assert!(s.is_success());
    allow_agents(&b, &a).await;

    println!("[Step 3/3] every SSH route is closed to a now");
    let one = format!("{base}/hosts/{id}");
    for (m, uri, body) in [
        ("GET", format!("{base}/hosts"), None),
        ("POST", format!("{base}/hosts"), Some(new)),
        ("PATCH", one.clone(), Some(json!({"name": "x"}))),
        ("DELETE", one, None),
        ("POST", check, None),
        ("GET", format!("{base}/suggestions"), None),
        ("GET", format!("{base}/keys"), None),
    ] {
        let (s, _) = a.json(m, &uri, body).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{m} {uri}");
    }
    assert_eq!(b.json("GET", "/api/ssh/hosts", None).await.1, json!([h]));
}

/// Reads the event stream until it holds `want`; the output is decoded.
async fn terminal_until(r: &mut Response<Body>, want: &str) -> String {
    use base64::Engine;
    let (mut raw, mut all) = (String::new(), String::new());
    while !all.contains(want) {
        let f = tokio::time::timeout(Duration::from_secs(5), r.body_mut().frame());
        let f = f
            .await
            .expect("nothing to read")
            .expect("stream ended")
            .unwrap();
        raw += &String::from_utf8_lossy(f.data_ref().unwrap());
        while let Some((e, rest)) = raw.split_once("\n\n") {
            if let Some(d) = e.strip_prefix("event: output\ndata: ") {
                let v: Value = serde_json::from_str(d).unwrap();
                let b = base64::engine::general_purpose::STANDARD
                    .decode(v["data"].as_str().unwrap())
                    .unwrap();
                all += &String::from_utf8_lossy(&b);
            } else if !e.starts_with("event: start\n") {
                all += e;
            }
            raw = rest.to_string();
        }
    }
    all
}

#[tokio::test]
async fn a_terminal_through_another_device_until_it_takes_its_access_back() {
    let (a, b, id_b) = paired_trust(None, None, Some(true)).await;
    let id_a = a.id().await;
    let s = ssh::serve(ssh::new_key(), None, ssh::Exec::Canned(vec![])).await;
    let base = format!("/api/nodes/{id_b}/ssh");
    let new = json!({"user": ssh::USER, "host": "127.0.0.1", "port": s.addr.port(),
                     "host_key": s.fingerprint,
                     "auth": {"kind": "password", "password": ssh::PASSWORD}});
    let (_, h) = a.json("POST", &format!("{base}/hosts"), Some(new)).await;

    println!("[Step 1/3] a types into a shell that b holds");
    let open = format!("{base}/hosts/{}/terminals", h["id"].as_str().unwrap());
    let (_, t) = a
        .json("POST", &open, Some(json!({"cols": 80, "rows": 24})))
        .await;
    assert_eq!(t["state"], "open", "{t}");
    let one = format!("{base}/terminals/{}", t["id"].as_str().unwrap());
    let mut out = a.call("GET", &format!("{one}/output"), None).await;
    assert_eq!(out.headers()["content-type"], "text/event-stream");
    terminal_until(&mut out, "$ ").await;
    let input = format!("{one}/input");
    let (st, _) = a.json("POST", &input, Some(json!({"data": "hello"}))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    terminal_until(&mut out, "hello").await;
    a.json(
        "POST",
        &format!("{one}/size"),
        Some(json!({"cols": 90, "rows": 30})),
    )
    .await;
    terminal_until(&mut out, "[resized 90x30]").await;

    println!("[Step 2/3] a comes back later and goes on from where it was");
    drop(out);
    a.json("POST", &input, Some(json!({"data": "again"}))).await;
    let mut out = a.call("GET", &format!("{one}/output?from=7"), None).await;
    let got = terminal_until(&mut out, "again").await;
    assert_eq!(got, "[resized 90x30]again");

    println!("[Step 3/3] b takes a out of Private: no input, and no more output");
    let trust = format!("/api/nodes/{id_a}/trust");
    b.json("PATCH", &trust, Some(json!({"trust": "public"})))
        .await;
    let (st, _) = a
        .json("POST", &input, Some(json!({"data": "secret"})))
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let own = input.replace(&format!("/nodes/{id_b}"), "");
    b.json("POST", &own, Some(json!({"data": "secret"}))).await;
    let rest = tokio::time::timeout(Duration::from_secs(5), out.into_body().collect()).await;
    if let Ok(body) = rest.expect("the stream went on") {
        assert!(!String::from_utf8_lossy(&body.to_bytes()).contains("event: output"));
    }
}

#[tokio::test]
async fn a_web_port_through_another_device_until_it_takes_its_access_back() {
    let (a, b, id_b) = paired_trust(None, None, Some(true)).await;
    let id_a = a.id().await;
    let s = ssh::serve(ssh::new_key(), None, ssh::Exec::Canned(vec![])).await;
    let new = json!({"user": ssh::USER, "host": "127.0.0.1", "port": s.addr.port(),
                     "host_key": s.fingerprint,
                     "auth": {"kind": "password", "password": ssh::PASSWORD}});
    let (_, h) = b.json("POST", "/api/ssh/hosts", Some(new)).await;
    let port = web::serve("").await;
    let open = json!({"device_id": id_b, "host_id": h["id"], "port": port});

    println!("[Step 1/3] a opens a port that b reaches; the listener is on a");
    let (st, v) = a
        .json("POST", "/api/windows/ports", Some(open.clone()))
        .await;
    assert_eq!((st, &v["state"]), (StatusCode::OK, &json!("open")), "{v}");
    let local = v["local"].as_u64().unwrap() as u16;
    assert!(web::get(local, "/x").await.ends_with("page /x"));
    let mut ws = web::upgrade(local).await;
    web::echoes(&mut ws, &"both ways ".repeat(20_000)).await;
    let all = futures_util::future::join_all((0..20).map(|_| web::get(local, "/y"))).await;
    assert!(all.iter().all(|r| r.ends_with("page /y")));

    println!("[Step 2/3] nobody opens listeners on another device");
    let there = format!("/api/nodes/{id_b}/windows/ports");
    let here = json!({"host_id": h["id"], "port": port});
    let (st, _) = a.json("POST", &there, Some(here)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    println!("[Step 3/3] b takes a out of Private: open streams end, new ones get nowhere");
    let trust = format!("/api/nodes/{id_a}/trust");
    b.json("PATCH", &trust, Some(json!({"trust": "public"})))
        .await;
    web::ends(ws).await;
    assert_eq!(web::get(local, "/x").await, "");
    let (st, _) = a.json("POST", "/api/windows/ports", Some(open)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}
