//! `/api/ssh/hosts/{id}/node*`: the Octo node on a server of this device: what is there, and
//! installing, updating, adding to the network and removing it over SSH. `relay*`: the same for
//! a relay.
//!
//! Local only: another device could otherwise bring a server of its own into this network and
//! give it Private access.
use crate::node::Node;
use crate::ssh_api::SshPorts;
use crate::{ApiResult, blocking};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use octo_core::nodes::{PairingStage, PrivateLevel};
use octo_core::{CoreError, Hub};
use octo_ssh::install::{self, InstallError, Look, Program, Server, Talk};
use octo_ssh::relay::{self, Found, Front, RelayLook, Way};
use octo_ssh::{CheckResult, Secret};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tokio::time::{sleep, timeout};
use ts_rs::TS;

/// Most lines of output kept of a run.
const MAX_LOG: usize = 2000;
/// For each step of the pairing before the number is agreed to.
const PAIR: Duration = Duration::from_secs(60);
/// Longer than `octo-server join` waits for the end of a pairing.
const SETTLE: Duration = Duration::from_secs(420);

/// Whether the node on a server is in a network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
enum NodeNetwork {
    None,
    /// In this device's network.
    Here {
        device_id: String,
    },
    Other {
        relay_host: Option<String>,
    },
}

/// The Octo node on a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
enum ServerNode {
    /// Not installed, and what installing it does there that depends on the server.
    None {
        version: String,
        /// The user's services must be allowed to run without a session, so after a reboot.
        linger: bool,
    },
    /// Not installed, and why it cannot be.
    Impossible { why: String },
    Stopped {
        version: Option<String>,
        /// The release it can be updated to.
        update: Option<String>,
    },
    Running {
        version: Option<String>,
        update: Option<String>,
        network: NodeNetwork,
    },
}

