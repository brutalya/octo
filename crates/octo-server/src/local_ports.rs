//! `/api/windows/ports`: web ports of servers, opened on this device for its own tabs.
//!
//! Each open tab has a listener on 127.0.0.1 here, like `ssh -L`: what connects to it reaches the
//! port on the server, over SSH and, when another device connects to the server, through the tunnel
//! to that device. Other programs on this device can use the address while the tab is open; the
//! network cannot. Local only: member nodes never open listeners here.
use crate::node::{Node, NodeError};
use crate::ssh_api::{PortCheck, SshPorts};
use crate::{ApiError, ApiResult, MAX_JSON};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post};
use axum::{Json, Router};
use octo_core::CoreError;
use octo_ssh::{CheckResult, Secret};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, timeout};
use ts_rs::TS;

const MAX_OPEN: usize = 32;
/// Connections at a time over all ports: each through another device takes a tunnel stream.
const MAX_CONNECTIONS: usize = 128;
/// A port whose tab does not ask for it any more is closed after this.
const UNWANTED: Duration = Duration::from_secs(5 * 60);
/// How often the device that connects to the server is told that the port is in use.
const KEEP: Duration = Duration::from_secs(60);
const PROBE: Duration = Duration::from_secs(3);
const MAX_HEAD: usize = 32 * 1024;

