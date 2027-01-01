mod bridge;
mod files_root_api;
pub mod local;
mod local_ports;
mod mcp;
pub mod node;
pub mod policy;
mod ssh_api;
mod ssh_node;
mod tunnel;
pub mod updates;
mod windows_api;

use axum::Json;
pub use axum::Router;
use axum::extract::multipart::MultipartError;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, Request, State};
use axum::handler::Handler;
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use node::{Node, NodeError};
use octo_core::actions::Tools;
use octo_core::apis::ApiInput;
use octo_core::files::{Files, FilesError};
use octo_core::providers::{Effort, ProviderKind};
use octo_core::settings::SettingsPatch;
use octo_core::storage::{Approval, AttachmentRef, Space};
use octo_core::{CoreError, Hub};
use serde::Deserialize;
use serde_json::json;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

pub use files_root_api::{NativeFolders, OpenFolder, OpenWith, PickFolder, ShowFile};
pub use local_ports::LocalPorts;

type Shared = Arc<Hub>;

/// The version of Octo this was built as: the one of the release, kept in `tauri.conf.json`.
pub fn version() -> &'static str {
    static VERSION: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let conf = include_str!("../../octo-desktop/tauri.conf.json");
        serde_json::from_str::<serde_json::Value>(conf)
            .ok()
            .and_then(|v| v["version"].as_str().map(str::to_owned))
            .unwrap_or_default()
    });
    &VERSION
}

/// Told to the handlers of a served app when it stops: a stream without an end of its own ends.
#[derive(Clone)]
pub(crate) struct Stopping(tokio::sync::watch::Receiver<bool>);

impl Stopping {
    pub(crate) async fn wait(mut self) {
        // An error: the server is gone.
        let _ = self.0.wait_for(|stop| *stop).await;
    }
}

/// Serves `app` on `listener` until `shutdown` resolves, then drains connections.
pub async fn serve(
    listener: tokio::net::TcpListener,
    app: Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let (stop, stopping) = tokio::sync::watch::channel(false);
    let app = app.layer(axum::Extension(Stopping(stopping)));
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown.await;
            stop.send_replace(true);
        })
        .await
}

/// Router for the separate relay listener: only `/relay` (WebSocket) and `/healthz`.
pub fn relay_app(relay: octo_net::relay::Relay) -> Router {
    octo_net::relay::router(relay).route("/healthz", get(|| async { "ok" }))
}

/// Refuses a non-loopback API address without a bearer token.
pub fn check_exposure(addr: std::net::SocketAddr, token: Option<&str>) -> Result<(), String> {
    if addr.ip().is_loopback() || token.is_some() {
        return Ok(());
    }
    Err(format!(
        "refusing to serve the API on non-loopback address {addr} without --token: \
         the API would be open to the network. Pass --token <secret> or bind to 127.0.0.1"
    ))
}

/// A usable bearer token: not empty or blank.
pub fn check_token(token: &str) -> Result<(), String> {
    if token.trim().is_empty() {
        return Err("the API token is empty; pass a non-empty --token or use --token-file".into());
    }
    Ok(())
}