#[derive(Serialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
enum ServerLook {
    Ok {
        /// `Ubuntu 24.04.1 LTS, x86_64`
        system: String,
        node: ServerNode,
    },
    Failed {
        check: CheckResult,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Action {
    Install {
        name: String,
        private: PrivateLevel,
        /// The user agreed to services that run without a session.
        #[serde(default)]
        linger: bool,
    },
    Update,
    /// Also starts a stopped one.
    Restart,
    Add {
        name: String,
        private: PrivateLevel,
    },
    /// Out of the network it is in, into this one.
    Move {
        name: String,
        private: PrivateLevel,
    },
    /// Out of the network and off the server; its data stays there.
    Uninstall,
    RelayInstall {
        /// Where devices reach it, over HTTPS.
        domain: String,
        /// In Docker, not as a service.
        docker: bool,
        /// Octo sets up HTTPS too.
        #[serde(default)]
        https: bool,
        #[serde(default)]
        linger: bool,
    },
    RelayUpdate,
    /// Also starts a stopped one.
    RelayRestart,
    /// With its key.
    RelayRemove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
enum NodeStep {
    Check,
    Download,
    Service,
    Network,
}

impl Action {
    fn steps(&self) -> &'static [NodeStep] {
        use NodeStep::*;
        match self {
            Action::Install { .. } => &[Check, Download, Service, Network],
            Action::Update => &[Check, Download, Service],
            Action::Restart => &[Service],
            Action::Add { .. } | Action::Move { .. } => &[Network],
            Action::Uninstall => &[Service, Network],
            Action::RelayInstall { .. } | Action::RelayUpdate => &[Check, Download, Service],
            Action::RelayRestart | Action::RelayRemove => &[Service],
        }
    }

    fn relay(&self) -> Option<RelayRun> {
        match self {
            Action::RelayInstall { .. } => Some(RelayRun::Install),
            Action::RelayUpdate => Some(RelayRun::Update),
            Action::RelayRestart => Some(RelayRun::Restart),
            Action::RelayRemove => Some(RelayRun::Remove),
            _ => None,
        }
    }

    fn joins(&self) -> Option<(&str, PrivateLevel)> {
        match self {
            Action::Install { name, private, .. }
            | Action::Add { name, private }
            | Action::Move { name, private } => Some((name, *private)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
enum RunEnd {
    Done,
    /// `undone`: what the run had changed was taken back.
    Cancelled {
        undone: bool,
    },
    Failed {
        why: String,
        undone: bool,
    },
}

/// What a run does with the relay there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
enum RelayRun {
    Install,
    Update,
    Restart,
    Remove,
}

/// A run on a server, as far as it is.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
struct NodeRun {
    /// None: it is about the node.
    relay: Option<RelayRun>,
    steps: Vec<NodeStep>,
    /// The step it is at, or ended at.
    at: usize,
    /// Output from line `from` on; the next one is asked for from `next`.
    log: Vec<String>,
    next: usize,
    /// It can still be cancelled.
    cancellable: bool,
    /// None: it goes on.
    end: Option<RunEnd>,
}

struct Progress {
    steps: Vec<NodeStep>,
    at: usize,
    log: Vec<String>,
    dropped: usize,
    /// Something may have been changed on the server.
    begun: bool,
    /// The node is out of the network it was in, which cannot be taken back.
    left: bool,
    /// Past the point where it can be taken back.
    committed: bool,
    end: Option<RunEnd>,
}

struct Run {
    relay: Option<RelayRun>,
    /// Its name on the server, `device:program:number`.
    by: String,
    progress: Mutex<Progress>,
    cancel: watch::Sender<bool>,
}

impl Run {
    fn new(action: &Action, by: String) -> Self {
        Self {
            relay: action.relay(),
            by,
            progress: Mutex::new(Progress {
                steps: action.steps().to_vec(),
                at: 0,
                log: Vec::new(),
                dropped: 0,
                begun: false,
                left: false,
                committed: false,
                end: None,
            }),
            cancel: watch::Sender::new(false),
        }
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn step(&self, s: NodeStep) {
        let mut p = self.progress();
        p.at = p.steps.iter().position(|x| *x == s).unwrap_or(p.at);
    }

    fn say(&self, line: impl Into<String>) {
        let mut p = self.progress();
        if p.log.len() >= MAX_LOG {
            p.log.drain(..MAX_LOG / 2);
            p.dropped += MAX_LOG / 2;
        }
        p.log.push(line.into());
    }

    /// From here on it is finished rather than cancelled.
    fn commit(&self) -> Result<(), Stop> {
        let mut p = self.progress();
        if *self.cancel.borrow() {
            return Err(Stop::Cancelled);
        }
        p.committed = true;
        Ok(())
    }

    fn cancel(&self) -> bool {
        let p = self.progress();
        if p.committed || p.end.is_some() {
            return false;
        }
        self.cancel.send_replace(true);
        true
    }

    fn view(&self, from: usize) -> NodeRun {
        let p = self.progress();
        let skip = from.saturating_sub(p.dropped).min(p.log.len());
        NodeRun {
            relay: self.relay,
            steps: p.steps.clone(),
            at: p.at,
            log: p.log[skip..].to_vec(),
            next: p.dropped + p.log.len(),
            cancellable: !p.committed && p.end.is_none() && !*self.cancel.borrow(),
            end: p.end.clone(),
        }
    }
}

/// Why a run did not get to its end.
enum Stop {
    Cancelled,
    Failed(String),
}

impl From<InstallError> for Stop {
    fn from(e: InstallError) -> Self {
        Stop::Failed(e.to_string())
    }
}

fn failed(why: impl std::fmt::Display) -> Stop {
    Stop::Failed(why.to_string())
}

/// The last run on a server that may have changed something there, for its node and its relay.
type Begun = Arc<Mutex<HashMap<(String, bool), String>>>;

struct Runs {
    /// Of this start of the program.
    instance: String,
    begun: Begun,
    all: Mutex<HashMap<String, (Arc<Run>, AbortHandle)>>,
}

impl Default for Runs {
    fn default() -> Self {
        Self {
            instance: format!("{:016x}", rand::random::<u64>()),
            begun: Arc::default(),
            all: Mutex::default(),
        }
    }
}

impl Runs {
    /// Something is being done on a server right now.
    fn at_work(&self) -> bool {
        let all = self.all.lock().unwrap_or_else(|e| e.into_inner());
        all.values().any(|(run, _)| run.progress().end.is_none())
    }
}

impl Drop for Runs {
    fn drop(&mut self) {
        for (_, task) in self.all.lock().unwrap_or_else(|e| e.into_inner()).values() {
            task.abort();
        }
    }
}

#[derive(Clone)]
struct Ctx {
    hub: Arc<Hub>,
    node: Arc<Node>,
    ssh: Arc<SshPorts>,
    runs: Arc<Runs>,
    /// One run at a time adds its device.
    pairing: Arc<tokio::sync::Mutex<()>>,
}

/// The routes, and whether something is being done on a server right now.
pub(crate) fn routes(
    hub: Arc<Hub>,
    node: Arc<Node>,
    ssh: Arc<SshPorts>,
) -> (Router, impl Fn() -> bool + Send + Sync + 'static) {
    let runs = Arc::<Runs>::default();
    let at_work = runs.clone();
    let routes = Router::new()
        .route("/ssh/hosts/{id}/node", post(look))
        .route("/ssh/hosts/{id}/node/run", post(start).get(progress))
        .route("/ssh/hosts/{id}/node/run/cancel", post(cancel))
        .route("/ssh/hosts/{id}/node/log", post(log))
        .route("/ssh/hosts/{id}/node/page", post(page))
        .route("/ssh/hosts/{id}/relay", post(look_relay))
        .route("/ssh/hosts/{id}/relay/log", post(relay_log))
        .route("/ssh/hosts/{id}/relay/code", post(relay_code))
        .route("/ssh/hosts/{id}/relay/check", post(relay_check))
        .with_state(Ctx {
            hub,
            node,
            ssh,
            runs,
            pairing: Arc::default(),
        });
    (routes, move || at_work.at_work())
}

#[derive(Deserialize, Default)]
struct Body {
    /// The password or the key's passphrase, for this connection only.
    #[serde(default)]
    secret: Option<Secret>,
}

impl Ctx {
    async fn connect(
        &self,
        id: &str,
        secret: Option<Secret>,
    ) -> ApiResult<Result<Server, CheckResult>> {
        let (store, id) = (self.ssh.store(), id.to_owned());
        let target = blocking(move || store.target(&id)).await?;
        Ok(Server::connect(target, secret).await)
    }

    /// The release a node of this version can be updated to: the one of this device.
    fn update(&self, has: Option<&str>) -> Option<String> {
        let own = crate::version();
        has.is_none_or(|h| install::newer(own, h))
            .then(|| own.to_owned())
    }

    async fn member(&self, id: &str) -> bool {
        let all = self.node.list().await;
        all.iter().any(|n| !n.is_self && n.node_id == id)
    }

    async fn describe(&self, f: &Look) -> ServerNode {
        if !f.unit {
            return match install::plan(f) {
                Ok(p) => ServerNode::None {
                    version: crate::version().into(),
                    linger: p.linger,
                },
                Err(why) => ServerNode::Impossible { why: why.into() },
            };
        }
        let version = f.version.clone();
        let update = self.update(version.as_deref());
        if !f.running {
            return ServerNode::Stopped { version, update };
        }
        let network = match &f.status {
            Some(s) if self.member(&s.id).await => NodeNetwork::Here {
                device_id: s.id.clone(),
            },
            Some(s) if s.network.devices > 1 => NodeNetwork::Other {
                relay_host: s.network.relay_host.clone(),
            },
            _ => NodeNetwork::None,
        };
        ServerNode::Running {
            version,
            update,
            network,
        }
    }

    async fn link(&self, host: &str, device: Option<String>) -> ApiResult<()> {
        let (store, host) = (self.ssh.store(), host.to_owned());
        blocking(move || store.link(&host, device.as_deref())).await?;
        Ok(())
    }

    /// The device this server is known as.
    async fn linked(&self, host: &str) -> ApiResult<Option<String>> {
        let store = self.ssh.store();
        let all = blocking(move || store.list()).await?;
        Ok(all
            .into_iter()
            .find(|h| h.id == host)
            .and_then(|h| h.device_id))
    }
}

async fn look(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    body: Option<Json<Body>>,
) -> ApiResult<Json<ServerLook>> {
    let server = match c.connect(&id, body.and_then(|Json(b)| b.secret)).await? {
        Ok(s) => s,
        Err(check) => return Ok(Json(ServerLook::Failed { check })),
    };
    let found = match server.look(c.hub.config().install_port).await {
        Ok(f) => f,
        Err(InstallError::Failed(why)) => {
            let node = ServerNode::Impossible { why };
            let system = String::new();
            return Ok(Json(ServerLook::Ok { system, node }));
        }
        Err(e) => {
            let error = e.to_string();
            let check = CheckResult::Unreachable { error };
            return Ok(Json(ServerLook::Failed { check }));
        }
    };
    let node = c.describe(&found).await;
    Ok(Json(ServerLook::Ok {
        system: system(&found),
        node,
    }))
}

fn system(f: &Look) -> String {
    let name = if f.system.is_empty() {
        &f.os
    } else {
        &f.system
    };
    format!("{name}, {}", f.arch)
}

#[derive(Deserialize)]
struct StartBody {
    action: Action,
    #[serde(default)]
    secret: Option<Secret>,
}

/// The run, or why the connection did not get there.
#[derive(Serialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
enum NodeRunStart {
    Started { run: NodeRun },
    Failed { check: CheckResult },
}

async fn start(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    Json(b): Json<StartBody>,
) -> ApiResult<Json<NodeRunStart>> {
    let mut action = b.action;
    if let Action::RelayInstall { domain, .. } = &action
        && relay::address(domain).is_none()
    {
        return Err(CoreError::Invalid(BAD_DOMAIN).into());
    }
    if let Action::Install { name, .. } | Action::Add { name, .. } | Action::Move { name, .. } =
        &mut action
    {
        *name = name.trim().to_owned();
        if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            return Err(CoreError::Invalid("the device needs a name of at most 64 letters").into());
        }
        let n = c.node.network();
        if !n.joined {
            return Err(CoreError::Conflict("Create a network on this device first").into());
        }
        if n.guest {
            return Err(crate::NodeError::Guest.into());
        }
    }
    // Refused at the end, it would leave a device in the network that is gone from its server.
    if matches!(action, Action::Uninstall)
        && c.node.network().guest
        && let Some(d) = c.linked(&id).await?
        && c.member(&d).await
    {
        return Err(crate::NodeError::Guest.into());
    }
    let server = match c.connect(&id, b.secret.clone()).await? {
        Ok(s) => s,
        Err(check) => return Ok(Json(NodeRunStart::Failed { check })),
    };
    let mut all = c.runs.all.lock().unwrap_or_else(|e| e.into_inner());
    if all
        .get(&id)
        .is_some_and(|(r, _)| r.progress().end.is_none())
    {
        return Err(CoreError::Conflict("Octo is already at work on this server").into());
    }
    let by = format!(
        "{}:{}:{:08x}",
        c.node.node_id(),
        c.runs.instance,
        rand::random::<u32>()
    );
    let run = Arc::new(Run::new(&action, by));
    // `runs` is not held by its own task: it would never be dropped.
    let work = Work {
        c: Ctx {
            runs: Arc::default(),
            ..c.clone()
        },
        run: run.clone(),
        host: id.clone(),
        secret: b.secret,
        relay: action.relay().is_some(),
        begun: c.runs.begun.clone(),
    };
    let server = if work.relay {
        server.of_relay()
    } else {
        server
    };
    let task = tokio::spawn(work.go(server, action)).abort_handle();
    let view = run.view(0);
    all.insert(id, (run, task));
    Ok(Json(NodeRunStart::Started { run: view }))
}

impl Ctx {
    fn run(&self, id: &str) -> ApiResult<Arc<Run>> {
        let all = self.runs.all.lock().unwrap_or_else(|e| e.into_inner());
        let run = all.get(id).map(|(r, _)| r.clone());
        Ok(run.ok_or(CoreError::NotFound)?)
    }
}

#[derive(Deserialize)]
struct Since {
    #[serde(default)]
    from: usize,
}

async fn progress(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    Query(q): Query<Since>,
) -> ApiResult<Json<NodeRun>> {
    Ok(Json(c.run(&id)?.view(q.from)))
}

async fn cancel(State(c): State<Ctx>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    if !c.run(&id)?.cancel() {
        return Err(CoreError::Conflict("too late to cancel").into());
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The answer to a question about an installed node.
#[derive(Serialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
enum NodeAnswer {
    Log {
        lines: Vec<String>,
    },
    /// Its own page: port of the server, and the token to open it with.
    Page {
        port: u16,
        token: String,
    },
    /// The server said no.
    Refused {
        why: String,
    },
    Failed {
        check: CheckResult,
    },
}

fn refused(e: InstallError) -> Json<NodeAnswer> {
    let why = e.to_string();
    Json(NodeAnswer::Refused { why })
}

async fn log(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    body: Option<Json<Body>>,
) -> ApiResult<Json<NodeAnswer>> {
    let server = match c.connect(&id, body.and_then(|Json(b)| b.secret)).await? {
        Ok(s) => s,
        Err(check) => return Ok(Json(NodeAnswer::Failed { check })),
    };
    Ok(match server.log().await {
        Ok(lines) => Json(NodeAnswer::Log { lines }),
        Err(e) => refused(e),
    })
}

async fn page(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    body: Option<Json<Body>>,
) -> ApiResult<Json<NodeAnswer>> {
    let server = match c.connect(&id, body.and_then(|Json(b)| b.secret)).await? {
        Ok(s) => s,
        Err(check) => return Ok(Json(NodeAnswer::Failed { check })),
    };
    Ok(match server.page().await {
        Ok((port, token)) => Json(NodeAnswer::Page {
            port,
            token: token.expose().to_owned(),
        }),
        Err(e) => refused(e),
    })
}

const BAD_DOMAIN: &str = "the address must be a domain, like relay.example.com";

/// The relay on a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
enum ServerRelay {
    /// Not installed, and the ways it can be.
    None {
        version: String,
        docker: bool,
        /// Octo can set up HTTPS too: nothing holds its ports.
        https: bool,
        /// A proxy in Docker that is there already.
        proxy: Option<RelayProxy>,
        /// As a service; true: the user's services must be allowed to run without a session.
        service: Option<bool>,
    },
    Impossible {
        why: String,
    },
    Ours {
        version: Option<String>,
        update: Option<String>,
        domain: String,
        running: bool,
        /// This device's network uses it.
        used: bool,
        /// A proxy in Docker that is there now.
        proxy: Option<RelayProxy>,
        /// The Docker network the relay is in, where it is `octo-relay`; none: it listens on
        /// the server's loopback, or Octo set up HTTPS.
        network: Option<String>,
        docker: bool,
        /// Octo set up HTTPS too.
        https: bool,
    },
    /// Set up by hand: Octo does not change it.
    ByHand {
        version: Option<String>,
        update: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
struct RelayProxy {
    name: String,
    /// The Docker network it is in, with names; a relay installed now joins it.
    network: Option<String>,
}

#[derive(Serialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
enum ServerRelayLook {
    Ok { relay: ServerRelay },
    Failed { check: CheckResult },
}

impl Ctx {
    fn describe_relay(&self, f: &RelayLook) -> ServerRelay {
        let proxy = f.proxy.as_ref().map(|p| RelayProxy {
            name: p.name.clone(),
            network: p.network.clone(),
        });
        match &f.found {
            Found::None => match relay::ways(f) {
                Ok(w) => ServerRelay::None {
                    version: crate::version().into(),
                    docker: w.docker,
                    https: w.https,
                    proxy,
                    service: w.service,
                },
                Err(why) => ServerRelay::Impossible { why: why.into() },
            },
            Found::Ours {
                way,
                version,
                domain,
                running,
            } => ServerRelay::Ours {
                version: version.clone(),
                update: self.update(version.as_deref()),
                used: self.node.network().relay_host.as_ref() == Some(domain),
                domain: domain.clone(),
                running: *running,
                proxy,
                network: f.network.clone(),
                docker: *way == Way::Docker,
                https: f.caddy,
            },
            Found::ByHand { version } => ServerRelay::ByHand {
                version: version.clone(),
                update: version.as_deref().and_then(|v| self.update(Some(v))),
            },
        }
    }
}

async fn look_relay(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    body: Option<Json<Body>>,
) -> ApiResult<Json<ServerRelayLook>> {
    let server = match c.connect(&id, body.and_then(|Json(b)| b.secret)).await? {
        Ok(s) => s.of_relay(),
        Err(check) => return Ok(Json(ServerRelayLook::Failed { check })),
    };
    let relay = match server.look_relay(c.hub.config().relay_port).await {
        Ok(f) => c.describe_relay(&f),
        Err(InstallError::Failed(why)) => ServerRelay::Impossible { why },
        Err(e) => {
            let error = e.to_string();
            let check = CheckResult::Unreachable { error };
            return Ok(Json(ServerRelayLook::Failed { check }));
        }
    };
    Ok(Json(ServerRelayLook::Ok { relay }))
}

/// The answer to a question about an installed relay.
#[derive(Serialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
enum RelayAnswer {
    Log {
        lines: Vec<String>,
    },
    /// What a device needs to use it, key included.
    Code {
        code: String,
    },
    /// Whether this device reaches it at its address.
    Checked {
        answers: bool,
        error: Option<String>,
    },
    Refused {
        why: String,
    },
    Failed {
        check: CheckResult,
    },
}

impl From<InstallError> for RelayAnswer {
    fn from(e: InstallError) -> Self {
        let why = e.to_string();
        RelayAnswer::Refused { why }
    }
}

async fn relay_log(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    body: Option<Json<Body>>,
) -> ApiResult<Json<RelayAnswer>> {
    let server = match c.connect(&id, body.and_then(|Json(b)| b.secret)).await? {
        Ok(s) => s.of_relay(),
        Err(check) => return Ok(Json(RelayAnswer::Failed { check })),
    };
    let lines = server.log_relay().await;
    Ok(Json(lines.map_or_else(Into::into, |lines| {
        RelayAnswer::Log { lines }
    })))
}

async fn relay_code(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    body: Option<Json<Body>>,
) -> ApiResult<Json<RelayAnswer>> {
    let server = match c.connect(&id, body.and_then(|Json(b)| b.secret)).await? {
        Ok(s) => s.of_relay(),
        Err(check) => return Ok(Json(RelayAnswer::Failed { check })),
    };
    let code = server.relay_code().await;
    Ok(Json(code.map_or_else(Into::into, |c| RelayAnswer::Code {
        code: c.expose().to_owned(),
    })))
}

async fn relay_check(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    body: Option<Json<Body>>,
) -> ApiResult<Json<RelayAnswer>> {
    let server = match c.connect(&id, body.and_then(|Json(b)| b.secret)).await? {
        Ok(s) => s.of_relay(),
        Err(check) => return Ok(Json(RelayAnswer::Failed { check })),
    };
    let code = match server.relay_code().await {
        Ok(c) => c,
        Err(e) => return Ok(Json(e.into())),
    };
    let r = c.node.relay_check(Some(code.expose().to_owned())).await?;
    Ok(Json(RelayAnswer::Checked {
        answers: r.ok,
        error: r.error,
    }))
}

/// One run on one server.
struct Work {
    c: Ctx,
    run: Arc<Run>,
    host: String,
    /// To sign in again when the connection was lost and something is to be taken back.
    secret: Option<Secret>,
    /// It is about the relay there, not the node.
    relay: bool,
    begun: Begun,
}

/// Ends a pairing that was not agreed to when the run stops.
struct Pairing(Option<Arc<Node>>);

impl Drop for Pairing {
    fn drop(&mut self) {
        if let Some(n) = &self.0 {
            n.cancel_pairing();
        }
    }
}

impl Work {
    async fn go(self, server: Server, action: Action) {
        let mut cancel = self.run.cancel.subscribe();
        let done = tokio::select! {
            r = self.act(&server, &action) => r,
            _ = cancel.wait_for(|c| *c) => Err(Stop::Cancelled),
        };
        let end = match done {
            Ok(()) => RunEnd::Done,
            Err(stop) => {
                let to_undo = {
                    let p = self.run.progress();
                    p.begun && !p.committed
                };
                let undone = to_undo && self.undo(server).await;
                // A new node goes as a whole; one that was there before stays without its network.
                let moved = matches!(action, Action::Move { .. }) && self.run.progress().left;
                let undone = undone && !moved;
                match stop {
                    Stop::Cancelled => RunEnd::Cancelled { undone },
                    Stop::Failed(why) => RunEnd::Failed { why, undone },
                }
            }
        };
        self.run.progress().end = Some(end);
    }

    async fn undo(&self, server: Server) -> bool {
        self.run.say("Taking back what was done");
        let mut log = |l: String| self.run.say(l);
        match server.undo(&self.run.by, &mut log).await {
            Ok(()) => return true,
            Err(InstallError::Lost) => {}
            Err(e) => {
                self.run.say(e.to_string());
                return false;
            }
        }
        drop(server);
        let Ok(Ok(again)) = self.c.connect(&self.host, self.secret.clone()).await else {
            self.run.say("The server cannot be reached");
            return false;
        };
        let again = if self.relay { again.of_relay() } else { again };
        again.undo(&self.run.by, &mut log).await.is_ok()
    }

    async fn act(&self, server: &Server, action: &Action) -> Result<(), Stop> {
        let run = &self.run;
        let mut log = |l: String| run.say(l);
        let mut leaves = matches!(action, Action::Move { .. });
        match action {
            Action::Install { linger, .. } => {
                let found = self.check(server).await?;
                if found.unit {
                    return Err(failed("Octo is already installed on this server"));
                }
                let plan = install::plan(&found).map_err(failed)?;
                if plan.linger && !linger {
                    return Err(failed(
                        "This user's services do not run after a reboot, and that was not agreed to",
                    ));
                }
                self.put(server, &plan.arch, plan.port, plan.linger).await?;
                // Kept from a node removed earlier, which may not have heard that it was.
                leaves = found.data;
            }
            Action::Update => {
                let found = self.check(server).await?;
                if !found.unit {
                    return Err(failed("Octo is not installed on this server"));
                }
                if self.c.update(found.version.as_deref()).is_none() {
                    return Err(failed("The node is up to date"));
                }
                let plan = install::plan(&found).map_err(failed)?;
                self.put(server, &plan.arch, plan.port, false).await?;
                run.commit()?;
                server.finish(&run.by).await?;
            }
            Action::Restart => {
                run.commit()?;
                server.restart(&mut log).await?;
            }
            Action::Add { .. } | Action::Move { .. } => self.begin(server).await?,
            Action::Uninstall => return self.uninstall(server).await,
            Action::RelayInstall {
                domain,
                docker,
                https,
                linger,
            } => {
                let found = self.check_relay(server).await?;
                if found.found != Found::None {
                    return Err(failed("There is a relay on this server already"));
                }
                let ways = relay::ways(&found).map_err(failed)?;
                let domain = relay::address(domain).ok_or_else(|| failed(BAD_DOMAIN))?;
                if *docker {
                    if !ways.docker || (*https && !ways.https) {
                        return Err(failed("The server has changed since it was looked at"));
                    }
                    let front = if *https { Front::Caddy } else { found.front() };
                    let file = relay::compose(&domain, crate::version(), &front);
                    let file = file.ok_or_else(|| failed(BAD_DOMAIN))?;
                    self.compose(server, &file).await?;
                } else {
                    let needs = ways
                        .service
                        .ok_or_else(|| failed("The server has changed since it was looked at"))?;
                    if needs && !linger {
                        return Err(failed(
                            "This user's services do not run after a reboot, and that was not agreed to",
                        ));
                    }
                    self.relay_service(server, &found, &domain, needs).await?;
                }
                run.commit()?;
                server.finish(&run.by).await?;
            }
            Action::RelayUpdate => {
                let found = self.check_relay(server).await?;
                let Found::Ours {
                    way,
                    version,
                    domain,
                    ..
                } = &found.found
                else {
                    return Err(failed("Octo did not install a relay on this server"));
                };
                if self.c.update(version.as_deref()).is_none() {
                    return Err(failed("The relay is up to date"));
                }
                match way {
                    Way::Docker => {
                        let old = server.compose_file().await?;
                        let new = relay::with_version(&old, crate::version());
                        let new = new.ok_or_else(|| {
                            failed(
                                "The compose file was changed: Octo cannot tell the version in it",
                            )
                        })?;
                        self.compose(server, &new).await?;
                    }
                    Way::Service => {
                        let domain = relay::address(domain)
                            .ok_or_else(|| failed("The service of the relay was changed"))?;
                        self.relay_service(server, &found, &domain, false).await?;
                    }
                }
                run.commit()?;
                server.finish(&run.by).await?;
            }
            Action::RelayRestart => {
                run.commit()?;
                server.restart_relay(&mut log).await?;
            }
            Action::RelayRemove => {
                run.commit()?;
                server.remove_relay(&mut log).await?;
            }
        }
        if let Some((name, private)) = action.joins() {
            run.step(NodeStep::Network);
            self.join(server, name, private, leaves).await?;
        }
        Ok(())
    }

    async fn check(&self, server: &Server) -> Result<Look, Stop> {
        let found = server.look(self.c.hub.config().install_port).await?;
        self.run.say(system(&found));
        Ok(found)
    }

    async fn check_relay(&self, server: &Server) -> Result<RelayLook, Stop> {
        let found = server.look_relay(self.c.hub.config().relay_port).await?;
        self.run.say(system(&found.server));
        Ok(found)
    }

    /// Runs the relay as this compose file says.
    async fn compose(&self, server: &Server, file: &str) -> Result<(), Stop> {
        let run = &self.run;
        self.begin(server).await?;
        run.step(NodeStep::Download);
        server.pull(file, &mut |l| run.say(l)).await?;
        run.step(NodeStep::Service);
        server.up(&mut |l| run.say(l)).await?;
        Ok(())
    }

    async fn relay_service(
        &self,
        server: &Server,
        found: &RelayLook,
        domain: &str,
        linger: bool,
    ) -> Result<(), Stop> {
        let run = &self.run;
        let program = self.program(&found.server.arch).await?;
        self.begin(server).await?;
        run.step(NodeStep::Download);
        server.download(&program, &mut |l| run.say(l)).await?;
        run.step(NodeStep::Service);
        let port = found.server.port;
        let mut log = |l| run.say(l);
        server.relay_service(port, domain, linger, &mut log).await?;
        Ok(())
    }

    /// Takes the server for this run: another device waits, and what an earlier run left goes.
    async fn begin(&self, server: &Server) -> Result<(), Stop> {
        let run = &self.run;
        run.progress().begun = true;
        let prev = {
            let mut all = self.begun.lock().unwrap_or_else(|e| e.into_inner());
            all.insert((self.host.clone(), self.relay), run.by.clone())
        };
        let mut log = |l| run.say(l);
        server.begin(&run.by, prev.as_deref(), &mut log).await?;
        Ok(())
    }

    /// Downloads this device's release and starts it as the service.
    async fn put(&self, server: &Server, arch: &str, port: u16, linger: bool) -> Result<(), Stop> {
        let run = &self.run;
        let mut log = |l: String| run.say(l);
        let program = self.program(arch).await?;
        self.begin(server).await?;
        run.step(NodeStep::Download);
        server.download(&program, &mut log).await?;
        run.step(NodeStep::Service);
        server.service(port, linger, &mut log).await?;
        Ok(())
    }

    /// The checksum is fetched by this device, apart from the file the server downloads.
    async fn program(&self, arch: &str) -> Result<Program, Stop> {
        let version = crate::version();
        let file = format!("octo-server-linux-{arch}");
        let url = format!("{}/v{version}/{file}", self.c.hub.config().releases);
        let text = self.c.hub.small_text(&format!("{url}.sha256")).await;
        let text = text.map_err(|_| {
            failed(format!(
                "The release {version} has no program for servers, or it cannot be reached"
            ))
        })?;
        let sum = text
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if sum.len() != 64 || !sum.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(failed("The checksum of the release cannot be read"));
        }
        Ok(Program { url, sum })
    }

    /// Pairs the node with this device. This end makes the code and compares the numbers: they
    /// come over SSH, so they are the same only when no one is between the two on the relay.
    /// `leaves`: the node may still be in another network.
    async fn join(
        &self,
        server: &Server,
        name: &str,
        private: PrivateLevel,
        leaves: bool,
    ) -> Result<(), Stop> {
        let (node, run) = (&self.c.node, &self.run);
        let busy = || failed("Another device is being added right now");
        let _one = self.c.pairing.try_lock().map_err(|_| busy())?;
        match node.pairing_state().stage {
            PairingStage::Idle => {}
            // A code nobody used, as the Add device dialog leaves one: this device takes its place.
            PairingStage::Inviting => node.cancel_pairing(),
            _ => return Err(busy()),
        }
        // Before the wait: a run cancelled during it must not leave the invite open.
        let mut pairing = Pairing(Some(node.clone()));
        let invite = node.invite().await.map_err(failed)?;
        // Only now, when the way into this one is open.
        if leaves {
            run.progress().left = true;
            server.leave(&mut |l| run.say(l)).await?;
        }
        let mut talk = server.join(name).await?;
        talk.send(&format!("{}\n", invite.code)).await?;
        let theirs = timeout(PAIR, number(&mut talk, run))
            .await
            .map_err(|_| failed("The node did not reach this device through the relay"))??;
        let own = async {
            loop {
                if let Some(p) = node.pending_with() {
                    return p;
                }
                sleep(Duration::from_millis(100)).await;
            }
        };
        let (number, device) = timeout(PAIR, own)
            .await
            .map_err(|_| failed("The node did not reach this device through the relay"))?;
        if number != theirs {
            return Err(failed(
                "The numbers of the two devices differ: someone may be between them. Nothing was added",
            ));
        }
        run.say(format!("Both devices show {number}"));
        // Not taken back from here on: the node may be in the network already when this fails.
        run.commit()?;
        server.finish(&run.by).await?;
        node.agree(&number, &device, private == PrivateLevel::Full)
            .map_err(failed)?;
        pairing.0 = None;
        // At once: whatever happens from here on, removing the node must find the device.
        let linked = self.c.link(&self.host, Some(device.clone())).await;
        let settled = async {
            talk.send(&format!("{number}\n")).await?;
            let mut joined = false;
            let mut last = String::new();
            loop {
                match talk.line().await {
                    Ok(Some(l)) if l == "joined" => joined = true,
                    Ok(Some(l)) => last = l,
                    Ok(None) if joined => return Ok(()),
                    Err(InstallError::Failed(_)) if !last.is_empty() => return Err(failed(&last)),
                    Ok(None) => return Err(failed("The pairing did not finish")),
                    Err(e) => return Err(e.into()),
                }
            }
        };
        match timeout(SETTLE, settled).await {
            Ok(r) => r?,
            Err(_) => return Err(failed("The pairing takes too long")),
        }
        let member = async {
            while !self.c.member(&device).await {
                sleep(Duration::from_millis(100)).await;
            }
        };
        timeout(PAIR, member)
            .await
            .map_err(|_| failed("The pairing did not finish"))?;
        node.set_private(&device, private).await.map_err(failed)?;
        linked.map_err(|_| failed("The device was added, but not noted as this server"))?;
        run.say(format!("{name} is in the network"));
        Ok(())
    }

    async fn uninstall(&self, server: &Server) -> Result<(), Stop> {
        let run = &self.run;
        let found = server.look(self.c.hub.config().install_port).await?;
        run.commit()?;
        if found.unit {
            server.uninstall(&mut |l| run.say(l)).await?;
        } else {
            run.say("Octo is not installed on this server any more");
        }
        run.step(NodeStep::Network);
        let linked = self.c.linked(&self.host).await;
        let linked = linked.map_err(|_| failed("The list of servers cannot be read"))?;
        // Which device it is comes from the pairing or the user, never from the server alone: it
        // could name any other one.
        let says = found.status.map(|s| s.id);
        if let Some(d) = linked
            && says.is_none_or(|s| s == d)
            && self.c.member(&d).await
        {
            self.c.node.remove(&d).await.map_err(failed)?;
        }
        let unlinked = self.c.link(&self.host, None).await;
        unlinked.map_err(|_| failed("The list of servers cannot be changed"))
    }
}

/// The number the node on the server shows.
async fn number(talk: &mut Talk, run: &Run) -> Result<String, Stop> {
    let mut last = None;
    loop {
        match talk.line().await {
            Ok(Some(l)) => match l.strip_prefix("number ") {
                Some(n) => return Ok(n.trim().to_owned()),
                None => {
                    run.say(l.clone());
                    last = Some(l);
                }
            },
            Ok(None) => return Err(failed("The node did not join")),
            Err(e) => return Err(last.map_or_else(|| e.into(), Stop::Failed)),
        }
    }
}
