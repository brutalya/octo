//! The node service: identity, membership, relay link, IK sessions, stream muxes and the
//! pairing state machine. One actor task owns the relay handle and the sessions; HTTP handlers
//! talk to it through commands. Tunneled requests are dispatched into the local router in-process.
mod pull;
mod shares;
mod transfers;

pub use transfers::{FetchRequest, TransferState, TransferView};

use crate::policy::{self, TunnelReq};
use crate::tunnel::{Framed, FramedWriter, ReqHead, RespHead};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use octo_core::Hub;
use octo_core::files::FilesError;
use octo_core::nodes::{
    AccessView, NetworkView, NodeInfo, PairingInvite, PairingPending, PairingStage, PairingState,
    RelayCheck, RelayStatus, TrustLevel, distinct_names,
};
use octo_core::settings::NetSettings;
use octo_core::shares::ShareError;
use octo_net::NetError;
use octo_net::identity::{NodeId, NodeKey};
use octo_net::membership::{Change, MemberState, Membership, Trust};
use octo_net::mux::{Mux, Stream};
use octo_net::pairing::{self, PAIR_TTL, PairHost, PairingCode};
use octo_net::relay_client::{Event, LinkStatus, LinkWaker, RelayClientConfig, RelayHandle};
use octo_net::session::{Handled, Sessions};
use shares::ShareMsg;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle};
use tokio_stream::StreamExt;
use tower::ServiceExt;

/// Request headers forwarded through the tunnel (the bearer token is deliberately absent).
const REQ_HEADERS: [&str; 3] = ["content-type", "accept", "content-length"];
/// Response headers the target puts on the wire (the receiving side sanitizes them again).
const RESP_HEADERS: [&str; 6] = [
    "content-type",
    "content-length",
    "cache-control",
    "content-disposition",
    "x-content-type-options",
    "content-security-policy",
];
/// Largest buffered request body through the tunnel; file uploads are streamed instead.
const MAX_BODY: usize = crate::MAX_JSON;
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a streamed upload waits for its answer after the last byte: the target answers
/// once the file is stored (synced to disk), which can take long for a large file.
const UPLOAD_ANSWER_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// A mobile link can take a few seconds; one slow answer is not a dead session.
const PING_TIMEOUT: Duration = Duration::from_secs(5);
/// While a tunneled request or stream to a peer is open, its liveness is checked this often
/// (one ping at a time), so a lost peer ends it without anyone polling `GET /api/nodes`.
const TUNNEL_PING_EVERY: Duration = Duration::from_secs(2);
/// While the relay link is up, each member that is online is pinged at least this often even
/// when nobody asks (`liveness`): a stop is reported within this plus two `PING_TIMEOUT`s.
const LIVENESS_EVERY: Duration = Duration::from_secs(3);
/// A peer's answered ping defers ours by this much more than `LIVENESS_EVERY`, so the peer's
/// next ping (same interval, some jitter) arrives first and only one side keeps pinging.
const PEER_PING_GRACE: Duration = Duration::from_millis(500);
/// Members not online are pinged this often in the background, so one that comes back is
/// noticed without a caller (a dial costs one handshake message).
const LIVENESS_OFFLINE_EVERY: Duration = Duration::from_secs(30);
const DEFAULT_NAME: &str = "octo";
/// Last event of a tunneled event stream whose peer was lost (same shape as an agent error).
const UNREACHABLE_EVENT: &[u8] =
    b"event: error\ndata: {\"type\":\"error\",\"message\":\"node unreachable\"}\n\n";

#[derive(Debug, Clone)]
pub struct NodeOpts {
    /// How long a request waits for a session with the target node.
    pub connect_timeout: Duration,
    /// Sending a request: a piece of it (head, 1 MB of body, end) that does not go out within
    /// this long means the session stalled (a lost frame); the request is sent again once.
    pub stall_timeout: Duration,
    /// How long a pairing waits for the other device while it is away (an app in the
    /// background) or for this device's own pairing link.
    pub pair_grace: Duration,
    /// How long a forwarded request waits for the answer's head once it is sent (a streamed
    /// upload waits [`UPLOAD_ANSWER_TIMEOUT`] instead: the target answers after storing it).
    pub answer_timeout: Duration,
}

impl Default for NodeOpts {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            stall_timeout: Duration::from_secs(20),
            pair_grace: pairing::PEER_GRACE,
            answer_timeout: HEAD_TIMEOUT,
        }
    }
}

/// Request bodies go out in pieces this size, each within `stall_timeout`.
const SEND_PIECE: usize = 1 << 20;

#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    #[error("relay_url is not configured")]
    NoRelay,
    #[error("a pairing is already in progress")]
    Busy,
    #[error("no pairing awaiting confirmation")]
    NoPending,
    #[error("invalid pairing code")]
    BadCode,
    #[error("unknown node")]
    UnknownNode,
    #[error("this device is already in a network; leave it first")]
    InNetwork,
    #[error("Only a device marked Mine can add devices; this one is a guest in the network")]
    Guest,
    #[error("the relay code must be a ws:// or wss:// address")]
    BadRelay,
    #[error("invalid path")]
    BadPath,
    #[error("unknown transfer")]
    UnknownTransfer,
    #[error("Private files are only taken from devices in Private")]
    NotInPrivate,
    #[error("request body too large")]
    TooLarge,
    #[error("node unreachable")]
    Unreachable,
    #[error("{0}")]
    Net(#[from] NetError),
    #[error("share: {0}")]
    Share(ShareError),
    #[error("files: {0}")]
    Files(FilesError),
    #[error("internal error")]
    Internal,
}

type OpenReq = oneshot::Sender<Result<Stream, NetError>>;
type Link = mpsc::Sender<OpenReq>;

enum Cmd {
    Ensure(NodeId, oneshot::Sender<Result<Link, NetError>>),
    /// Drops the session; with a link, only if that link is still the current one (a session
    /// established since the failure is left alone).
    Reset(NodeId, Option<Link>),
    Reconfigure,
    Control(NodeId, Vec<u8>),
    /// The peer was removed here: tell it if a session is up (or can be opened), then drop it.
    Removed(NodeId),
    /// The peer was taken out of Private here: drop share messages queued for it.
    Downgraded(NodeId),
    /// Tell online members of the units changed here to pull (`share_hint`).
    Hint,
    /// The UI is in front again: check the relay link now, reconnect without waiting.
    Wake,
}

/// The local user's choice in the SAS dialog: accept, trust level, may run CLI agents here.
type Decision = (bool, Trust, bool);

enum Pair {
    Idle,
    Starting,
    Inviting,
    Joining,
    /// Decision taken; the exchange is being completed.
    Finishing,
    Pending {
        sas: String,
        peer_name: String,
        peer_id: NodeId,
        decide: Option<oneshot::Sender<Decision>>,
    },
}

struct PairSlot {
    gen_: u64,
    st: Pair,
    abort: Option<AbortHandle>,
    /// The code handed out by the running invite (kept until that pairing ends).
    invite: Option<PairingInvite>,
    /// Why the last pairing failed (see `PairingState::error`).
    error: Option<String>,
    /// Wakes the relay link of the pairing in confirm or finishing (the app is back in front).
    waker: Option<LinkWaker>,
}

struct Shared {
    key: NodeKey,
    members: RwLock<Membership>,
    hub: Arc<Hub>,
    opts: NodeOpts,
    router: OnceLock<Router>,
    pair: Mutex<PairSlot>,
    cmd: mpsc::Sender<Cmd>,
    ts_path: std::path::PathBuf,
    hint: tokio::sync::Notify,
    /// Units changed here since the last `share_hint` round.
    hint_units: Mutex<std::collections::HashSet<String>>,
    /// Share control messages and trust changes, handled in order by the share worker.
    share_tx: mpsc::UnboundedSender<ShareMsg>,
    sync: Mutex<HashMap<NodeId, SyncSlot>>,
    /// Last ping result per peer: (online, misses in a row).
    pings: Mutex<HashMap<NodeId, (bool, u32)>>,
    /// Peers a member ping is running for (at most one per peer).
    pinging: Mutex<std::collections::HashSet<NodeId>>,
    /// When the last ping per peer started (any caller); spaces the background pings.
    ping_started: Mutex<HashMap<NodeId, tokio::time::Instant>>,
    /// When each peer last pinged us and got our answer: proof it is alive (and its session
    /// to us works both ways), so our own background ping to it waits (`ping_due`).
    pinged_by: Mutex<HashMap<NodeId, tokio::time::Instant>>,
    /// Open tunneled requests per peer; an entry means its liveness watcher runs.
    tunnels: Mutex<HashMap<NodeId, usize>>,
    /// Peers a Public auto-sync pull is running from (at most one per peer).
    public_pulls: Mutex<std::collections::HashSet<NodeId>>,
    /// Every task spawned on behalf of the node (sync runs, streams, peer tasks, body pumps);
    /// aborted when the node is dropped.
    tasks: Mutex<tokio::task::JoinSet<()>>,
    /// Status view of the actor's current relay link (None while no link is kept).
    link: Mutex<Option<LinkStatus>>,
    /// File transfers to this device ("Get here", "Move to Private").
    transfers: transfers::Registry,
}

/// At most one share pull per peer; `dirty` requests another run after the current one.
#[derive(Default)]
struct SyncSlot {
    running: bool,
    dirty: bool,
}

