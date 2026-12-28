//! "Same Wi-Fi": two nodes find each other over real multicast and pair through a relay.
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use octo_core::{Config, Hub};
use octo_net::relay::{Relay, router};
use octo_server::node::{Node, NodeOpts};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const KEEP: Duration = Duration::from_secs(3);

struct N {
    app: Router,
    _node: Arc<Node>,
    _dir: tempfile::TempDir,
}

/// Not the real port: nothing of this network is seen, and other tests are not either.
fn port() -> u16 {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    s.local_addr().unwrap().port()
}

async fn relay() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = router(Relay::new(Default::default()).unwrap());
    tokio::spawn(async move { axum::serve(l, app).await });
    format!("ws://{addr}/relay")
}

async fn start(name: &str, mdns_port: u16, relay: Option<&str>) -> N {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        data_dir: dir.path().to_path_buf(),
        openrouter_base: String::new(),
        ..Config::new(None)
    };
    let id = octo_server::node::node_id(dir.path()).unwrap();
    let hub = Arc::new(Hub::new(cfg, &id).unwrap());
    let opts = NodeOpts {
        mdns_port,
        nearby_keep: KEEP,
        ..Default::default()
    };
    let node = Node::start(hub.clone(), dir.path(), opts).unwrap();
    let app = octo_server::app(
        hub,
        octo_server::AppConfig {
            node: Some(node.clone()),
            ..Default::default()
        },
    );
    let n = N {
        app,
        _node: node,
        _dir: dir,
    };
    let mut set = json!({"node_name": name});
    if let Some(r) = relay {
        set["relay_url"] = json!(r);
    }
    assert_eq!(n.json("PATCH", "/api/settings", Some(set)).await.0, 200);
    n
}

impl N {
    async fn json(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let req = Request::builder().method(method).uri(uri);
        let req = match body {
            Some(v) => req
                .header("content-type", "application/json")
                .body(Body::from(v.to_string())),
            None => req.body(Body::empty()),
        };
        let r = self.app.clone().oneshot(req.unwrap()).await.unwrap();
        let s = r.status();
        let b = r.into_body().collect().await.unwrap().to_bytes();
        (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
    }

    async fn nearby(&self) -> Value {
        let (s, v) = self.json("POST", "/api/pairing/nearby", None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v
    }

    async fn stage(&self) -> Value {
        self.json("GET", "/api/pairing", None).await.1["stage"].clone()
    }
}

/// Both dialogs stay open until `a` lists `n` devices.
async fn listed(a: &N, b: Option<&N>, n: usize) -> Vec<Value> {
    for _ in 0..150 {
        if let Some(b) = b {
            b.nearby().await;
        }
        let v = a.nearby().await["devices"].as_array().unwrap().clone();
        if v.len() == n {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("never {n} devices");
}

async fn until(n: &N, stage: &str) {
    for _ in 0..200 {
        if n.stage().await == stage {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("never {stage}, but {}", n.stage().await);
}

#[tokio::test]
async fn a_found_device_is_added_after_both_compare_the_numbers() {
    let (p, url) = (port(), relay().await);
    let a = start("linux", p, Some(&url)).await;
    let b = start("pc-2", p, None).await;
    assert_eq!(
        b.nearby().await,
        json!({"visible_as": "pc-2", "devices": []})
    );
    let found = listed(&a, Some(&b), 1).await;
    assert_eq!(found[0]["name"], "pc-2");
    assert_eq!(found[0]["version"], octo_server::version());

    let add = format!(
        "/api/pairing/nearby/{}/add",
        found[0]["id"].as_str().unwrap()
    );
    assert_eq!(a.json("POST", &add, None).await.0, StatusCode::OK);
    until(&a, "confirm").await;
    until(&b, "confirm").await;
    let pa = a.json("GET", "/api/pairing/pending", None).await.1;
    let pb = b.json("GET", "/api/pairing/pending", None).await.1;
    assert_eq!(pa["sas"], pb["sas"]);
    assert_eq!(
        (&pa["peer_name"], &pb["peer_name"]),
        (&json!("pc-2"), &json!("linux"))
    );
    // Nothing is joined before both agreed.
    assert_eq!(b.json("GET", "/api/network", None).await.1["joined"], false);
    let trust = Some(json!({"trust_private": true}));
    for (n, body) in [(&a, trust), (&b, None)] {
        let (s, _) = n.json("POST", "/api/pairing/confirm", body).await;
        assert!(s.is_success());
    }
    until(&a, "idle").await;
    until(&b, "idle").await;
    assert_eq!(b.json("GET", "/api/network", None).await.1["devices"], 2);
    // In a network now: it looks for others and is not listed.
    assert_eq!(b.nearby().await["visible_as"], Value::Null);
    listed(&a, Some(&b), 0).await;
    // A guest adds nobody.
    let id = b.json("GET", "/api/nodes", None).await.1;
    let id = id
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["is_self"] == true)
        .unwrap()["node_id"]
        .clone();
    let uri = format!("/api/nodes/{}/trust", id.as_str().unwrap());
    let (s, _) = a
        .json("PATCH", &uri, Some(json!({"trust": "public"})))
        .await;
    assert!(s.is_success());
    for _ in 0..100 {
        if b.json("POST", "/api/pairing/nearby", None).await.0 == StatusCode::FORBIDDEN {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("a guest still looks for devices");
}

#[tokio::test]
async fn a_device_is_visible_only_while_its_dialog_is_open() {
    let (p, url) = (port(), relay().await);
    let a = start("linux", p, Some(&url)).await;
    let b = start("pc-2", p, None).await;
    // Nobody opened anything there.
    a.nearby().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(a.nearby().await["devices"], json!([]));
    let id = listed(&a, Some(&b), 1).await[0]["id"].clone();
    // The dialog of b is closed: nobody asks there any more.
    listed(&a, None, 0).await;
    let add = format!("/api/pairing/nearby/{}/add", id.as_str().unwrap());
    assert_eq!(a.json("POST", &add, None).await.0, StatusCode::NOT_FOUND);
    // No code went out for it.
    assert_eq!(a.stage().await, "idle");
}

#[tokio::test]
async fn without_looking_there_is_nothing_to_add() {
    let b = start("pc-2", port(), None).await;
    for _ in 0..2 {
        let (s, _) = b.json("POST", "/api/pairing/nearby/ab/add", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        b.nearby().await; // visible, but still not looking
    }
}
