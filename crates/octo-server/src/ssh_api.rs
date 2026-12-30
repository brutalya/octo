//! `/api/ssh/*`: the SSH hosts of this device. Members reach these routes through the tunnel
//! only with `Action::RemoteShell` (see `policy`).

use crate::{ApiError, ApiResult, Stopping, blocking};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{self, KeepAlive, Sse};
use axum::routing::{get, patch, post};
use axum::{Extension, Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use octo_core::CoreError;
use octo_ssh::keys::KeyFile;
use octo_ssh::ports::{Host, ListeningPort, PortError, PortStream, Ports};
use octo_ssh::store::{self, HostStore, StoreError};
use octo_ssh::terminal::{Event, Info, OpenError, Size, Terminals};
use octo_ssh::{CheckResult, HostPatch, HostView, NewHost, Secret, Suggestion, Target, client};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::Semaphore;
use ts_rs::TS;

/// Most connection checks at a time.
const MAX_CHECKS: usize = 8;

#[derive(Clone)]
struct Ctx {
    store: Arc<HostStore>,
    checks: Arc<Semaphore>,
    terminals: Arc<Terminals>,
    ports: Arc<SshPorts>,
}

/// The web ports of this device's SSH hosts; used by the routes here, by this device's own
/// port tabs and by those of members (`Action::RemoteShell`).
pub(crate) struct SshPorts {
    store: Arc<HostStore>,
    ports: Ports,
}

/// Whether a port answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum PortCheck {
    Ok,
    /// Nothing listens there.
    Refused,
    /// The server's SSH setup allows no forwarding.
    Forbidden,
    /// The sign-in did not work out.
    Failed {
        check: CheckResult,
    },
}

impl SshPorts {
    pub(crate) fn new(data_dir: &std::path::Path) -> Self {
        Self {
            store: Arc::new(HostStore::new(data_dir)),
            ports: Ports::default(),
        }
    }

    pub(crate) fn store(&self) -> Arc<HostStore> {
        self.store.clone()
    }

    /// The host, signed in. A page that needs many streams at once waits for one sign-in.
    async fn host(
        &self,
        id: &str,
        secret: Option<Secret>,
    ) -> ApiResult<Result<Arc<Host>, PortError>> {
        // Asked for before its data is read: a change after this point is noticed.
        let host = self.ports.host(id);
        if host.connected() {
            return Ok(Ok(host));
        }
        let (store, name) = (self.store.clone(), id.to_owned());
        let target = match blocking(move || store.target(&name)).await {
            Ok(t) => t,
            Err(e) => {
                self.ports.close_host(id);
                return Err(e);
            }
        };
        let done = host.connect(target, secret, client::Timeouts::default());
        Ok(done.await.map(|()| host))
    }

    /// A stream to `port` of the server itself; signs in (again) when that takes no question.
    pub(crate) async fn dial(
        &self,
        id: &str,
        port: u16,
        secret: Option<Secret>,
    ) -> ApiResult<Result<PortStream, PortError>> {
        for last in [false, true] {
            let host = match self.host(id, secret.clone()).await? {
                Ok(h) => h,
                Err(e) => return Ok(Err(e)),
            };
            match host.dial(port).await {
                // The connection broke since it was used last.
                Err(PortError::Lost) if !last => {}
                r => return Ok(r),
            }
        }
        Ok(Err(PortError::Lost))
    }

    async fn listening(
        &self,
        id: &str,
        secret: Option<Secret>,
    ) -> ApiResult<Result<Vec<ListeningPort>, PortError>> {
        for last in [false, true] {
            let host = match self.host(id, secret.clone()).await? {
                Ok(h) => h,
                Err(e) => return Ok(Err(e)),
            };
            match host.listening().await {
                Err(PortError::Lost) if !last => {}
                r => return Ok(r),
            }
        }
        Ok(Err(PortError::Lost))
    }

    pub(crate) async fn check(
        &self,
        id: &str,
        port: u16,
        secret: Option<Secret>,
    ) -> ApiResult<PortCheck> {
        Ok(match self.dial(id, port, secret).await? {
            Ok(_) => PortCheck::Ok,
            Err(PortError::Refused) => PortCheck::Refused,
            Err(PortError::Forbidden) => PortCheck::Forbidden,
            Err(e) => PortCheck::Failed { check: outcome(e)? },
        })
    }