pub struct Node {
    sh: Arc<Shared>,
    task: AbortHandle,
    hint_task: JoinHandle<()>,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.task.abort();
        self.hint_task.abort();
        if let Ok(mut t) = self.sh.tasks.lock() {
            t.abort_all();
        }
        if let Ok(p) = self.sh.pair.lock()
            && let Some(a) = &p.abort
        {
            a.abort();
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

impl Shared {
    fn membership(&self) -> Membership {
        self.members
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Spawns a task owned by the node: it ends when the node is dropped.
    fn spawn(&self, fut: impl Future<Output = ()> + Send + 'static) -> AbortHandle {
        let mut set = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        while set.try_join_next().is_some() {} // reap finished tasks
        set.spawn(fut)
    }

    fn is_member(&self, id: &NodeId) -> bool {
        self.members
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .is_some()
    }

    fn caller_of(&self, id: &NodeId) -> Option<Caller> {
        self.members
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(|m| Caller::Member {
                id: *id,
                trust: m.trust,
                agents: m.agents,
            })
    }

    fn trust_of(&self, id: &NodeId) -> Option<Trust> {
        self.members
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .trust_of(id)
    }

    fn net(&self) -> NetSettings {
        self.hub.watch_net().borrow().clone()
    }

    fn name(&self) -> String {
        self.net().node_name.unwrap_or_else(|| DEFAULT_NAME.into())
    }

    fn pair(&self) -> std::sync::MutexGuard<'_, PairSlot> {
        self.pair.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn ensure(&self, peer: NodeId) -> Result<Link, NodeError> {
        let (tx, rx) = oneshot::channel();
        self.cmd
            .send(Cmd::Ensure(peer, tx))
            .await
            .map_err(|_| NodeError::Unreachable)?;
        match tokio::time::timeout(self.opts.connect_timeout, rx).await {
            Ok(Ok(Ok(l))) => Ok(l),
            _ => Err(NodeError::Unreachable),
        }
    }

    async fn open(&self, peer: NodeId) -> Result<(Stream, Link), NodeError> {
        let link = self.ensure(peer).await?;
        let s = tokio::time::timeout(self.opts.connect_timeout, open_stream(&link))
            .await
            .map_err(|_| NodeError::Unreachable)??;
        Ok((s, link))
    }

    fn finish_pair(&self, gen_: u64) {
        let mut p = self.pair();
        if p.gen_ == gen_ {
            p.st = Pair::Idle;
            p.abort = None;
            p.invite = None;
            p.waker = None;
        }
    }

    /// Records why pairing `gen_` failed (ignored once it was cancelled or replaced).
    fn fail_pair(&self, gen_: u64, msg: String) {
        let mut p = self.pair();
        if p.gen_ == gen_ {
            p.error = Some(msg);
        }
    }

    /// Ends the running invite or join (its code stops working). Idle: nothing to do. While
    /// the numbers are shown it is a reject, so the other device hears it at once instead of
    /// waiting out the grace for a device that is away.
    fn cancel_pairing(&self) {
        let mut p = self.pair();
        let decide = match &mut p.st {
            Pair::Pending { decide, .. } => decide.take(),
            _ => None,
        };
        let abort = p.abort.take();
        match decide.map(|tx| tx.send((false, Trust::Public, false))) {
            Some(Ok(())) => {}
            _ => {
                if let Some(a) = abort {
                    a.abort();
                }
            }
        }
        p.gen_ += 1;
        p.st = Pair::Idle;
        p.invite = None;
        p.error = None;
        p.waker = None;
    }

    /// Leaves the network: ends any pairing, forgets members and tombstones (new network and
    /// private keys), the relay and the network name. `removed_by` is kept for the UI when
    /// another device removed this one. Returns the peers that were known.
    fn leave_network(&self, removed_by: Option<String>) -> Result<Vec<NodeId>, NodeError> {
        self.cancel_pairing();
        let peers = {
            let mut g = self.members.write().unwrap_or_else(|e| e.into_inner());
            let ids = g
                .members()
                .iter()
                .chain(g.removed())
                .map(|m| m.node_id)
                .collect();
            g.reset()?;
            if removed_by.is_some() {
                g.set_removed_by(removed_by)?;
            }
            ids
        };
        // Out of the network, out of every unit: the files held here stay as Private files.
        match self.shares() {
            Ok(s) => s.depart_all(),
            Err(e) => eprintln!("octo: leaving the shares: {e}"),
        }
        let patch = octo_core::settings::SettingsPatch {
            relay_url: Some(String::new()),
            network_name: Some(String::new()),
            ..Default::default()
        };
        self.hub
            .update_settings(patch)
            .map_err(|e| NodeError::Net(NetError::Relay(e.to_string())))?;
        Ok(peers)
    }
}

/// The id of this node (derived from `keys/node.key`, created if missing).
pub fn node_id(data_dir: &Path) -> Result<String, NetError> {
    Ok(
        NodeKey::load_or_create(&data_dir.join("keys").join("node.key"))?
            .node_id()
            .to_string(),
    )
}

impl Node {
    /// Loads (or creates) identity and membership under `data_dir` and starts the actor.
    /// Needs a tokio runtime.
    pub fn start(hub: Arc<Hub>, data_dir: &Path, opts: NodeOpts) -> Result<Arc<Self>, NetError> {
        let key = NodeKey::load_or_create(&data_dir.join("keys").join("node.key"))?;
        if hub.files().node_id() != key.node_id().to_string() {
            return Err(NetError::Io(std::io::Error::other(
                "the hub was opened with another node id than keys/node.key",
            )));
        }
        let mut members = Membership::load_or_create(&data_dir.join("membership.json"))?;
        members.set_me(key.node_id());
        let ts_path = data_dir.join("keys").join("ik_ts.json");
        let sessions = Sessions::with_store(key.clone(), &ts_path)?;
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let (share_tx, share_rx) = mpsc::unbounded_channel();
        let sh = Arc::new(Shared {
            key,
            members: RwLock::new(members),
            hub,
            opts,
            router: OnceLock::new(),
            pair: Mutex::new(PairSlot {
                gen_: 0,
                st: Pair::Idle,
                abort: None,
                invite: None,
                error: None,
                waker: None,
            }),
            cmd: cmd_tx,
            ts_path,
            hint: tokio::sync::Notify::new(),
            hint_units: Mutex::new(std::collections::HashSet::new()),
            share_tx,
            sync: Mutex::new(HashMap::new()),
            public_pulls: Mutex::new(std::collections::HashSet::new()),
            pings: Mutex::new(HashMap::new()),
            pinging: Mutex::new(std::collections::HashSet::new()),
            ping_started: Mutex::new(HashMap::new()),
            pinged_by: Mutex::new(HashMap::new()),
            tunnels: Mutex::new(HashMap::new()),
            tasks: Mutex::new(tokio::task::JoinSet::new()),
            link: Mutex::new(None),
            transfers: transfers::Registry::default(),
        });
        let actor = tokio::spawn(run(sh.clone(), sessions, cmd_rx));
        let task = actor.abort_handle();
        // An actor that panics would silently leave the node deaf: say so.
        tokio::spawn(async move {
            if let Err(e) = actor.await
                && e.is_panic()
            {
                eprintln!("octo: node actor panicked: {e}");
            }
        });
        let hint_task = tokio::spawn(debounce_hints(sh.clone()));
        sh.spawn(shares::share_worker(sh.clone(), share_rx));
        sh.spawn(liveness(sh.clone()));
        Ok(Arc::new(Self {
            sh,
            task,
            hint_task,
        }))
    }

    /// The router that tunneled requests are dispatched into (set once by the server).
    pub fn set_router(&self, r: Router) {
        let fresh = self.sh.router.set(r).is_ok();
        debug_assert!(fresh, "set_router called twice");
    }

    pub fn node_id(&self) -> NodeId {
        self.sh.key.node_id()
    }

    /// Self plus members; online = last ping result (unknown = offline), never waits for a ping.
    pub async fn list(&self) -> Vec<NodeInfo> {
        let m = self.sh.membership();
        let mut out = vec![NodeInfo {
            node_id: self.node_id().to_string(),
            name: self.sh.name(),
            is_self: true,
            online: true,
            trust: None,
            agents: None,
        }];
        // Answers from the last ping result (unknown = offline) and probes in the background:
        // the next call sees the outcome. A silent peer never delays the list.
        let known = self
            .sh
            .pings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for mem in m.members() {
            start_ping(&self.sh, mem.node_id);
            out.push(NodeInfo {
                node_id: mem.node_id.to_string(),
                name: mem.name.clone(),
                is_self: false,
                online: known.get(&mem.node_id).is_some_and(|p| p.0),
                trust: Some(match mem.trust {
                    Trust::Full => TrustLevel::Full,
                    Trust::Public => TrustLevel::Public,
                }),
                agents: Some(mem.agents),
            });
        }
        // Two devices with one name stay apart: each such entry gets its short id.
        let mut names: Vec<(String, String)> = out
            .iter()
            .map(|n| (n.node_id.clone(), n.name.clone()))
            .collect();
        distinct_names(&mut names);
        for (n, (_, name)) in out.iter_mut().zip(names) {
            n.name = name;
        }
        out
    }

    /// Brings a Public file `path` to this node directly from a holder (or any member).
    pub async fn public_fetch(&self, path: &str, from: &[String]) -> Result<(), NodeError> {
        use octo_core::storage::Space;
        let norm = octo_core::files::path::normalize(path).map_err(|_| NodeError::BadPath)?;
        if norm.is_empty() {
            return Err(NodeError::BadPath);
        }
        let files = self.sh.hub.files().clone();
        if files.public_moving() {
            return Err(NodeError::Files(FilesError::Moving));
        }
        let p = norm.clone();
        let have = tokio::task::spawn_blocking(move || files.size(Space::Public, &p))
            .await
            .map_err(|_| NodeError::Internal)?;
        match have {
            Ok(_) => return Ok(()),
            Err(FilesError::NotFound) => {}
            Err(e) => return Err(NodeError::Files(e)),
        }
        let me = self.node_id();
        let mut candidates: Vec<NodeId> = Vec::new();
        if !from.is_empty() {
            for id in from {
                if let Ok(peer) = NodeId::parse(id)
                    && peer != me
                    && self.sh.is_member(&peer)
                    && !candidates.contains(&peer)
                {
                    candidates.push(peer);
                }
            }
        } else {
            let online = self
                .sh
                .pings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let mut rest = Vec::new();
            for m in self.sh.membership().members() {
                if m.node_id == me {
                    continue;
                }
                if online.get(&m.node_id).is_some_and(|p| p.0) {
                    candidates.push(m.node_id);
                } else {
                    rest.push(m.node_id);
                }
            }
            candidates.extend(rest);
        }
        let uri = pull::content_uri(Space::Public, &norm);
        let (_keep, cancel) = pull::no_cancel();
        for peer in candidates {
            let progress = pull::Progress::default();
            match pull::pull_file(
                &self.sh,
                peer,
                &uri,
                Space::Public,
                &norm,
                &progress,
                cancel.clone(),
            )
            .await
            {
                // Put here by something else meanwhile (the pull never replaces it): it is here.
                Ok(_) | Err(pull::PullError::Files(FilesError::Exists)) => return Ok(()),
                Err(pull::PullError::Files(e)) => return Err(NodeError::Files(e)),
                Err(_) => continue,
            }
        }
        Err(NodeError::Share(ShareError::Offline))
    }

    /// Starts pulling a file here from a holder (see `transfers`); returns the transfer id.
    pub async fn fetch(&self, req: FetchRequest) -> Result<String, NodeError> {
        transfers::start(&self.sh, req).await
    }

    /// Transfers to this device: waiting, running, and recently ended.
    pub fn transfers(&self) -> Vec<TransferView> {
        self.sh.transfers.views()
    }

    /// Cancels a waiting or running transfer, or dismisses one that ended.
    pub fn cancel_transfer(&self, id: &str) -> Result<(), NodeError> {
        self.sh.transfers.cancel(id)
    }

    // ------------------------------------------------------------ forwarding

    /// Forwards a request to `id` (a member, or this node) and streams the response back.
    pub async fn forward(
        &self,
        id: &str,
        rest: &str,
        req: Request<Body>,
    ) -> Result<Response<Body>, NodeError> {
        let peer = NodeId::parse(id).map_err(|_| NodeError::UnknownNode)?;
        if rest.split('/').any(|s| s == ".." || s == ".") {
            return Err(NodeError::BadPath);
        }
        let (parts, body) = req.into_parts();
        let uri = match parts.uri.query() {
            Some(q) => format!("/api/{rest}?{q}"),
            None => format!("/api/{rest}"),
        };
        let headers = REQ_HEADERS
            .iter()
            .filter_map(|n| {
                let v = parts.headers.get(*n)?.to_str().ok()?;
                Some(((*n).to_string(), v.to_string()))
            })
            .collect();
        let head = ReqHead {
            method: parts.method.to_string(),
            uri,
            headers,
        };
        if peer == self.node_id() {
            return Ok(dispatch(&self.sh, Caller::Local, head, body).await);
        }
        if !self.sh.is_member(&peer) {
            return Err(NodeError::UnknownNode);
        }
        let upload = policy::is_upload(&head.method, &head.uri);
        let open = TunnelOpen::new(&self.sh, peer);
        let (mut f, link, early) = if upload {
            self.send_streamed(peer, &head, body).await?
        } else {
            let body = axum::body::to_bytes(body, MAX_BODY)
                .await
                .map_err(|_| NodeError::TooLarge)?;
            let (f, link) = self.send_request(peer, &head, &body).await?;
            (f, link, None)
        };
        let wait = match upload {
            true => UPLOAD_ANSWER_TIMEOUT,
            false => self.sh.opts.answer_timeout,
        };
        let answer = match early {
            Some(h) => Ok(Ok(h)),
            None => tokio::time::timeout(wait, f.read_head()).await,
        };
        let resp: RespHead = match answer {
            Ok(Ok(h)) => h,
            r => {
                let why = match r {
                    Ok(Err(e)) => e.to_string(),
                    _ => "no answer in time".into(),
                };
                eprintln!(
                    "octo: tunnel to {peer}: {} {}: {why}",
                    head.method, head.uri
                );
                // A slow upload answer is that request's problem, not the session's (the ping
                // verdict resets a dead session anyway); dropping `f` resets just this stream.
                if !upload {
                    let _ = self.sh.cmd.send(Cmd::Reset(peer, Some(link))).await;
                }
                return Err(NodeError::Unreachable);
            }
        };
        let sse = resp.headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("content-type") && v.starts_with("text/event-stream")
        });
        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
        self.sh.spawn(async move {
            let _open = open;
            loop {
                // A lost peer (session reset after the ping verdict turns offline, or a new
                // session) drops the mux, which fails this read at once.
                match f.next_body().await {
                    Ok(Some(b)) => {
                        if tx.send(Ok(b.into())).await.is_err() {
                            return; // client went away: dropping the stream resets it
                        }
                    }
                    Ok(None) => return,
                    Err(e) => {
                        eprintln!("octo: tunnel to {peer}: {} {}: {e}", head.method, head.uri);
                        // An event stream ends with an error event the client can show.
                        let end = if sse {
                            Ok(Bytes::from_static(UNREACHABLE_EVENT))
                        } else {
                            Err(std::io::Error::other("node unreachable"))
                        };
                        let _ = tx.send(end).await;
                        return;
                    }
                }
            }
        });
        let mut b = Response::builder()
            .status(StatusCode::from_u16(resp.status).unwrap_or(StatusCode::BAD_GATEWAY));
        for (k, v) in policy::sanitize_forwarded_headers(&resp.headers) {
            b = b.header(k, v);
        }
        b.body(Body::from_stream(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        ))
        .map_err(|_| NodeError::Unreachable)
    }

    /// Sends a request whose body is streamed as it arrives (a file upload of any size).
    /// Not retried: the body is gone once sent. The target may answer before the whole body
    /// is in (e.g. a refusal); that answer is returned and the rest is not sent.
    async fn send_streamed(
        &self,
        peer: NodeId,
        head: &ReqHead,
        body: Body,
    ) -> Result<(Framed, Link, Option<RespHead>), NodeError> {
        let stall = self.sh.opts.stall_timeout;
        let within = |r: Result<Result<(), NetError>, tokio::time::error::Elapsed>| match r {
            Ok(r) => r,
            Err(_) => Err(NetError::Timeout),
        };
        let (stream, link) = self.sh.open(peer).await?;
        let mut f = Framed::new(stream);
        let w = f.writer();
        let sending = async move {
            within(tokio::time::timeout(stall, w.send_head(head)).await)?;
            let mut data = body.into_data_stream();
            while let Some(piece) = data.next().await {
                // The browser stopped sending: the target must not keep a partial file.
                let piece = piece.map_err(|_| NetError::Closed)?;
                within(tokio::time::timeout(stall, w.write(&piece)).await)?;
            }
            within(tokio::time::timeout(stall, w.finish()).await)
        };
        tokio::pin!(sending);
        let sent = tokio::select! {
            r = &mut sending => r,
            h = f.read_head::<RespHead>() => match h {
                Ok(h) => return Ok((f, link, Some(h))),
                Err(e) => Err(e),
            },
        };
        match sent {
            Ok(()) => Ok((f, link, None)),
            Err(e) => {
                eprintln!(
                    "octo: tunnel to {peer}: sending {} {} failed: {e}",
                    head.method, head.uri
                );
                f.reset().await;
                if !matches!(e, NetError::Closed) {
                    let _ = self.sh.cmd.send(Cmd::Reset(peer, Some(link))).await;
                }
                Err(NodeError::Unreachable)
            }
        }
    }

    // ------------------------------------------------------------ trust

    /// Opens a stream to `peer` and sends the request. A send that stalls (a frame lost on the
    /// way) or breaks is retried once on a fresh session: the target only acts on a request
    /// once it has all of it, so a request that did not get through was never carried out.
    async fn send_request(
        &self,
        peer: NodeId,
        head: &ReqHead,
        body: &[u8],
    ) -> Result<(Framed, Link), NodeError> {
        let stall = self.sh.opts.stall_timeout;
        let within = |r: Result<Result<(), NetError>, tokio::time::error::Elapsed>| match r {
            Ok(r) => r,
            Err(_) => Err(NetError::Timeout),
        };
        for attempt in 1..=2 {
            let (stream, link) = self.sh.open(peer).await?;
            let f = Framed::new(stream);
            let sent = async {
                within(tokio::time::timeout(stall, f.send_head(head)).await)?;
                for piece in body.chunks(SEND_PIECE) {
                    within(tokio::time::timeout(stall, f.write(piece)).await)?;
                }
                within(tokio::time::timeout(stall, f.finish()).await)
            }
            .await;
            match sent {
                Ok(()) => return Ok((f, link)),
                Err(e) => {
                    eprintln!(
                        "octo: tunnel to {peer}: sending {} {} failed (attempt {attempt}): {e}",
                        head.method, head.uri
                    );
                    f.reset().await;
                    let _ = self.sh.cmd.send(Cmd::Reset(peer, Some(link))).await;
                }
            }
        }
        Err(NodeError::Unreachable)
    }

    /// Changes a member's network-wide trust: the decision goes to every full member, which
    /// apply it too, and to the member itself (it keeps its own state: a guest cannot add
    /// devices). Taking a device out of Private also takes it out of every share unit
    /// (the membership private key is retired: never rotated or sent).
    pub async fn set_trust(&self, id: &str, trust: Trust) -> Result<(), NodeError> {
        let peer = NodeId::parse(id).map_err(|_| NodeError::UnknownNode)?;
        let me = self.node_id();
        let (change, to) = {
            let mut g = self.sh.members.write().unwrap_or_else(|e| e.into_inner());
            let old = g.trust_of(&peer).ok_or(NodeError::UnknownNode)?;
            if old == trust {
                return Ok(());
            }
            let change = g
                .record_local(me, &peer, trust.into(), now_ms())?
                .ok_or(NodeError::UnknownNode)?;
            let mut to: Vec<NodeId> = full_members(&g)
                .into_iter()
                .filter(|x| *x != peer)
                .collect();
            to.push(peer);
            (change, to)
        };
        self.announce_change(&change, &to).await;
        if trust == Trust::Public {
            let _ = self.sh.cmd.send(Cmd::Downgraded(peer)).await;
            let _ = self.sh.share_tx.send(ShareMsg::TrustLost(peer));
        }
        Ok(())
    }

    /// Sends a decision this node made to `to` (full members; queued while they are offline,
    /// and part of the log every session with a full member starts with).
    async fn announce_change(&self, change: &Change, to: &[NodeId]) {
        let Ok(msg) = pairing::state_message(change) else {
            return;
        };
        for id in to {
            let _ = self.sh.cmd.send(Cmd::Control(*id, msg.clone())).await;
        }
    }

    /// Changes whether a member may run CLI agents here (local opinion, nothing is sent).
    pub fn set_agents(&self, id: &str, agents: bool) -> Result<(), NodeError> {
        let peer = NodeId::parse(id).map_err(|_| NodeError::UnknownNode)?;
        let mut g = self.sh.members.write().unwrap_or_else(|e| e.into_inner());
        if g.get(&peer).is_none() {
            return Err(NodeError::UnknownNode);
        }
        g.set_agents(&peer, agents)?;
        Ok(())
    }

    /// Removes a member from the network: it is kept as a tombstone (so it is told when it
    /// connects), told now if reachable, and the decision goes to every full member. It is
    /// also taken out of every share unit.
    pub async fn remove(&self, id: &str) -> Result<(), NodeError> {
        let peer = NodeId::parse(id).map_err(|_| NodeError::UnknownNode)?;
        let me = self.node_id();
        let (change, to) = {
            let mut g = self.sh.members.write().unwrap_or_else(|e| e.into_inner());
            let change = g
                .record_local(me, &peer, MemberState::Removed, now_ms())?
                .ok_or(NodeError::UnknownNode)?;
            (change, full_members(&g))
        };
        let _ = self.sh.cmd.send(Cmd::Removed(peer)).await;
        let _ = self.sh.cmd.send(Cmd::Reconfigure).await;
        self.announce_change(&change, &to).await;
        let _ = self.sh.share_tx.send(ShareMsg::TrustLost(peer));
        Ok(())
    }

    // ------------------------------------------------------------ pairing

    fn reserve(&self, st: Pair) -> Result<u64, NodeError> {
        let mut p = self.sh.pair();
        if !matches!(p.st, Pair::Idle) {
            return Err(NodeError::Busy);
        }
        p.gen_ += 1;
        p.st = st;
        p.error = None;
        Ok(p.gen_)
    }

    fn release(&self, gen_: u64) {
        self.sh.finish_pair(gen_);
    }

    fn relay_url(&self) -> Result<String, NodeError> {
        self.sh.net().relay_url.ok_or(NodeError::NoRelay)
    }

    /// Starts an invite, or returns the running one (Settings may be reopened meanwhile).
    pub async fn invite(&self) -> Result<PairingInvite, NodeError> {
        if let Some(i) = self.running_invite() {
            return Ok(i);
        }
        if self.sh.membership().is_guest() {
            return Err(NodeError::Guest);
        }
        let url = self.relay_url()?;
        let gen_ = self.reserve(Pair::Starting)?;
        let mut host = match PairHost::start(&url, &self.sh.key, &self.sh.name(), PAIR_TTL).await {
            Ok(h) => h,
            Err(e) => {
                self.release(gen_);
                return Err(e.into());
            }
        };
        let code = host.code().to_string();
        let sh = self.sh.clone();
        // Inviting is set before the task can run: a task that ends at once returns to Idle and
        // nothing afterwards may overwrite that.
        let invite = PairingInvite {
            code,
            expires_at: now_secs() + PAIR_TTL.as_secs(),
        };
        {
            let mut p = self.sh.pair();
            if p.gen_ == gen_ {
                p.st = Pair::Inviting;
                p.invite = Some(invite.clone());
            }
        }
        let task = tokio::spawn(async move {
            host_flow(&sh, gen_, &mut host).await;
            sh.finish_pair(gen_);
        });
        self.store_abort(gen_, &task);
        Ok(invite)
    }

    /// The invite whose code is still waiting to be used.
    fn running_invite(&self) -> Option<PairingInvite> {
        let p = self.sh.pair();
        match p.st {
            Pair::Inviting => p.invite.clone(),
            _ => None,
        }
    }

    pub fn pairing_state(&self) -> PairingState {
        let p = self.sh.pair();
        let stage = match p.st {
            Pair::Idle => PairingStage::Idle,
            Pair::Starting | Pair::Inviting => PairingStage::Inviting,
            Pair::Joining => PairingStage::Joining,
            Pair::Pending { .. } => PairingStage::Confirm,
            Pair::Finishing => PairingStage::Finishing,
        };
        PairingState {
            stage,
            invite: p.invite.clone(),
            error: p.error.clone(),
        }
    }

    /// Ends the running invite or join (its code stops working). Idle: nothing to do.
    pub fn cancel_pairing(&self) {
        self.sh.cancel_pairing();
    }

    pub fn join(&self, code: &str, name: &str) -> Result<(), NodeError> {
        let code = PairingCode::parse(code).map_err(|_| NodeError::BadCode)?;
        // Adopting another network only works while this one has no members; refuse up front
        // instead of letting the host add a device that then never joins.
        if !self.sh.membership().members().is_empty() {
            return Err(NodeError::InNetwork);
        }
        let name: String = name.trim().chars().take(64).collect();
        let name = if name.is_empty() {
            self.sh.name()
        } else {
            name
        };
        let gen_ = self.reserve(Pair::Joining)?;
        let sh = self.sh.clone();
        let task = tokio::spawn(async move {
            join_flow(&sh, gen_, code, name).await;
            sh.finish_pair(gen_);
        });
        self.store_abort(gen_, &task);
        Ok(())
    }

    /// Remembers how to cancel the pairing task, unless it already finished.
    fn store_abort(&self, gen_: u64, task: &JoinHandle<()>) {
        let mut p = self.sh.pair();
        if p.gen_ == gen_ && !matches!(p.st, Pair::Idle) {
            p.abort = Some(task.abort_handle());
        }
    }

    // ------------------------------------------------------------ network

    pub fn network(&self) -> NetworkView {
        let s = self.sh.hub.settings();
        let m = self.sh.membership();
        let others = m.members().len();
        let relay_host = s.relay_url.as_deref().and_then(relay_host);
        let joined = s.relay_url.is_some() || others > 0;
        let name = joined.then(|| {
            s.network_name
                .clone()
                .or_else(|| relay_host.clone())
                .unwrap_or_else(|| "Network".into())
        });
        NetworkView {
            joined,
            name,
            relay_host,
            devices: u32::try_from(others + 1).unwrap_or(u32::MAX),
            removed_by: m.removed_by().map(str::to_owned),
            guest: m.is_guest(),
        }
    }

    /// Starts a network on `relay_url` (the relay code) with this device as its first member.
    pub async fn create_network(
        &self,
        relay_url: &str,
        name: &str,
    ) -> Result<NetworkView, NodeError> {
        if !self.sh.membership().members().is_empty() {
            return Err(NodeError::InNetwork);
        }
        let url = relay_url.trim();
        if url.is_empty() {
            return Err(NodeError::BadRelay);
        }
        let patch = octo_core::settings::SettingsPatch {
            relay_url: Some(url.to_string()),
            network_name: Some(name.to_string()),
            ..Default::default()
        };
        self.sh.hub.update_settings(patch).map_err(|e| match e {
            octo_core::CoreError::Settings(octo_core::settings::SettingsError::BadRelayUrl) => {
                NodeError::BadRelay
            }
            e => NodeError::Net(NetError::Relay(e.to_string())),
        })?;
        self.dismiss_removed()?;
        let _ = self.sh.cmd.send(Cmd::Reconfigure).await;
        Ok(self.network())
    }

    /// Leaves the network: ends any pairing, forgets members (new network and private keys),
    /// the relay and the network name. The other devices see this one go offline.
    /// The UI is in front again (phone unlocked, app resumed): a relay link that died
    /// meanwhile is found and replaced within seconds instead of after its timeouts.
    pub async fn wake(&self) {
        let pairing = self.sh.pair().waker.clone();
        if let Some(w) = pairing {
            w.wake();
        }
        let _ = self.sh.cmd.send(Cmd::Wake).await;
    }

    pub async fn leave(&self) -> Result<(), NodeError> {
        let peers = self.sh.leave_network(None)?;
        for p in peers {
            let _ = self.sh.cmd.send(Cmd::Reset(p, None)).await;
        }
        let _ = self.sh.cmd.send(Cmd::Reconfigure).await;
        Ok(())
    }

    /// Hides "Removed from the network by ..." in Settings.
    pub fn dismiss_removed(&self) -> Result<(), NodeError> {
        let mut g = self.sh.members.write().unwrap_or_else(|e| e.into_inner());
        if g.removed_by().is_some() {
            g.set_removed_by(None)?;
        }
        Ok(())
    }

    pub fn relay_status(&self) -> RelayStatus {
        let link = self
            .sh
            .link
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        RelayStatus {
            configured: self.sh.net().relay_url.is_some(),
            active: link.is_some(),
            online: link.as_ref().is_some_and(LinkStatus::online),
            error: link.and_then(|l| l.last_error()),
        }
    }

    /// One connection attempt to `url` (default: the configured relay), never touching this
    /// node's own link.
    pub async fn relay_check(&self, url: Option<String>) -> Result<RelayCheck, NodeError> {
        let url = match url {
            Some(u) => u,
            None => self.relay_url()?,
        };
        Ok(
            match octo_net::relay_client::probe(&url, Duration::from_secs(10)).await {
                Ok(()) => RelayCheck {
                    ok: true,
                    error: None,
                },
                Err(e) => RelayCheck {
                    ok: false,
                    error: Some(octo_net::relay_client::describe(&e)),
                },
            },
        )
    }

    pub fn pending(&self) -> Option<PairingPending> {
        match &self.sh.pair().st {
            Pair::Pending {
                sas,
                peer_name,
                peer_id,
                ..
            } => Some(PairingPending {
                sas: sas.clone(),
                peer_name: self.distinct_peer_name(peer_name, peer_id),
            }),
            _ => None,
        }
    }

    /// The other device's name on the numbers card, with its short id when this device or a
    /// member (other than itself) has the same name.
    fn distinct_peer_name(&self, name: &str, id: &NodeId) -> String {
        let m = self.sh.membership();
        let others = m
            .members()
            .iter()
            .filter(|x| x.node_id != *id)
            .map(|x| x.name.clone())
            .chain([self.sh.name()]);
        let mut all: Vec<(String, String)> = vec![(id.to_string(), name.to_owned())];
        all.extend(others.map(|n| (String::new(), n)));
        distinct_names(&mut all);
        all.swap_remove(0).1
    }

    /// `trust_private` is the host user's choice for the new device (ignored on the joiner);
    /// `allow_agents` is each side's choice for the other device.
    pub fn decide(
        &self,
        accept: bool,
        trust_private: bool,
        allow_agents: bool,
    ) -> Result<(), NodeError> {
        let mut p = self.sh.pair();
        let Pair::Pending { decide, .. } = &mut p.st else {
            return Err(NodeError::NoPending);
        };
        let tx = decide.take().ok_or(NodeError::NoPending)?;
        p.st = Pair::Finishing;
        let trust = if trust_private {
            Trust::Full
        } else {
            Trust::Public
        };
        tx.send((accept, trust, allow_agents))
            .map_err(|_| NodeError::NoPending)
    }
}

fn full_members(m: &Membership) -> Vec<NodeId> {
    m.members()
        .iter()
        .filter(|x| x.trust == Trust::Full)
        .map(|x| x.node_id)
        .collect()
}

/// Announcements of every member other than `peer`, each with the decision on record about it
/// (as at pairing). None from a guest: members take announcements only from full members.
fn member_catch_up(m: &Membership, peer: &NodeId) -> Vec<Vec<u8>> {
    if m.is_guest() {
        return Vec::new();
    }
    m.members()
        .iter()
        .filter(|x| x.node_id != *peer)
        .filter_map(|x| pairing::announcement_with(x, m.change_of(&x.node_id)).ok())
        .collect()
}

/// One open tunneled request to `peer` (head and response body); dropped when it ends.
/// The first one starts a watcher that pings the peer while any of them is open.
struct TunnelOpen {
    sh: Arc<Shared>,
    peer: NodeId,
}

impl TunnelOpen {
    fn new(sh: &Arc<Shared>, peer: NodeId) -> Self {
        let first = {
            let mut g = sh.tunnels.lock().unwrap_or_else(|e| e.into_inner());
            let n = g.entry(peer).or_insert(0);
            *n += 1;
            *n == 1
        };
        if first {
            let sh2 = sh.clone();
            sh.spawn(async move { watch_tunnels(&sh2, peer).await });
        }
        Self {
            sh: sh.clone(),
            peer,
        }
    }
}

impl Drop for TunnelOpen {
    fn drop(&mut self) {
        let mut g = self.sh.tunnels.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = g.get_mut(&self.peer) {
            *n = n.saturating_sub(1);
        }
    }
}

/// Pings `peer` while tunneled requests to it are open: the offline verdict resets its
/// session, which ends those requests (an event stream with its error event).
async fn watch_tunnels(sh: &Arc<Shared>, peer: NodeId) {
    loop {
        tokio::time::sleep(TUNNEL_PING_EVERY).await;
        {
            let mut g = sh.tunnels.lock().unwrap_or_else(|e| e.into_inner());
            if g.get(&peer).is_none_or(|n| *n == 0) {
                g.remove(&peer);
                return;
            }
        }
        start_ping(sh, peer);
    }
}

/// Starts a background ping unless one is already running for `peer`.
fn start_ping(sh: &Arc<Shared>, peer: NodeId) {
    if !claim(&sh.pinging, peer) {
        return;
    }
    sh.ping_started
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(peer, tokio::time::Instant::now());
    let sh2 = sh.clone();
    sh.spawn(async move {
        // A first miss of a member that was online is confirmed by the next ping at once, not
        // when the next list or tunnel tick comes: the verdict never depends on their cadence.
        while ping(&sh2, peer).await == Ping::Unsure {}
        sh2.pinging
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&peer);
    });
}

