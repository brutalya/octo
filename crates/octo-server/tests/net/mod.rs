//! Devices in one process, with real folders and a real relay between them.
#![allow(dead_code)]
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

pub struct N {
    pub app: Router,
    pub hub: Arc<Hub>,
    pub _node: Arc<Node>,
    pub dir: tempfile::TempDir,
}

pub async fn relay() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = router(Relay::new(Default::default()).unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    format!("ws://{addr}/relay")
}

pub fn fake() -> PathBuf {
    PathBuf::from(format!(
        "{}/../../tests/fixtures/fake_cli.sh",
        env!("CARGO_MANIFEST_DIR")
    ))
}

pub async fn start(relay_url: &str, name: &str) -> N {
    let opts = NodeOpts {
        connect_timeout: Duration::from_millis(1500),
        ..Default::default()
    };
    start_with(relay_url, name, opts).await
}

pub async fn start_with(relay_url: &str, name: &str, opts: NodeOpts) -> N {
    let dir = tempfile::tempdir().unwrap();
    start_in(relay_url, name, opts, dir).await
}

pub async fn start_in(relay_url: &str, name: &str, opts: NodeOpts, dir: tempfile::TempDir) -> N {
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
    pub async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> Response<Body> {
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

    pub async fn json(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let r = self.call(method, uri, body).await;
        let s = r.status();
        let b = r.into_body().collect().await.unwrap().to_bytes();
        (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
    }

    pub async fn id(&self) -> String {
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

    pub async fn pending(&self) {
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

    pub async fn transfers(&self) -> Vec<Value> {
        let (s, v) = self.json("GET", "/api/transfers", None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v.as_array().unwrap().clone()
    }

    pub async fn transfer(&self, id: &str) -> Value {
        self.transfers()
            .await
            .into_iter()
            .find(|t| t["id"] == id)
            .unwrap_or(Value::Null)
    }

    /// Polls a transfer until it is no longer queued or running; returns every view seen.
    pub async fn settle(&self, id: &str) -> Vec<Value> {
        let mut seen = vec![];
        // a debug build on a busy machine takes long for a large file
        for _ in 0..3600 {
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

pub async fn pair(a: &N, b: &N, full: bool) {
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