/// Reads the API token from `path`, creating a random 0600 one when missing. Creation is atomic:
/// the token is written to a private temp file and linked into place, so a concurrent start
/// either sees the complete file or loses the race and reads the winner's.
pub fn load_or_create_token(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::Write;
    let read = |p: &std::path::Path| -> std::io::Result<Option<String>> {
        match std::fs::read_to_string(p) {
            Ok(s) => {
                let t = s.trim().to_string();
                check_token(&t).map_err(|_| std::io::Error::other("token file is empty"))?;
                Ok(Some(t))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    };
    if let Some(t) = read(path)? {
        return Ok(t);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut raw = [0u8; 48];
    rand::fill(&mut raw[..]);
    let token: String = raw
        .iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect();
    let mut tmp_name = path.as_os_str().to_owned();
    let mut salt = [0u8; 6];
    rand::fill(&mut salt[..]);
    let salt: String = salt.iter().map(|b| format!("{b:02x}")).collect();
    tmp_name.push(format!(".{salt}.tmp"));
    let tmp = std::path::PathBuf::from(tmp_name);
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(&tmp)?;
    f.write_all(token.as_bytes())?;
    f.sync_all()?;
    drop(f);
    let linked = octo_core::fsutil::place_new(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(token),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            read(path)?.ok_or_else(|| std::io::Error::other("token file vanished"))
        }
        Err(e) => Err(e),
    }
}

/// Minimal HTTP GET /healthz over plain TCP (no curl in the slim image).
pub fn healthcheck(addr: &str) -> std::io::Result<()> {
    use std::io::{Read, Write};
    use std::net::ToSocketAddrs;
    use std::time::Duration;
    let sa = addr
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::other("bad address"))?;
    let t = Duration::from_secs(3);
    let mut s = std::net::TcpStream::connect_timeout(&sa, t)?;
    s.set_read_timeout(Some(t))?;
    s.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut buf = String::new();
    s.read_to_string(&mut buf)?;
    if buf.starts_with("HTTP/1.1 200") {
        Ok(())
    } else {
        Err(std::io::Error::other("healthz: not 200"))
    }
}

enum ApiError {
    Core(CoreError),
    Upload(MultipartError),
    Node(NodeError),
    /// Another device's answer, passed on as it is.
    Passed(Box<Response>),
}

impl From<CoreError> for ApiError {
    fn from(e: CoreError) -> Self {
        Self::Core(e)
    }
}

impl From<MultipartError> for ApiError {
    fn from(e: MultipartError) -> Self {
        Self::Upload(e)
    }
}

impl From<NodeError> for ApiError {
    fn from(e: NodeError) -> Self {
        Self::Node(e)
    }
}

impl From<FilesError> for ApiError {
    fn from(e: FilesError) -> Self {
        Self::Core(e.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let err = match self {
            ApiError::Core(e) => e,
            ApiError::Upload(e) => {
                let body = Json(json!({"error": e.body_text()}));
                return (e.status(), body).into_response();
            }
            ApiError::Node(e) => return e.into_response(),
            ApiError::Passed(r) => return *r,
        };
        let space = match &err {
            CoreError::Files(f) => no_space(f),
            _ => None,
        };
        if let Some(r) = space {
            return r;
        }
        let status = match &err {
            CoreError::NotFound => StatusCode::NOT_FOUND,
            CoreError::Busy | CoreError::Conflict(_) => StatusCode::CONFLICT,
            CoreError::Invalid(_) => StatusCode::BAD_REQUEST,
            CoreError::UnsupportedMedia(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            CoreError::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            CoreError::Upstream(_) => StatusCode::BAD_GATEWAY,
            CoreError::Policy(_) => StatusCode::FORBIDDEN,
            CoreError::Settings(octo_core::settings::SettingsError::BadUrl)
            | CoreError::Settings(octo_core::settings::SettingsError::BadBudget)
            | CoreError::Settings(octo_core::settings::SettingsError::BadName)
            | CoreError::Settings(octo_core::settings::SettingsError::BadRelayUrl) => {
                StatusCode::BAD_REQUEST
            }
            CoreError::Files(e) => files_status(e),
            CoreError::FilesRoot(e) => files_root_api::status(e),
            CoreError::Settings(_)
            | CoreError::Storage(_)
            | CoreError::Internal(_)
            | CoreError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        // Server-side failures can carry SQL, paths or OS errors: log them, tell the client little.
        let msg = if status.is_server_error() && status != StatusCode::BAD_GATEWAY {
            eprintln!("octo: {status}: {err}");
            "internal error".to_string()
        } else {
            err.to_string()
        };
        (status, Json(json!({"error": msg}))).into_response()
    }
}

type ApiResult<T> = Result<T, ApiError>;

#[derive(Deserialize)]
struct NewThread {
    provider: ProviderKind,
    space: Space,
    #[serde(default)]
    approval: Approval,
    /// Which API, for the provider `api`.
    connection: Option<String>,
    model: Option<String>,
    cwd: Option<String>,
}

#[derive(Deserialize)]
struct PatchThread {
    approval: Option<Approval>,
    /// Present (also as `null`, the CLI's default) to change the model and its effort.
    #[serde(default, deserialize_with = "present")]
    model: Option<Option<String>>,
    effort: Option<Effort>,
    tools: Option<Tools>,
}

/// Tells a field sent as `null` from a missing one.
fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
struct NewMessage {
    content: String,
    #[serde(default)]
    attachments: Vec<AttachmentRef>,
}

#[derive(Deserialize)]
struct SessionsQuery {
    #[serde(default)]
    q: String,
}

#[derive(Deserialize)]
struct ImportBody {
    external_id: String,
}

#[derive(Deserialize)]
struct PathQuery {
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
struct RenameBody {
    new_path: String,
}

/// Largest buffered request body (JSON and the like). File uploads are streamed and have no
/// size limit besides the free disk space.
pub(crate) const MAX_JSON: usize = 16 * 1024 * 1024;

/// Everything that varies between the server binary, the desktop app and the tests.
#[derive(Default)]
pub struct AppConfig {
    /// Web UI to serve besides the API.
    pub web: Option<WebAssets>,
    /// When set, `/api/*` requires `Authorization: Bearer <token>`.
    pub token: Option<String>,
    /// Adds the node endpoints (`/api/nodes`, `/api/pairing/*`). Requests tunneled from member
    /// nodes are dispatched into the local API only (no token, no node/pairing endpoints, so
    /// they cannot hop further).
    pub node: Option<Arc<Node>>,
    /// Host name (no port) of the configured listen address, accepted in the `Host` header
    /// besides the loopback names when no token is set.
    pub allowed_host: Option<String>,
    /// The page may be shown in a port tab of Octo on another device, which reaches it on that
    /// device's loopback. Only with a token: without one, any page there could frame it.
    pub framed: bool,
    /// Native folder picker and file manager of the device (desktop app only).
    pub folders: NativeFolders,
    /// Web ports open for this device's tabs; the desktop app shows their pages.
    pub ports: Arc<LocalPorts>,
    /// Updates of this program, when it can look for them.
    pub updates: Option<Arc<updates::Updates>>,
}

/// The one router builder used by the binary, the desktop app and the tests.
pub fn app(hub: Shared, cfg: AppConfig) -> Router {
    let AppConfig {
        web,
        token,
        node,
        allowed_host,
        framed,
        folders,
        ports,
        updates,
    } = cfg;
    let framed = framed && token.is_some();
    let mcp = Router::new()
        .route("/mcp/{token}", post(mcp::handle))
        .with_state(hub.clone());
    let files_root = files_root_api::routes(hub.clone(), folders);
    let windows = windows_api::routes(hub.clone(), node.clone());
    // SSH hosts are used by this device and, through the tunnel, by callers allowed `RemoteShell`
    let ssh_ports = Arc::new(ssh_api::SshPorts::new(hub.data_dir()));
    let local_ports = local_ports::routes(ports, ssh_ports.clone(), node.clone());
    let (ssh, terminals) = ssh_api::routes(ssh_ports.clone());
    let (ssh_node, on_server) = node
        .clone()
        .map(|n| ssh_node::routes(hub.clone(), n, ssh_ports.clone()))
        .unzip();
    if let Some(u) = &updates {
        u.mind(terminals, move || on_server.as_ref().is_some_and(|f| f()));
    }
    let local = local_api(hub).merge(ssh);
    let api = match node {
        Some(n) => {
            // Weak<Node> avoids an Arc<Node> <-> Router cycle in Node::set_router so Node::drop still runs.
            let weak = Arc::downgrade(&n);
            let fetch = Router::new().route(
                "/files/{space}/fetch",
                post(
                    move |space: Path<Space>, body: Json<BringBody>| async move {
                        let n = weak.upgrade().ok_or(NodeError::Unreachable)?;
                        bring_here(State(n), space, body).await
                    },
                ),
            );
            n.set_ports(ssh_ports);
            n.set_router(Router::new().nest("/api", local.clone().merge(fetch)));
            local.merge(node_routes(n))
        }
        None => local,
    };
    // not in `local`: member nodes never reach these through the tunnel
    let api = api
        .merge(files_root)
        .merge(windows)
        .merge(local_ports)
        .merge(updates::routes(updates));
    let api = match ssh_node {
        Some(r) => api.merge(r),
        None => api,
    };
    // an unknown /api path is an API error, never the web UI
    let api = api.fallback(api_not_found);
    let guard_host = token.is_none();
    let api = match token {
        Some(t) => api.layer(middleware::from_fn_with_state(
            Arc::<str>::from(t),
            require_token,
        )),
        None => api,
    };
    // API answers carry Private data: the browser must not keep them (static assets may)
    let api = api.layer(middleware::map_response(no_store));
    // The MCP route authenticates by its per-run token, not by the bearer token; it is not
    // reachable through the tunnel (only `/api` is dispatched there).
    let router = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .merge(mcp)
        .nest("/api", api);
    let router = match web {
        Some(WebAssets::Dir(dir)) => router.fallback(get(serve_dir).with_state(Arc::new(dir))),
        Some(WebAssets::Embedded(lookup)) => router.fallback(get(move |uri: axum::http::Uri| {
            let lookup = lookup.clone();
            async move { serve_embedded(&lookup, uri.path()) }
        })),
        None => router,
    };
    let router = if framed {
        router.layer(middleware::map_response(allow_frame))
    } else {
        router
    };
    if guard_host {
        // Without a token the loopback listener is the only protection; a browser tricked into
        // resolving an attacker's name to 127.0.0.1 (DNS rebinding) must not get through.
        let allowed: Arc<[String]> = ["127.0.0.1", "localhost", "[::1]"]
            .into_iter()
            .map(String::from)
            .chain(allowed_host.map(|h| h.to_ascii_lowercase()))
            .collect();
        router.layer(middleware::from_fn(move |req: Request, next: Next| {
            let allowed = allowed.clone();
            async move {
                let host = req.headers().get(header::HOST);
                let refuse =
                    if host.is_some_and(|h| !h.to_str().is_ok_and(|h| host_allowed(h, &allowed))) {
                        "host not allowed"
                    } else if !req.method().is_safe() && from_another_page(req.headers()) {
                        "origin not allowed"
                    } else {
                        return next.run(req).await;
                    };
                (StatusCode::FORBIDDEN, Json(json!({"error": refuse}))).into_response()
            }
        }))
    } else {
        router
    }
}

async fn api_not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))).into_response()
}

async fn no_store(mut resp: Response) -> Response {
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    resp
}

/// True when a browser sends the request for a page that is not Octo's own. Every port of this
/// device is another page: a web port tab shows what a server sends.
fn from_another_page(headers: &header::HeaderMap) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        return site != "same-origin" && site != "none";
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return false;
    };
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    let origin = origin.to_str().ok().and_then(|o| o.split_once("://"));
    !matches!((origin, host), (Some((_, o)), Some(h)) if o.eq_ignore_ascii_case(h))
}