/// Keeps the `online` answers fresh while nobody asks: while the relay link is up, pings each
/// member when `ping_due` says so. Sleeps until the next one is due.
async fn liveness(sh: Arc<Shared>) {
    loop {
        let up = sh
            .link
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(LinkStatus::online);
        let now = tokio::time::Instant::now();
        let mut wake = now + LIVENESS_EVERY;
        if up {
            let known = sh.pings.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let started = sh
                .ping_started
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let heard = sh
                .pinged_by
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let running = sh.pinging.lock().unwrap_or_else(|e| e.into_inner()).clone();
            for mem in sh.membership().members() {
                let id = mem.node_id;
                if running.contains(&id) {
                    continue; // its end is not known yet: looked at again by `wake`
                }
                let online = known.get(&id).is_some_and(|p| p.0);
                let due = ping_due(
                    now,
                    online,
                    started.get(&id).copied(),
                    heard.get(&id).copied(),
                );
                if due <= now {
                    start_ping(&sh, id);
                } else {
                    wake = wake.min(due);
                }
            }
        }
        tokio::time::sleep_until(wake).await;
    }
}

/// When the next background ping to a member is due: `LIVENESS_EVERY` after our last ping to
/// an online member (`started`, from any caller), or `PEER_PING_GRACE` more after its last
/// answered ping to us (`heard`), whichever is later, so two peers do not both ping each other; `LIVENESS_OFFLINE_EVERY`
/// after our last ping to a member not online. Never pinged: at once.
fn ping_due(
    now: tokio::time::Instant,
    online: bool,
    started: Option<tokio::time::Instant>,
    heard: Option<tokio::time::Instant>,
) -> tokio::time::Instant {
    let Some(started) = started else {
        return now;
    };
    if !online {
        return started + LIVENESS_OFFLINE_EVERY;
    }
    let mine = started + LIVENESS_EVERY;
    heard.map_or(mine, |h| mine.max(h + LIVENESS_EVERY + PEER_PING_GRACE))
}

