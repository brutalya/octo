//! The node service: identity, membership, relay link, IK sessions, stream muxes and the
//! pairing state machine. One actor task owns the relay handle and the sessions; HTTP handlers
//! talk to it through commands. Tunneled requests are dispatched into the local router in-process.
mod actor;
mod files;
mod liveness;
mod master;
mod pairing_flow;
mod port_stream;
mod pull;
mod recover;
mod restore;
mod shares;
mod sync;
mod transfers;
mod tunnel_client;
mod tunnel_server;
mod vault;

pub use restore::RemovedPick;
pub use transfers::{FetchRequest, TransferState, TransferView};

use actor::run;
use liveness::{TunnelOpen, liveness, open_stream, start_ping};
use sync::{CHUNK_TIMEOUT, MAX_MANIFEST, SYNC_EVERY, debounce_hints, peer_get, trigger_sync};
use tunnel_server::{Caller, dispatch, reply, serve_stream};

use crate::policy::{self, TunnelReq};
use crate::tunnel::{Framed, FramedWriter, ReqHead, RespHead};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use octo_core::Hub;
use octo_core::files::FilesError;
use octo_core::nodes::{
    AccessView, NetworkView, NodeInfo, PairingInvite, PairingPending, PairingStage, PairingState,
    PrivateLevel, RelayCheck, RelayStatus, TrustLevel, distinct_names,
};
use octo_core::settings::NetSettings;
use octo_core::shares::ShareError;
use octo_net::NetError;
use octo_net::access::{self, Action};
use octo_net::identity::{NodeId, NodeKey};
use octo_net::membership::{Change, MemberState, Membership, Trust};
use octo_net::mux::{Budget, Mux, Stream};
use octo_net::pairing::{self, PAIR_TTL, PairHost, PairingCode};
use octo_net::relay_client::{Event, LinkStatus, LinkWaker, RelayClientConfig, RelayHandle};
use octo_net::session::{Handled, Sessions};
use shares::ShareMsg;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{AbortHandle, JoinHandle};
use tokio_stream::StreamExt;
use tower::ServiceExt;

/// Request headers forwarded through the tunnel (the bearer token is deliberately absent).
const REQ_HEADERS: [&str; 3] = ["content-type", "accept", "content-length"];
/// Request headers of a pull that goes on after a cut (sent by devices, not by browsers).
const RESUME_HEADERS: [&str; 2] = ["range", "if-range"];
/// Response headers the target puts on the wire (the receiving side sanitizes them again).
const RESP_HEADERS: [&str; 7] = [
    "etag",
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
/// So many stream frames from a peer during a ping say it is alive although the answer did not
/// come in time. More than a peer sends with nothing under way (its own ping: three).
const ALIVE_FRAMES: u64 = 8;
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
    /// Sending a request: a piece of it (head, 256 KiB of body, end) that does not go out within
    /// this long means the session stalled (a lost frame); the request is sent again once.
    pub stall_timeout: Duration,
    /// How long a pairing waits for the other device while it is away (an app in the
    /// background) or for this device's own pairing link.
    pub pair_grace: Duration,
    /// How long a forwarded request waits for the answer's head once it is sent (a streamed
    /// upload waits [`UPLOAD_ANSWER_TIMEOUT`] instead: the target answers after storing it).
    pub answer_timeout: Duration,
    /// How often a full device looks whether the storage devices have its Private; a change goes
    /// out at once.
    pub vault_every: Duration,
    /// How soon a push that failed (a store offline or not yet aware it stores) is tried again.
    pub vault_retry: Duration,
    /// Bytes an upload must leave free on the disk of a storage device.
    pub storage_reserve: u64,
    /// How long getting back in with the recovery phrase waits for a member to answer.
    pub recover_wait: Duration,
    /// How long a file transfer that was cut waits for the holder to come back and goes on
    /// where it stopped.
    pub resume_wait: Duration,
}

impl Default for NodeOpts {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            stall_timeout: Duration::from_secs(20),
            pair_grace: pairing::PEER_GRACE,
            answer_timeout: HEAD_TIMEOUT,
            vault_every: VAULT_EVERY,
            vault_retry: VAULT_RETRY,
            storage_reserve: octo_core::files::SPACE_MARGIN,
            recover_wait: Duration::from_secs(20),
            resume_wait: Duration::from_secs(5 * 60),
        }
    }
}

/// Default of [`NodeOpts::vault_every`].
const VAULT_EVERY: Duration = Duration::from_secs(10 * 60);

/// Default of [`NodeOpts::vault_retry`].
const VAULT_RETRY: Duration = Duration::from_secs(30);

/// Request bodies go out in pieces this size, each within `stall_timeout`.
const SEND_PIECE: usize = 256 << 10;

