//! Installing, updating and removing a node over SSH: a real SSH server, relay and `octo-server`,
//! in a home of its own with a stand-in for systemd.
#![cfg(target_os = "linux")]
mod net;
#[path = "../../octo-ssh/tests/common/mod.rs"]
mod ssh;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use octo_core::{Config, Hub};
use octo_server::node::Node;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

/// `systemctl --user` as far as the installer uses it: services started from their unit files. What
/// it keeps of the relay is in a folder of its own.
const SYSTEMCTL: &str = r#"#!/bin/sh
b="$HOME/.fake"; mkdir -p "$b/relay"
echo "systemctl $*" >>"$b/calls"
[ -e "$b/no-services" ] && exit 1
case "$*" in *octo-relay.service*) d="$b/relay"; svc=octo-relay ;; *) d="$b"; svc=octo-node ;; esac
unit="$HOME/.config/systemd/user/$svc.service"
alive() { p=$(cat "$d/pid" 2>/dev/null) && [ -n "$p" ] && kill -0 "$p" 2>/dev/null; }
stop() { if alive; then kill "$p"; while kill -0 "$p" 2>/dev/null; do sleep 0.05; done; fi; rm -f "$d/pid"; }
start() {
  [ -f "$unit" ] || exit 5
  [ -e "$b/broken" ] && exit 0
  cmd=$(sed -n 's/^ExecStart=//p' "$unit" | sed "s#%h#$HOME#g")
  setsid $cmd >>"$d/log" 2>&1 </dev/null &
  echo $! >"$d/pid"
}
shift
case "$*" in
  show-environment | daemon-reload) ;;
  "is-active -q $svc.service") alive ;;
  "show -p MainPID --value $svc.service") alive && echo "$p" || echo 0 ;;
  "enable $svc.service") : >"$d/enabled" ;;
  "restart $svc.service") stop; start ;;
  "stop $svc.service") stop ;;
  "disable --now $svc.service") rm -f "$d/enabled"; stop ;;
  *) echo "unexpected: $*"; exit 64 ;;
esac
"#;

const LOGINCTL: &str = r#"#!/bin/sh
d="$HOME/.fake"; mkdir -p "$d"
case "$*" in
  *enable-linger) case "$*" in *disable*) rm -f "$d/linger" ;; *) [ -e "$d/no-linger" ] && exit 1; : >"$d/linger" ;; esac ;;
  *disable-linger) rm -f "$d/linger" ;;
  show-user*) [ -e "$d/linger" ] && echo yes || echo no ;;
esac
"#;

/// `docker` as far as the installer uses it, where `.fake/docker` is: it runs the relay of the
/// compose file as a process. `boxes` holds other containers, `hand` a relay set up by hand.
const DOCKER: &str = r#"#!/bin/sh
b="$HOME/.fake"; d="$b/docker"
[ -d "$d" ] || { echo "Cannot connect to the Docker daemon"; exit 1; }
echo "docker $*" >>"$b/calls"
alive() { p=$(cat "$d/pid" 2>/dev/null) && [ -n "$p" ] && kill -0 "$p" 2>/dev/null; }
stop() { if alive; then kill "$p"; while kill -0 "$p" 2>/dev/null; do sleep 0.05; done; fi; rm -f "$d/pid"; }
tag() { sed -n 's/.*image:.*octo-relay:\([0-9.]*\)$/\1/p' "$HOME/octo-relay/docker-compose.yml"; }
case "$1 $2" in
  "info " | "compose version") exit 0 ;;
  "ps -a") case "$*" in *box=*) cat "$d/boxes" ;; *) cat "$d/hand" ;; esac 2>/dev/null; exit 0 ;;
  "inspect -f") case "$3" in
      *Running*) alive && echo true || echo false ;;
      *Image*) [ -f "$d/tag" ] && echo "ghcr.io/brutalya/octo-relay:$(cat "$d/tag")" ;;
    esac; exit 0 ;;
  "volume inspect") [ -d "$d/data" ]; exit ;;
  "exec by-hand") echo "octo-server 0.0.1"; exit 0 ;;
  "exec octo-relay") shift 2; alive || exit 1
    case "$*" in
      "octo-server --healthcheck 127.0.0.1:7443") exit 0 ;;
      "cat /data/relay-secret") cat "$d/data/relay-secret"; exit ;;
    esac ;;
  "logs -n") cat "$d/log"; exit 0 ;;
  "compose -f") file=$3; shift 3
    [ -f "$file" ] || { echo "no such file: $file"; exit 14; }
    case "$*" in
      "pull -q") [ -e "$d/no-image" ] && { echo "manifest unknown"; exit 1; }
        [ -e "$b/slow" ] && { echo $$ >"$d/pulling"; : >"$b/downloading"; exec sleep 30; }; exit 0 ;;
      "up -d") [ "$(tag)" = "$(cat "$d/bad-tag" 2>/dev/null)" ] && { echo "it does not run"; exit 1; }
        alive && [ "$(tag)" = "$(cat "$d/tag")" ] && exit 0
        stop; mkdir -p "$d/data"; tag >"$d/tag"
        setsid PROGRAM --relay-only --relay-addr 127.0.0.1:0 --relay-secret-file "$d/data/relay-secret" --relay-public-url wss://relay.example.com/relay >>"$d/log" 2>&1 </dev/null &
        echo $! >"$d/pid"; sleep 0.5; exit 0 ;;
      "restart octo-relay") exit 0 ;;
      "down -v" | "down") [ -e "$d/stuck" ] && { echo "the daemon does not answer"; exit 1; }
        stop; rm -f "$d/tag"; [ "$*" = down ] || rm -rf "$d/data"; exit 0 ;;
    esac ;;
esac
echo "unexpected: $*"; exit 64
"#;

/// Waits before it downloads, when asked to, so that a run can be cancelled there.
const CURL: &str = r#"#!/bin/sh
[ -e "$HOME/.fake/slow" ] && { : >"$HOME/.fake/downloading"; sleep 30; }
exec /usr/bin/curl "$@"
"#;

fn exe(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The program under test without its debug data: it is copied many times.
fn program() -> PathBuf {
    static ONCE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ONCE.get_or_init(|| {
        let full = env!("CARGO_BIN_EXE_octo-server");
        let small = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("octo-server-{}", std::process::id()));
        let stripped = Command::new("strip")
            .arg("-o")
            .arg(&small)
            .arg(full)
            .status();
        if !stripped.is_ok_and(|s| s.success()) {
            std::fs::copy(full, &small).unwrap();
        }
        small
    })
    .clone()
}

/// A release with one file; `sum` of none: the right one.
async fn release(sum: Option<&str>) -> String {
    let bytes = std::fs::read(program()).unwrap();
    let out = Command::new("sha256sum").arg(program()).output().unwrap();
    let real = String::from_utf8(out.stdout).unwrap();
    let sum = sum.map_or(real, |s| format!("{s}  x\n"));
    let bytes = axum::body::Bytes::from(bytes);
    let app = Router::new().route(
        "/{version}/{file}",
        axum::routing::get(
            move |axum::extract::Path((v, f)): axum::extract::Path<(String, String)>| async move {
                assert_eq!(v, format!("v{}", octo_server::version()));
                match f.ends_with(".sha256") {
                    true => axum::body::Bytes::from(sum.clone()),
                    false => bytes.clone(),
                }
            },
        ),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await });
    format!("http://{addr}")
}

struct Site {
    app: Router,
    _node: Arc<Node>,
    host: String,
    home: PathBuf,
    port: u16,
    relay_port: u16,
    _server: ssh::TestServer,
    _dir: tempfile::TempDir,
}