/// Opens a mux stream on the session behind `link`.
async fn open_stream(link: &Link) -> Result<Stream, NodeError> {
    let (tx, rx) = oneshot::channel();
    link.send(tx).await.map_err(|_| NodeError::Unreachable)?;
    match rx.await {
        Ok(Ok(s)) => Ok(s),
        _ => Err(NodeError::Unreachable),
    }
}

/// True when `peer` was not yet in the set (the caller now owns the slot).
fn claim(set: &Mutex<std::collections::HashSet<NodeId>>, peer: NodeId) -> bool {
    set.lock().unwrap_or_else(|e| e.into_inner()).insert(peer)
}

#[derive(Debug, PartialEq, Eq)]
enum Ping {
    Online,
    Offline,
    /// Missed once, still reported online: ping again to decide.
    Unsure,
}

/// One ping, `PING_TIMEOUT` at most once a session exists (opening the stream included, so
/// a session whose mux no longer moves counts as a miss instead of holding the ping).
async fn ping(sh: &Arc<Shared>, peer: NodeId) -> Ping {
    let Ok(link) = sh.ensure(peer).await else {
        sh.pings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(peer, (false, 0));
        return Ping::Offline;
    };
    let probe = async {
        let mut f = Framed::new(open_stream(&link).await.ok()?);
        f.send_head(&ReqHead {
            method: "PING".into(),
            uri: String::new(),
            headers: vec![],
        })
        .await
        .ok()?;
        f.finish().await.ok()?;
        let r: RespHead = f.read_head().await.ok()?;
        Some(r.status == 204)
    };
    let ok = matches!(
        tokio::time::timeout(PING_TIMEOUT, probe).await,
        Ok(Some(true))
    );
    let (online, reset) = {
        let mut g = sh.pings.lock().unwrap_or_else(|e| e.into_inner());
        let (online, reset, next) = ping_verdict(g.get(&peer).copied(), ok);
        g.insert(peer, next);
        (online, reset)
    };
    if reset {
        let _ = sh.cmd.send(Cmd::Reset(peer, Some(link))).await;
    }
    match (ok, online) {
        (true, _) => Ping::Online,
        (false, true) => Ping::Unsure,
        (false, false) => Ping::Offline,
    }
}

/// One missed ping keeps the previous answer (a slow mobile link, a busy peer) and the
/// session; the second miss in a row reports offline and starts a fresh session.
/// Returns (online, reset the session, new state).
fn ping_verdict(prev: Option<(bool, u32)>, ok: bool) -> (bool, bool, (bool, u32)) {
    if ok {
        return (true, false, (true, 0));
    }
    let (was, misses) = prev.unwrap_or((false, 0));
    let misses = misses + 1;
    if misses >= 2 || !was {
        (false, true, (false, misses))
    } else {
        (true, false, (true, misses))
    }
}