    /// The connection is still wanted. False when there is none.
    pub(crate) fn keep(&self, id: &str) -> bool {
        self.ports.host(id).keep()
    }
}

/// What the user is told about a connection that did not come about.
fn outcome(e: PortError) -> ApiResult<CheckResult> {
    match e {
        PortError::Check(c) => Ok(c),
        PortError::Changed => Err(CoreError::Conflict("the server was changed or removed").into()),
        _ => Ok(CheckResult::Unreachable {
            error: "the connection was lost".into(),
        }),
    }
}

/// The routes, and how many terminals are open.
pub(crate) fn routes(ports: Arc<SshPorts>) -> (Router, impl Fn() -> usize + Send + Sync + 'static) {
    let terminals = Arc::<Terminals>::default();
    let open = terminals.clone();
    let routes = Router::new()
        .route("/ssh/hosts", get(list).post(add))
        .route("/ssh/hosts/{id}", patch(change).delete(remove))
        .route("/ssh/hosts/{id}/check", post(check))
        .route("/ssh/hosts/{id}/trust-key", post(trust_key))
        .route("/ssh/hosts/{id}/terminals", post(open_terminal))
        .route("/ssh/hosts/{id}/ports", post(list_ports))
        .route("/ssh/hosts/{id}/ports/{port}", post(check_port))
        .route("/ssh/hosts/{id}/ports/{port}/keep", post(keep_port))
        .route("/ssh/terminals", get(list_terminals))
        .route(
            "/ssh/terminals/{id}",
            patch(rename_terminal).delete(close_terminal),
        )
        .route("/ssh/terminals/{id}/output", get(terminal_output))
        .route("/ssh/terminals/{id}/input", post(terminal_input))
        .route("/ssh/terminals/{id}/size", post(terminal_size))
        .route("/ssh/terminals/{id}/keep", post(keep_terminal))
        .route("/ssh/check", post(check_draft))
        .route("/ssh/suggestions", get(suggestions))
        .route("/ssh/keys", get(keys))
        .with_state(Ctx {
            store: ports.store.clone(),
            checks: Arc::new(Semaphore::new(MAX_CHECKS)),
            terminals,
            ports,
        });
    let count = move || open.list().iter().filter(|t| t.ended.is_none()).count();
    (routes, count)
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        ApiError::Core(match e {
            StoreError::NotFound => CoreError::NotFound,
            StoreError::Invalid(m) => CoreError::Invalid(m),
            StoreError::KeyHeld => CoreError::Conflict("another host key is trusted"),
            StoreError::Io(e) => CoreError::Io(e),
            StoreError::Damaged => {
                CoreError::Conflict("the SSH host list (ssh.json) is damaged; repair or delete it")
            }
            StoreError::Crypto(_) => CoreError::Internal("cannot seal or open an SSH password"),
        })
    }
}

async fn list(State(c): State<Ctx>) -> ApiResult<Json<Vec<HostView>>> {
    Ok(Json(blocking(move || c.store.list()).await?))
}

async fn add(
    State(c): State<Ctx>,
    Json(new): Json<NewHost>,
) -> ApiResult<(StatusCode, Json<HostView>)> {
    let host = blocking(move || c.store.add(new)).await?;
    Ok((StatusCode::CREATED, Json(host)))
}

async fn change(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    Json(p): Json<HostPatch>,
) -> ApiResult<Json<HostView>> {
    // All in one step that a caller going away does not cut in two.
    let view = blocking(move || {
        let of = |h: &HostView| (h.user.clone(), h.host.clone(), h.port);
        let before = c.store.list()?.iter().find(|h| h.id == id).map(of);
        let view = c.store.patch(&id, p)?;
        // Another server or user: a terminal opened before is not on it.
        if before != Some(of(&view)) {
            c.terminals.close_host(&id);
            c.ports.ports.close_host(&id);
        }
        c.ports.ports.try_again(&id);
        Ok::<_, StoreError>(view)
    })
    .await?;
    Ok(Json(view))
}