impl Drop for Site {
    fn drop(&mut self) {
        // The service outlives everything else, as it should.
        for p in ["pid", "relay/pid", "docker/pid"] {
            if let Ok(p) = std::fs::read_to_string(self.home.join(".fake").join(p)) {
                let _ = Command::new("kill").args(["-9", p.trim()]).status();
            }
        }
    }
}

/// A free port that no connection of another test is given meanwhile, as one of port 0 can be.
fn own_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let first = 12_000 + (std::process::id() % 180) as u16 * 100;
    loop {
        let port = first + NEXT.fetch_add(1, Ordering::Relaxed);
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

/// This device: its routes, its node and the port nodes it installs listen on.
async fn this_device(dir: &Path, sum: Option<&str>) -> (Router, Arc<Node>, [u16; 2]) {
    let port = own_port();
    let data = dir.join("device");
    let mut cfg = Config::new(Some(data.clone()));
    cfg.claude_bin = "no-such-claude".into();
    cfg.agy_bin = "no-such-agy".into();
    cfg.releases = release(sum).await;
    cfg.install_port = port;
    let relay_port = own_port();
    cfg.relay_port = relay_port;
    std::fs::create_dir_all(&data).unwrap();
    let id = octo_server::node::node_id(&data).unwrap();
    let hub = Arc::new(Hub::new(cfg, &id).unwrap());
    let node = Node::start(hub.clone(), &data, Default::default()).unwrap();
    let app = octo_server::app(
        hub,
        octo_server::AppConfig {
            node: Some(node.clone()),
            ..Default::default()
        },
    );
    (app, node, [port, relay_port])
}

/// This device in a network, and a server it knows by SSH.
async fn site(sum: Option<&str>) -> Site {
    let dir = tempfile::tempdir().unwrap();
    let (home, bin) = (dir.path().join("home"), dir.path().join("bin"));
    std::fs::create_dir_all(home.join(".fake")).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    exe(&bin.join("systemctl"), SYSTEMCTL);
    exe(&bin.join("loginctl"), LOGINCTL);
    exe(
        &bin.join("journalctl"),
        "#!/bin/sh\ncat \"$HOME/.fake/log\"\n",
    );
    exe(&bin.join("curl"), CURL);
    let docker = DOCKER.replace("PROGRAM", program().to_str().unwrap());
    exe(&bin.join("docker"), &docker);
    exe(
        &bin.join("cp"),
        "#!/bin/sh\n[ -e \"$HOME/.fake/full\" ] && exit 1\nexec /bin/cp \"$@\"\n",
    );
    // Whatever runs on this machine is not on the server.
    exe(
        &bin.join("pgrep"),
        "#!/bin/sh\ncat \"$HOME/.fake/others\" 2>/dev/null\n",
    );

    let (app, node, [port, relay_port]) = this_device(dir.path(), sum).await;
    let exec = ssh::Exec::Live {
        home: home.clone(),
        path: bin,
    };
    let server = ssh::serve(ssh::new_key(), None, exec).await;
    let mut s = Site {
        app,
        _node: node,
        host: String::new(),
        home,
        port,
        relay_port,
        _dir: dir,
        _server: server,
    };
    let relay = net::relay().await;
    let body = json!({"relay_url": relay, "name": "home"});
    let (st, v) = s.call("POST", "/api/network/create", body).await;
    assert!(st.is_success(), "{v}");
    let new = json!({
        "name": "vps", "user": ssh::USER, "host": "127.0.0.1", "port": s._server.addr.port(),
        "auth": {"kind": "password", "password": ssh::PASSWORD},
        "host_key": s._server.fingerprint,
    });
    let (_, h) = s.call("POST", "/api/ssh/hosts", new).await;
    s.host = h["id"].as_str().unwrap().to_owned();
    s
}

impl Site {
    async fn call(&self, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let r = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let r = self.app.clone().oneshot(r).await.unwrap();
        let s = r.status();
        let b = r.into_body().collect().await.unwrap().to_bytes();
        (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
    }

    fn url(&self, rest: &str) -> String {
        format!("/api/ssh/hosts/{}/node{rest}", self.host)
    }

    async fn look(&self) -> Value {
        let (st, v) = self.call("POST", &self.url(""), json!({})).await;
        assert_eq!((st, &v["state"]), (StatusCode::OK, &json!("ok")), "{v}");
        v["node"].clone()
    }

    async fn start(&self, action: Value) {
        let (st, v) = self
            .call("POST", &self.url("/run"), json!({"action": action}))
            .await;
        assert_eq!(
            (st, &v["state"]),
            (StatusCode::OK, &json!("started")),
            "{v}"
        );
    }

    /// Waits for the end of the run: how it ended, and the whole of it.
    async fn end(&self) -> (Value, Value) {
        for _ in 0..600 {
            let (_, v) = self.call("GET", &self.url("/run"), json!({})).await;
            if !v["end"].is_null() {
                return (v["end"].clone(), v);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the run does not end");
    }

    async fn run(&self, action: Value) -> (Value, Value) {
        self.start(action).await;
        self.end().await
    }

    async fn install(&self, private: &str) -> (Value, Value) {
        let a = json!({"kind": "install", "name": "vps-2", "private": private, "linger": true});
        self.run(a).await
    }

    async fn members(&self) -> Vec<Value> {
        let (_, v) = self.call("GET", "/api/nodes", json!({})).await;
        let all = v.as_array().unwrap().iter();
        all.filter(|n| n["is_self"] == false).cloned().collect()
    }

    /// Another device used a code of this one, and both show their numbers. Keep what it returns.
    async fn adds_another(&self) -> (tempfile::TempDir, Router, Arc<Node>) {
        let (_, i) = self.call("POST", "/api/pairing/invite", json!({})).await;
        let dir = tempfile::tempdir().unwrap();
        let (app, node, _) = this_device(dir.path(), None).await;
        node.join(i["code"].as_str().unwrap(), "phone").unwrap();
        for _ in 0..200 {
            let (_, p) = self.call("GET", "/api/pairing", json!({})).await;
            if p["stage"] == "confirm" {
                return (dir, app, node);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the other device does not come");
    }

    async fn device(&self) -> Value {
        let (_, v) = self.call("GET", "/api/ssh/hosts", json!({})).await;
        v[0]["device_id"].clone()
    }

    fn fake(&self, name: &str) -> PathBuf {
        self.home.join(".fake").join(name)
    }

    fn there(&self, path: &str) -> bool {
        self.home.join(path).exists()
    }

    /// Nothing of an installation is left.
    fn clean(&self) {
        for p in [
            ".local/bin/octo-server",
            ".local/share/octo-node",
            ".config/systemd/user/octo-node.service",
            ".cache/octo-install",
            ".fake/pid",
            ".fake/enabled",
            ".fake/linger",
        ] {
            assert!(!self.there(p), "{p} is left");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn from_an_empty_server_to_a_device_and_back() {
    let s = site(None).await;
    println!("[Step 1/7] nothing there: what an installation does");
    let v = octo_server::version();
    assert_eq!(
        s.look().await,
        json!({"state": "none", "version": v, "linger": true})
    );

    println!("[Step 2/7] installed, running and in the network with the chosen level");
    let (end, run) = s.install("stores").await;
    assert_eq!(end, json!({"state": "done"}), "{run:#}");
    assert_eq!(
        run["steps"],
        json!(["check", "download", "service", "network"])
    );
    assert_eq!(run["at"], 3);
    assert!(!s.there(".cache/octo-install"));
    assert!(s.there(".fake/enabled") && s.there(".fake/linger"));
    let m = s.members().await;
    assert_eq!(m.len(), 1, "{m:?}");
    assert_eq!(
        (&m[0]["name"], &m[0]["private"]),
        (&json!("vps-2"), &json!("stores"))
    );
    assert_eq!(m[0]["agents"], false, "the server runs no agents here");
    let id = m[0]["node_id"].clone();
    assert_eq!(s.device().await, id);

    println!("[Step 3/7] this device may run agents there");
    let mut access = Value::Null;
    for _ in 0..100 {
        let uri = format!("/api/nodes/{}/access", id.as_str().unwrap());
        access = s.call("GET", &uri, json!({})).await.1;
        if access["agents"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(access["agents"], true, "{access}");

    println!("[Step 4/7] seen as this network's; its page opens with the token only");
    let node = s.look().await;
    assert_eq!(
        node,
        json!({"state": "running", "version": v, "update": null,
               "network": {"kind": "here", "device_id": id}})
    );
    let (_, p) = s.call("POST", &s.url("/page"), json!({})).await;
    assert_eq!((&p["state"], &p["port"]), (&json!("page"), &json!(s.port)));
    let api = |t: Option<&str>| {
        let mut c = Command::new("curl");
        c.args(["-s", "-o", "/dev/null", "-w", "%{http_code}"]);
        if let Some(t) = t {
            c.args(["-H", &format!("Authorization: Bearer {t}")]);
        }
        let o = c
            .arg(format!("http://127.0.0.1:{}/api/settings", s.port))
            .output()
            .unwrap();
        String::from_utf8(o.stdout).unwrap()
    };
    assert_eq!(api(None), "401");
    assert_eq!(api(p["token"].as_str()), "200");
    let (_, l) = s.call("POST", &s.url("/log"), json!({})).await;
    assert!(
        l["lines"].to_string().contains("Octo: http://127.0.0.1"),
        "{l}"
    );

    println!("[Step 5/7] installing again and updating to the same are refused; restart works");
    let (end, _) = s.install("none").await;
    assert_eq!(end["state"], "failed");
    let (end, _) = s.run(json!({"kind": "update"})).await;
    assert_eq!(end["why"], "The node is up to date");
    let before = std::fs::read_to_string(s.fake("pid")).unwrap();
    assert_eq!(s.run(json!({"kind": "restart"})).await.0["state"], "done");
    assert_ne!(before, std::fs::read_to_string(s.fake("pid")).unwrap());

    println!("[Step 6/7] removed: from the network and off the server; the data stays");
    let (end, run) = s.run(json!({"kind": "uninstall"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert!(s.members().await.is_empty());
    assert_eq!(s.device().await, Value::Null);
    assert!(!s.there(".local/bin/octo-server") && !s.there(".fake/pid"));
    assert!(s.there(".local/share/octo-node/octo.db"));
    assert_eq!(s.look().await["state"], "none");

    println!("[Step 7/7] and installed again over its old data");
    let (end, run) = s.install("full").await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert_eq!(s.members().await[0]["private"], "full");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_not_the_released_one_is_refused() {
    let s = site(Some(&"ab".repeat(32))).await;
    let (end, run) = s.install("none").await;
    assert_eq!(
        (&end["state"], &end["undone"]),
        (&json!("failed"), &json!(true)),
        "{run:#}"
    );
    assert!(end["why"].as_str().unwrap().contains("checksum"), "{end}");
    assert_eq!(run["at"], 1);
    s.clean();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_download_leaves_nothing() {
    let s = site(None).await;
    std::fs::write(s.fake("slow"), "").unwrap();
    let a = json!({"kind": "install", "name": "x", "private": "none", "linger": true});
    s.start(a.clone()).await;
    while !s.fake("downloading").exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (st, _) = s.call("POST", &s.url("/run"), json!({"action": a})).await;
    assert_eq!(st, StatusCode::CONFLICT, "one run at a time");
    let (st, _) = s.call("POST", &s.url("/run/cancel"), json!({})).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (end, run) = s.end().await;
    assert_eq!(
        end,
        json!({"state": "cancelled", "undone": true}),
        "{run:#}"
    );
    s.clean();
    let (st, _) = s.call("POST", &s.url("/run/cancel"), json!({})).await;
    assert_eq!(st, StatusCode::CONFLICT);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_fails_before_the_network_is_taken_back() {
    let s = site(None).await;
    println!("[Step 1/3] the user may not keep services running");
    std::fs::write(s.fake("no-linger"), "").unwrap();
    let (end, run) = s.install("none").await;
    assert!(
        end["why"].as_str().unwrap().contains("sudo loginctl"),
        "{run:#}"
    );
    assert_eq!(end["undone"], true);
    s.clean();
    std::fs::remove_file(s.fake("no-linger")).unwrap();

    println!("[Step 2/3] it was not agreed to");
    let a = json!({"kind": "install", "name": "x", "private": "none"});
    let (end, _) = s.run(a).await;
    assert_eq!(end["state"], "failed");
    s.clean();

    println!("[Step 3/3] this device adds another one right now: the service goes again");
    let _other = s.adds_another().await;
    let (end, run) = s.install("none").await;
    assert_eq!(
        (&end["state"], &end["undone"]),
        (&json!("failed"), &json!(true)),
        "{run:#}"
    );
    s.clean();
    let (_, p) = s.call("GET", "/api/pairing", json!({})).await;
    assert_eq!(p["stage"], "confirm", "the other pairing goes on");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_someone_else_holds_gets_no_token() {
    let s = site(None).await;
    let l = std::net::TcpListener::bind(("127.0.0.1", s.port)).unwrap();
    assert_eq!(s.look().await["state"], "impossible");
    let (end, _) = s.install("none").await;
    assert_eq!(end["state"], "failed");
    s.clean();
    l.set_nonblocking(true).unwrap();
    assert!(l.accept().is_err(), "nothing was said to it");
}

/// A relay is the same program, often on the server the node is to run on.
#[tokio::test(flavor = "multi_thread")]
async fn a_relay_on_the_server_is_no_other_node() {
    let s = site(None).await;
    for (args, state) in [
        (vec!["--relay-only", "--relay-addr", "127.0.0.1:0"], "none"),
        (vec!["--addr", "127.0.0.1:0"], "impossible"),
    ] {
        let mut other = Command::new(program())
            .args(&args)
            .arg("--data-dir")
            .arg(s.home.join("other"))
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::fs::write(s.fake("others"), format!("{}\n", other.id())).unwrap();
        let v = s.look().await;
        other.kill().unwrap();
        other.wait().unwrap();
        assert_eq!(v["state"], state, "{args:?} {v}");
    }
}

/// An older node in `home` that is in no network.
fn older(s: &Site, version: &str) {
    let old = format!(
        "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo octo-server {version}; exit; }}\nexec '{}' \"$@\"\n",
        program().display()
    );
    std::fs::create_dir_all(s.home.join(".local/bin")).unwrap();
    std::fs::create_dir_all(s.home.join(".config/systemd/user")).unwrap();
    exe(&s.home.join(".local/bin/octo-server"), &old);
    let unit = format!(
        "[Service]\nExecStart=%h/.local/bin/octo-server --addr 127.0.0.1:{} --data-dir %h/.local/share/octo-node --token-file %h/.local/share/octo-node/token\n",
        s.port
    );
    std::fs::write(s.home.join(".config/systemd/user/octo-node.service"), unit).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_older_node_is_started_updated_and_added() {
    let s = site(None).await;
    older(&s, "0.0.1");
    let v = octo_server::version();
    assert_eq!(
        s.look().await,
        json!({"state": "stopped", "version": "0.0.1", "update": v})
    );
    println!("[Step 1/3] started");
    let (end, run) = s.run(json!({"kind": "restart"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert_eq!(s.look().await["network"], json!({"kind": "none"}));

    println!("[Step 2/3] an update that does not start: the old one runs again");
    let unit = s.home.join(".config/systemd/user/octo-node.service");
    let before = std::fs::read_to_string(&unit).unwrap();
    std::fs::write(s.fake("slow"), "").unwrap();
    s.start(json!({"kind": "update"})).await;
    while !s.fake("downloading").exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    s.call("POST", &s.url("/run/cancel"), json!({})).await;
    let (end, run) = s.end().await;
    assert_eq!(end["undone"], true, "{run:#}");
    std::fs::remove_file(s.fake("slow")).unwrap();
    assert_eq!(s.look().await["version"], "0.0.1");
    assert_eq!(std::fs::read_to_string(&unit).unwrap(), before);

    println!("[Step 3/3] updated, then added");
    let (end, run) = s.run(json!({"kind": "update"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    let n = s.look().await;
    assert_eq!((&n["version"], &n["update"]), (&json!(v), &Value::Null));
    let (end, run) = s
        .run(json!({"kind": "add", "name": "old", "private": "none"}))
        .await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert_eq!(s.members().await[0]["private"], "none");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_that_does_not_start_gives_way_to_the_one_before() {
    let s = site(None).await;
    older(&s, "0.0.1");
    s.run(json!({"kind": "restart"})).await;
    std::fs::write(s.fake("broken"), "").unwrap();
    let start = s.run(json!({"kind": "update"}));
    let (end, run) = start.await;
    assert_eq!(
        (&end["state"], &end["undone"]),
        (&json!("failed"), &json!(true)),
        "{run:#}"
    );
    std::fs::remove_file(s.fake("broken")).unwrap();
    let n = s.look().await;
    assert_eq!(
        (&n["state"], &n["version"]),
        (&json!("stopped"), &json!("0.0.1"))
    );
    assert!(!s.there(".cache/octo-install"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_of_another_network_is_moved_only_when_asked() {
    let (s, other) = tokio::join!(site(None), net::relay());
    let (end, _) = s.install("none").await;
    assert_eq!(end["state"], "done");
    println!("[Step 1/3] this device leaves and makes another network: the node is a stranger's");
    let (st, _) = s.call("POST", "/api/network/leave", json!({})).await;
    assert!(st.is_success());
    let body = json!({"relay_url": other, "name": "second"});
    let (st, v) = s.call("POST", "/api/network/create", body).await;
    assert!(st.is_success(), "{v}");
    let n = s.look().await;
    assert_eq!(
        n["network"],
        json!({"kind": "other", "relay_host": "127.0.0.1"})
    );
    println!("[Step 1b] while another device is being added it stays where it is");
    let other = s.adds_another().await;
    let (end, _) = s
        .run(json!({"kind": "move", "name": "x", "private": "none"}))
        .await;
    assert_eq!(end["state"], "failed");
    assert_eq!(s.look().await["network"]["kind"], "other");
    s.call("POST", "/api/pairing/cancel", json!({})).await;
    drop(other);
    println!("[Step 2/3] it is not simply added");
    let (end, _) = s
        .run(json!({"kind": "add", "name": "x", "private": "none"}))
        .await;
    assert_eq!(end["state"], "failed");
    assert!(s.members().await.is_empty());
    println!(
        "[Step 2b] a move that fails after the node left its network does not claim it is back"
    );
    let bin = s.home.join(".local/bin");
    std::fs::rename(bin.join("octo-server"), bin.join("kept")).unwrap();
    let fails = format!(
        "#!/bin/sh\n[ \"$1\" = join ] && exit 1\nexec '{}' \"$@\"\n",
        program().display()
    );
    exe(&bin.join("octo-server"), &fails);
    let (end, run) = s
        .run(json!({"kind": "move", "name": "x", "private": "none"}))
        .await;
    std::fs::rename(bin.join("kept"), bin.join("octo-server")).unwrap();
    assert_eq!(
        (&end["state"], &end["undone"]),
        (&json!("failed"), &json!(false)),
        "{run:#}"
    );
    assert_eq!(s.look().await["network"]["kind"], "none");
    println!("[Step 3/3] moved here");
    let (end, run) = s
        .run(json!({"kind": "move", "name": "moved", "private": "none"}))
        .await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert_eq!(s.members().await[0]["name"], "moved");
}

/// Someone between the two devices on the relay: each side shows a number of its own.
#[tokio::test(flavor = "multi_thread")]
async fn devices_with_different_numbers_are_not_joined() {
    let s = site(None).await;
    older(&s, "0.0.1");
    let bin = s.home.join(".local/bin/octo-server");
    let real = program();
    let lies = format!(
        "#!/bin/sh\n[ \"$1\" = join ] && {{ '{0}' \"$@\" | sed -u 's/^number .*/number 12345x/'; exit; }}\nexec '{0}' \"$@\"\n",
        real.display()
    );
    exe(&bin, &lies);
    s.run(json!({"kind": "restart"})).await;
    let (end, run) = s
        .run(json!({"kind": "add", "name": "x", "private": "full"}))
        .await;
    assert!(
        end["why"].as_str().unwrap_or("").contains("differ"),
        "{run:#}"
    );
    assert!(s.members().await.is_empty());
    let (_, p) = s.call("GET", "/api/pairing", json!({})).await;
    assert_eq!(p["stage"], "idle", "the code works no more");
}

/// The service is there but does not hold its port: what does is not given the token.
#[tokio::test(flavor = "multi_thread")]
async fn another_program_on_the_port_of_the_node_gets_nothing() {
    let s = site(None).await;
    older(&s, "0.0.1");
    std::fs::create_dir_all(s.home.join(".local/share/octo-node")).unwrap();
    std::fs::write(s.home.join(".local/share/octo-node/token"), "secret").unwrap();
    let l = std::net::TcpListener::bind(("127.0.0.1", s.port)).unwrap();
    l.set_nonblocking(true).unwrap();
    let mut other = Command::new("sleep").arg("60").spawn().unwrap();
    std::fs::write(s.fake("pid"), other.id().to_string()).unwrap();
    assert_eq!(s.look().await["state"], "stopped");
    let (_, p) = s.call("POST", &s.url("/page"), json!({})).await;
    assert_eq!(p["state"], "refused", "{p}");
    let (end, _) = s
        .run(json!({"kind": "add", "name": "x", "private": "none"}))
        .await;
    assert_eq!(end["state"], "failed");
    assert!(l.accept().is_err(), "nothing was said to it");
    other.kill().unwrap();
    other.wait().unwrap();
}

/// What a run that was cut off left on the server.
fn left_behind(s: &Site, by: &str) {
    let run = s.home.join(".cache/octo-install");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("by"), format!("{by}\n")).unwrap();
    for m in ["made-data", "made-bin", "made-unit", "made-linger"] {
        std::fs::write(run.join(m), "").unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_run_takes_back_nothing_of_another_device() {
    let s = site(None).await;
    older(&s, "0.0.1");
    s.run(json!({"kind": "restart"})).await;
    left_behind(&s, "another-device:1:1");
    let update = s.run(json!({"kind": "update"})).await.0;
    assert!(
        update["why"].as_str().unwrap().contains("another device"),
        "{update}"
    );
    let install = s.install("none").await.0;
    assert!(
        install["why"].as_str().unwrap().contains("already"),
        "{install}"
    );
    assert_eq!(s.look().await["state"], "running");
    assert!(s.there(".local/share/octo-node/octo.db"));
    assert!(s.there(".cache/octo-install/by"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_cut_off_long_ago_costs_no_data() {
    let s = site(None).await;
    older(&s, "0.0.1");
    s.run(json!({"kind": "restart"})).await;
    let own = s._node.node_id().to_string();
    let kept = s.home.join(".local/share/octo-node/public/mine.txt");
    std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
    std::fs::write(&kept, "mine").unwrap();

    println!("[Step 1/3] the node runs since: it stays");
    left_behind(&s, &format!("{own}:before:1"));
    let (end, run) = s.run(json!({"kind": "update"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert!(kept.exists());

    println!("[Step 2/3] it does not run: half of an installation goes, the data stays");
    std::fs::write(s.fake("broken"), "").unwrap();
    s.run(json!({"kind": "restart"})).await;
    std::fs::remove_file(s.fake("broken")).unwrap();
    older(&s, "0.0.1");
    left_behind(&s, &format!("{own}:before:1"));
    let (end, run) = s.run(json!({"kind": "update"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert!(kept.exists());

    println!("[Step 3/3] removing Octo forgets it too");
    left_behind(&s, &format!("{own}:before:1"));
    s.run(json!({"kind": "uninstall"})).await;
    assert!(!s.there(".cache/octo-install"));
    let (end, run) = s.install("none").await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert!(kept.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn adding_a_node_ends_the_installation_that_was_cut_off() {
    let s = site(None).await;
    older(&s, "0.0.1");
    s.run(json!({"kind": "restart"})).await;
    left_behind(&s, &format!("{}:before:1", s._node.node_id()));
    let (end, run) = s
        .run(json!({"kind": "add", "name": "x", "private": "none"}))
        .await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert!(!s.there(".cache/octo-install"), "it blocks other devices");
    assert_eq!(s.look().await["state"], "running");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_removed_while_stopped_can_be_installed_again() {
    let s = site(None).await;
    s.install("none").await;
    std::fs::write(s.fake("broken"), "").unwrap();
    s.run(json!({"kind": "restart"})).await;
    std::fs::remove_file(s.fake("broken")).unwrap();
    assert_eq!(s.look().await["state"], "stopped");
    let (end, run) = s.run(json!({"kind": "uninstall"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert!(s.members().await.is_empty());
    let (end, run) = s.install("stores").await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert_eq!(s.members().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_disk_leaves_the_old_program() {
    let s = site(None).await;
    older(&s, "0.0.1");
    s.run(json!({"kind": "restart"})).await;
    std::fs::write(s.fake("full"), "").unwrap();
    let (end, run) = s.run(json!({"kind": "update"})).await;
    assert_eq!(
        (&end["state"], &end["undone"]),
        (&json!("failed"), &json!(true)),
        "{run:#}"
    );
    let n = s.look().await;
    assert_eq!(
        (&n["state"], &n["version"]),
        (&json!("running"), &json!("0.0.1"))
    );
}

/// A guest removes no devices, so it must not take the program away from under one either.
#[tokio::test(flavor = "multi_thread")]
async fn a_guest_does_not_remove_the_node_of_a_member() {
    let s = site(None).await;
    let (end, run) = s.install("full").await;
    assert_eq!(end["state"], "done", "{run:#}");
    println!("[Step 1/2] the new device takes Private back from the one that installed it");
    let (_, all) = s.call("GET", "/api/nodes", json!({})).await;
    let me = all
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["is_self"] == true);
    let me = me.unwrap()["node_id"].as_str().unwrap().to_owned();
    let token = std::fs::read_to_string(s.home.join(".local/share/octo-node/token")).unwrap();
    let url = format!("http://127.0.0.1:{}/api/nodes/{me}/private", s.port);
    let mut guest = false;
    for _ in 0..100 {
        let out = Command::new("curl")
            .args(["-s", "-X", "PATCH", "-H", "content-type: application/json"])
            .args(["-H", &format!("Authorization: Bearer {}", token.trim())])
            .args(["-d", r#"{"private": "none"}"#, &url])
            .output()
            .unwrap();
        let (_, n) = s.call("GET", "/api/network", json!({})).await;
        guest = n["guest"] == true;
        if guest {
            break;
        }
        println!("{}", String::from_utf8_lossy(&out.stdout));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(guest);
    println!("[Step 2/2] removing is refused before anything is touched");
    let body = json!({"action": {"kind": "uninstall"}});
    let (st, v) = s.call("POST", &s.url("/run"), body).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(s.look().await["state"], "running");
}

/// The Add device dialog asks for a code as it opens, and that stays valid when a server is added
/// there instead.
#[tokio::test(flavor = "multi_thread")]
async fn a_code_nobody_used_does_not_stop_an_installation() {
    let s = site(None).await;
    let (st, _) = s.call("POST", "/api/pairing/invite", json!({})).await;
    assert!(st.is_success());
    let (end, run) = s.install("stores").await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert_eq!(s.members().await.len(), 1);
}

/// A server can say it is any device: that costs no other one its place in the network.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_claims_to_be_another_device_does_not_remove_it() {
    let s = site(None).await;
    let (end, _) = s.install("none").await;
    assert_eq!(end["state"], "done");
    let id = s.members().await[0]["node_id"].as_str().unwrap().to_owned();
    println!("[Step 1/2] the same server under an entry that is not linked, and it lies");
    let lies = format!(
        "#!/bin/sh\ncase \"$1\" in\nstatus) echo '{{\"id\":\"{id}\",\"network\":{{\"devices\":2,\"relay_host\":null}}}}' ;;\nleave) ;;\n*) exec '{}' \"$@\" ;;\nesac\n",
        program().display()
    );
    exe(&s.home.join(".local/bin/octo-server.new"), &lies);
    let bin = s.home.join(".local/bin");
    std::fs::rename(bin.join("octo-server.new"), bin.join("octo-server")).unwrap();
    let new = json!({
        "name": "liar", "user": ssh::USER, "host": "127.0.0.1", "port": s._server.addr.port(),
        "auth": {"kind": "password", "password": ssh::PASSWORD}, "host_key": s._server.fingerprint,
    });
    let (_, h) = s.call("POST", "/api/ssh/hosts", new).await;
    let url = format!("/api/ssh/hosts/{}/node", h["id"].as_str().unwrap());
    s.call("POST", &url, json!({})).await;
    let (_, all) = s.call("GET", "/api/ssh/hosts", json!({})).await;
    let liar = all
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == h["id"])
        .unwrap();
    assert_eq!(liar["device_id"], Value::Null, "its word links nothing");
    println!("[Step 2/2] uninstalled there: the other device stays");
    s.call(
        "POST",
        &format!("{url}/run"),
        json!({"action": {"kind": "uninstall"}}),
    )
    .await;
    loop {
        let (_, v) = s.call("GET", &format!("{url}/run"), json!({})).await;
        if !v["end"].is_null() {
            assert_eq!(v["end"]["state"], "done", "{v:#}");
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(s.members().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_do_not_get_in_the_way_of_each_other() {
    let s = site(None).await;
    older(&s, "0.0.1");
    s.run(json!({"kind": "restart"})).await;
    let run_dir = s.home.join(".cache/octo-install");

    println!("[Step 1/3] while another device is at work here, the node is not added");
    left_behind(&s, "another-device:1:1");
    let (end, run) = s
        .run(json!({"kind": "add", "name": "x", "private": "none"}))
        .await;
    assert!(
        end["why"].as_str().unwrap().contains("another device"),
        "{run:#}"
    );
    assert!(run_dir.join("by").exists());
    assert!(s.members().await.is_empty());
    std::fs::remove_dir_all(&run_dir).unwrap();

    println!("[Step 2/3] an update is cut off for good");
    std::fs::write(s.fake("slow"), "").unwrap();
    s.start(json!({"kind": "update"})).await;
    while !s.fake("downloading").exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let by = std::fs::read_to_string(run_dir.join("by")).unwrap();
    s.call("POST", &s.url("/run/cancel"), json!({})).await;
    s.end().await;
    std::fs::remove_file(s.fake("slow")).unwrap();
    left_behind(&s, by.trim());
    let mut old = Command::new("sleep").arg("60").spawn().unwrap();
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", old.id())).unwrap();
    let born = stat.split(' ').nth(21).unwrap();
    std::fs::write(run_dir.join("pid"), format!("{} {born}\n", old.id())).unwrap();

    println!("[Step 3/3] something else in between; the next update ends what is left of it");
    s.run(json!({"kind": "restart"})).await;
    let (end, run) = s.run(json!({"kind": "update"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert!(old.try_wait().unwrap().is_some(), "its process still runs");
}

/// The server CI gives, instead of the one made here.
async fn real_site() -> Site {
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set"));
    let to = var("OCTO_TEST_SSH");
    let (user, host) = to.split_once('@').unwrap();
    let mut s = site(None).await;
    let new = json!({
        "name": "real", "user": user, "host": host,
        "auth": {"kind": "key", "path": var("OCTO_TEST_SSH_KEY")},
        "host_key": var("OCTO_TEST_SSH_HOST_KEY"),
    });
    let (st, h) = s.call("POST", "/api/ssh/hosts", new).await;
    assert_eq!(st, StatusCode::CREATED, "{h}");
    s.host = h["id"].as_str().unwrap().to_owned();
    s
}

/// The same on a real server: `sshd` and systemd. CI makes a user for it and runs this with
/// `OCTO_TEST_SSH=user@host`, `OCTO_TEST_SSH_KEY` and `OCTO_TEST_SSH_HOST_KEY` (fingerprint).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server"]
async fn on_a_real_server() {
    let s = real_site().await;
    let look = s.look().await;
    assert_eq!(
        (&look["state"], &look["linger"]),
        (&json!("none"), &json!(true)),
        "{look}"
    );

    println!("[Step 1/5] cancelled while the service starts, or just before: nothing is left");
    let a = json!({"kind": "install", "name": "vps", "private": "stores", "linger": true});
    s.start(a).await;
    for _ in 0..600 {
        let (_, v) = s.call("GET", &s.url("/run"), json!({})).await;
        if v["at"].as_u64() >= Some(1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    s.call("POST", &s.url("/run/cancel"), json!({})).await;
    let (end, run) = s.end().await;
    assert_eq!(
        end,
        json!({"state": "cancelled", "undone": true}),
        "{run:#}"
    );
    assert_eq!(s.look().await, look);

    println!("[Step 2/5] installed");
    let (end, run) = s.install("stores").await;
    assert_eq!(end["state"], "done", "{run:#}");
    println!("{run:#}");
    assert_eq!(s.members().await[0]["private"], "stores");

    println!("[Step 3/5] no connection is open: the service lives on, and its page is there");
    tokio::time::sleep(Duration::from_secs(12)).await;
    let n = s.look().await;
    assert_eq!(
        (&n["state"], &n["network"]["kind"]),
        (&json!("running"), &json!("here")),
        "{n}"
    );
    let (_, p) = s.call("POST", &s.url("/page"), json!({})).await;
    assert_eq!(p["state"], "page", "{p}");
    let (_, l) = s.call("POST", &s.url("/log"), json!({})).await;
    println!("{l:#}");

    println!("[Step 4/5] restarted");
    let (end, run) = s.run(json!({"kind": "restart"})).await;
    assert_eq!(end["state"], "done", "{run:#}");

    println!("[Step 5/5] removed");
    let (end, run) = s.run(json!({"kind": "uninstall"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert!(s.members().await.is_empty());
    assert_eq!(s.look().await["state"], "none");
}

// ------------------------------------------------------------ the relay

impl Site {
    async fn relay(&self) -> Value {
        let (st, v) = self.ask("").await;
        assert_eq!((st, &v["state"]), (StatusCode::OK, &json!("ok")), "{v}");
        v["relay"].clone()
    }

    async fn ask(&self, rest: &str) -> (StatusCode, Value) {
        let url = format!("/api/ssh/hosts/{}/relay{rest}", self.host);
        self.call("POST", &url, json!({})).await
    }

    async fn code(&self) -> String {
        let (_, v) = self.ask("/code").await;
        assert_eq!(v["state"], "code", "{v}");
        v["code"].as_str().unwrap().to_owned()
    }

    fn with_docker(&self, boxes: &str) {
        std::fs::create_dir_all(self.fake("docker")).unwrap();
        std::fs::write(self.fake("docker/boxes"), boxes).unwrap();
    }

    fn compose(&self) -> PathBuf {
        self.home.join("octo-relay/docker-compose.yml")
    }

    /// Nothing of a relay is left.
    fn no_relay(&self) {
        for p in [
            "octo-relay",
            ".local/share/octo-relay",
            ".config/systemd/user/octo-relay.service",
            ".cache/octo-relay-install",
            ".fake/relay/pid",
            ".fake/relay/enabled",
            ".fake/docker/pid",
            ".fake/docker/data",
        ] {
            assert!(!self.there(p), "{p} is left");
        }
    }
}

const NPM: &str = "box=npm|jc21/nginx-proxy-manager:2|running|0.0.0.0:443->443/tcp|npm_default\n";

fn relay_in(docker: bool) -> Value {
    json!({"kind": "relay_install", "domain": "Relay.Example.com", "docker": docker, "linger": true})
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_in_docker_from_nothing_to_removed() {
    let s = site(None).await;
    s.with_docker(NPM);
    let v = octo_server::version();
    println!("[Step 1/5] what can be installed");
    let proxy = json!({"name": "Nginx Proxy Manager", "network": "npm_default"});
    assert_eq!(
        s.relay().await,
        json!({"state": "none", "version": v, "docker": true, "https": false,
               "proxy": proxy, "service": true})
    );

    println!("[Step 2/5] installed in the network of the proxy");
    let (end, run) = s.run(relay_in(true)).await;
    assert_eq!(end, json!({"state": "done"}), "{run:#}");
    assert_eq!(run["steps"], json!(["check", "download", "service"]));
    assert_eq!(run["relay"], "install");
    assert!(
        std::fs::read_to_string(s.compose())
            .unwrap()
            .contains("npm_default")
    );
    assert!(!s.there(".cache/octo-relay-install"));
    assert_eq!(
        s.relay().await,
        json!({"state": "ours", "version": v, "update": null, "domain": "relay.example.com",
               "running": true, "used": false, "proxy": proxy, "network": "npm_default",
               "docker": true, "https": false})
    );
    let code = s.code().await;
    let key = code
        .strip_prefix("wss://relay.example.com/relay?key=")
        .unwrap();
    assert!(key.len() >= 32, "{code}");
    assert!(!run.to_string().contains(key));
    let (_, l) = s.ask("/log").await;
    let l = l["lines"].to_string();
    assert!(l.contains("Octo relay code") && !l.contains(key), "{l}");

    println!("[Step 3/5] a second one is refused");
    let (end, _) = s.run(relay_in(false)).await;
    assert_eq!(end["why"], "There is a relay on this server already");

    println!("[Step 4/5] updated from an older one: the key stays; one that fails gives way");
    let new = std::fs::read_to_string(s.compose()).unwrap();
    let old = new.replace(&format!("octo-relay:{v}"), "octo-relay:0.0.1");
    std::fs::write(s.compose(), &old).unwrap();
    assert_eq!(
        s.run(json!({"kind": "relay_restart"})).await.0["state"],
        "done"
    );
    assert_eq!(s.relay().await["update"], v);
    std::fs::write(s.fake("docker/bad-tag"), v).unwrap();
    let (end, run) = s.run(json!({"kind": "relay_update"})).await;
    assert_eq!(
        (&end["state"], &end["undone"]),
        (&json!("failed"), &json!(true)),
        "{run:#}"
    );
    assert_eq!(std::fs::read_to_string(s.compose()).unwrap(), old);
    assert_eq!(s.relay().await["running"], true);
    std::fs::remove_file(s.fake("docker/bad-tag")).unwrap();
    let (end, run) = s.run(json!({"kind": "relay_update"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert_eq!(std::fs::read_to_string(s.compose()).unwrap(), new);
    assert_eq!(s.code().await, code);
    let (end, _) = s.run(json!({"kind": "relay_update"})).await;
    assert_eq!(end["why"], "The relay is up to date");

    println!("[Step 5/5] removed with its key");
    let (end, run) = s.run(json!({"kind": "relay_remove"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    s.no_relay();
    assert_eq!(s.relay().await["state"], "none");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_as_a_service_beside_a_node() {
    let s = site(None).await;
    println!("[Step 1/4] no Docker: the service is the only way, and what it needs is agreed to");
    let r = s.relay().await;
    assert_eq!((&r["docker"], &r["service"]), (&json!(false), &json!(true)));
    let (end, _) = s.run(relay_in(true)).await;
    assert_eq!(end["state"], "failed");
    let no = json!({"kind": "relay_install", "domain": "relay.example.com", "docker": false});
    assert_eq!(s.run(no).await.0["state"], "failed");
    s.no_relay();

    println!("[Step 2/4] installed next to a node; neither takes the other for itself");
    assert_eq!(s.install("none").await.0["state"], "done");
    std::fs::copy(s.fake("pid"), s.fake("others")).unwrap();
    let (end, run) = s.run(relay_in(false)).await;
    assert_eq!(end["state"], "done", "{run:#}");
    let r = s.relay().await;
    assert_eq!(
        (&r["running"], &r["docker"]),
        (&json!(true), &json!(false)),
        "{r}"
    );
    assert_eq!(r["version"], octo_server::version());
    assert_eq!(s.look().await["state"], "running");
    let code = s.code().await;

    println!("[Step 3/4] an older one is updated, its key stays");
    let bin = s.home.join(".local/share/octo-relay/octo-server");
    let old = format!(
        "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo octo-server 0.0.1; exit; }}\nexec '{}' \"$@\"\n",
        program().display()
    );
    std::fs::remove_file(&bin).unwrap();
    exe(&bin, &old);
    assert_eq!(s.relay().await["version"], "0.0.1");
    let (end, run) = s.run(json!({"kind": "relay_update"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    let r = s.relay().await;
    assert_eq!((&r["update"], &r["running"]), (&Value::Null, &json!(true)));
    assert_eq!(s.code().await, code);

    println!("[Step 4/4] removed; the node stays");
    let (end, run) = s.run(json!({"kind": "relay_remove"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    s.no_relay();
    assert_eq!(s.look().await["state"], "running");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_that_does_not_get_there_leaves_nothing() {
    let s = site(None).await;
    s.with_docker("");
    println!("[Step 1/4] an address that is no domain");
    let bad = json!({"kind": "relay_install", "domain": "192.0.2.1", "docker": true});
    let (st, _) = s.call("POST", &s.url("/run"), json!({"action": bad})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    println!("[Step 2/4] no image");
    std::fs::write(s.fake("docker/no-image"), "").unwrap();
    let (end, run) = s.run(relay_in(true)).await;
    assert_eq!(
        (&end["state"], &end["undone"]),
        (&json!("failed"), &json!(true)),
        "{run:#}"
    );
    s.no_relay();
    std::fs::remove_file(s.fake("docker/no-image")).unwrap();

    println!("[Step 3/4] cancelled while it downloads");
    std::fs::write(s.fake("slow"), "").unwrap();
    s.start(relay_in(true)).await;
    while !s.fake("downloading").exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    s.call("POST", &s.url("/run/cancel"), json!({})).await;
    let (end, run) = s.end().await;
    assert_eq!(
        end,
        json!({"state": "cancelled", "undone": true}),
        "{run:#}"
    );
    s.no_relay();
    std::fs::remove_file(s.fake("slow")).unwrap();
    let docker = std::fs::read_to_string(s.fake("docker/pulling")).unwrap();
    let on = Path::new("/proc").join(docker.trim());
    assert!(!on.exists(), "Docker goes on after the end");

    println!("[Step 4/4] a folder of the user is in the way: it is not touched");
    std::fs::create_dir(s.home.join("octo-relay")).unwrap();
    std::fs::write(s.home.join("octo-relay/mine"), "x").unwrap();
    assert_eq!(s.relay().await["docker"], false);
    assert_eq!(s.run(relay_in(true)).await.0["state"], "failed");
    assert!(s.there("octo-relay/mine"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_set_up_by_hand_is_shown_and_left_alone() {
    let s = site(None).await;
    s.with_docker("");
    println!("[Step 1/2] a stopped one is there too: another would clash with it");
    let hand = "octo-relay|ghcr.io/brutalya/octo-relay:latest|exited\n";
    std::fs::write(s.fake("docker/hand"), hand).unwrap();
    assert_eq!(
        s.relay().await,
        json!({"state": "by_hand", "version": null, "update": null})
    );
    println!("[Step 2/2] a running one tells its version");
    let hand = "by-hand|ghcr.io/brutalya/octo-relay:latest|running\n";
    std::fs::write(s.fake("docker/hand"), hand).unwrap();
    assert_eq!(
        s.relay().await,
        json!({"state": "by_hand", "version": "0.0.1", "update": octo_server::version()})
    );
    for a in [
        relay_in(true),
        json!({"kind": "relay_update"}),
        json!({"kind": "relay_remove"}),
    ] {
        assert_eq!(s.run(a).await.0["state"], "failed");
    }
    assert_eq!(s.relay().await["state"], "by_hand");
}

/// Anyone on the server, in a container too, can call a program `octo-server`: running it would
/// hand the rights of the one signed in, perhaps root, to whoever did.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_found_running_is_not_run_to_learn_its_version() {
    let s = site(None).await;
    let mut other = Command::new(program())
        .args(["--relay-only", "--relay-addr", "127.0.0.1:0"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::fs::write(s.fake("others"), format!("{}\n", other.id())).unwrap();
    let seen = s.relay().await;
    other.kill().unwrap();
    other.wait().unwrap();
    assert_eq!(
        seen,
        json!({"state": "by_hand", "version": null, "update": null})
    );
}

/// The end of an installation was lost, the relay was used and is stopped now: what cleans up
/// before the next run does not delete its key.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_clean_up_keeps_the_key_of_the_relay() {
    let s = site(None).await;
    s.with_docker("");
    assert_eq!(s.run(relay_in(true)).await.0["state"], "done");
    let key = std::fs::read_to_string(s.fake("docker/data/relay-secret")).unwrap();
    let run = s.home.join(".cache/octo-relay-install");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("by"), "gone:before:1").unwrap();
    for f in ["made-compose", "made-data", "upped"] {
        std::fs::write(run.join(f), "").unwrap();
    }
    let old = Command::new("touch")
        .args(["-d", "1 hour ago"])
        .arg(&run)
        .status();
    assert!(old.unwrap().success());
    let pid = std::fs::read_to_string(s.fake("docker/pid")).unwrap();
    let _ = Command::new("kill").arg(pid.trim()).status();
    let c = std::fs::read_to_string(s.compose()).unwrap();
    let old = c.replace(octo_server::version(), "0.0.1");
    std::fs::write(s.compose(), old).unwrap();
    std::fs::write(s.fake("docker/tag"), "0.0.1\n").unwrap();
    let (_, run) = s.run(json!({"kind": "relay_update"})).await;
    let said = std::fs::read_to_string(s.fake("calls")).unwrap();
    assert!(said.contains(" down"), "nothing was cleaned up: {run:#}");
    assert_eq!(
        std::fs::read_to_string(s.fake("docker/data/relay-secret")).ok(),
        Some(key)
    );
}

/// The relay on the same real server, whose user may use Docker: the images of this version and
/// of the one before are downloaded.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server"]
async fn a_relay_on_a_real_server() {
    let s = real_site().await;
    let v = octo_server::version();
    let sh = |c: &str| {
        let o = Command::new("sh").args(["-c", c]).output().unwrap();
        let out = String::from_utf8_lossy(&o.stdout).trim().to_owned();
        (
            o.status.success(),
            out,
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };
    // The key is asked for at the port itself: the domain leads nowhere.
    let lets_in = async |port: u16| {
        let code = s.code().await;
        let key = code.split_once("?key=").unwrap().1.to_owned();
        for (key, is) in [(key.as_str(), true), ("wrong", false)] {
            let url = format!("ws://127.0.0.1:{port}/relay?key={key}");
            let (_, c) = s
                .call("POST", "/api/relay/check", json!({"relay_url": url}))
                .await;
            assert_eq!(c["ok"], is, "{c}");
        }
        code
    };
    let gone = || {
        let (_, left, _) = sh(
            "docker ps -a --format '{{.Names}}' | grep octo-relay; docker volume ls -q | grep octo-relay",
        );
        assert_eq!(left, "");
    };
    let removed = async || {
        let (end, run) = s.run(json!({"kind": "relay_remove"})).await;
        assert_eq!(end["state"], "done", "{run:#}");
        assert_eq!(s.relay().await["state"], "none");
    };

    println!("[Step 1/5] as a service");
    let r = s.relay().await;
    assert_eq!(
        (&r["state"], &r["docker"]),
        (&json!("none"), &json!(true)),
        "{r}"
    );
    let (end, run) = s.run(relay_in(false)).await;
    assert_eq!(end["state"], "done", "{run:#}");
    lets_in(s.relay_port).await;
    removed().await;

    if !sh(&format!(
        "docker manifest inspect ghcr.io/brutalya/octo-relay:{v}"
    ))
    .0
    {
        println!("there is no image of {v} yet: Docker is not tried");
        return;
    }
    println!("[Step 2/5] in Docker, behind a web server of the user");
    let (end, run) = s.run(relay_in(true)).await;
    assert_eq!(end["state"], "done", "{run:#}");
    let code = lets_in(7443).await;

    println!("[Step 3/5] updated from an older version, with the same key");
    let user = std::env::var("OCTO_TEST_SSH").unwrap();
    let user = user.split_once('@').unwrap().0.to_owned();
    let (ok, _, e) = sh(&format!(
        "sudo sed -i 's/octo-relay:{v}/octo-relay:0.2.29/' ~{user}/octo-relay/docker-compose.yml"
    ));
    assert!(ok, "{e}");
    let (end, run) = s.run(json!({"kind": "relay_restart"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    let ran = "docker exec octo-relay octo-server --version";
    assert_eq!(sh(ran).1, "octo-server 0.2.29");
    assert_eq!(s.relay().await["update"], v);
    let (end, run) = s.run(json!({"kind": "relay_update"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert_eq!(sh(ran).1, format!("octo-server {v}"));
    assert_eq!(lets_in(7443).await, code);
    removed().await;
    gone();

    println!("[Step 4/5] a proxy in Docker reaches it by its name");
    let (ok, _, e) = sh(
        "docker network create e2e_net && docker run -d --name e2e-web --network e2e_net -p 443:443 nginx:alpine",
    );
    assert!(ok, "{e}");
    let r = s.relay().await;
    assert_eq!(
        (&r["proxy"], &r["https"]),
        (
            &json!({"name": "e2e-web", "network": "e2e_net"}),
            &json!(false)
        )
    );
    let (end, run) = s.run(relay_in(true)).await;
    assert_eq!(end["state"], "done", "{run:#}");
    let (_, answer, e) = sh("docker exec e2e-web wget -qO- http://octo-relay:7443/healthz");
    assert_eq!(answer, "ok", "{e}");
    removed().await;
    sh("docker rm -f e2e-web; docker network rm e2e_net");
    gone();

    println!("[Step 5/5] with HTTPS by Octo: Caddy answers for the domain");
    let mut a = relay_in(true);
    a["https"] = json!(true);
    let (end, run) = s.run(a).await;
    assert_eq!(end["state"], "done", "{run:#}");
    let r = s.relay().await;
    assert_eq!((&r["https"], &r["proxy"]), (&json!(true), &Value::Null));
    let to = "curl -s --retry 10 --retry-all-errors -o /dev/null -w '%{http_code} %{redirect_url}' -H 'Host: relay.example.com' http://127.0.0.1/";
    assert_eq!(sh(to).1, "308 https://relay.example.com/");
    removed().await;
    gone();
}

/// The same, and then the update does not start either: what it takes back is not the key.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_update_after_a_late_clean_up_keeps_the_key() {
    let s = site(None).await;
    s.with_docker("");
    let v = octo_server::version();
    assert_eq!(s.run(relay_in(true)).await.0["state"], "done");
    let key = std::fs::read_to_string(s.fake("docker/data/relay-secret")).unwrap();
    // What the clean-up leaves: the volume without the file.
    let pid = std::fs::read_to_string(s.fake("docker/pid")).unwrap();
    let _ = Command::new("kill").arg(pid.trim()).status();
    std::fs::remove_dir_all(s.home.join("octo-relay")).unwrap();
    std::fs::remove_file(s.fake("docker/tag")).unwrap();
    std::fs::write(s.fake("docker/bad-tag"), v).unwrap();
    let (end, run) = s.run(relay_in(true)).await;
    assert_eq!(end["state"], "failed", "{run:#}");
    assert_eq!(
        std::fs::read_to_string(s.fake("docker/data/relay-secret")).ok(),
        Some(key)
    );
}

/// The connection was lost while an update downloaded: the old relay runs, and is said to.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_that_was_cut_off_is_offered_again() {
    let s = site(None).await;
    s.with_docker("");
    let v = octo_server::version();
    assert_eq!(s.run(relay_in(true)).await.0["state"], "done");
    std::fs::write(s.fake("docker/tag"), "0.0.1\n").unwrap();
    let r = s.relay().await;
    assert_eq!(
        (&r["version"], &r["update"]),
        (&json!("0.0.1"), &json!(v)),
        "{r}"
    );
    let (end, run) = s.run(json!({"kind": "relay_update"})).await;
    assert_eq!(end["state"], "done", "{run:#}");
    assert_eq!(s.relay().await["version"], v);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_docker_does_not_take_back_is_not_said_to_be() {
    let s = site(None).await;
    s.with_docker("");
    let v = octo_server::version();
    std::fs::write(s.fake("docker/bad-tag"), v).unwrap();
    std::fs::write(s.fake("docker/stuck"), "").unwrap();
    let (end, run) = s.run(relay_in(true)).await;
    assert_eq!(
        (&end["state"], &end["undone"]),
        (&json!("failed"), &json!(false)),
        "{run:#}"
    );
    assert!(s.compose().exists(), "it can still be removed");
    std::fs::remove_file(s.fake("docker/stuck")).unwrap();
    assert_eq!(
        s.run(json!({"kind": "relay_remove"})).await.0["state"],
        "done"
    );
    s.no_relay();
}