// ---------------------------------------------------------------- pairing flows

fn set_pending(
    sh: &Shared,
    gen_: u64,
    sas: &str,
    peer_name: &str,
    peer_id: NodeId,
    waker: LinkWaker,
) -> oneshot::Receiver<Decision> {
    let (tx, rx) = oneshot::channel();
    let mut p = sh.pair();
    if p.gen_ == gen_ {
        p.st = Pair::Pending {
            sas: sas.to_owned(),
            peer_name: peer_name.to_owned(),
            peer_id,
            decide: Some(tx),
        };
        p.waker = Some(waker);
    }
    rx
}

async fn host_flow(sh: &Arc<Shared>, gen_: u64, host: &mut PairHost) {
    let mut pending = match host.wait_peer().await {
        Ok(p) => p,
        Err(e) => return sh.fail_pair(gen_, pairing::describe(&e)),
    };
    pending.set_network_name(sh.hub.settings().network_name);
    pending.set_grace(sh.opts.pair_grace);
    let mut rx = set_pending(
        sh,
        gen_,
        pending.sas(),
        pending.peer_name(),
        pending.peer_node_id(),
        pending.waker(),
    );
    // While the user decides, the joiner may reject or vanish: that ends the card at once.
    let decision = tokio::select! {
        d = &mut rx => d.ok(),
        e = pending.watch() => return sh.fail_pair(gen_, pairing::describe(&e)),
    };
    let Some((true, trust, agents)) = decision else {
        pending.reject().await;
        return;
    };
    // The exchange waits on the network, so it runs on a detached copy; the result is merged
    // into the live membership under its lock (trust changes made meanwhile are not lost).
    // `accept` returns only once the joiner acknowledged that it saved the network.
    let scratch = sh.membership().detached();
    let mut member = match pending.accept(trust, &scratch).await {
        Ok(m) => m,
        Err(e) => return sh.fail_pair(gen_, pairing::describe(&e)),
    };
    member.agents = agents;
    let (before, change) = {
        let mut g = sh.members.write().unwrap_or_else(|e| e.into_inner());
        let before: Vec<NodeId> = g
            .members()
            .iter()
            .map(|x| x.node_id)
            .filter(|id| *id != member.node_id)
            .collect();
        if let Err(e) = g.put(member.clone()) {
            eprintln!("octo: pairing: saving the new member failed: {e}");
            drop(g);
            return sh.fail_pair(gen_, "Could not save the new device".into());
        }
        // The decision that added it: a device removed earlier comes back on every member.
        let change = g
            .record_local(
                sh.key.node_id(),
                &member.node_id,
                member.trust.into(),
                now_ms(),
            )
            .unwrap_or_else(|e| {
                eprintln!("octo: pairing: recording the new member failed: {e}");
                None
            });
        (before, change)
    };
    let _ = sh.cmd.send(Cmd::Reconfigure).await;
    let Ok(msg) = pairing::announcement_with(&member, change.as_ref()) else {
        return;
    };
    for id in before {
        let _ = sh.cmd.send(Cmd::Control(id, msg.clone())).await;
    }
}

async fn join_flow(sh: &Arc<Shared>, gen_: u64, code: PairingCode, name: String) {
    let mut jp = match pairing::join(&code, &sh.key, &name, PAIR_TTL).await {
        Ok(p) => p,
        Err(e) => return sh.fail_pair(gen_, pairing::describe(&e)),
    };
    jp.set_grace(sh.opts.pair_grace);
    let mut rx = set_pending(
        sh,
        gen_,
        jp.sas(),
        jp.host_name(),
        code.token.host,
        jp.waker(),
    );
    let decision = tokio::select! {
        d = &mut rx => d.ok(),
        e = jp.watch() => return sh.fail_pair(gen_, pairing::describe(&e)),
    };
    let Some((true, _, agents)) = decision else {
        jp.reject().await;
        return;
    };
    let mut scratch = sh.membership().detached();
    let welcomed = match jp.accept(&mut scratch).await {
        Ok(w) => w,
        Err(e) => return sh.fail_pair(gen_, pairing::describe(&e)),
    };
    let network_name = welcomed.network_name().map(str::to_owned);
    let adopted = {
        let mut g = sh.members.write().unwrap_or_else(|e| e.into_inner());
        match g.adopt_from(&scratch) {
            Ok(true) => {
                if let Err(e) = g.set_agents(&code.token.host, agents) {
                    eprintln!("octo: pairing: saving the agents permission failed: {e}");
                }
                Ok(())
            }
            Ok(false) => Err(pairing::IN_NETWORK.to_owned()),
            Err(e) => {
                eprintln!("octo: pairing: saving the network failed: {e}");
                Err("Could not save the network".to_owned())
            }
        }
    };
    if let Err(msg) = adopted {
        welcomed.abort().await;
        return sh.fail_pair(gen_, msg);
    }
    // The host stores this device only on the ack; one that cannot go out leaves the host
    // without it, so undo the adoption instead of keeping a one-sided network.
    if let Err(e) = welcomed.ack().await {
        let mut g = sh.members.write().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = g.reset() {
            eprintln!("octo: pairing: undoing the network failed: {e}");
        }
        drop(g);
        return sh.fail_pair(gen_, pairing::describe(&e));
    }
    // The network lives on the relay of the code (its URL carries the relay key): keep it, or
    // the new members stay unreachable until the relay is typed in. The host's name for the
    // network comes with it (none: the UI shows the relay host).
    let relay_changed = sh.net().relay_url.as_deref() != Some(code.relay_url.as_str());
    let patch = octo_core::settings::SettingsPatch {
        relay_url: relay_changed.then(|| code.relay_url.clone()),
        network_name: Some(network_name.unwrap_or_default()),
        ..Default::default()
    };
    if let Err(e) = sh.hub.update_settings(patch) {
        eprintln!("octo: pairing: saving the relay failed: {e}");
    }
    let _ = sh.cmd.send(Cmd::Reconfigure).await;
}

// ---------------------------------------------------------------- tunnel target side

/// The log line for a member's request this node refused or failed (4xx/5xx), so the serving
/// side shows why a remote panel stayed empty. The query (file paths) is left out.
fn tunnel_failure_line(method: &str, uri: &str, status: StatusCode) -> Option<String> {
    let path = uri.split('?').next().unwrap_or_default();
    (status.is_client_error() || status.is_server_error())
        .then(|| format!("octo: tunnel {method} {path}: {status}"))
}

fn reply(status: StatusCode, msg: &str) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({"error": msg}).to_string()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// Who is calling the local API through the dispatcher.
#[derive(Clone, Copy)]
enum Caller {
    /// This node itself (`/api/nodes/<own id>/...`): no trust restrictions.
    Local,
    Member {
        id: NodeId,
        trust: Trust,
        agents: bool,
    },
}