async fn remove(State(c): State<Ctx>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    blocking(move || {
        c.store.remove(&id)?;
        c.terminals.close_host(&id);
        c.ports.ports.close_host(&id);
        Ok::<_, StoreError>(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
struct CheckBody {
    /// The password or the key's passphrase, for this attempt only.
    #[serde(default)]
    secret: Option<Secret>,
}

/// Connects once and says how it went; the connection is closed before the answer. A caller
/// here that goes away ends it at once; one on another device leaves it to its time limit.
async fn check(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    body: Option<Json<CheckBody>>,
) -> ApiResult<Json<CheckResult>> {
    let store = c.store.clone();
    let target = blocking(move || store.target(&id)).await?;
    connect(&c, target, body.and_then(|Json(b)| b.secret)).await
}

#[derive(Deserialize)]
struct DraftBody {
    #[serde(flatten)]
    host: NewHost,
    /// The key's passphrase (or the password), for this attempt only.
    #[serde(default)]
    secret: Option<Secret>,
}

/// The same for a server that is not added yet; nothing is kept.
async fn check_draft(
    State(c): State<Ctx>,
    Json(b): Json<DraftBody>,
) -> ApiResult<Json<CheckResult>> {
    connect(&c, store::draft(b.host)?, b.secret).await
}

async fn connect(c: &Ctx, target: Target, secret: Option<Secret>) -> ApiResult<Json<CheckResult>> {
    let _permit = c
        .checks
        .try_acquire()
        .map_err(|_| CoreError::Conflict("too many SSH checks at once"))?;
    Ok(Json(
        client::check(target, secret, client::Timeouts::default()).await,
    ))
}

#[derive(Deserialize)]
struct TrustBody {
    fingerprint: String,
    /// The trusted fingerprint this one replaces, when the server's key has changed.
    #[serde(default)]
    replaces: Option<String>,
}

async fn trust_key(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    Json(b): Json<TrustBody>,
) -> ApiResult<Json<HostView>> {
    Ok(Json(
        blocking(move || {
            let view = c
                .store
                .trust_key(&id, &b.fingerprint, b.replaces.as_deref())?;
            c.ports.ports.try_again(&id);
            Ok::<_, StoreError>(view)
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct NewTerminal {
    cols: u32,
    rows: u32,
    #[serde(default)]
    name: String,
    /// As for a check.
    #[serde(default)]
    secret: Option<Secret>,
}

/// The new terminal, or why the connection did not get there.
#[derive(Serialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
enum TerminalOpen {
    Open(Info),
    Failed { check: CheckResult },
}

async fn open_terminal(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    Json(b): Json<NewTerminal>,
) -> ApiResult<Json<TerminalOpen>> {
    let (store, host) = (c.store.clone(), id.clone());
    // Before the server is read: a change after this point ends what is opened on the old one.
    let place = c.terminals.place(&id)?;
    let target = blocking(move || store.target(&host)).await?;
    let size = Size {
        cols: b.cols,
        rows: b.rows,
    };
    let times = client::Timeouts::default();
    match place.open(&b.name, target, b.secret, size, times).await {
        Ok(info) => Ok(Json(TerminalOpen::Open(info))),
        Err(OpenError::Check(check)) => Ok(Json(TerminalOpen::Failed { check })),
        Err(e) => Err(e.into()),
    }
}

impl From<OpenError> for ApiError {
    fn from(e: OpenError) -> Self {
        ApiError::Core(match e {
            OpenError::TooMany => CoreError::Conflict("too many open terminals"),
            OpenError::Changed => CoreError::Conflict("the server was changed or removed"),
            // Told in the answer.
            OpenError::Check(_) => CoreError::Internal("no terminal"),
        })
    }
}

async fn list_terminals(State(c): State<Ctx>) -> Json<Vec<Info>> {
    Json(c.terminals.list())
}

/// 204, or 404 when the terminal is not there (any more).
fn done(found: bool) -> ApiResult<StatusCode> {
    if !found {
        return Err(CoreError::NotFound.into());
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Rename {
    name: String,
}

async fn rename_terminal(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    Json(b): Json<Rename>,
) -> ApiResult<StatusCode> {
    done(c.terminals.rename(&id, &b.name))
}

async fn close_terminal(State(c): State<Ctx>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    done(c.terminals.close(&id))
}

#[derive(Deserialize)]
struct Since {
    #[serde(default)]
    from: u64,
    /// The window that reads, by a name of its own choice.
    #[serde(default)]
    reader: String,
    /// Goes on after a lost link, unless another window took over meanwhile.
    #[serde(default)]
    resume: bool,
}

/// Events `start` (`{seen}`: bytes some reader got before), `output` (`{at, data}`, `data` in base64),
/// then `ended` (why) or `taken` (another reader took over). The terminal stays open when the reader goes away.
async fn terminal_output(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    Query(q): Query<Since>,
    stopping: Option<Extension<Stopping>>,
) -> ApiResult<impl IntoResponse> {
    let reader = c.terminals.read(&id, q.from, &q.reader, q.resume);
    let reader = reader.ok_or(CoreError::NotFound)?;
    let start = reader.seen().map(|seen| {
        sse::Event::default()
            .event("start")
            .json_data(serde_json::json!({ "seen": seen }))
    });
    let events = futures_util::stream::unfold(reader, |mut r| async move {
        let e = match r.next().await? {
            Event::Output { at, data } => sse::Event::default()
                .event("output")
                .json_data(serde_json::json!({ "at": at, "data": STANDARD.encode(data) })),
            Event::Ended(end) => sse::Event::default().event("ended").json_data(end),
            Event::Taken => Ok(sse::Event::default().event("taken").data("{}")),
        };
        Some((e, r))
    });
    let events = futures_util::stream::iter(start).chain(events);
    // Without this the open stream would hold the node when it stops.
    let events = events.take_until(async move {
        match stopping {
            Some(Extension(s)) => s.wait().await,
            None => std::future::pending().await,
        }
    });
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

#[derive(Deserialize)]
struct TypedInput {
    data: String,
}

async fn terminal_input(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    Json(b): Json<TypedInput>,
) -> ApiResult<StatusCode> {
    done(c.terminals.write(&id, b.data.into_bytes()).await)
}

async fn terminal_size(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    Json(size): Json<Size>,
) -> ApiResult<StatusCode> {
    done(c.terminals.resize(&id, size).await)
}

/// A window has it in a hidden tab: it is still wanted.
async fn keep_terminal(State(c): State<Ctx>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    done(c.terminals.keep(&id))
}

/// The ports a server listens on, or why the connection did not get there.
#[derive(Serialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
enum PortList {
    Ok { ports: Vec<ListeningPort> },
    Failed { check: CheckResult },
}

/// Looks on the server; nothing is opened. The connection stays for a while for what follows.
async fn list_ports(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    body: Option<Json<CheckBody>>,
) -> ApiResult<Json<PortList>> {
    let secret = body.and_then(|Json(b)| b.secret);
    Ok(Json(match c.ports.listening(&id, secret).await? {
        Ok(ports) => PortList::Ok { ports },
        Err(e) => PortList::Failed { check: outcome(e)? },
    }))
}

/// Whether the port can be opened; it also signs in with what the user typed.
async fn check_port(
    State(c): State<Ctx>,
    Path((id, port)): Path<(String, u16)>,
    body: Option<Json<CheckBody>>,
) -> ApiResult<Json<PortCheck>> {
    let secret = body.and_then(|Json(b)| b.secret);
    Ok(Json(c.ports.check(&id, port, secret).await?))
}

/// A tab with the port is open: the connection is still wanted.
async fn keep_port(
    State(c): State<Ctx>,
    Path((id, _)): Path<(String, u16)>,
) -> ApiResult<StatusCode> {
    done(c.ports.keep(&id))
}

async fn keys() -> ApiResult<Json<Vec<KeyFile>>> {
    Ok(Json(
        blocking(|| Ok::<_, StoreError>(octo_ssh::keys::list())).await?,
    ))
}

async fn suggestions() -> ApiResult<Json<Vec<Suggestion>>> {
    Ok(Json(
        blocking(|| Ok::<_, StoreError>(octo_ssh::config_file::suggestions())).await?,
    ))
}