#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    #[error("relay_url is not configured")]
    NoRelay,
    #[error("a pairing is already in progress")]
    Busy,
    #[error("a restore is already running")]
    RestoreBusy,
    #[error("a recovery is already running")]
    RecoveryBusy,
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
    #[error(
        "Only a device marked Mine can change other devices; this one is a guest in the network"
    )]
    GuestDecides,
    #[error("This network already has a recovery phrase")]
    HasPhrase,
    #[error("This network has no recovery phrase yet")]
    NoPhrase,
    #[error("These are not the words shown last: create the phrase again")]
    NotDrafted,
    #[error("Only a device marked Mine can restore Private")]
    NotMine,
    #[error("That device keeps no vaults for this one")]
    VaultRefused,
    #[error("Turn storage off on that device first")]
    StorageOn,
    #[error("No such vault on that device")]
    NoVault,
    #[error("That vault does not open with this network's recovery phrase")]
    VaultSealed,
    #[error("Those are not the words of a recovery phrase")]
    BadPhrase,
    #[error("No device of the network answered for this recovery phrase")]
    NoAnswer,
    #[error("The network did not take this recovery phrase")]
    Refused,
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
    #[error("{0} runs an older Octo; update it first")]
    OlderOcto(String),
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
    /// Send the master key to the peer if it is in Private at send time, or its member
    /// certificate if it stores Private; never queued (a session open sends it anyway), so a
    /// key cannot outlive a later downgrade in a queue.
    Master(NodeId),
    /// Send the network's public recovery key to the peer (any member: guests and stores
    /// devices check a recovering device with it).
    Recovery(NodeId),
    /// The peer was removed here: tell it if a session is up (or can be opened), then drop it.
    Removed(NodeId),
    /// The peer was taken out of Private here: drop share messages queued for it.
    Downgraded(NodeId),
    /// Tell online members of the units changed here to pull (`share_hint`).
    Hint,
    /// Tell online members that Public changed here (`files_hint`).
    FilesHint,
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
    /// Web ports of this device's SSH hosts, for members with `RemoteShell`.
    ports: OnceLock<Arc<crate::ssh_api::SshPorts>>,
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
    /// Stream frames received per peer: a ping that got no answer in time while they keep
    /// coming waits behind them, the peer is not gone.
    heard: Mutex<HashMap<NodeId, u64>>,
    /// Open tunneled requests per peer; an entry means its liveness watcher runs.
    tunnels: Mutex<HashMap<NodeId, usize>>,
    /// Peers asked for changes of Public (at most once at a time per peer).
    public_pulls: Mutex<HashMap<NodeId, SyncSlot>>,
    /// Public files between devices.
    files: files::State,
    /// Every task spawned on behalf of the node (sync runs, streams, peer tasks, body pumps);
    /// aborted when the node is dropped.
    tasks: Mutex<tokio::task::JoinSet<()>>,
    /// Status view of the actor's current relay link (None while no link is kept).
    link: Mutex<Option<LinkStatus>>,
    /// File transfers to this device ("Get here", "Move to Private").
    transfers: transfers::Registry,
    /// `keys/master.key`: the master key of Private while this device is in Private.
    master_path: std::path::PathBuf,
    /// Serializes reads and writes of the master key file.
    master_lock: Mutex<()>,
    /// The words shown last for a new phrase, until they are saved (memory only).
    draft: Mutex<Option<octo_core::recovery::Phrase>>,
    /// `vault/`: the vaults this device keeps for others. Only their own request deletes them.
    vault_root: std::path::PathBuf,
    /// Wakes the vault pusher to ask every storage device again (storage turned on or off, one
    /// is connected, another key).
    vault_wake: tokio::sync::Notify,
    /// How far this device's upload to each storage device is.
    uploads: vault::Uploads,
    /// Whether this device answers for the recovery phrase on its recovery address.
    listens: std::sync::atomic::AtomicBool,
    /// A recovery with the phrase is running here.
    recovering: std::sync::atomic::AtomicBool,
    /// The restore from a vault running here, or the last one (until the next starts).
    restore: Mutex<Option<restore::RestoreJob>>,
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

    /// Member `id` as a caller of this device's API. A guest serves no Private to anyone
    /// (network v2 rule 2), so there every member counts as without Private access.
    fn caller_of(&self, id: &NodeId) -> Option<Caller> {
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        let guest = g.is_guest();
        g.get(id).map(|m| {
            let mut access = m.caller(m.agents);
            if guest {
                access.private = access::PrivateAccess::None;
            }
            Caller::Member { id: *id, access }
        })
    }

    /// May member `id` do `action` here ([`access::authorize`], with this device's agents
    /// permission for it)? False for a non-member.
    fn may(&self, id: &NodeId, action: Action) -> bool {
        matches!(self.caller_of(id), Some(Caller::Member { access, .. }) if access::authorize(access, action))
    }

    /// Whether member `id` holds and serves Private data: what this device may send to it or
    /// take from it.
    fn in_private(&self, id: &NodeId) -> bool {
        self.members
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .in_private(id)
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

    /// Leaves the network: ends any pairing, forgets members and tombstones (new network
    /// key), the relay and the network name. `removed_by` is kept for the UI when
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
        // The master key belonged to the network left: deleted now (it no longer matches).
        if let Err(e) = self.master() {
            eprintln!("octo: forgetting the master key: {e}");
        }
        // What this device stores for the others stays; its own uploads end.
        self.vault_wake.notify_one();
        // Out of the network, out of every unit: the files held here stay as Private files.
        match self.shares() {
            Ok(s) => s.depart_all(),
            Err(e) => eprintln!("octo: leaving the shares: {e}"),
        }
        // Public files here stay; what the others have is no longer this device's to know.
        self.files.leave();
        let hub_files = self.hub.files();
        if let Err(e) = hub_files.public_read(|s, d| s.leave_network(d)) {
            eprintln!("octo: leaving the Public list: {e}");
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
        let files = files::State::load(data_dir)
            .map_err(|e| NetError::Io(std::io::Error::other(e.to_string())))?;
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let (share_tx, share_rx) = mpsc::unbounded_channel();
        let sh = Arc::new(Shared {
            key,
            members: RwLock::new(members),
            hub,
            opts,
            router: OnceLock::new(),
            ports: OnceLock::new(),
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
            public_pulls: Mutex::new(HashMap::new()),
            files,
            pings: Mutex::new(HashMap::new()),
            pinging: Mutex::new(std::collections::HashSet::new()),
            ping_started: Mutex::new(HashMap::new()),
            pinged_by: Mutex::new(HashMap::new()),
            heard: Mutex::new(HashMap::new()),
            tunnels: Mutex::new(HashMap::new()),
            tasks: Mutex::new(tokio::task::JoinSet::new()),
            link: Mutex::new(None),
            transfers: transfers::Registry::default(),
            master_path: data_dir.join("keys").join("master.key"),
            master_lock: Mutex::new(()),
            draft: Mutex::new(None),
            vault_root: data_dir.join("vault"),
            vault_wake: tokio::sync::Notify::new(),
            uploads: vault::Uploads::load(&data_dir.join("vault-uploads.json")),
            listens: std::sync::atomic::AtomicBool::new(false),
            recovering: std::sync::atomic::AtomicBool::new(false),
            restore: Mutex::new(None),
        });
        // Uploads cut off by a crash; none runs yet.
        if let Err(e) = octo_core::vault::VaultStore::new(&sh.vault_root).sweep() {
            eprintln!("octo: cleaning up the vault: {e}");
        }
        // A device that held the master key before the recovery key existed learns it here.
        sh.sync_recovery();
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
        sh.spawn(vault::vault_loop(sh.clone()));
        sh.spawn(files::files_loop(sh.clone()));
        sh.spawn(recover::listen_loop(sh.clone()));
        Ok(Arc::new(Self {
            sh,
            task,
            hint_task,
        }))
    }

    /// What members reach web ports through (set once by the server).
    pub(crate) fn set_ports(&self, p: Arc<crate::ssh_api::SshPorts>) {
        let fresh = self.sh.ports.set(p).is_ok();
        debug_assert!(fresh, "set_ports called twice");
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
            private: None,
            stores: Some(m.stores_here()),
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
                // What the member may do here: nothing Private on a guest.
                trust: Some(match mem.trust() {
                    Trust::Full if !m.is_guest() => TrustLevel::Full,
                    _ => TrustLevel::Public,
                }),
                agents: Some(mem.agents),
                // A guest lists every member without Private, as it lists their trust.
                private: Some(match mem.private {
                    access::PrivateAccess::Full if !m.is_guest() => PrivateLevel::Full,
                    access::PrivateAccess::None if !m.is_guest() && mem.stores => {
                        PrivateLevel::Stores
                    }
                    _ => PrivateLevel::None,
                }),
                stores: Some(!m.is_guest() && mem.stores),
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
        if self.get_shown(&norm, from).await? {
            return Ok(());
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
                Duration::ZERO,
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

    /// The same list for the app around this node; it does not count as seen by the UI.
    pub fn peek_transfers(&self) -> Vec<TransferView> {
        self.sh.transfers.peek()
    }

    /// Changes whenever a transfer is added or ends.
    pub fn transfer_changes(&self) -> watch::Receiver<()> {
        self.sh.transfers.changes()
    }

    /// Cancels a waiting or running transfer, or dismisses one that ended.
    pub fn cancel_transfer(&self, id: &str) -> Result<(), NodeError> {
        self.sh.transfers.cancel(id)
    }

    /// Changes a member's network-wide trust: the decision goes to every full member, which
    /// apply it too, and to the member itself (it keeps its own state: a guest cannot add
    /// devices). Taking a device out of Private also takes it out of every share unit.
    pub async fn set_trust(&self, id: &str, trust: Trust) -> Result<(), NodeError> {
        self.decide_member(id, |m| (trust, m.stores)).await
    }

    /// Turns a member's storage of Private on or off, network-wide; its access stays, and so
    /// does what it stored.
    pub async fn set_storage(&self, id: &str, private: bool) -> Result<(), NodeError> {
        self.decide_member(id, |m| (m.trust(), private)).await
    }

    /// Access and storage as one level: `none` and `stores` are without access, with storage
    /// off or on; `full` leaves storage as it is.
    pub async fn set_private(&self, id: &str, level: PrivateLevel) -> Result<(), NodeError> {
        self.decide_member(id, |m| match level {
            PrivateLevel::Full => (Trust::Full, m.stores),
            PrivateLevel::Stores => (Trust::Public, true),
            PrivateLevel::None => (Trust::Public, false),
        })
        .await
    }

    /// Decides access and storage of member `id`: `to` gives both from what they are now.
    async fn decide_member(
        &self,
        id: &str,
        to: impl FnOnce(&octo_net::membership::Member) -> (Trust, bool),
    ) -> Result<(), NodeError> {
        let peer = NodeId::parse(id).map_err(|_| NodeError::UnknownNode)?;
        let me = self.node_id();
        let (change, was, to) = {
            let mut g = self.sh.members.write().unwrap_or_else(|e| e.into_inner());
            if g.is_guest() {
                return Err(NodeError::GuestDecides);
            }
            let m = g.get(&peer).ok_or(NodeError::UnknownNode)?;
            let was = (m.trust(), m.stores);
            let (trust, stores) = to(m);
            if was == (trust, stores) {
                return Ok(());
            }
            let change = match was.0 == trust {
                true => g.record_storage(me, &peer, stores, now_ms())?,
                false => g.record(me, &peer, trust.into(), stores, now_ms())?,
            };
            let change = change.ok_or(NodeError::UnknownNode)?;
            let mut to: Vec<NodeId> = managing_members(&g)
                .into_iter()
                .filter(|x| *x != peer)
                .collect();
            to.push(peer);
            (change, was, to)
        };
        self.announce_change(&change, &to).await;
        let full = change.state == MemberState::Full;
        if was.0 == Trust::Full && !full {
            let _ = self.sh.cmd.send(Cmd::Downgraded(peer)).await;
            let _ = self.sh.share_tx.send(ShareMsg::TrustLost(peer));
        }
        if full || change.stores {
            // The master key; without access, the certificate a storage device answers for the
            // phrase with.
            self.send_master(peer).await;
        }
        if was.1 != change.stores {
            self.sh.vault_wake.notify_one();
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
            if g.is_guest() {
                return Err(NodeError::GuestDecides);
            }
            let change = g
                .record_local(me, &peer, MemberState::Removed, now_ms())?
                .ok_or(NodeError::UnknownNode)?;
            (change, managing_members(&g))
        };
        self.sh.vault_wake.notify_one();
        let _ = self.sh.cmd.send(Cmd::Removed(peer)).await;
        let _ = self.sh.cmd.send(Cmd::Reconfigure).await;
        self.announce_change(&change, &to).await;
        let _ = self.sh.share_tx.send(ShareMsg::TrustLost(peer));
        Ok(())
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

    /// Leaves the network: ends any pairing, forgets members (new network key),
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
}

/// Members that hear every membership decision: all that manage (network v2: managing
/// devices see everything, managed ones nothing). Each takes a decision only from a member it
/// has as full and managing.
fn managing_members(m: &Membership) -> Vec<NodeId> {
    m.members()
        .iter()
        .filter(|x| x.manages)
        .map(|x| x.node_id)
        .collect()
}

/// Members this device takes management decisions from (full and managing).
fn full_members(m: &Membership) -> Vec<NodeId> {
    m.members()
        .iter()
        .filter(|x| m.may(&x.node_id, Action::Manage))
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
        // A device that let itself in spreads by its admission only (checked against the
        // phrase by each member), never as this device's word.
        .filter(|x| m.change_of(&x.node_id).is_none_or(|c| c.by != x.node_id))
        .filter_map(|x| pairing::announcement_with(x, m.change_of(&x.node_id)).ok())
        .collect()
}

/// Host of a relay URL, for naming the network.
fn relay_host(url: &str) -> Option<String> {
    url::Url::parse(url).ok()?.host_str().map(str::to_string)
}