/// Runs a request against the local router (no TCP, no bearer token).
async fn dispatch(sh: &Shared, caller: Caller, head: ReqHead, body: Body) -> Response<Body> {
    // What the caller may do here; answered from the caller itself, never routed further.
    if head.method == "GET" && head.uri.split('?').next() == Some("/api/access") {
        let access = match caller {
            Caller::Local => AccessView {
                agents: true,
                private_files: true,
            },
            Caller::Member { trust, agents, .. } => AccessView {
                agents,
                private_files: trust == Trust::Full,
            },
        };
        let json = serde_json::to_vec(&access).unwrap_or_default();
        return Response::builder()
            .header("content-type", "application/json")
            .body(Body::from(json))
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }
    if !policy::path_allowed(&head.uri) {
        return reply(StatusCode::FORBIDDEN, "not available through the tunnel");
    }
    // A file upload goes on streaming (its space is in the path, checked below); any other
    // body is small and read whole for the checks.
    let (body, bytes) = if policy::is_upload(&head.method, &head.uri) {
        (body, Bytes::new())
    } else {
        match axum::body::to_bytes(body, MAX_BODY).await {
            Ok(b) => (Body::from(b.clone()), b),
            Err(_) => return reply(StatusCode::PAYLOAD_TOO_LARGE, "request body too large"),
        }
    };
    let trust = match caller {
        Caller::Local => Trust::Full,
        Caller::Member {
            id: peer,
            trust,
            agents,
        } => {
            // Fail closed: if the thread cannot be looked up, nothing is decided from a guess.
            let meta = match policy::thread_id(&head.uri) {
                Some(id) => {
                    let hub = sh.hub.clone();
                    let id = id.to_owned();
                    match tokio::task::spawn_blocking(move || hub.thread_meta(&id)).await {
                        Ok(Ok(m)) => m,
                        Ok(Err(e)) => {
                            eprintln!("octo: thread lookup failed: {e}");
                            return reply(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
                        }
                        Err(e) => {
                            eprintln!("octo: thread lookup task failed: {e}");
                            return reply(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
                        }
                    }
                }
                None => None,
            };
            let req = TunnelReq {
                method: &head.method,
                path: &head.uri,
                thread_space: meta.map(|m| m.0),
                thread_provider: meta.map(|m| m.1),
                body_private: policy::body_touches_private(&bytes),
                body_agents: policy::body_agent_fields(&bytes),
            };
            if !policy::tunnel_allows(trust, agents, &req) {
                return reply(StatusCode::FORBIDDEN, "not permitted through the tunnel");
            }
            let mut required_units = Vec::new();
            if let Some(unit_id) = policy::share_fetch_unit(&head.uri) {
                required_units.push(unit_id.to_owned());
            }
            if head.method == "POST" && policy::is_thread_messages(&head.uri) {
                let Some(units) = policy::message_share_units(&bytes) else {
                    return reply(StatusCode::FORBIDDEN, "not a member of this share");
                };
                required_units.extend(units);
            }
            if !required_units.is_empty() {
                let caller = peer.to_string();
                let peers = sh.peers();
                let ok = sh.shares().is_ok_and(|s| {
                    required_units
                        .iter()
                        .all(|u| s.is_effective_member(u, &caller, &peers))
                });
                if !ok {
                    return reply(StatusCode::FORBIDDEN, "not a member of this share");
                }
            }
            trust
        }
    };
    let filter_list = trust != Trust::Full
        && head.method == "GET"
        && head.uri.split('?').next() == Some("/api/threads");
    let Ok(method) = Method::from_bytes(head.method.as_bytes()) else {
        return reply(StatusCode::BAD_REQUEST, "bad method");
    };
    let mut b = Request::builder().method(method).uri(&head.uri);
    for (k, v) in &head.headers {
        if REQ_HEADERS.contains(&k.to_ascii_lowercase().as_str())
            && let (Ok(k), Ok(v)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            )
        {
            b = b.header(k, v);
        }
    }
    let Ok(req) = b.body(body) else {
        return reply(StatusCode::BAD_REQUEST, "bad request");
    };
    let Some(router) = sh.router.get() else {
        return reply(StatusCode::SERVICE_UNAVAILABLE, "not ready");
    };
    let resp = match router.clone().oneshot(req).await {
        Ok(r) => r,
        Err(never) => match never {},
    };
    if !filter_list || !resp.status().is_success() {
        return resp;
    }
    // Thread list for a public-trust member: private threads never leave this node.
    let (mut parts, body) = resp.into_parts();
    let filtered = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(b) => policy::filter_thread_list(&b),
        Err(_) => None,
    };
    match filtered {
        Some(out) => {
            parts.headers.remove("content-length");
            Response::from_parts(parts, Body::from(out))
        }
        None => reply(StatusCode::FORBIDDEN, "private space is not available"),
    }
}

async fn serve_stream(sh: Arc<Shared>, peer: NodeId, stream: Stream) {
    let mut f = Framed::new(stream);
    let Ok(head) = f.read_head::<ReqHead>().await else {
        return;
    };
    let Some(caller) = sh.caller_of(&peer) else {
        let _ = f.send_head(&respond_status(403)).await;
        let _ = f.finish().await;
        return;
    };
    if head.method == "PING" {
        if f.send_head(&respond_status(204)).await.is_ok() && f.finish().await.is_ok() {
            sh.pinged_by
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(peer, tokio::time::Instant::now());
        }
        return;
    }
    if policy::is_upload(&head.method, &head.uri) && !shares::is_share_route(&head.uri) {
        // The body streams into the handler while it arrives; the answer may go out first.
        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
        let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
        let w = f.writer();
        let pump = async {
            loop {
                match f.next_body().await {
                    Ok(Some(c)) => {
                        if tx.send(Ok(c.into())).await.is_err() {
                            return; // answered already
                        }
                    }
                    Ok(None) => return,
                    Err(_) => {
                        let cut = std::io::Error::other("upload cut off");
                        let _ = tx.send(Err(cut)).await;
                        return;
                    }
                }
            }
        };
        let answer = respond(&sh, peer, caller, head, body, &w);
        tokio::join!(pump, answer);
        return;
    }
    let mut body = Vec::new();
    loop {
        match f.next_body().await {
            Ok(Some(c)) => {
                if body.len() + c.len() > MAX_BODY {
                    let _ = f.send_head(&respond_status(413)).await;
                    let _ = f.finish().await;
                    return;
                }
                body.extend_from_slice(&c);
            }
            Ok(None) => break,
            Err(_) => return,
        }
    }
    let w = f.writer();
    respond(&sh, peer, caller, head, Body::from(body), &w).await;
}

fn respond_status(status: u16) -> RespHead {
    RespHead {
        status,
        headers: vec![],
    }
}

/// Runs a tunneled request here and writes the answer to the stream.
async fn respond(
    sh: &Arc<Shared>,
    peer: NodeId,
    caller: Caller,
    head: ReqHead,
    body: Body,
    f: &FramedWriter,
) {
    let was_full = matches!(
        caller,
        Caller::Member {
            trust: Trust::Full,
            ..
        }
    );
    let (method, uri) = (head.method.clone(), head.uri.clone());
    let resp = if shares::is_share_route(&head.uri) {
        shares::serve_share(sh, peer, &head).await
    } else {
        dispatch(sh, caller, head, body).await
    };
    if let Some(line) = tunnel_failure_line(&method, &uri, resp.status()) {
        eprintln!("{line}");
    }
    let out = RespHead {
        status: resp.status().as_u16(),
        headers: resp
            .headers()
            .iter()
            .filter(|(k, _)| RESP_HEADERS.contains(&k.as_str()))
            .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
            .collect(),
    };
    if f.send_head(&out).await.is_err() {
        return;
    }
    let mut data = resp.into_body().into_data_stream();
    while let Some(chunk) = data.next().await {
        // A response that may carry Private data (e.g. a private thread's event stream) stops
        // once the caller is taken out of Private or removed.
        if was_full && sh.trust_of(&peer) != Some(Trust::Full) {
            f.reset().await;
            return;
        }
        match chunk {
            Ok(c) => {
                if f.write(&c).await.is_err() {
                    return;
                }
            }
            Err(_) => {
                f.reset().await;
                return;
            }
        }
    }
    let _ = f.finish().await;
}

// ---------------------------------------------------------------- actor

const CONNECT_RETRY: Duration = Duration::from_secs(3);
/// How often peers with waiting requests and no session are dialled again. The relay drops a
/// session frame for a peer that is not on it yet (`ERR_PEER_UNAVAILABLE`, which does not name
/// the peer), so a request waits for a re-dial; `maybe_connect` keeps it to one per `CONNECT_RETRY`.
const REDIAL_EVERY: Duration = Duration::from_secs(1);
const PLAIN_MUX: u8 = 0;
const PLAIN_CTL: u8 = 1;

struct PeerEntry {
    in_tx: mpsc::Sender<Vec<u8>>,
    link: Link,
    task: AbortHandle,
}

/// Control messages waiting for a session with an offline peer. A newer message replaces an
/// older one of the same kind (a stale `private_key` is worthless once a newer one exists), so
/// the queue stays small however long the peer is away.
#[derive(Default)]
struct CtlQueue {
    q: HashMap<NodeId, Vec<(String, Vec<u8>)>>,
}

impl CtlQueue {
    /// Messages of one kind supersede each other; announcements and member decisions are keyed
    /// by the member too.
    fn key(bytes: &[u8]) -> String {
        let v: serde_json::Value = serde_json::from_slice(bytes).unwrap_or_default();
        let t = v.get("t").and_then(|t| t.as_str()).unwrap_or("");
        let member = v
            .pointer("/member/node_id")
            .or_else(|| v.get("node_id"))
            .or_else(|| v.get("unit"))
            .and_then(|m| m.as_str());
        match member {
            Some(m) => format!("{t}:{m}"),
            None => t.to_string(),
        }
    }

    fn push(&mut self, peer: NodeId, bytes: Vec<u8>) {
        let key = Self::key(&bytes);
        let list = self.q.entry(peer).or_default();
        match list.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = bytes,
            None => list.push((key, bytes)),
        }
    }

    fn take(&mut self, peer: &NodeId) -> Vec<Vec<u8>> {
        self.q
            .remove(peer)
            .unwrap_or_default()
            .into_iter()
            .map(|(_, b)| b)
            .collect()
    }

    fn clear(&mut self, peer: &NodeId) {
        self.q.remove(peer);
    }

    /// Drops queued share messages for `peer` (it left Private: nothing about units may reach
    /// it any more, except the notices sent after this).
    fn clear_shares(&mut self, peer: &NodeId) {
        if let Some(list) = self.q.get_mut(peer) {
            list.retain(|(k, _)| !k.starts_with("share_"));
        }
    }

    fn peers(&self) -> impl Iterator<Item = &NodeId> {
        self.q.keys()
    }
}

struct Actor {
    sh: Arc<Shared>,
    sessions: Sessions,
    relay: Option<RelayHandle>,
    current: Option<(String, [u8; 32])>,
    peers: HashMap<NodeId, PeerEntry>,
    waiters: HashMap<NodeId, Vec<oneshot::Sender<Result<Link, NetError>>>>,
    ctl: CtlQueue,
    connecting: HashMap<NodeId, Instant>,
    out_tx: mpsc::Sender<(NodeId, Vec<u8>)>,
}

async fn next_event(r: &mut Option<RelayHandle>) -> Option<Event> {
    match r {
        Some(h) => h.recv().await,
        None => std::future::pending().await,
    }
}

async fn run(sh: Arc<Shared>, sessions: Sessions, mut cmd_rx: mpsc::Receiver<Cmd>) {
    let (out_tx, mut out_rx) = mpsc::channel::<(NodeId, Vec<u8>)>(256);
    let mut net_rx = sh.hub.watch_net();
    let mut a = Actor {
        sh,
        sessions,
        relay: None,
        current: None,
        peers: HashMap::new(),
        waiters: HashMap::new(),
        ctl: CtlQueue::default(),
        connecting: HashMap::new(),
        out_tx,
    };
    a.reconfigure();
    a.check_own_name().await;
    let mut net_open = true;
    let mut periodic = tokio::time::interval(SYNC_EVERY);
    periodic.tick().await;
    let mut redial = tokio::time::interval(REDIAL_EVERY);
    redial.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            ev = next_event(&mut a.relay) => match ev {
                Some(Event::Frame { from, payload }) => a.on_frame(from, payload).await,
                Some(Event::Connected) => a.on_connected().await,
                Some(_) => {}
                None => a.relay = None,
            },
            cmd = cmd_rx.recv() => match cmd {
                Some(c) => a.on_cmd(c).await,
                None => return,
            },
            Some((peer, plain)) = out_rx.recv() => a.send_plain(peer, &plain).await,
            _ = redial.tick() => a.redial().await,
            _ = periodic.tick() => {
                let online: Vec<NodeId> = a.peers.keys().copied().collect();
                for p in online {
                    trigger_sync(&a.sh, p);
                    trigger_public(&a.sh, p);
                }
                a.remind_guests().await;
            }
            r = net_rx.changed(), if net_open => {
                if r.is_err() {
                    net_open = false
                } else {
                    a.reconfigure();
                    a.check_own_name().await;
                    // Auto-sync may have just been turned on: pull from who is online now.
                    for p in a.peers.keys().copied() {
                        trigger_public(&a.sh, p);
                    }
                }
            }
        }
    }
}

impl Actor {
    fn reconfigure(&mut self) {
        let net = self.sh.net();
        let m = self.sh.membership();
        // Removed members keep the link up too: they are told when they connect.
        let want = net
            .relay_url
            .filter(|_| !m.members().is_empty() || !m.removed().is_empty())
            .map(|u| (u, m.network_id()));
        if want == self.current {
            return;
        }
        for (_, p) in self.peers.drain() {
            p.task.abort();
        }
        self.waiters.clear();
        self.connecting.clear();
        self.relay = None;
        self.current = want.clone();
        if let Ok(s) = Sessions::with_store(self.sh.key.clone(), &self.sh.ts_path) {
            self.sessions = s;
        }
        if let Some((url, network_id)) = want {
            self.relay = Some(RelayHandle::connect(RelayClientConfig {
                url,
                key: self.sh.key.clone(),
                network_id,
                backoff_base: Duration::from_millis(250),
                backoff_max: Duration::from_secs(10),
            }));
        }
        *self.sh.link.lock().unwrap_or_else(|e| e.into_inner()) =
            self.relay.as_ref().map(RelayHandle::status);
    }

    async fn send(&self, to: NodeId, frame: Vec<u8>) {
        if let Some(r) = &self.relay {
            let _ = r.send(to, frame).await;
        }
    }

    async fn send_plain(&mut self, peer: NodeId, plain: &[u8]) {
        if let Ok(f) = self.sessions.encrypt(peer, plain) {
            self.send(peer, f).await;
        }
    }

    async fn start_connect(&mut self, peer: NodeId) {
        let connect = {
            let m = self.sh.members.read().unwrap_or_else(|e| e.into_inner());
            self.sessions.connect(&m, peer)
        };
        if let Ok(f) = connect {
            self.connecting.insert(peer, Instant::now());
            self.send(peer, f).await;
        }
    }

    async fn on_connected(&mut self) {
        for p in full_members(&self.sh.membership()) {
            trigger_sync(&self.sh, p);
        }
        let want: Vec<NodeId> = self
            .waiters
            .keys()
            .chain(self.ctl.peers())
            .filter(|p| !self.sessions.is_established(p))
            .copied()
            .collect();
        for p in want {
            self.start_connect(p).await;
        }
    }

    async fn on_cmd(&mut self, c: Cmd) {
        match c {
            Cmd::Reconfigure => self.reconfigure(),
            Cmd::Wake => {
                if let Some(r) = &self.relay {
                    r.wake();
                }
            }
            Cmd::Reset(peer, link) => {
                if let (Some(l), Some(p)) = (&link, self.peers.get(&peer))
                    && !p.link.same_channel(l)
                {
                    return;
                }
                if link.is_none() {
                    // Removed member: nothing queued for it, no session or replay state kept.
                    self.ctl.clear(&peer);
                    if let Err(e) = self.sessions.forget(&peer) {
                        eprintln!("octo: forgetting session state failed: {e}");
                    }
                }
                self.drop_peer(&peer);
            }
            Cmd::Ensure(peer, reply) => {
                if let (Some(p), true) =
                    (self.peers.get(&peer), self.sessions.is_established(&peer))
                {
                    let _ = reply.send(Ok(p.link.clone()));
                    return;
                }
                if self.relay.is_none() || !self.sh.is_member(&peer) {
                    let _ = reply.send(Err(NetError::Offline));
                    return;
                }
                let w = self.waiters.entry(peer).or_default();
                w.retain(|s| !s.is_closed());
                w.push(reply);
                self.maybe_connect(peer).await;
            }
            Cmd::Hint => {
                let units: Vec<String> = self
                    .sh
                    .hint_units
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .drain()
                    .collect();
                // Members offline now pull when their session opens.
                for (p, msg) in shares::hint_targets(&self.sh, &units) {
                    if self.sessions.is_established(&p) {
                        self.send_ctl(p, &msg).await;
                    }
                }
            }
            Cmd::Downgraded(peer) => self.ctl.clear_shares(&peer),
            Cmd::Removed(peer) => {
                self.ctl.clear(&peer);
                if self.sessions.is_established(&peer) {
                    self.tell_removed(peer).await;
                } else {
                    // Told once the session is up (`open_peer`), now or when it connects.
                    self.drop_peer(&peer);
                    self.maybe_connect(peer).await;
                }
            }
            Cmd::Control(peer, bytes) => {
                if self.relay.is_none() || !self.sh.is_member(&peer) {
                    return;
                }
                if self.sessions.is_established(&peer) {
                    self.send_ctl(peer, &bytes).await;
                } else {
                    self.ctl.push(peer, bytes);
                    self.maybe_connect(peer).await;
                }
            }
        }
    }