/// Host header value (optionally with port) against the allowed host names.
fn host_allowed(value: &str, allowed: &[String]) -> bool {
    let value = value.trim().to_ascii_lowercase();
    let host = if value.starts_with('[') {
        value.split_once(']').map(|(h, _)| format!("{h}]"))
    } else {
        Some(
            value
                .rsplit_once(':')
                .map_or(value.as_str(), |(h, _)| h)
                .to_string(),
        )
    };
    host.is_some_and(|h| allowed.contains(&h))
}

/// Where the web UI comes from.
#[derive(Clone)]
pub enum WebAssets {
    /// A built `web/dist` directory on disk.
    Dir(PathBuf),
    /// Assets embedded in the binary: path (no leading slash) to bytes and mime type.
    Embedded(EmbeddedLookup),
}

pub type EmbeddedLookup = Arc<dyn Fn(&str) -> Option<(Vec<u8>, String)> + Send + Sync>;

/// Headers for everything the web UI serves: no inline script, no foreign origins. Frames show
/// web ports, which open on this device's loopback address.
const WEB_CSP: &str = "default-src 'self'; connect-src 'self'; img-src 'self' data: blob:; \
style-src 'self' 'unsafe-inline'; object-src 'none'; frame-src http://127.0.0.1:* http://localhost:*; frame-ancestors 'none'";

/// [`WEB_CSP`] for a page that port tabs may show.
const FRAMED_CSP: &str = "default-src 'self'; connect-src 'self'; img-src 'self' data: blob:; \
style-src 'self' 'unsafe-inline'; object-src 'none'; frame-src http://127.0.0.1:* http://localhost:*; \
frame-ancestors http://127.0.0.1:* http://localhost:*";

fn web_headers(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static(WEB_CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    resp
}

async fn allow_frame(mut resp: Response) -> Response {
    if let Some(csp) = resp.headers_mut().get_mut(header::CONTENT_SECURITY_POLICY) {
        *csp = header::HeaderValue::from_static(FRAMED_CSP);
    }
    resp
}

/// The web UI built into this binary (feature `web-ui`: the headless release).
#[cfg(feature = "web-ui")]
pub fn built_in_web() -> Option<WebAssets> {
    static DIST: include_dir::Dir = include_dir::include_dir!("$CARGO_MANIFEST_DIR/../../web/dist");
    Some(WebAssets::Embedded(Arc::new(|path| {
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        DIST.get_file(path)
            .map(|f| (f.contents().to_vec(), mime.to_string()))
    })))
}

#[cfg(not(feature = "web-ui"))]
pub fn built_in_web() -> Option<WebAssets> {
    None
}

/// True if the last path segment has an extension (a file request, not a client route).
fn has_extension(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|s| s.contains('.'))
}

/// Exact asset; unknown path with an extension is 404, without one it is a client route and
/// gets `index.html` (SPA fallback).
fn serve_embedded(lookup: &EmbeddedLookup, path: &str) -> Response {
    let path = path.trim_start_matches('/');
    let found = if path.is_empty() { None } else { lookup(path) };
    let found = match found {
        Some(f) => Some(f),
        None if has_extension(path) => None,
        None => lookup("index.html"),
    };
    web_headers(match found {
        Some((bytes, mime)) => ([(header::CONTENT_TYPE, mime)], bytes).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    })
}