struct Open {
    /// Its number here.
    local: u16,
    way: Way,
    host: String,
    port: u16,
    wanted: Arc<Mutex<Instant>>,
    task: AbortHandle,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The ports open on this device. Dropping it closes them all.
pub struct LocalPorts {
    open: Mutex<HashMap<String, Open>>,
    connections: Arc<Semaphore>,
}

impl Default for LocalPorts {
    fn default() -> Self {
        Self {
            open: Mutex::default(),
            connections: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        }
    }
}

impl LocalPorts {
    fn all(&self) -> MutexGuard<'_, HashMap<String, Open>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `http://127.0.0.1:<port>` is a page of an open port tab.
    pub fn is_open(&self, port: u16) -> bool {
        self.all().values().any(|o| o.local == port)
    }
}

/// How the server is reached: by this device, or by a member that connects to it.
#[derive(Clone)]
enum Way {
    Here(Arc<SshPorts>),
    Through(Weak<Node>, String),
}

impl Way {
    /// A call to the member's own API.
    async fn ask(&self, path: &str, body: serde_json::Value) -> Result<Response, NodeError> {
        let Way::Through(node, id) = self else {
            return Err(NodeError::Internal);
        };
        let node = node.upgrade().ok_or(NodeError::Unreachable)?;
        let req = Request::post("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .map_err(|_| NodeError::BadPath)?;
        Ok(node.forward(id, path, req).await?.into_response())
    }

    async fn check(&self, host: &str, port: u16, secret: Option<Secret>) -> ApiResult<PortCheck> {
        if let Way::Here(p) = self {
            return p.check(host, port, secret).await;
        }
        let body = json!({ "secret": secret.as_ref().map(Secret::expose) });
        let path = format!("ssh/hosts/{host}/ports/{port}");
        let r = self.ask(&path, body).await?;
        if !r.status().is_success() {
            return Err(ApiError::Passed(Box::new(r)));
        }
        let bytes = axum::body::to_bytes(r.into_body(), MAX_JSON).await;
        let answer = bytes.ok().and_then(|b| serde_json::from_slice(&b).ok());
        answer.ok_or(NodeError::Unreachable.into())
    }

    async fn keep(&self, host: &str, port: u16) {
        match self {
            Way::Here(p) => {
                p.keep(host);
            }
            Way::Through(..) => {
                let path = format!("ssh/hosts/{host}/ports/{port}/keep");
                let _ = self.ask(&path, json!({})).await;
            }
        }
    }

    /// Joins a connection made here to the port on the server.
    async fn join(&self, host: &str, port: u16, mut tcp: TcpStream) {
        let _ = tcp.set_nodelay(true);
        match self {
            Way::Here(p) => {
                if let Ok(Ok(mut s)) = p.dial(host, port, None).await {
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut s).await;
                }
            }
            Way::Through(node, id) => {
                let Some(node) = node.upgrade() else { return };
                let stream = node.dial_port(id, host, port).await;
                // The node must not be held by a connection that stays open.
                drop(node);
                if let Ok(s) = stream {
                    s.carry(tcp).await;
                }
            }
        }
    }
}

#[derive(Clone)]
struct Ctx {
    open: Arc<LocalPorts>,
    ssh: Arc<SshPorts>,
    node: Option<Arc<Node>>,
}

pub(crate) fn routes(open: Arc<LocalPorts>, ssh: Arc<SshPorts>, node: Option<Arc<Node>>) -> Router {
    Router::new()
        .route("/windows/ports", post(open_port))
        .route("/windows/ports/{id}", delete(close_port))
        .route("/windows/ports/{id}/check", post(check_port))
        .route("/windows/ports/{id}/keep", post(keep_port))
        .with_state(Ctx { open, ssh, node })
}

#[derive(Deserialize)]
struct OpenBody {
    /// The device that connects to the server; absent: this one.
    #[serde(default)]
    device_id: Option<String>,
    host_id: String,
    port: u16,
    /// The password or the key's passphrase, for this connection only.
    #[serde(default)]
    secret: Option<Secret>,
    /// The local port the tab had before: its page is still there.
    #[serde(default)]
    local: Option<u16>,
}

/// A port opened here, or why it was not.
#[derive(Serialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
enum PortOpen {
    Open {
        id: String,
        /// It answers on `http://127.0.0.1:<local>`.
        local: u16,
        /// False: the page forbids being shown inside another one.
        embeds: bool,
    },
    Refused,
    Forbidden,
    Failed {
        check: CheckResult,
    },
}

/// Listens on the server's own port number when it is free here, as pages and the browser's
/// storage go by it; else on any.
async fn listen(wanted: u16) -> std::io::Result<TcpListener> {
    let at = |p: u16| (Ipv4Addr::LOCALHOST, p);
    if wanted >= 1024 {
        // Windows lets two programs listen on one port: what answers there already is left alone.
        let taken = timeout(Duration::from_millis(300), TcpStream::connect(at(wanted))).await;
        if !matches!(taken, Ok(Ok(_)))
            && let Ok(l) = TcpListener::bind(at(wanted)).await
        {
            return Ok(l);
        }
    }
    TcpListener::bind(at(0)).await
}

async fn open_port(State(c): State<Ctx>, Json(b): Json<OpenBody>) -> ApiResult<Json<PortOpen>> {
    let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if b.port == 0 || !plain(&b.host_id) {
        return Err(CoreError::Invalid("no such port").into());
    }
    let way = match (b.device_id, &c.node) {
        (None, _) => Way::Here(c.ssh.clone()),
        (Some(id), Some(n)) if id == n.node_id().to_string() => Way::Here(c.ssh.clone()),
        (Some(id), Some(n)) => Way::Through(Arc::downgrade(n), id),
        (Some(_), None) => return Err(NodeError::UnknownNode.into()),
    };
    match way.check(&b.host_id, b.port, b.secret).await? {
        PortCheck::Ok => {}
        PortCheck::Refused => return Ok(Json(PortOpen::Refused)),
        PortCheck::Forbidden => return Ok(Json(PortOpen::Forbidden)),
        PortCheck::Failed { check } => return Ok(Json(PortOpen::Failed { check })),
    }
    let listener = listen(b.local.unwrap_or(b.port)).await;
    let listener = listener.map_err(CoreError::Io)?;
    let local = listener.local_addr().map_err(CoreError::Io)?.port();
    let id = format!("p{:032x}", rand::random::<u128>());
    let wanted = Arc::new(Mutex::new(Instant::now()));
    {
        let mut all = c.open.all();
        if all.len() >= MAX_OPEN {
            return Err(CoreError::Conflict("too many open ports").into());
        }
        let task = tokio::spawn(serve(
            listener,
            way.clone(),
            (b.host_id.clone(), b.port),
            wanted.clone(),
            c.open.connections.clone(),
            (Arc::downgrade(&c.open), id.clone()),
        ));
        let task = task.abort_handle();
        all.insert(
            id.clone(),
            Open {
                local,
                way,
                host: b.host_id,
                port: b.port,
                wanted,
                task,
            },
        );
    }
    // A caller that goes away now leaves it open until nobody asked for it in a while.
    let embeds = timeout(PROBE, embeds(local)).await.unwrap_or(true);
    Ok(Json(PortOpen::Open { id, local, embeds }))
}

/// Runs one open port until it is closed or its tab is gone.
async fn serve(
    listener: TcpListener,
    way: Way,
    (host, port): (String, u16),
    wanted: Arc<Mutex<Instant>>,
    connections: Arc<Semaphore>,
    (all, id): (Weak<LocalPorts>, String),
) {
    let host: Arc<str> = host.into();
    // Its connections end with it.
    let mut open = JoinSet::new();
    let mut tick = interval(KEEP);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            c = listener.accept() => {
                let Ok((tcp, _)) = c else {
                    // Out of file descriptors, say: no use in trying at once.
                    sleep(Duration::from_millis(100)).await;
                    continue;
                };
                // Over the limit it is closed.
                if let Ok(permit) = connections.clone().try_acquire_owned() {
                    let (way, host) = (way.clone(), host.clone());
                    open.spawn(async move {
                        let _permit = permit;
                        way.join(&host, port, tcp).await;
                    });
                }
            }
            _ = tick.tick() => {
                let since = wanted.lock().unwrap_or_else(|e| e.into_inner()).elapsed();
                if since >= UNWANTED {
                    break;
                }
                let (way, host) = (way.clone(), host.clone());
                open.spawn(async move { way.keep(&host, port).await });
            }
            Some(_) = open.join_next() => {}
        }
    }
    if let Some(a) = all.upgrade() {
        // Ends this task too; there is nothing left to do.
        a.all().remove(&id);
    }
}