    /// Ends the session and the mux of `peer`.
    fn drop_peer(&mut self, peer: &NodeId) {
        self.sessions.reset(peer);
        if let Some(p) = self.peers.remove(peer) {
            p.task.abort();
        }
        self.connecting.remove(peer);
    }

    async fn maybe_connect(&mut self, peer: NodeId) {
        let stale = self
            .connecting
            .get(&peer)
            .is_none_or(|t| t.elapsed() > CONNECT_RETRY);
        if stale && self.relay.as_ref().is_some_and(|r| r.is_online()) {
            self.start_connect(peer).await;
        }
    }

    /// Dials again every peer a request is still waiting for (waiters that gave up are
    /// dropped), so a peer that joins the relay later is reached well before `connect_timeout`.
    async fn redial(&mut self) {
        self.waiters.retain(|_, w| {
            w.retain(|s| !s.is_closed());
            !w.is_empty()
        });
        let want: Vec<NodeId> = self
            .waiters
            .keys()
            .filter(|p| !self.sessions.is_established(p))
            .copied()
            .collect();
        for p in want {
            self.maybe_connect(p).await;
        }
    }

    async fn send_ctl(&mut self, peer: NodeId, bytes: &[u8]) {
        let plain = [&[PLAIN_CTL][..], bytes].concat();
        self.send_plain(peer, &plain).await;
    }

    async fn on_frame(&mut self, from: NodeId, payload: Vec<u8>) {
        // Under the read lock only for the (synchronous) handling, never across an await.
        let handled = {
            let m = self.sh.members.read().unwrap_or_else(|e| e.into_inner());
            self.sessions.handle(&m, from, &payload)
        };
        match handled {
            Ok(Handled::Reply(f)) => {
                self.send(from, f).await;
                self.open_peer(from).await;
            }
            Ok(Handled::Established) => self.open_peer(from).await,
            // Frames lost on the way (a relay that refused one as busy) leave holes in the
            // streams: their data would arrive cut or they would wait forever. Start over, so
            // requests fail cleanly and are sent again on a fresh session.
            Ok(Handled::Data(_)) if self.sessions.take_gap(&from) => {
                eprintln!("octo: frames from a peer were lost on the way, resetting its session");
                self.drop_peer(&from);
            }
            Ok(Handled::Data(d)) => match d.split_first() {
                Some((&PLAIN_MUX, rest)) => {
                    // Waits for room (the mux reader never blocks): a frame is never dropped.
                    let in_tx = self.peers.get(&from).map(|p| p.in_tx.clone());
                    if let Some(in_tx) = in_tx
                        && in_tx.send(rest.to_vec()).await.is_err()
                    {
                        self.drop_peer(&from); // its mux is gone
                    }
                }
                Some((&PLAIN_CTL, rest)) => self.on_ctl(from, rest).await,
                _ => {}
            },
            Ok(Handled::Ignored) => {}
            Ok(Handled::Rehandshake(f)) => {
                if let Some(p) = self.peers.remove(&from) {
                    p.task.abort();
                }
                self.send(from, f).await;
            }
            Err(_) => {}
        }
    }

    async fn on_ctl(&mut self, from: NodeId, bytes: &[u8]) {
        let Ok(msg) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            return; // not a control message
        };
        let full = self.sh.trust_of(&from) == Some(Trust::Full);
        match msg.get("t").and_then(|t| t.as_str()) {
            Some("share_hint") => {
                if full {
                    trigger_sync(&self.sh, from);
                }
            }
            Some("share_log" | "share_key") => {
                let _ = self.sh.share_tx.send(ShareMsg::Ctl(from, bytes.to_vec()));
            }
            _ => {
                let applied = {
                    let mut g = self.sh.members.write().unwrap_or_else(|e| e.into_inner());
                    pairing::handle_control(&mut g, &from, bytes)
                };
                let Ok(applied) = applied else {
                    return; // not for us (unknown kind, or a sender that is not a member)
                };
                if let Some(by) = applied.removed_by {
                    return self.on_removed(from, by);
                }
                self.on_changes(&applied.changed);
            }
        }
    }

    /// Each online guest hears the decision about itself again (it got it when the decision
    /// was made, `set_trust`; this catches up one that missed it, e.g. across a restart of the
    /// device that made it). Full members get it in the log on session open.
    async fn remind_guests(&mut self) {
        let m = self.sh.membership();
        let msgs: Vec<(NodeId, Vec<u8>)> = self
            .peers
            .keys()
            .filter(|p| m.trust_of(p) == Some(Trust::Public))
            .filter_map(|p| Some((*p, pairing::state_message(m.change_of(p)?).ok()?)))
            .collect();
        for (p, msg) in msgs {
            if self.sessions.is_established(&p) {
                self.send_ctl(p, &msg).await;
            }
        }
    }

    /// This device's name changed (settings): every member is told, now or when its session
    /// opens (`open_peer` sends it again, so members offline now catch up).
    async fn check_own_name(&mut self) {
        let name = self.sh.name();
        if !octo_net::membership::valid_display_name(&name) {
            return;
        }
        let changed = {
            let mut g = self.sh.members.write().unwrap_or_else(|e| e.into_inner());
            g.set_own_name(&name, now_ms())
        };
        let ts = match changed {
            Ok(Some(ts)) => ts,
            Ok(None) => return,
            Err(e) => return eprintln!("octo: saving the device name failed: {e}"),
        };
        let Ok(msg) = pairing::name_message(&name, ts) else {
            return;
        };
        let to: Vec<NodeId> = self
            .sh
            .membership()
            .members()
            .iter()
            .map(|m| m.node_id)
            .collect();
        for p in to {
            if self.sessions.is_established(&p) {
                self.send_ctl(p, &msg).await;
            } else if self.relay.is_some() {
                self.ctl.push(p, msg.clone());
                self.maybe_connect(p).await;
            }
        }
    }

    /// Member decisions received from another device take effect here. Every request checks
    /// trust when it arrives and open responses stop once the caller is no longer full
    /// (`serve_stream`); a device out of Private is also taken out of the share units.
    fn on_changes(&mut self, changed: &[(NodeId, MemberState)]) {
        let mut removed = false;
        for (id, state) in changed {
            match state {
                MemberState::Public => {
                    self.ctl.clear_shares(id);
                    let _ = self.sh.share_tx.send(ShareMsg::TrustLost(*id));
                }
                MemberState::Removed => {
                    self.ctl.clear(id);
                    self.drop_peer(id);
                    removed = true;
                    let _ = self.sh.share_tx.send(ShareMsg::TrustLost(*id));
                }
                MemberState::Full => trigger_sync(&self.sh, *id),
            }
        }
        if removed {
            self.reconfigure();
        }
    }

    /// A full member told this device that `by` removed it: leave the network and keep the
    /// remover's name for Settings.
    fn on_removed(&mut self, from: NodeId, by: NodeId) {
        let name = {
            let g = self.sh.members.read().unwrap_or_else(|e| e.into_inner());
            g.get(&by).or_else(|| g.get(&from)).map(|m| m.name.clone())
        };
        let name = name.unwrap_or_else(|| "another device".into());
        eprintln!("octo: removed from the network by {name}");
        match self.sh.leave_network(Some(name)) {
            Ok(peers) => {
                for p in peers {
                    self.ctl.clear(&p);
                    if let Err(e) = self.sessions.forget(&p) {
                        eprintln!("octo: forgetting session state failed: {e}");
                    }
                    self.drop_peer(&p);
                }
            }
            Err(e) => eprintln!("octo: leaving the network failed: {e}"),
        }
        self.reconfigure();
    }

    /// `peer` was removed: send it the `removed` notice over the session that is up, then end
    /// the session. Nothing else is ever sent to it.
    async fn tell_removed(&mut self, peer: NodeId) {
        let by = {
            let g = self.sh.members.read().unwrap_or_else(|e| e.into_inner());
            g.change_of(&peer)
                .filter(|c| c.state == MemberState::Removed)
                .map(|c| c.by)
        };
        if let Some(by) = by
            && let Ok(msg) = pairing::removed_message(&by)
        {
            self.send_ctl(peer, &msg).await;
        }
        self.drop_peer(&peer);
    }

    /// A fresh session replaces the mux (and with it every stream) of the peer.
    async fn open_peer(&mut self, peer: NodeId) {
        self.connecting.remove(&peer);
        if let Some(old) = self.peers.remove(&peer) {
            old.task.abort();
        }
        if !self.sh.is_member(&peer) {
            // A removed member: the session exists only to tell it so.
            return self.tell_removed(peer).await;
        }
        let (mux_out_tx, mux_out_rx) = mpsc::channel(64);
        let (in_tx, in_rx) = mpsc::channel(4096);
        let (open_tx, open_rx) = mpsc::channel(16);
        let initiator = self.sh.key.node_id() < peer;
        let mux = Mux::new(mux_out_tx, in_rx, initiator);
        let task = self.sh.spawn(peer_task(
            self.sh.clone(),
            peer,
            mux,
            mux_out_rx,
            open_rx,
            self.out_tx.clone(),
        ));
        for w in self.waiters.remove(&peer).unwrap_or_default() {
            let _ = w.send(Ok(open_tx.clone()));
        }
        self.peers.insert(
            peer,
            PeerEntry {
                in_tx,
                link: open_tx,
                task,
            },
        );
        // Every member hears this device's current name when a session opens (catch-up).
        let own = self
            .sh
            .membership()
            .own_name()
            .and_then(|(n, ts)| pairing::name_message(n, ts).ok());
        if let Some(msg) = own {
            self.send_ctl(peer, &msg).await;
        }
        // Every member this device knows, so a peer that missed an announcement (offline, or
        // queued here and lost on a restart) catches up. Known members change nothing there.
        for m in member_catch_up(&self.sh.membership(), &peer) {
            self.send_ctl(peer, &m).await;
        }
        let full = self.sh.trust_of(&peer) == Some(Trust::Full);
        if full {
            // Catch-up first: the decision log goes out before any queued key, so a member
            // never holds a key without the downgrades and removals that led to it.
            let log = pairing::log_messages(self.sh.membership().changes()).unwrap_or_default();
            for m in log {
                self.send_ctl(peer, &m).await;
            }
        }
        for c in self.ctl.take(&peer) {
            self.send_ctl(peer, &c).await;
        }
        // Share units: logs the peer has a record in, then the keys it should hold.
        for m in shares::catch_up(&self.sh, &peer) {
            self.send_ctl(peer, &m).await;
        }
        trigger_public(&self.sh, peer);
        if full {
            trigger_sync(&self.sh, peer);
        }
    }
}

async fn peer_task(
    sh: Arc<Shared>,
    peer: NodeId,
    mut mux: Mux,
    mut mux_out: mpsc::Receiver<Vec<u8>>,
    mut open_rx: mpsc::Receiver<OpenReq>,
    out: mpsc::Sender<(NodeId, Vec<u8>)>,
) {
    loop {
        tokio::select! {
            Some(f) = mux_out.recv() => {
                let plain = [&[PLAIN_MUX][..], &f].concat();
                if out.send((peer, plain)).await.is_err() {
                    return;
                }
            }
            s = mux.accept() => match s {
                Some(s) => {
                    sh.spawn(serve_stream(sh.clone(), peer, s));
                }
                None => return,
            },
            Some(req) = open_rx.recv() => {
                let _ = req.send(mux.open().await);
            }
        }
    }
}