/// `web/dist` from disk with the same fallback rules as [`serve_embedded`].
async fn serve_dir(State(dir): State<Arc<PathBuf>>, req: Request) -> Response {
    let (method, uri) = (req.method().clone(), req.uri().clone());
    drop(req);
    let path = uri.path().to_string();
    let again = |uri: axum::http::Uri| {
        Request::builder()
            .method(method.clone())
            .uri(uri)
            .body(axum::body::Body::empty())
    };
    let Ok(first) = again(uri) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let resp = match ServeDir::new(&*dir).oneshot(first).await {
        Ok(r) => r.map(axum::body::Body::new),
        Err(never) => match never {},
    };
    if resp.status() != StatusCode::NOT_FOUND || has_extension(&path) {
        return web_headers(resp);
    }
    let Ok(index) = again(axum::http::Uri::from_static("/")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    web_headers(
        match ServeFile::new(dir.join("index.html")).oneshot(index).await {
            Ok(r) => r.map(axum::body::Body::new),
            Err(never) => match never {},
        },
    )
}

fn local_api(hub: Shared) -> Router {
    Router::new()
        .route("/providers", get(providers))
        .route("/threads", get(list_threads).post(create_thread))
        .route(
            "/threads/{id}",
            axum::routing::delete(delete_thread).patch(patch_thread),
        )
        .route(
            "/threads/{id}/messages",
            get(list_messages).post(send_message),
        )
        .route("/threads/{id}/cancel", post(cancel))
        .route("/threads/{id}/run", get(run_state))
        .route("/threads/{id}/context", get(context_breakdown))
        .route("/threads/{id}/calls", get(list_calls))
        .route("/threads/{id}/approvals", get(list_approvals))
        .route("/threads/{id}/approvals/{aid}", post(decide_approval))
        .route("/providers/{kind}/models", get(models))
        .route("/import/{kind}/sessions", get(import_sessions))
        .route("/import/{kind}", post(import_session))
        .route("/settings", get(get_settings).patch(patch_settings))
        .route("/settings/apis", post(save_api))
        .route("/settings/apis/check", post(check_api))
        .route("/settings/apis/{id}", axum::routing::delete(remove_api))
        // This device asking itself; through the tunnel the node answers for the member.
        .route(
            "/access",
            get(|| async {
                Json(octo_core::nodes::AccessView {
                    agents: true,
                    private_files: true,
                })
            }),
        )
        .route(
            "/files/{space}",
            get(list_files)
                // streamed: no limit besides the free disk space; JSON bodies keep theirs
                .post(upload_files.layer(DefaultBodyLimit::disable()))
                .patch(rename_file)
                .delete(delete_file),
        )
        .route("/files/{space}/content", get(file_content))
        .route("/files/{space}/free", get(free_space))
        .route("/files/{space}/dir", post(make_dir))
        .with_state(hub)
}

async fn list_approvals(
    State(hub): State<Shared>,
    Path(id): Path<String>,
) -> Json<Vec<octo_core::approvals::PendingApproval>> {
    Json(hub.pending_approvals(&id))
}

#[derive(Deserialize)]
struct Decision {
    allow: bool,
}

async fn decide_approval(
    State(hub): State<Shared>,
    Path((id, aid)): Path<(String, String)>,
    Json(d): Json<Decision>,
) -> ApiResult<StatusCode> {
    hub.resolve_approval(&id, &aid, d.allow)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn require_token(State(token): State<Arc<str>>, req: Request, next: Next) -> Response {
    let ok = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|given| ct_eq(given.as_bytes(), token.as_bytes()));
    if ok {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response()
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn providers(State(h): State<Shared>) -> impl IntoResponse {
    Json(h.providers().await)
}

async fn list_threads(State(h): State<Shared>) -> ApiResult<impl IntoResponse> {
    Ok(Json(h.list_threads()?))
}

async fn create_thread(
    State(h): State<Shared>,
    Json(b): Json<NewThread>,
) -> ApiResult<impl IntoResponse> {
    if let (ProviderKind::Api, Some(c)) = (b.provider, &b.connection) {
        let t = h.create_api_thread(b.space, b.approval, c, b.model.as_deref())?;
        return Ok(Json(t));
    }
    Ok(Json(h.create_thread_in(
        b.provider,
        b.space,
        b.approval,
        b.model.as_deref(),
        b.cwd.as_deref(),
    )?))
}

async fn patch_thread(
    State(h): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<PatchThread>,
) -> ApiResult<impl IntoResponse> {
    let mut thread = None;
    if let Some(m) = b.model {
        thread = Some(h.set_model(&id, m.as_deref(), b.effort)?);
    } else if b.effort.is_some() {
        return Err(CoreError::Invalid("effort needs a model").into());
    }
    if let Some(a) = b.approval {
        thread = Some(h.set_approval(&id, a)?);
    }
    if let Some(t) = &b.tools {
        thread = Some(h.set_tools(&id, t)?);
    }
    Ok(Json(thread.ok_or(CoreError::Invalid("nothing to change"))?))
}

async fn delete_thread(State(h): State<Shared>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    h.delete_thread(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_messages(
    State(h): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    // may re-read the CLI's session file
    Ok(Json(blocking(move || h.list_messages(&id)).await?))
}

async fn list_calls(
    State(h): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(blocking(move || h.calls(&id)).await?))
}

async fn import_sessions(
    State(h): State<Shared>,
    Path(kind): Path<ProviderKind>,
    Query(q): Query<SessionsQuery>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(blocking(move || h.import_sessions(kind, &q.q)).await?))
}

async fn import_session(
    State(h): State<Shared>,
    Path(kind): Path<ProviderKind>,
    Json(b): Json<ImportBody>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(
        blocking(move || h.import_session(kind, &b.external_id)).await?,
    ))
}

/// Runs blocking work (sync fs, SQLite, crypto) off the async runtime; a panicked or
/// cancelled task is a 500.
async fn blocking<T, E, F>(f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    E: Send + 'static,
    ApiError: From<E>,
    F: FnOnce() -> Result<T, E> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| {
            eprintln!("octo: blocking task failed: {e}");
            ApiError::Core(CoreError::Internal("task failed"))
        })?
        .map_err(ApiError::from)
}

/// Answers once the run is over: a client reads the thread next, partial reply included.
async fn cancel(State(h): State<Shared>, Path(id): Path<String>) -> StatusCode {
    h.stop(&id).await;
    StatusCode::NO_CONTENT
}

/// Whether a run is going on in the thread; it outlives the stream that started it, so a
/// client that lost that stream asks here until the run ends. `text`: its reply so far.
async fn run_state(
    State(h): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    if h.thread_meta(&id)?.is_none() {
        return Err(CoreError::NotFound.into());
    }
    let reply = h.reply_so_far(&id);
    let mut state = serde_json::json!({ "running": reply.is_some() });
    if let Some(text) = reply.filter(|t| !t.is_empty()) {
        state["text"] = text.into();
    }
    Ok(Json(state))
}

async fn context_breakdown(
    State(h): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<Json<octo_core::providers::claude::ContextBreakdown>> {
    Ok(Json(h.context_breakdown(&id).await?))
}

async fn send_message(
    State(h): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<NewMessage>,
) -> ApiResult<impl IntoResponse> {
    // in a task of its own: a client that goes away must not leave a half started run
    let start = async move { h.send_message(&id, &b.content, &b.attachments).await };
    let rx = tokio::spawn(start)
        .await
        .map_err(|_| CoreError::Internal("task failed"))??;
    let stream = ReceiverStream::new(rx).map(|ev| {
        let data = serde_json::to_string(&ev).unwrap_or_default();
        Ok::<_, Infallible>(Event::default().event(ev.name()).data(data))
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[derive(Deserialize)]
struct ModelsOf {
    /// Which API, for the provider `api`.
    connection: Option<String>,
}

async fn models(
    State(h): State<Shared>,
    Path(kind): Path<ProviderKind>,
    Query(q): Query<ModelsOf>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(match (kind, q.connection) {
        (ProviderKind::Api, Some(c)) => h.api_models(&c).await?,
        _ => h.models(kind).await?,
    }))
}

async fn save_api(
    State(h): State<Shared>,
    Json(b): Json<ApiInput>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(blocking(move || h.save_api(b)).await?))
}

async fn remove_api(
    State(h): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(blocking(move || h.remove_api(&id)).await?))
}

async fn check_api(
    State(h): State<Shared>,
    Json(b): Json<ApiInput>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(h.check_api(b).await?))
}

async fn get_settings(State(h): State<Shared>) -> impl IntoResponse {
    Json(h.settings())
}

async fn patch_settings(
    State(h): State<Shared>,
    Json(b): Json<SettingsPatch>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(blocking(move || h.update_settings(b)).await?))
}