async fn close_port(State(c): State<Ctx>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    match c.open.all().remove(&id) {
        Some(_) => Ok(StatusCode::NO_CONTENT),
        None => Err(CoreError::NotFound.into()),
    }
}

#[derive(Deserialize)]
struct CheckBody {
    #[serde(default)]
    secret: Option<Secret>,
}

/// Whether an open port still answers; signs in again when the connection was lost.
async fn check_port(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    Json(b): Json<CheckBody>,
) -> ApiResult<Json<PortCheck>> {
    let at = c.open.all().get(&id).map(|o| {
        *o.wanted.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        (o.way.clone(), o.host.clone(), o.port)
    });
    let (way, host, port) = at.ok_or(CoreError::NotFound)?;
    Ok(Json(way.check(&host, port, b.secret).await?))
}

/// The tab is still open. 404: the port was closed meanwhile.
async fn keep_port(State(c): State<Ctx>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    let all = c.open.all();
    let o = all.get(&id).ok_or(CoreError::NotFound)?;
    *o.wanted.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    Ok(StatusCode::NO_CONTENT)
}

/// Whether the page of a local port may be shown in a tab of Octo, by the headers it sends.
/// True when that cannot be told.
async fn embeds(local: u16) -> bool {
    let mut path = "/".to_string();
    for _ in 0..3 {
        let Some(head) = head_of(local, &path).await else {
            return true;
        };
        if !allows_frame(&head) {
            return false;
        }
        match redirect(&head) {
            Some(p) => path = p,
            None => break,
        }
    }
    true
}

/// The status line and headers of a page, in lines.
async fn head_of(local: u16, path: &str) -> Option<Vec<String>> {
    let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, local))
        .await
        .ok()?;
    let ask = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{local}\r\nAccept: text/html\r\nConnection: close\r\n\r\n"
    );
    s.write_all(ask.as_bytes()).await.ok()?;
    let mut buf = Vec::new();
    while buf.len() < MAX_HEAD {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let text = String::from_utf8_lossy(&buf[..end]).into_owned();
            return Some(text.split("\r\n").map(String::from).collect());
        }
        if s.read_buf(&mut buf).await.ok()? == 0 {
            return None;
        }
    }
    None
}

fn values<'a>(head: &'a [String], name: &'a str) -> impl Iterator<Item = &'a str> {
    head.iter().filter_map(move |l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// Octo's own page is on another port, so another origin: `self` does not mean it.
fn allows_frame(head: &[String]) -> bool {
    let mut listed = false;
    for policy in values(head, "content-security-policy").flat_map(|v| v.split([';', ','])) {
        let mut words = policy.split_ascii_whitespace();
        if !words
            .next()
            .is_some_and(|w| w.eq_ignore_ascii_case("frame-ancestors"))
        {
            continue;
        }
        listed = true;
        let any = ["*", "http:", "http://*:*", "http://127.0.0.1:*"];
        if !words.any(|w| any.contains(&w)) {
            return false;
        }
    }
    // Browsers leave the older header aside when there is a list.
    listed
        || !values(head, "x-frame-options").any(|v| {
            v.split(',').any(|x| {
                matches!(
                    x.trim().to_ascii_lowercase().as_str(),
                    "deny" | "sameorigin"
                )
            })
        })
}

/// Where a redirect within the page's own site goes.
fn redirect(head: &[String]) -> Option<String> {
    let status = head.first()?.split(' ').nth(1)?;
    let to = values(head, "location").next()?;
    let own =
        to.starts_with('/') && !to.starts_with("//") && to.bytes().all(|b| b.is_ascii_graphic());
    (status.starts_with('3') && own).then(|| to.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn pages_that_forbid_being_framed_are_told() {
        let ok = |l: &str| allows_frame(&head(&["HTTP/1.1 200 OK", l]));
        assert!(ok("Server: x"));
        assert!(!ok("X-Frame-Options: DENY"));
        assert!(!ok("x-frame-options: SameOrigin"));
        assert!(!ok(
            "Content-Security-Policy: default-src 'self'; frame-ancestors 'self'"
        ));
        assert!(!ok("content-security-policy: frame-ancestors 'none'"));
        assert!(ok("content-security-policy: frame-ancestors *"));
        assert!(ok("content-security-policy: default-src 'self'"));
        let both = [
            "200",
            "x-frame-options: deny",
            "content-security-policy: frame-ancestors *",
        ];
        assert!(allows_frame(&head(&both)));
    }

    #[test]
    fn only_redirects_within_the_site_are_followed() {
        let to = |s: &str, l: &str| {
            redirect(&head(&[
                &format!("HTTP/1.1 {s} X"),
                &format!("Location: {l}"),
            ]))
        };
        assert_eq!(
            to("302", "/login?next=%2F").as_deref(),
            Some("/login?next=%2F")
        );
        assert_eq!(to("200", "/login"), None);
        assert_eq!(to("302", "//example.com/"), None);
        assert_eq!(to("302", "https://example.com/"), None);
        assert_eq!(to("302", "/a b"), None);
    }
}