// ---------------------------------------------------------------- share pulls

const SYNC_EVERY: Duration = Duration::from_secs(60);
const HINT_DEBOUNCE: Duration = Duration::from_secs(1);
const MAX_MANIFEST: usize = 32 * 1024 * 1024;
const SYNC_RETRIES: u32 = 6;
const CHUNK_TIMEOUT: Duration = Duration::from_secs(10);

async fn debounce_hints(sh: Arc<Shared>) {
    loop {
        sh.hint.notified().await;
        tokio::time::sleep(HINT_DEBOUNCE).await;
        let _ = sh.cmd.send(Cmd::Hint).await;
    }
}

/// Starts a share pull from `peer` (full members only) unless one is running; then it runs
/// once more.
fn trigger_sync(sh: &Arc<Shared>, peer: NodeId) {
    if sh.trust_of(&peer) != Some(Trust::Full) {
        return;
    }
    {
        let mut g = sh.sync.lock().unwrap_or_else(|e| e.into_inner());
        let slot = g.entry(peer).or_default();
        if slot.running {
            slot.dirty = true;
            return;
        }
        slot.running = true;
    }
    let sh2 = sh.clone();
    sh.spawn(async move {
        let sh = sh2;
        let mut failures = 0u32;
        loop {
            let ok = shares::shares_once(&sh, peer).await.is_some();
            // A failed run (session churn, peer restarting) is retried with backoff.
            let retry = !ok && failures < SYNC_RETRIES;
            if retry {
                tokio::time::sleep(Duration::from_secs(1 << failures.min(4))).await;
                failures += 1;
            } else {
                failures = 0;
            }
            let mut g = sh.sync.lock().unwrap_or_else(|e| e.into_inner());
            let slot = g.entry(peer).or_default();
            let full = sh.trust_of(&peer) == Some(Trust::Full);
            if full && (retry || slot.dirty) {
                slot.dirty = false;
            } else {
                *slot = SyncSlot::default();
                return;
            }
        }
    });
}

// ---------------------------------------------------------------- public files auto-sync

/// What a public file listing entry needs to say for a pull.
#[derive(serde::Deserialize)]
struct RemoteEntry {
    path: String,
    kind: octo_core::files::FileKind,
}

/// Pulls Public files `peer` has and this device lacks, when auto-sync is on. Additive only:
/// nothing here is overwritten or deleted (Delete and Rename in the UI act on every device).
fn trigger_public(sh: &Arc<Shared>, peer: NodeId) {
    if !sh.net().public_sync {
        return;
    }
    if !sh
        .public_pulls
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(peer)
    {
        return; // one is running
    }
    let sh2 = sh.clone();
    sh.spawn(async move {
        public_once(&sh2, peer).await;
        sh2.public_pulls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&peer);
    });
}

async fn public_once(sh: &Arc<Shared>, peer: NodeId) {
    use octo_core::files::FileKind;
    use octo_core::storage::Space;
    if sh.hub.files().public_moving() {
        return; // paused: the next round after the move fetches into the new folder
    }
    let Some(list) = peer_get(sh, peer, "/api/files/public", MAX_MANIFEST).await else {
        return;
    };
    let Ok(remote) = serde_json::from_slice::<Vec<RemoteEntry>>(&list) else {
        return;
    };
    let files = sh.hub.files().clone();
    let Ok(Ok(local)) = tokio::task::spawn_blocking(move || files.list(Space::Public)).await else {
        return;
    };
    let have: std::collections::HashSet<String> = local.into_iter().map(|e| e.path).collect();
    let (_keep, cancel) = pull::no_cancel();
    for e in remote {
        // a peer on an older version may list the temp files of its own move
        let temp = e
            .path
            .split('/')
            .any(|c| c.starts_with(octo_core::files::root::PART_PREFIX));
        if temp || e.kind != FileKind::File || have.contains(&e.path) {
            continue;
        }
        if !sh.net().public_sync || sh.hub.files().public_moving() {
            return; // turned off or moving meanwhile
        }
        // Re-checked right before pulling, and the pull only creates (never replaces): a
        // file put here meanwhile is kept.
        let files = sh.hub.files().clone();
        let path = e.path.clone();
        if let Ok(Ok(_)) =
            tokio::task::spawn_blocking(move || files.size(Space::Public, &path)).await
        {
            continue;
        }
        let uri = pull::content_uri(Space::Public, &e.path);
        let progress = pull::Progress::default();
        let res = pull::pull_file(
            sh,
            peer,
            &uri,
            Space::Public,
            &e.path,
            &progress,
            cancel.clone(),
        )
        .await;
        match res {
            Ok(_) => {}
            Err(pull::PullError::Offline { .. }) => return,
            // a move started meanwhile, or the folder is gone (an unplugged drive)
            Err(pull::PullError::Files(FilesError::Moving | FilesError::Unavailable)) => return,
            // A folder or file of that name here is a lasting conflict, and a full disk
            // is reported by the UI: not worth a log line a minute.
            Err(pull::PullError::Files(
                FilesError::NotDir
                | FilesError::IsDir
                | FilesError::Exists
                | FilesError::NoSpace { .. },
            )) => {}
            Err(err) => eprintln!("octo: public sync from {peer}: {:?}: {err:?}", e.path),
        }
    }
}

/// GET `uri` on `peer` through the tunnel; the body is capped at `cap` bytes. `None` unless 200.
async fn peer_get(sh: &Arc<Shared>, peer: NodeId, uri: &str, cap: usize) -> Option<Vec<u8>> {
    let (stream, link) = sh.open(peer).await.ok()?;
    let r = read_response(stream, uri, cap).await;
    if matches!(r, Err(true)) {
        let _ = sh.cmd.send(Cmd::Reset(peer, Some(link))).await;
    }
    r.ok()
}

/// `Err(true)` = transport failure (the session may be dead), `Err(false)` = refused or too big.
async fn read_response(stream: Stream, uri: &str, cap: usize) -> Result<Vec<u8>, bool> {
    let mut f = Framed::new(stream);
    let head = ReqHead {
        method: "GET".into(),
        uri: uri.into(),
        headers: vec![],
    };
    f.send_head(&head).await.map_err(|_| true)?;
    f.finish().await.map_err(|_| true)?;
    let resp: RespHead = tokio::time::timeout(HEAD_TIMEOUT, f.read_head())
        .await
        .map_err(|_| true)?
        .map_err(|_| true)?;
    if resp.status != 200 {
        return Err(false);
    }
    let mut out = Vec::new();
    while let Some(c) = tokio::time::timeout(CHUNK_TIMEOUT, f.next_body())
        .await
        .map_err(|_| true)?
        .map_err(|_| true)?
    {
        out.extend_from_slice(&c);
        if out.len() > cap {
            return Err(false);
        }
    }
    Ok(out)
}

/// Host of a relay URL, for naming the network.
fn relay_host(url: &str) -> Option<String> {
    url::Url::parse(url).ok()?.host_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use octo_net::identity::NodeKey;

    fn id() -> NodeId {
        NodeKey::generate().node_id()
    }

    fn msg(t: &str, extra: &str) -> Vec<u8> {
        format!(r#"{{"t":"{t}"{extra}}}"#).into_bytes()
    }

    #[test]
    fn refused_tunnel_requests_are_logged_without_the_query() {
        let ok = StatusCode::OK;
        let forbidden = StatusCode::FORBIDDEN;
        println!("[Step 1/2] success: nothing logged");
        assert_eq!(
            tunnel_failure_line("GET", "/api/threads/t1/context", ok),
            None
        );
        println!("[Step 2/2] refusal: method, path and status; the query stays out");
        assert_eq!(
            tunnel_failure_line("GET", "/api/files/public/content?path=a/b.txt", forbidden)
                .as_deref(),
            Some("octo: tunnel GET /api/files/public/content: 403 Forbidden")
        );
    }

    #[test]
    fn background_ping_is_deferred_while_the_peer_pings_us() {
        let t0 = tokio::time::Instant::now();
        let s = Duration::from_secs;
        println!("[Step 1/3] never pinged: due at once");
        assert_eq!(ping_due(t0, true, None, None), t0);
        println!("[Step 2/3] our last ping 3 s ago, the peer's ping 1 s ago: skipped");
        let h = t0 + s(2);
        let due = ping_due(t0 + s(3), true, Some(t0), Some(h));
        assert!(due > t0 + s(3), "skipped while the peer pinged us recently");
        // The peer pings every LIVENESS_EVERY: its next ping arrives before ours is due, so
        // only one of the two keeps pinging.
        assert!(ping_due(h + LIVENESS_EVERY, true, Some(t0), Some(h)) > h + LIVENESS_EVERY);
        // Peer silent since then: due a little over one interval after its last ping, which
        // keeps a stop under the R1 bound (this plus two ping timeouts < 15 s).
        let due = ping_due(t0 + s(5), true, Some(t0), Some(h));
        assert!(due - h + 2 * PING_TIMEOUT < s(15), "{:?}", due - h);
        println!("[Step 3/3] a member not online is not deferred by its pings");
        assert_eq!(ping_due(t0, false, Some(t0), Some(t0 + s(20))), t0 + s(30));
    }

    #[test]
    fn one_slow_ping_is_forgiven_two_are_not() {
        // A device that answered stays online through one miss; the session is kept.
        assert_eq!(
            ping_verdict(Some((true, 0)), false),
            (true, false, (true, 1))
        );
        // The second miss in a row: offline, fresh session.
        assert_eq!(
            ping_verdict(Some((true, 1)), false),
            (false, true, (false, 2))
        );
        // Never answered yet: a miss is offline right away.
        assert_eq!(ping_verdict(None, false), (false, true, (false, 1)));
        // An answer clears everything.
        assert_eq!(
            ping_verdict(Some((false, 5)), true),
            (true, false, (true, 0))
        );
    }

    #[test]
    fn a_peer_is_pinged_by_one_task_at_a_time() {
        let set = Mutex::new(std::collections::HashSet::new());
        let peer = id();
        assert!(claim(&set, peer));
        assert!(!claim(&set, peer), "second ping must not stack");
        assert!(claim(&set, id()), "another peer is independent");
        set.lock().unwrap().clear();
        assert!(claim(&set, peer));
    }

    #[test]
    fn ctl_queue_keeps_only_the_latest_per_type() {
        let (a, b) = (id(), id());
        let mut q = CtlQueue::default();
        q.push(a, msg("private_key", r#","epoch":1"#));
        q.push(a, msg("private_key", r#","epoch":2"#));
        q.push(a, msg("private_key", r#","epoch":3"#));
        q.push(b, msg("private_key", r#","epoch":9"#));
        let got = q.take(&a);
        assert_eq!(got, vec![msg("private_key", r#","epoch":3"#)]);
        assert!(q.take(&a).is_empty());
        // Announcements about different members are different messages.
        q.push(a, msg("member_added", r#","member":{"node_id":"x"}"#));
        q.push(a, msg("member_added", r#","member":{"node_id":"y"}"#));
        q.push(a, msg("member_added", r#","member":{"node_id":"x","n":2}"#));
        assert_eq!(q.take(&a).len(), 2);
        // Removal clears the peer's queue.
        q.clear(&b);
        assert!(q.take(&b).is_empty());
    }

    #[test]
    fn a_downgrade_drops_only_the_queued_share_messages() {
        let a = id();
        let mut q = CtlQueue::default();
        q.push(a, msg("share_log", r#","unit":"u1""#));
        q.push(a, msg("share_key", r#","unit":"u1""#));
        q.push(a, msg("share_log", r#","unit":"u2""#));
        q.push(a, msg("member_name", r#","name":"x""#));
        q.clear_shares(&a);
        assert_eq!(q.take(&a), vec![msg("member_name", r#","name":"x""#)]);
        // queued per unit: two units are two messages
        q.push(a, msg("share_log", r#","unit":"u1""#));
        q.push(a, msg("share_log", r#","unit":"u2""#));
        assert_eq!(q.take(&a).len(), 2);
    }
}