/// Runs file I/O (sync fs + crypto) off the async runtime.
async fn files_blocking<T, F>(h: &Shared, f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&Files) -> Result<T, FilesError> + Send + 'static,
{
    let files = h.files().clone();
    blocking(move || f(&files)).await
}

async fn list_files(
    State(h): State<Shared>,
    Path(space): Path<Space>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(files_blocking(&h, move |f| f.list(space)).await?))
}

async fn upload_files(
    State(h): State<Shared>,
    Path(space): Path<Space>,
    Query(q): Query<PathQuery>,
    headers: axum::http::HeaderMap,
    mut mp: Multipart,
) -> ApiResult<impl IntoResponse> {
    // What the client announces; refused up front when it cannot fit.
    let announced = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    if let Some(len) = announced {
        files_blocking(&h, move |f| f.ensure_space(space, len)).await?;
    }
    let mut saved = vec![];
    while let Some(mut field) = mp.next_field().await? {
        let Some(name) = field.file_name().map(str::to_string) else {
            continue;
        };
        let target = if q.path.is_empty() {
            name
        } else {
            format!("{}/{name}", q.path)
        };
        let unannounced = announced.is_none();
        saved.push(store_field(&h, space, target, &mut field, unannounced).await?);
    }
    if saved.is_empty() {
        return Err(CoreError::Invalid("no file in request").into());
    }
    Ok(Json(saved))
}

/// Bytes an upload of unknown length may write between two free space checks.
const SPACE_STEP: u64 = 64 * 1024 * 1024;

/// Streams one multipart file to the store chunk by chunk: memory stays bounded whatever
/// the size; a cut upload leaves nothing behind. With `check_space` (the client did not say
/// how much it sends) the free space is checked before every `SPACE_STEP` bytes.
async fn store_field(
    h: &Shared,
    space: Space,
    target: String,
    field: &mut axum::extract::multipart::Field<'_>,
    check_space: bool,
) -> ApiResult<octo_core::files::FileEntry> {
    let (feed, mut reader) = bridge::channel();
    let files = h.files().clone();
    let writer = tokio::task::spawn_blocking(move || files.write_from(space, &target, &mut reader));
    let mut allowed = 0u64;
    loop {
        match field.chunk().await {
            Ok(Some(c)) => {
                let len = c.len() as u64;
                if check_space && len > allowed {
                    let step = SPACE_STEP.max(len);
                    if let Err(e) = files_blocking(h, move |f| f.ensure_space(space, step)).await {
                        feed.fail("insufficient space").await;
                        let _ = writer.await;
                        return Err(e);
                    }
                    allowed = step;
                }
                allowed -= len.min(allowed);
                if !feed.send(c).await {
                    break; // the writer failed: its error is the answer
                }
            }
            Ok(None) => break,
            Err(e) => {
                feed.fail("upload cut off").await;
                let _ = writer.await;
                return Err(e.into());
            }
        }
    }
    feed.finish().await;
    let entry = writer.await.map_err(|e| {
        eprintln!("octo: upload task failed: {e}");
        ApiError::Core(CoreError::Internal("task failed"))
    })??;
    Ok(entry)
}

async fn file_content(
    State(h): State<Shared>,
    Path(space): Path<Space>,
    Query(q): Query<PathQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let resume = resume_from(&headers);
    let file = files_blocking(&h, move |f| {
        f.open_from(space, &q.path, |size, version| match &resume {
            Some((from, tag)) if *tag == format!("\"{version}\"") && *from < size => *from,
            _ => 0,
        })
    })
    .await?;
    // Never rendered by the browser: user files share the app's origin.
    let mut resp = (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_LENGTH, (file.size - file.start).to_string()),
            (header::ETAG, format!("\"{}\"", file.version)),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            (header::CONTENT_SECURITY_POLICY, "sandbox".to_string()),
        ],
        bridge::reader_body(file.reader),
    )
        .into_response();
    if file.start > 0 {
        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
        let range = format!("bytes {}-{}/{}", file.start, file.size - 1, file.size);
        if let Ok(v) = range.parse() {
            resp.headers_mut().insert(header::CONTENT_RANGE, v);
        }
    }
    Ok(resp)
}

/// Where a cut transfer goes on and the version it needs (`Range: bytes=N-` with `If-Range`).
/// Any other range is ignored: the whole file is a valid answer to it.
fn resume_from(headers: &HeaderMap) -> Option<(u64, String)> {
    let text = |h| headers.get(h)?.to_str().ok();
    let from = text(header::RANGE)?
        .strip_prefix("bytes=")?
        .strip_suffix('-')?;
    Some((from.parse().ok()?, text(header::IF_RANGE)?.to_string()))
}

/// Bytes a new file may take in `space` (free disk space less the safety margin).
async fn free_space(
    State(h): State<Shared>,
    Path(space): Path<Space>,
) -> ApiResult<impl IntoResponse> {
    let free = files_blocking(&h, move |f| f.free_space(space)).await?;
    Ok(Json(json!({
        "free": free.saturating_sub(octo_core::files::SPACE_MARGIN)
    })))
}

async fn make_dir(
    State(h): State<Shared>,
    Path(space): Path<Space>,
    Query(q): Query<PathQuery>,
) -> ApiResult<StatusCode> {
    files_blocking(&h, move |f| f.mkdir(space, &q.path)).await?;
    Ok(StatusCode::CREATED)
}

async fn rename_file(
    State(h): State<Shared>,
    Path(space): Path<Space>,
    Query(q): Query<PathQuery>,
    Json(b): Json<RenameBody>,
) -> ApiResult<StatusCode> {
    files_blocking(&h, move |f| f.rename(space, &q.path, &b.new_path)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_file(
    State(h): State<Shared>,
    Path(space): Path<Space>,
    Query(q): Query<PathQuery>,
) -> ApiResult<StatusCode> {
    files_blocking(&h, move |f| f.delete(space, &q.path)).await?;
    Ok(StatusCode::NO_CONTENT)
}

impl IntoResponse for NodeError {
    fn into_response(self) -> Response {
        if let NodeError::Files(f) = &self
            && let Some(r) = no_space(f)
        {
            return r;
        }
        let (status, msg) = node_error_parts(&self);
        (status, Json(json!({"error": msg}))).into_response()
    }
}

/// HTTP status of a files error.
fn files_status(f: &FilesError) -> StatusCode {
    match f {
        FilesError::NotFound => StatusCode::NOT_FOUND,
        FilesError::Exists
        | FilesError::NotEmpty
        | FilesError::Moving
        | FilesError::Changed
        | FilesError::Busy
        | FilesError::KeepsAll
        | FilesError::NotHere
        | FilesError::Unavailable => StatusCode::CONFLICT,
        FilesError::Path(_)
        | FilesError::IsDir
        | FilesError::NotDir
        | FilesError::HashMismatch
        | FilesError::Invalid => StatusCode::BAD_REQUEST,
        FilesError::NoSpace { .. } => StatusCode::INSUFFICIENT_STORAGE,
        FilesError::Crypto(_) | FilesError::Corrupt | FilesError::Serialize | FilesError::Io(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

/// 507 `{error, code: "insufficient_space", needed, free}` when `f` is a lack of disk space.
fn no_space(f: &FilesError) -> Option<Response> {
    let FilesError::NoSpace { needed, free } = f else {
        return None;
    };
    let body = json!({
        "error": f.to_string(),
        "code": "insufficient_space",
        "needed": needed,
        "free": free,
    });
    Some((StatusCode::INSUFFICIENT_STORAGE, Json(body)).into_response())
}

/// The status and message an error is answered with (the body of a 507 lacks its sizes).
pub(crate) fn node_error_parts(e: &NodeError) -> (StatusCode, String) {
    let status = match e {
        NodeError::NoRelay
        | NodeError::BadCode
        | NodeError::BadPath
        | NodeError::BadRelay
        | NodeError::BadPhrase => StatusCode::BAD_REQUEST,
        NodeError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        NodeError::Busy
        | NodeError::RecoveryBusy
        | NodeError::InNetwork
        | NodeError::HasPhrase
        | NodeError::NoPhrase
        | NodeError::NotDrafted
        | NodeError::StorageOn
        | NodeError::OlderOcto(_) => StatusCode::CONFLICT,
        NodeError::NoPending
        | NodeError::UnknownNode
        | NodeError::UnknownTransfer
        | NodeError::NoAnswer => StatusCode::NOT_FOUND,
        NodeError::Guest
        | NodeError::GuestDecides
        | NodeError::NotInPrivate
        | NodeError::NotMine
        | NodeError::Refused => StatusCode::FORBIDDEN,
        NodeError::Unreachable | NodeError::NobodyOn | NodeError::Net(_) => StatusCode::BAD_GATEWAY,
        NodeError::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        NodeError::Files(e) => files_status(e),
    };
    let msg = match e {
        NodeError::Net(e) => {
            eprintln!("octo: node error: {e}");
            "network error".to_string()
        }
        NodeError::Files(
            e @ (FilesError::Moving
            | FilesError::Unavailable
            | FilesError::Changed
            | FilesError::Busy
            | FilesError::KeepsAll
            | FilesError::NotHere),
        ) => e.to_string(),
        // 502: the text says which device or file could not be reached
        _ if status == StatusCode::BAD_GATEWAY => e.to_string(),
        _ if status.is_server_error() => {
            eprintln!("octo: {status}: {e}");
            "internal error".to_string()
        }
        _ => e.to_string(),
    };
    (status, msg)
}

fn node_routes(node: Arc<Node>) -> Router {
    Router::new()
        .route("/files/{space}/fetch", post(bring_here))
        .route("/files/fetch", post(fetch_file))
        .route("/transfers", get(list_transfers))
        .route("/transfers/{id}", axum::routing::delete(cancel_transfer))
        .route("/nodes", get(list_nodes))
        .route("/nodes/{id}", axum::routing::delete(remove_node))
        .route("/nodes/{id}/trust", axum::routing::patch(set_node_trust))
        .route(
            "/nodes/{id}/private",
            axum::routing::patch(set_node_private),
        )
        .route(
            "/nodes/{id}/storage",
            axum::routing::patch(set_node_storage),
        )
        .merge(space_routes())
        .route("/nodes/{id}/agents", axum::routing::patch(set_node_agents))
        .route(
            "/nodes/{id}/connect-over",
            axum::routing::patch(set_connect_over),
        )
        .route("/nodes/{id}/{*rest}", any(forward_to_node))
        .route("/lan", get(lan_view))
        .route("/relay", get(relay_status))
        .route("/relay/check", post(relay_check))
        .route("/pairing/invite", post(pairing_invite))
        .route("/pairing/join", post(pairing_join))
        .route("/pairing/pending", get(pairing_pending))
        .route("/pairing/confirm", post(pairing_confirm))
        .route("/pairing/reject", post(pairing_reject))
        .route("/pairing/cancel", post(pairing_cancel))
        .route("/pairing", get(pairing_state))
        .route("/network", get(network_view))
        .route("/network/create", post(network_create))
        .route("/network/leave", post(network_leave))
        .route("/network/wake", post(network_wake))
        .route("/network/dismiss", post(network_dismiss))
        .route("/recovery", get(recovery_view))
        .route("/recovery/phrase/draft", post(draft_phrase))
        .route("/recovery/phrase", post(recovery_phrase))
        .route("/recovery/phrase/replace", post(replace_phrase))
        .route("/recovery/join", post(recovery_join))
        .route("/storage/{id}", get(private_storage).delete(delete_stored))
        .route("/storage/{id}/only", get(stored_only))
        .with_state(node)
}

/// Public and Private with versions, for this device's own UI only: members use the routes of
/// `/files`.
fn space_routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/spaces/{space}", get(files_list).delete(files_delete))
        .route("/spaces/{space}/rename", post(files_rename))
        .route("/spaces/{space}/remove", post(files_remove))
        .route("/spaces/{space}/deleted", get(files_deleted))
        .route("/spaces/{space}/versions", get(files_versions))
        .route("/spaces/{space}/restore", post(files_restore))
        .route("/public/period", get(public_period).put(set_public_period))
        .route("/public/period/loses", get(public_period_loses))
        .route("/public/storage/{id}", get(public_storage))
}

#[derive(Deserialize)]
struct SpaceFile {
    path: String,
    /// The version the user saw (none for a folder): another one now is refused.
    #[serde(default)]
    version: Option<String>,
}

#[derive(Deserialize)]
struct SpaceRename {
    #[serde(flatten)]
    file: SpaceFile,
    to: String,
}

#[derive(Deserialize)]
struct SpaceRestore {
    versions: Vec<String>,
    /// The file that gets the earlier version, as shown; none for deleted files.
    #[serde(default)]
    onto: Option<Onto>,
}

#[derive(Deserialize)]
struct Onto {
    path: String,
    version: String,
}

#[derive(serde::Serialize, Deserialize)]
struct Period {
    days: u32,
}

async fn files_list(
    State(n): State<Arc<Node>>,
    Path(space): Path<Space>,
) -> Result<impl IntoResponse, NodeError> {
    Ok(Json(n.files_list(space).await?))
}

async fn files_rename(
    State(n): State<Arc<Node>>,
    Path(space): Path<Space>,
    Json(b): Json<SpaceRename>,
) -> Result<StatusCode, NodeError> {
    n.files_rename(space, &b.file.path, b.file.version.as_deref(), &b.to)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn files_delete(
    State(n): State<Arc<Node>>,
    Path(space): Path<Space>,
    Query(q): Query<SpaceFile>,
) -> Result<StatusCode, NodeError> {
    n.files_delete(space, &q.path, q.version.as_deref()).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn files_remove(
    State(n): State<Arc<Node>>,
    Path(space): Path<Space>,
    Json(b): Json<SpaceFile>,
) -> Result<impl IntoResponse, NodeError> {
    Ok(Json(
        n.files_remove(space, &b.path, b.version.as_deref()).await?,
    ))
}

async fn files_deleted(
    State(n): State<Arc<Node>>,
    Path(space): Path<Space>,
) -> Result<impl IntoResponse, NodeError> {
    Ok(Json(n.files_deleted(space).await?))
}

async fn files_versions(
    State(n): State<Arc<Node>>,
    Path(space): Path<Space>,
    Query(q): Query<SpaceFile>,
) -> Result<impl IntoResponse, NodeError> {
    Ok(Json(n.files_versions(space, &q.path).await?))
}

async fn files_restore(
    State(n): State<Arc<Node>>,
    Path(space): Path<Space>,
    Json(b): Json<SpaceRestore>,
) -> Result<StatusCode, NodeError> {
    let onto = b
        .onto
        .as_ref()
        .map(|o| (o.path.as_str(), o.version.as_str()));
    n.files_restore(space, &b.versions, onto).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn public_period(State(n): State<Arc<Node>>) -> impl IntoResponse {
    Json(Period {
        days: n.public_period(),
    })
}

async fn set_public_period(
    State(n): State<Arc<Node>>,
    Json(b): Json<Period>,
) -> Result<StatusCode, NodeError> {
    n.set_public_period(b.days).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// How many deleted files and old versions a shorter period takes at once.
async fn public_period_loses(
    State(n): State<Arc<Node>>,
    Query(q): Query<Period>,
) -> Result<impl IntoResponse, NodeError> {
    Ok(Json(
        json!({ "files": n.public_period_loses(q.days).await? }),
    ))
}

async fn public_storage(
    State(n): State<Arc<Node>>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, NodeError> {
    Ok(Json(n.public_storage(&id).await?))
}

/// The master key this device holds (its public id only), or `null`, the network's public
/// recovery key (hex), or `null`, and whether this device answers for the phrase.
async fn recovery_view(State(n): State<Arc<Node>>) -> Result<Json<serde_json::Value>, NodeError> {
    Ok(Json(
        json!({ "key": n.master()?, "made": n.phrase_made(), "recovery": n.recovery_key(), "listens": n.listens() }),
    ))
}

#[derive(Deserialize)]
struct RecoverBody {
    relay_url: String,
    words: String,
    #[serde(default)]
    name: String,
}

/// Gets this device, in no network, back into the network of the recovery phrase through a
/// member answering on the relay.
async fn recovery_join(
    State(n): State<Arc<Node>>,
    Json(b): Json<RecoverBody>,
) -> Result<Json<serde_json::Value>, NodeError> {
    let via = n.recover(&b.relay_url, &b.words, &b.name).await?;
    Ok(Json(json!({ "via": via.to_string() })))
}

/// New words for the recovery phrase, to write down; nothing is saved until they come back.
async fn draft_phrase(State(n): State<Arc<Node>>) -> Result<Json<serde_json::Value>, NodeError> {
    Ok(Json(json!({ "words": n.draft_phrase()? })))
}

#[derive(Deserialize)]
struct WordsBody {
    words: String,
}

/// Makes the network's recovery phrase and master key from the words shown last.
async fn recovery_phrase(
    State(n): State<Arc<Node>>,
    Json(b): Json<WordsBody>,
) -> Result<Json<serde_json::Value>, NodeError> {
    Ok(Json(json!({ "id": n.save_phrase(&b.words, false).await? })))
}

/// Replaces the recovery phrase with the words shown last: a new master key.
async fn replace_phrase(
    State(n): State<Arc<Node>>,
    Json(b): Json<WordsBody>,
) -> Result<Json<serde_json::Value>, NodeError> {
    Ok(Json(json!({ "id": n.save_phrase(&b.words, true).await? })))
}

/// The Private storage of a device.
async fn private_storage(
    State(n): State<Arc<Node>>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, NodeError> {
    Ok(Json(n.private_storage(&id).await?))
}

/// What no other device has of the files a device keeps sealed.
async fn stored_only(
    State(n): State<Arc<Node>>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, NodeError> {
    Ok(Json(n.stored_only(&id).await?))
}

/// Deletes everything a device keeps sealed for the others; only while its storage is off.
async fn delete_stored(
    State(n): State<Arc<Node>>,
    Path(id): Path<String>,
) -> Result<StatusCode, NodeError> {
    n.delete_stored(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct BringBody {
    path: String,
    #[serde(default)]
    from: Vec<String>,
}

async fn bring_here(
    State(n): State<Arc<Node>>,
    Path(space): Path<Space>,
    Json(b): Json<BringBody>,
) -> Result<StatusCode, NodeError> {
    n.bring_here(space, &b.path, &b.from).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn fetch_file(
    State(n): State<Arc<Node>>,
    Json(b): Json<node::FetchRequest>,
) -> Result<impl IntoResponse, NodeError> {
    let id = n.fetch(b).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "id": id }))))
}

async fn list_transfers(State(n): State<Arc<Node>>) -> impl IntoResponse {
    Json(n.transfers())
}

async fn cancel_transfer(
    State(n): State<Arc<Node>>,
    Path(id): Path<String>,
) -> Result<StatusCode, NodeError> {
    n.cancel_transfer(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_nodes(State(n): State<Arc<Node>>) -> impl IntoResponse {
    Json(n.list().await)
}

async fn forward_to_node(
    State(n): State<Arc<Node>>,
    Path((id, rest)): Path<(String, String)>,
    req: Request,
) -> Result<Response, NodeError> {
    Ok(n.forward(&id, &rest, req).await?.into_response())
}

async fn relay_status(State(n): State<Arc<Node>>) -> impl IntoResponse {
    Json(n.relay_status())
}

#[derive(Deserialize, Default)]
struct RelayCheckBody {
    relay_url: Option<String>,
}

async fn relay_check(State(n): State<Arc<Node>>, body: axum::body::Bytes) -> Response {
    let b: RelayCheckBody = if body.is_empty() {
        RelayCheckBody::default()
    } else if let Ok(b) = serde_json::from_slice(&body) {
        b
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid request body"})),
        )
            .into_response();
    };
    let url = b.relay_url.map(|u| u.trim().to_string());
    if url
        .as_deref()
        .is_some_and(|u| !(u.starts_with("ws://") || u.starts_with("wss://")))
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "relay_url must start with ws:// or wss://"})),
        )
            .into_response();
    }
    match n.relay_check(url).await {
        Ok(c) => Json(c).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn pairing_invite(State(n): State<Arc<Node>>) -> Result<impl IntoResponse, NodeError> {
    Ok(Json(n.invite().await?))
}

#[derive(Deserialize)]
struct JoinBody {
    code: String,
    #[serde(default)]
    name: String,
}

async fn pairing_join(
    State(n): State<Arc<Node>>,
    Json(b): Json<JoinBody>,
) -> Result<StatusCode, NodeError> {
    n.join(&b.code, &b.name)?;
    Ok(StatusCode::ACCEPTED)
}

async fn pairing_pending(State(n): State<Arc<Node>>) -> Result<impl IntoResponse, NodeError> {
    n.pending().map(Json).ok_or(NodeError::NoPending)
}

#[derive(Deserialize, Default)]
struct ConfirmBody {
    #[serde(default)]
    trust_private: bool,
    #[serde(default)]
    allow_agents: bool,
}

async fn pairing_confirm(State(n): State<Arc<Node>>, body: axum::body::Bytes) -> Response {
    let b: ConfirmBody = if body.is_empty() {
        ConfirmBody::default()
    } else if let Ok(b) = serde_json::from_slice(&body) {
        b
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid request body"})),
        )
            .into_response();
    };
    match n.decide(true, b.trust_private, b.allow_agents) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
struct TrustBody {
    trust: octo_net::membership::Trust,
}

async fn set_node_trust(
    State(n): State<Arc<Node>>,
    Path(id): Path<String>,
    Json(b): Json<TrustBody>,
) -> Result<StatusCode, NodeError> {
    n.set_trust(&id, b.trust).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct PrivateBody {
    private: octo_core::nodes::PrivateLevel,
}

async fn set_node_private(
    State(n): State<Arc<Node>>,
    Path(id): Path<String>,
    Json(b): Json<PrivateBody>,
) -> Result<StatusCode, NodeError> {
    n.set_private(&id, b.private).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct StorageBody {
    #[serde(default)]
    private: Option<bool>,
    #[serde(default)]
    public: Option<bool>,
}

/// Turns the storage of a space on a device on or off; nothing stored is deleted.
async fn set_node_storage(
    State(n): State<Arc<Node>>,
    Path(id): Path<String>,
    Json(b): Json<StorageBody>,
) -> Result<StatusCode, NodeError> {
    if let Some(on) = b.public {
        n.set_public_storage(&id, on).await?;
    }
    if let Some(on) = b.private {
        n.set_storage(&id, on).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct AgentsBody {
    agents: bool,
}

async fn set_node_agents(
    State(n): State<Arc<Node>>,
    Path(id): Path<String>,
    Json(b): Json<AgentsBody>,
) -> Result<StatusCode, NodeError> {
    n.set_agents(&id, b.agents)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ConnectOverBody {
    over: octo_core::nodes::ConnectOver,
}

async fn set_connect_over(
    State(n): State<Arc<Node>>,
    Path(id): Path<String>,
    Json(b): Json<ConnectOverBody>,
) -> Result<StatusCode, NodeError> {
    n.connect_over(&id, b.over).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn lan_view(State(n): State<Arc<Node>>) -> impl IntoResponse {
    Json(n.lan())
}

async fn remove_node(
    State(n): State<Arc<Node>>,
    Path(id): Path<String>,
) -> Result<StatusCode, NodeError> {
    n.remove(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn pairing_state(State(n): State<Arc<Node>>) -> impl IntoResponse {
    Json(n.pairing_state())
}

async fn network_view(State(n): State<Arc<Node>>) -> impl IntoResponse {
    Json(n.network())
}

#[derive(Deserialize)]
struct CreateNetworkBody {
    relay_url: String,
    #[serde(default)]
    name: String,
}

async fn network_create(
    State(n): State<Arc<Node>>,
    Json(b): Json<CreateNetworkBody>,
) -> Result<impl IntoResponse, NodeError> {
    Ok(Json(n.create_network(&b.relay_url, &b.name).await?))
}

async fn network_leave(State(n): State<Arc<Node>>) -> Result<StatusCode, NodeError> {
    n.leave().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn network_wake(State(n): State<Arc<Node>>) -> StatusCode {
    n.wake().await;
    StatusCode::NO_CONTENT
}

async fn network_dismiss(State(n): State<Arc<Node>>) -> Result<StatusCode, NodeError> {
    n.dismiss_removed()?;
    Ok(StatusCode::NO_CONTENT)
}

async fn pairing_cancel(State(n): State<Arc<Node>>) -> StatusCode {
    n.cancel_pairing();
    StatusCode::NO_CONTENT
}

async fn pairing_reject(State(n): State<Arc<Node>>) -> Result<StatusCode, NodeError> {
    n.decide(false, false, false)?;
    Ok(StatusCode::NO_CONTENT)
}
