//! Public and Private between devices (`docs/files.md`): what each knows and has goes through
//! the file engine in core; here it is told to the others, asked from them and fetched. Private
//! only between devices with access to it; a storage device without access keeps it sealed, see
//! `storage`.
//!
//! A device tells the others that something changed (`files_hint`); they ask for the records
//! that changed since they asked last (`POST changes`) and fetch what they lack by content
//! (`GET blob/<hash>`). Before a copy is removed another holder confirms its own
//! (`POST confirm`). A device that refuses these questions about Public runs an older Octo: it is
//! read as a plain holder through `GET /api/files/public`, and nothing there is changed by itself.
use super::pull::{Progress, PullError};
use super::*;
use octo_core::files::any_space::AnySpace;
use octo_core::files::engine::{Ask, Net, Ref, Ver};
use octo_core::files::net_settings::NetSettings as FileSettings;
use octo_core::files::space::{Changes, Old, Removed, Since};
use octo_core::files::{FileKind, space::deleted_together};
use octo_core::nodes::{
    DeletedFile, FileVersion, PublicStorageView, RemovedCopies, SpaceEntry, SpaceList,
};
use octo_core::storage::Space;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) const SPACES: [Space; 2] = [Space::Public, Space::Private];

fn prefix(space: Space) -> &'static str {
    match space {
        Space::Public => "/api/public-sync/",
        Space::Private => "/api/private-sync/",
    }
}

/// Largest answer to `changes`.
const MAX_CHANGES: usize = 64 << 20;
/// The folder is looked at this often, also without a word from the watcher.
const SCAN_EVERY: Duration = Duration::from_secs(60);
/// Several changes in a row are looked at, and told, together.
const DEBOUNCE: Duration = Duration::from_secs(1);
/// Files fetched at the same time.
const FETCH_AT_ONCE: usize = 3;
/// Fetched files show up in the folder after so many, or so long.
const TAKE_FILES: usize = 64;
const TAKE_EVERY: Duration = Duration::from_secs(2);
/// A fetch that failed is tried again after this, or when something changes.
const FETCH_AGAIN: Duration = Duration::from_secs(20);
const ASK_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a device may take to tell what it has before a file is asked for by its path.
const ASK_FIRST: Duration = Duration::from_secs(5);

pub(super) fn hint(space: Space) -> &'static [u8] {
    match space {
        Space::Public => br#"{"t":"files_hint"}"#,
        Space::Private => br#"{"t":"private_hint"}"#,
    }
}

/// The space a request of another device is about.
pub(super) fn route(uri: &str) -> Option<Space> {
    SPACES.into_iter().find(|s| uri.starts_with(prefix(*s)))
}

/// What this device keeps about the spaces and the others.
pub(super) struct State {
    file: octo_core::files::net_settings::NetSettingsFile,
    settings: Mutex<FileSettings>,
    peers: Mutex<HashMap<NodeId, Peer>>,
    /// Content that comes for the user now, and for how many: see [`Coming`].
    fetching: Mutex<HashMap<(Space, String), usize>>,
    /// See [`State::no_space`]: Public, Private.
    full: [AtomicBool; 2],
    /// Damaged copies on other devices, which are not fetched again and again.
    bad: [Mutex<storage::Bad>; 2],
    /// Look at the folder and the network again.
    pub(super) wake: tokio::sync::Notify,
    pub(super) fetch: tokio::sync::Notify,
    /// The devices with an older Octo, also known while they are away after a restart.
    older: std::path::PathBuf,
}

#[derive(Default, Clone)]
struct Peer {
    since: Since,
    /// The same for Private.
    private: Since,
    /// Whether it runs an older Octo; unknown until it answered.
    old: Option<bool>,
}

impl State {
    pub(super) fn load(data: &Path) -> Result<Self, FilesError> {
        let file = octo_core::files::net_settings::NetSettingsFile::new(data);
        let settings = file.load()?;
        let older = data.join("files").join("older.json");
        let known = std::fs::read(&older).ok();
        let known: Vec<String> = known
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let old = || Peer {
            old: Some(true),
            ..Default::default()
        };
        let peers = known.iter().filter_map(|id| NodeId::parse(id).ok());
        let peers = peers.map(|id| (id, old())).collect();
        Ok(Self {
            older,
            file,
            settings: Mutex::new(settings),
            peers: Mutex::new(peers),
            fetching: Mutex::new(HashMap::new()),
            full: Default::default(),
            bad: Default::default(),
            wake: tokio::sync::Notify::new(),
            fetch: tokio::sync::Notify::new(),
        })
    }

    pub(super) fn settings(&self) -> FileSettings {
        let g = self.settings.lock().unwrap_or_else(|e| e.into_inner());
        g.clone()
    }

    /// Changes the settings if they can be saved.
    fn change<T>(
        &self,
        f: impl FnOnce(&mut FileSettings) -> Result<T, FilesError>,
    ) -> Result<T, FilesError> {
        let mut g = self.settings.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = g.clone();
        let r = f(&mut next)?;
        if next != *g {
            self.file.save(&next)?;
            *g = next;
        }
        Ok(r)
    }

    fn peers(&self) -> std::sync::MutexGuard<'_, HashMap<NodeId, Peer>> {
        self.peers.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bad(&self, space: Space) -> std::sync::MutexGuard<'_, storage::Bad> {
        let of = match space {
            Space::Public => &self.bad[0],
            Space::Private => &self.bad[1],
        };
        of.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A file that belongs here does not fit on the disk.
    fn no_space(&self, space: Space) -> &AtomicBool {
        match space {
            Space::Public => &self.full[0],
            Space::Private => &self.full[1],
        }
    }

    fn fetching(&self) -> std::sync::MutexGuard<'_, HashMap<(Space, String), usize>> {
        self.fetching.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save_older(&self, peers: &HashMap<NodeId, Peer>) {
        let old = peers.iter().filter(|(_, p)| p.old == Some(true));
        let mut old: Vec<String> = old.map(|(id, _)| id.to_string()).collect();
        old.sort();
        let save = || -> std::io::Result<()> {
            if let Some(d) = self.older.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(&self.older, serde_json::to_vec(&old)?)
        };
        if let Err(e) = save() {
            eprintln!("octo: devices with an older Octo: {e}");
        }
    }

    fn set_old(&self, peer: NodeId, old: bool, since: Option<Since>) {
        let mut g = self.peers();
        let p = g.entry(peer).or_default();
        let was = p.old.replace(old) == Some(true);
        if let Some(s) = since {
            p.since = s;
        }
        if was != old {
            self.save_older(&g);
        }
    }

    fn since(&self, space: Space, peer: &NodeId) -> Since {
        let g = self.peers();
        let p = g.get(peer).cloned().unwrap_or_default();
        match space {
            Space::Public => p.since,
            Space::Private => p.private,
        }
    }

    /// What this device heard about Private is void: it was taken out, or let in again.
    pub(super) fn forget_private(&self) {
        for p in self.peers().values_mut() {
            p.private = Since::default();
        }
    }

    pub(super) fn leave(&self) {
        {
            let mut g = self.peers();
            g.clear();
            self.save_older(&g);
        }
        if let Err(e) = self.change(|s| {
            s.leave();
            Ok(())
        }) {
            eprintln!("octo: file settings: {e}");
        }
        self.wake.notify_one();
    }
}

/// While it lives, the regular fetching leaves this content alone. Taken before the engine
/// hears that the file belongs here, or both would bring it.
pub(super) struct Coming {
    sh: Arc<Shared>,
    what: (Space, String),
}

impl Coming {
    pub(super) fn new(sh: &Arc<Shared>, space: Space, hash: &str) -> Self {
        let what = (space, hash.to_string());
        *sh.files.fetching().entry(what.clone()).or_default() += 1;
        Self {
            sh: sh.clone(),
            what,
        }
    }
}

impl Drop for Coming {
    fn drop(&mut self) {
        let mut g = self.sh.files.fetching();
        if let Some(n) = g.get_mut(&self.what) {
            *n -= 1;
            if *n == 0 {
                g.remove(&self.what);
            }
        }
    }
}

impl Shared {
    /// The network as the file engine needs it. Of Private: the devices with access, and those
    /// that keep it sealed.
    pub(super) fn files_net(&self, space: Space) -> Net {
        let s = self.files.settings();
        let me = self.key.node_id();
        let mut net = Net {
            members: [me.to_string()].into(),
            online: [me.to_string()].into(),
            storage: BTreeSet::new(),
            period_ms: u64::from(s.period_days()) * octo_core::files::engine::DAY_MS,
        };
        let up = self.pings.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let all = self.membership();
        // without a phrase nothing is sealed: a device that lost access has nothing to give
        let sealed = space == Space::Private && self.seal_keys().is_some();
        for m in all.members() {
            let id = m.node_id.to_string();
            if space == Space::Private {
                let stores = self.stores_private(&all, &m.node_id);
                // turned off, a storage device still has what it kept
                let kept = sealed && (stores || self.still_has(&id));
                if all.is_guest() || !(m.in_private() || kept) {
                    continue;
                }
                if stores {
                    net.storage.insert(id.clone());
                }
            }
            net.members.insert(id);
            if up.get(&m.node_id).is_some_and(|p| p.0) {
                net.online.insert(m.node_id.to_string());
            }
        }
        match space {
            Space::Public => {
                net.storage = net.members.clone();
                net.storage.retain(|n| s.stores_public(n));
            }
            Space::Private if !all.is_guest() && all.stores_here() => {
                net.storage.insert(me.to_string());
            }
            Space::Private => {}
        }
        net
    }

    /// Runs `f` on a space with the network as it is now. `change`: refused while the Public
    /// folder moves.
    pub(super) async fn on<T: Send + 'static>(
        self: &Arc<Self>,
        space: Space,
        change: bool,
        f: impl Fn(&AnySpace) -> Result<T, FilesError> + Send + 'static,
    ) -> Result<T, NodeError> {
        let sh = self.clone();
        tokio::task::spawn_blocking(move || {
            let files = sh.hub.files();
            sh.set_files_net(space)?;
            files.on(space, change, f)
        })
        .await
        .map_err(|_| NodeError::Internal)?
        .map_err(NodeError::Files)
    }

    fn set_files_net(&self, space: Space) -> Result<(), FilesError> {
        let files = self.hub.files();
        match space {
            Space::Public => files.public_space().set_net(self.files_net(space)),
            Space::Private => files.private()?.set_net(self.files_net(space)),
        }
        Ok(())
    }

    /// Whether this device exchanges `space` with `peer`: what it knows and what it has.
    pub(super) fn exchanges(&self, space: Space, peer: &NodeId) -> bool {
        match space {
            Space::Public => self.is_member(peer),
            Space::Private => self.in_private(peer),
        }
    }

    pub(super) fn is_old(&self, peer: &NodeId) -> bool {
        self.files.peers().get(peer).and_then(|p| p.old) == Some(true)
    }

    pub(super) fn device_name(&self, id: &str) -> Option<String> {
        if id == self.key.node_id().to_string() {
            return Some(self.name());
        }
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        let id = NodeId::parse(id).ok()?;
        g.get(&id).map(|m| m.name.clone())
    }
}

// ---------------------------------------------------------------- answering

#[derive(Serialize, Deserialize)]
struct AskChanges {
    since: Since,
    #[serde(default)]
    settings: FileSettings,
}

#[derive(Serialize, Deserialize)]
struct Told {
    changes: Changes,
    #[serde(default)]
    settings: FileSettings,
}

#[derive(Serialize, Deserialize)]
struct Confirmed {
    yes: bool,
}

#[derive(Serialize, Deserialize)]
struct Room {
    free: u64,
}

pub(super) fn json_reply<T: Serialize>(v: &T) -> Response<Body> {
    match serde_json::to_vec(v) {
        Ok(b) => Response::builder()
            .header("content-type", "application/json")
            .body(Body::from(b))
            .unwrap_or_else(|_| Response::new(Body::empty())),
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    }
}

pub(super) fn refuse(e: &NodeError) -> Response<Body> {
    let (status, msg) = crate::node_error_parts(e);
    reply(status, &msg)
}

/// The actions that asking about `space` takes.
fn actions(space: Space) -> [Action; 2] {
    match space {
        Space::Public => [Action::ReadPublic, Action::ChangePublic],
        Space::Private => [Action::ReadPrivate, Action::ChangePrivate],
    }
}

/// Answers a member (tunnel only). Every member reads and changes Public; Private takes access
/// to it, on both sides.
pub(super) async fn serve(
    sh: &Arc<Shared>,
    peer: NodeId,
    space: Space,
    head: &ReqHead,
    body: Body,
) -> Response<Body> {
    if !actions(space).into_iter().all(|a| sh.may(&peer, a)) {
        return reply(StatusCode::FORBIDDEN, "not permitted through the tunnel");
    }
    sh.is_there(peer);
    let path = head.uri.split('?').next().unwrap_or_default();
    let rest = path.strip_prefix(prefix(space)).unwrap_or_default();
    let bytes = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(b) => b,
        Err(_) => return reply(StatusCode::PAYLOAD_TOO_LARGE, "request body too large"),
    };
    let bad = || reply(StatusCode::BAD_REQUEST, "bad request");
    match (head.method.as_str(), rest) {
        ("POST", "changes") => {
            let Ok(q) = serde_json::from_slice::<AskChanges>(&bytes) else {
                return bad();
            };
            take_settings(sh, &peer, &q.settings);
            match sh.on(space, false, move |s| s.since(&q.since)).await {
                Ok(changes) => json_reply(&Told {
                    changes,
                    settings: sh.files.settings(),
                }),
                Err(e) => refuse(&e),
            }
        }
        ("POST", "confirm") => {
            let ask = serde_json::from_slice::<Ask>(&bytes);
            let Some(ask) = ask.ok().filter(|a| a.node == peer.to_string()) else {
                return bad();
            };
            match confirm(sh, peer, space, ask).await {
                Ok(yes) => json_reply(&Confirmed { yes }),
                Err(e) => refuse(&e),
            }
        }
        ("GET", "room") => {
            let files = sh.hub.files().clone();
            let free = tokio::task::spawn_blocking(move || files.free_space(space)).await;
            match free {
                Ok(Ok(free)) => json_reply(&Room { free }),
                _ => reply(StatusCode::CONFLICT, "the folder is not available"),
            }
        }
        ("GET", blob) => match blob.strip_prefix("blob/") {
            Some(hash) => serve_blob(sh, space, hash, head).await,
            None => reply(StatusCode::NOT_FOUND, "not found"),
        },
        _ => reply(StatusCode::NOT_FOUND, "not found"),
    }
}

/// Another device wants to remove its copy.
async fn confirm(
    sh: &Arc<Shared>,
    peer: NodeId,
    space: Space,
    ask: Ask,
) -> Result<bool, NodeError> {
    let a = ask.clone();
    if sh.on(space, true, move |s| s.confirm(&a)).await? {
        return Ok(true);
    }
    // perhaps it knows a version that did not reach this device yet
    let news = tokio::time::timeout(ASK_TIMEOUT / 2, pull_changes(sh, peer, space)).await;
    if !matches!(news, Ok(Ok(()))) {
        return Ok(false);
    }
    sh.on(space, true, move |s| s.confirm(&ask)).await
}

/// Where a cut transfer goes on (`Range: bytes=N-`); content never changes under its name.
pub(super) fn range_from(head: &ReqHead) -> u64 {
    let header = |name: &str| {
        let h = head.headers.iter();
        let mut h = h.filter(|(k, _)| k.eq_ignore_ascii_case(name));
        h.next().map(|(_, v)| v.clone())
    };
    header("range")
        .and_then(|r| {
            r.strip_prefix("bytes=")?
                .strip_suffix('-')?
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(0)
}

/// Content of `size` bytes named `name`, read from byte `start` on.
pub(super) fn blob_reply(
    name: &str,
    size: u64,
    start: u64,
    r: impl std::io::Read + Send + 'static,
) -> Response<Body> {
    Response::builder()
        .status(match start {
            0 => StatusCode::OK,
            _ => StatusCode::PARTIAL_CONTENT,
        })
        .header("content-type", "application/octet-stream")
        .header("content-length", size - start)
        .header("etag", format!("\"{name}\""))
        .body(crate::bridge::reader_body(r))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn serve_blob(sh: &Arc<Shared>, space: Space, hash: &str, head: &ReqHead) -> Response<Body> {
    let (h, from) = (hash.to_string(), range_from(head));
    match sh.on(space, false, move |s| s.content(&h, from)).await {
        Ok((size, start, r)) => blob_reply(hash, size, start, r),
        Err(e) => refuse(&e),
    }
}

/// Takes what a peer that may decide says about storage and the period.
fn take_settings(sh: &Shared, peer: &NodeId, theirs: &FileSettings) {
    let take = |s: &mut FileSettings| {
        // asked here: nothing comes in after this device left the network
        let g = sh.members.read().unwrap_or_else(|e| e.into_inner());
        Ok(g.may(peer, Action::Manage) && s.merge(theirs))
    };
    match sh.files.change(take) {
        Ok(true) => {
            sh.files.wake.notify_one();
            sh.files.fetch.notify_one();
        }
        Ok(false) => {}
        Err(e) => eprintln!("octo: file settings: {e}"),
    }
}

// ---------------------------------------------------------------- asking

enum CallError {
    /// The peer does not know the question.
    Old,
    Failed,
}

async fn call<T: serde::de::DeserializeOwned>(
    sh: &Arc<Shared>,
    (peer, space): (NodeId, Space),
    method: &str,
    rest: &str,
    body: &impl Serialize,
) -> Result<T, CallError> {
    let head = ReqHead {
        method: method.into(),
        uri: format!("{}{rest}", prefix(space)),
        headers: vec![],
    };
    let body = serde_json::to_vec(body).map_err(|_| CallError::Failed)?;
    let (mut f, _link, early) = sh
        .send_streamed(peer, &head, Body::from(body))
        .await
        .map_err(|_| CallError::Failed)?;
    let resp = match early {
        Some(h) => h,
        None => match tokio::time::timeout(sh.opts.answer_timeout, f.read_head::<RespHead>()).await
        {
            Ok(Ok(h)) => h,
            _ => return Err(CallError::Failed),
        },
    };
    let mut out = Vec::new();
    while let Some(c) = sh
        .next_chunk(&peer, &mut f)
        .await
        .map_err(|_| CallError::Failed)?
    {
        out.extend_from_slice(&c);
        if out.len() > MAX_CHANGES {
            return Err(CallError::Failed);
        }
    }
    match resp.status {
        200 => serde_json::from_slice(&out).map_err(|_| CallError::Failed),
        // "not available through the tunnel": a member may ask these, so it does not know them
        403 | 404 => Err(CallError::Old),
        _ => Err(CallError::Failed),
    }
}

/// Takes what changed on `peer` since it was asked last.
async fn pull_changes(sh: &Arc<Shared>, peer: NodeId, space: Space) -> Result<(), CallError> {
    loop {
        if !sh.exchanges(space, &peer) {
            return Err(CallError::Failed);
        }
        let known = sh.on(space, false, |s| s.known()).await;
        let mut since = sh.files.since(space, &peer);
        since.holdings = known.map_err(|_| CallError::Failed)?;
        let q = AskChanges {
            since,
            settings: sh.files.settings(),
        };
        let told: Told = call(sh, (peer, space), "POST", "changes", &q).await?;
        take_settings(sh, &peer, &told.settings);
        let (run, upto, more) = (
            told.changes.run.clone(),
            told.changes.upto,
            told.changes.more,
        );
        let changes = Mutex::new(Some(told.changes));
        let sh2 = sh.clone();
        sh.on(space, true, move |s| {
            let c = changes.lock().unwrap_or_else(|e| e.into_inner()).take();
            let still = || sh2.exchanges(space, &peer);
            c.map_or(Ok(()), |c| s.merge(c, &still))
        })
        .await
        .map_err(|_| CallError::Failed)?;
        if !sh.exchanges(space, &peer) {
            return Err(CallError::Failed);
        }
        sh.is_there(peer);
        let since = Since {
            run,
            upto,
            ..Default::default()
        };
        match space {
            Space::Public => sh.files.set_old(peer, false, Some(since)),
            Space::Private => sh.files.peers().entry(peer).or_default().private = since,
        }
        if !more {
            return Ok(());
        }
    }
}

/// Asks every device with access what changed in Private, if this one has access.
pub(super) fn ask_private(sh: &Arc<Shared>) {
    for p in full_members(&sh.membership()) {
        trigger(sh, p, Space::Private);
    }
}

/// Asks `peer` for changes, unless that is running: then once more after it.
pub(super) fn trigger(sh: &Arc<Shared>, peer: NodeId, space: Space) {
    if !sh.exchanges(space, &peer) {
        return;
    }
    {
        let mut g = sh.file_pulls.lock().unwrap_or_else(|e| e.into_inner());
        let slot = g.entry((peer, space)).or_default();
        if slot.running {
            slot.dirty = true;
            return;
        }
        slot.running = true;
    }
    let sh2 = sh.clone();
    sh.spawn(async move {
        loop {
            match pull_changes(&sh2, peer, space).await {
                Ok(()) => sh2.files.fetch.notify_one(),
                Err(CallError::Old) if space == Space::Public => {
                    sh2.files.set_old(peer, true, None);
                    sync::pull_from_older(&sh2, peer).await;
                }
                Err(_) => {}
            }
            let mut g = sh2.file_pulls.lock().unwrap_or_else(|e| e.into_inner());
            let slot = g.entry((peer, space)).or_default();
            if !slot.dirty {
                *slot = SyncSlot::default();
                return;
            }
            slot.dirty = false;
        }
    });
}

pub(super) fn online_first(sh: &Shared, holders: &[String]) -> Vec<NodeId> {
    let up = sh.pings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let me = sh.key.node_id();
    let ids = holders.iter().filter_map(|h| NodeId::parse(h).ok());
    let mut ids: Vec<NodeId> = ids.filter(|p| *p != me && sh.is_member(p)).collect();
    ids.sort_by_key(|p| !up.get(p).is_some_and(|p| p.0));
    ids
}

/// The version of the file at `path`, asking the `from` devices when it is not in the list yet.
pub(super) async fn find(
    sh: &Arc<Shared>,
    space: Space,
    path: &str,
    from: &[NodeId],
) -> Result<Option<Ref>, NodeError> {
    if let Some(v) = shown(sh, space, path).await? {
        return Ok(Some(v));
    }
    let up = sh.pings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let me = sh.key.node_id();
    let ask = from
        .iter()
        .filter(|p| **p != me && up.get(p).is_some_and(|p| p.0) && !sh.is_old(p))
        .filter(|p| sh.exchanges(space, p))
        .map(|p| tokio::time::timeout(ASK_FIRST, pull_changes(sh, *p, space)));
    futures_util::future::join_all(ask).await;
    shown(sh, space, path).await
}

/// The version the list shows at `path`, if any device in it has the content.
async fn shown(sh: &Arc<Shared>, space: Space, path: &str) -> Result<Option<Ref>, NodeError> {
    let p = path.to_string();
    sh.on(space, false, move |s| {
        let Some(v) = s.shown(&p)? else {
            return Ok(None);
        };
        let Some((hash, _)) = s.version(&v)? else {
            return Ok(None);
        };
        Ok((!s.holders(&hash)?.is_empty()).then_some(v))
    })
    .await
}

/// Fetches content from `peer` to this device; [`AnySpace::stored`] then takes it.
pub(super) async fn pull_blob(
    sh: &Arc<Shared>,
    (peer, space): (NodeId, Space),
    hash: &str,
    progress: &Progress,
    cancel: watch::Receiver<bool>,
    wait: Duration,
) -> Result<(), PullError> {
    if space == Space::Private && !sh.in_private(&peer) {
        return storage::pull(sh, peer, hash, progress, cancel, wait).await;
    }
    let files = sh.hub.files().clone();
    let (sh2, h) = (sh.clone(), hash.to_string());
    let frozen = move || space == Space::Public && sh2.hub.files().public_moving();
    let sink = move |total: Option<u64>, mut reader: crate::bridge::ChannelReader| {
        if let Some(t) = total {
            files.ensure_space(space, t).map_err(PullError::Files)?;
        }
        arrived(&files, space, &h, &mut reader)
    };
    let uri = blob_uri(space, hash);
    pull::pull_resuming(sh, peer, &uri, progress, cancel, (wait, frozen), sink).await
}

pub(super) fn blob_uri(space: Space, hash: &str) -> String {
    format!("{}blob/{hash}", prefix(space))
}

/// Puts content into a space, once: a reader is not read twice.
pub(super) fn arrived(
    files: &octo_core::files::Files,
    space: Space,
    hash: &str,
    r: &mut dyn std::io::Read,
) -> Result<(), PullError> {
    match space {
        Space::Public => files.public_do(|s, d| s.arrived(d, hash, r)),
        Space::Private => files.private().and_then(|p| p.arrived(hash, r)),
    }
    .map_err(PullError::Files)
}

pub(super) async fn take_stored(
    sh: &Arc<Shared>,
    space: Space,
    hashes: Vec<String>,
) -> Result<(), NodeError> {
    sh.on(space, true, move |s| s.stored(&hashes)).await
}

/// The user cancelled a Get: the file does not come by itself later.
pub(super) async fn no_longer_wanted(sh: &Arc<Shared>, space: Space, path: &str) {
    let p = path.to_string();
    let r = sh.on(space, true, move |s| s.unwant(&p)).await;
    if let Err(e) = r {
        eprintln!("octo: cancelling a file: {e}");
    }
}

/// Brings here what belongs here.
async fn fetch_loop(sh: Arc<Shared>) {
    loop {
        let mut got = false;
        for space in SPACES {
            got |= fetch_round(&sh, space).await;
        }
        // with something fetched there may be more; else until something changes
        if !got {
            tokio::select! {
                _ = sh.files.fetch.notified() => {}
                _ = tokio::time::sleep(FETCH_AGAIN) => {}
            }
        }
    }
}

fn autosync(net: &octo_core::settings::NetSettings, space: Space) -> bool {
    match space {
        Space::Public => net.public_sync,
        Space::Private => net.private_sync,
    }
}

fn disk_full(e: &FilesError) -> bool {
    use std::io::ErrorKind;
    match e {
        FilesError::NoSpace { .. } => true,
        FilesError::Io(e) => {
            matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded)
        }
        _ => false,
    }
}

/// Whether `size` more bytes do not fit into the space now.
async fn no_room(sh: &Arc<Shared>, space: Space, size: u64) -> bool {
    let files = sh.hub.files().clone();
    let r = tokio::task::spawn_blocking(move || files.ensure_space(space, size)).await;
    matches!(r, Ok(Err(FilesError::NoSpace { .. })))
}

/// Counts `size` as coming if it fits together with what is coming already. One that does not
/// fit takes no room from the others.
async fn reserve(
    coming: &tokio::sync::Mutex<u64>,
    size: u64,
    fits: impl AsyncFnOnce(u64) -> bool,
) -> bool {
    let mut all = coming.lock().await;
    let ok = fits(*all + size).await;
    if ok {
        *all += size;
    }
    ok
}

/// Brings content that belongs here. Ends early when auto-sync is turned off meanwhile.
async fn fetch_round(sh: &Arc<Shared>, space: Space) -> bool {
    use futures_util::StreamExt as _;
    let mut settings = sh.hub.watch_net();
    let auto = autosync(&settings.borrow_and_update(), space);
    let Ok(mut todo) = sh.on(space, false, |s| s.fetches()).await else {
        return false;
    };
    // also of files whose holders are off now
    let largest = todo.iter().map(|f| f.size).max();
    let full = match largest {
        Some(size) => no_room(sh, space, size).await,
        None => false,
    };
    sh.files.no_space(space).store(full, Ordering::Relaxed);
    sh.files
        .bad(space)
        .retain(&todo.iter().map(|f| f.hash.as_str()).collect());
    {
        let busy = sh.files.fetching();
        todo.retain(|f| !f.from.is_empty() && !busy.contains_key(&(space, f.hash.clone())));
    }
    todo.truncate(1000);
    let (stop, cancel) = pull::no_cancel();
    let wait = sh.opts.resume_wait.min(FETCH_AGAIN);
    // bytes on their way: the disk does not know of them yet
    let coming = &tokio::sync::Mutex::new(0);
    let jobs = todo.into_iter().map(|f| {
        let cancel = cancel.clone();
        async move {
            // stopped, or the user asked for it meanwhile
            if *cancel.borrow() || sh.files.fetching().contains_key(&(space, f.hash.clone())) {
                return None;
            }
            if !reserve(coming, f.size, async |all| !no_room(sh, space, all).await).await {
                return None; // the next round, when those before it are here
            }
            let got = fetch_one(sh, space, &f, &cancel, wait).await;
            *coming.lock().await -= f.size;
            got
        }
    });
    let mut stream = futures_util::stream::iter(jobs).buffer_unordered(FETCH_AT_ONCE);
    let (mut got, mut any) = (vec![], false);
    let mut since = tokio::time::Instant::now();
    loop {
        let next = tokio::select! {
            next = futures_util::StreamExt::next(&mut stream) => next,
            r = settings.changed(), if !*stop.borrow() => {
                if r.is_err() || (auto && !autosync(&settings.borrow_and_update(), space)) {
                    let _ = stop.send(true);
                }
                continue;
            }
        };
        let end = next.is_none();
        if let Some(Some(hash)) = next {
            got.push(hash);
        }
        if !got.is_empty() && (end || got.len() >= TAKE_FILES || since.elapsed() > TAKE_EVERY) {
            let hashes = std::mem::take(&mut got);
            let taken = sh.on(space, true, move |s| {
                if auto {
                    // it may be turned off by now: here for the user to see, not only on the disk
                    s.keep_here(&hashes)?;
                }
                s.stored(&hashes)
            });
            any |= taken.await.is_ok();
            since = tokio::time::Instant::now();
        }
        if end {
            return any;
        }
    }
}

/// Brings one content from the first device that can give it.
async fn fetch_one(
    sh: &Arc<Shared>,
    space: Space,
    f: &octo_core::files::engine::Fetch,
    cancel: &tokio::sync::watch::Receiver<bool>,
    wait: Duration,
) -> Option<String> {
    for peer in online_first(sh, &f.from) {
        if sh.files.bad(space).rests(peer, &f.hash) {
            continue;
        }
        let p = Progress::default();
        match pull_blob(sh, (peer, space), &f.hash, &p, cancel.clone(), wait).await {
            Ok(()) => return Some(f.hash.clone()),
            // no other holder changes that
            Err(PullError::Files(e)) if disk_full(&e) => {
                sh.files.no_space(space).store(true, Ordering::Relaxed);
                return None;
            }
            Err(PullError::Files(FilesError::Moving | FilesError::Unavailable)) => return None,
            Err(PullError::Cancelled) => return None,
            Err(PullError::Offline { .. } | PullError::Refused { .. }) => {}
            Err(e) => {
                eprintln!("octo: a file from {peer}: {e:?}");
                if e.is_bad_copy() {
                    let mut bad = sh.files.bad(space);
                    bad.failed(peer, f.hash.clone(), FETCH_AGAIN);
                }
            }
        }
    }
    None
}

/// Asks holders to confirm that they keep the content; how many copies must stay here.
async fn ask_holders(sh: &Arc<Shared>, space: Space, asks: Vec<Ask>) -> Result<usize, NodeError> {
    use futures_util::StreamExt as _;
    let net = sh.files_net(space);
    let jobs = asks.into_iter().map(|a| {
        let net = &net;
        async move {
            let hash = a.hash.clone();
            let holders = sh.on(space, false, move |s| s.holders(&hash)).await;
            let mut holders = holders.unwrap_or_default();
            holders
                .retain(|h| net.online.contains(h) && (!a.storage_only || net.storage.contains(h)));
            // a storage device keeps it in any case
            holders.sort_by_key(|h| !net.storage.contains(h));
            let mut yes = false;
            for h in holders {
                let Some(peer) = NodeId::parse(&h).ok().filter(|p| *p != sh.key.node_id()) else {
                    continue;
                };
                let r = async {
                    if space == Space::Private && !sh.in_private(&peer) {
                        return storage::confirms(sh, peer, &a).await;
                    }
                    let r = call::<Confirmed>(sh, (peer, space), "POST", "confirm", &a).await;
                    r.is_ok_and(|c| c.yes)
                };
                if tokio::time::timeout(ASK_TIMEOUT, r).await == Ok(true) {
                    yes = true;
                    break;
                }
            }
            (a.hash, a.seq, yes)
        }
    });
    let mut answers = futures_util::stream::iter(jobs).buffer_unordered(8);
    let mut all = vec![];
    while let Some(a) = futures_util::StreamExt::next(&mut answers).await {
        all.push(a);
    }
    sh.on(space, true, move |s| s.answered(&all)).await
}

// ---------------------------------------------------------------- the folder

/// Watches the Public folder; a system that cannot (too many folders) leaves it to the timer.
struct Watch {
    dir: std::path::PathBuf,
    watcher: Option<notify::RecommendedWatcher>,
    changed: Arc<tokio::sync::Notify>,
}

impl Watch {
    fn new() -> Self {
        Self {
            dir: Default::default(),
            watcher: None,
            changed: Default::default(),
        }
    }

    /// Follows `dir`. Tried again on every round while it does not work (a drive is away).
    fn follow(&mut self, dir: &Path) {
        use notify::Watcher;
        if self.dir == dir && self.watcher.is_some() && dir.is_dir() {
            return;
        }
        self.watcher = None;
        self.dir = dir.into();
        let changed = self.changed.clone();
        let own = dir.join(octo_core::files::root::KEPT_DIR);
        let on = move |e: notify::Result<notify::Event>| {
            let ours = |e: &notify::Event| {
                e.kind.is_access()
                    || !e.paths.is_empty() && e.paths.iter().all(|p| p.starts_with(&own))
            };
            if !e.as_ref().is_ok_and(ours) {
                changed.notify_one();
            }
        };
        let Ok(mut w) = notify::recommended_watcher(on) else {
            return;
        };
        if w.watch(dir, notify::RecursiveMode::Recursive).is_ok() {
            self.watcher = Some(w);
        }
    }
}

/// Keeps the folder and the engine in step: looks at the folder, lets go of what is over.
pub(super) async fn files_loop(sh: Arc<Shared>) {
    sh.spawn(fetch_loop(sh.clone()));
    for space in SPACES {
        sh.spawn(tell_loop(sh.clone(), space));
    }
    let mut settings = sh.hub.watch_net();
    let mut watch = Watch::new();
    let mut told: Option<(String, bool, bool)> = None;
    let mut asking: HashMap<Space, AbortHandle> = HashMap::new();
    loop {
        let start = tokio::time::Instant::now();
        let net = sh.net();
        let now = (sh.name(), net.public_sync, net.private_sync);
        if told.as_ref() != Some(&now) {
            let (name, on, on_private) = now.clone();
            let n = name.clone();
            let public = sh.on(Space::Public, true, move |s| {
                s.set_device(&n)?;
                s.set_autosync(on)
            });
            let public = public.await.is_ok();
            let private = sh.on(Space::Private, true, move |s| {
                s.set_device(&name)?;
                s.set_autosync(on_private)
            });
            if private.await.is_ok() && public {
                told = Some(now);
                sh.files.fetch.notify_one();
            }
        }
        let hub = sh.hub.clone();
        hub.files()
            .public_space()
            .set_net(sh.files_net(Space::Public));
        let dir = hub.files().public_dir();
        watch.follow(&dir);
        let scan = tokio::task::spawn_blocking(move || {
            hub.find_files_root();
            hub.files().public_scan()
        });
        let mut next = SCAN_EVERY;
        match scan.await {
            Ok(Ok(s)) => next = s.again.unwrap_or(next).min(next),
            Ok(Err(FilesError::Moving | FilesError::Unavailable)) => {}
            Ok(Err(e)) => eprintln!("octo: looking at the Public folder: {e}"),
            Err(_) => {}
        }
        for space in SPACES {
            if asking.get(&space).is_none_or(AbortHandle::is_finished)
                && let Ok(asks) = sh.on(space, true, |s| s.upkeep()).await
                && !asks.is_empty()
            {
                let sh2 = sh.clone();
                let task = sh.spawn(async move {
                    let _ = ask_holders(&sh2, space, asks).await;
                });
                asking.insert(space, task);
            }
        }
        // at most a tenth of the time goes into looking, unless one look takes long
        let rest = (start.elapsed() * 9).clamp(DEBOUNCE, SCAN_EVERY);
        tokio::select! {
            _ = tokio::time::sleep(next.max(rest)) => continue,
            _ = watch.changed.notified() => {}
            _ = sh.files.wake.notified() => continue,
            r = settings.changed() => if r.is_err() { return } else { continue },
        }
        tokio::time::sleep(rest).await;
    }
}

/// Tells the others about changes.
async fn tell_loop(sh: Arc<Shared>, space: Space) {
    let mut changes = match space {
        Space::Public => sh.hub.files().public_space().changes(),
        Space::Private => loop {
            // opening it takes over what an older Octo left, which can take long
            let files = sh.hub.files().clone();
            match tokio::task::spawn_blocking(move || files.private()).await {
                Ok(Ok(p)) => break p.changes(),
                Ok(Err(e)) => eprintln!("octo: Private: {e}"),
                Err(e) => eprintln!("octo: Private: {e}"),
            }
            tokio::time::sleep(SCAN_EVERY).await;
        },
    };
    while changes.changed().await.is_ok() {
        tokio::time::sleep(DEBOUNCE).await;
        changes.mark_unchanged();
        sh.files.fetch.notify_one();
        if space == Space::Private {
            sh.stores.wake.notify_one();
        }
        let _ = sh.cmd.send(Cmd::FilesHint(space)).await;
    }
}

// ---------------------------------------------------------------- what the user does

/// A version as the UI names it.
pub(super) fn version_id(r: &Ref) -> String {
    format!("{}:{}:{}", r.file_id, r.ver.ts, r.ver.by)
}

pub(super) fn parse_version(s: &str) -> Result<Ref, NodeError> {
    let mut p = s.split(':');
    let r = (|| {
        Some(Ref {
            file_id: p.next()?.into(),
            ver: Ver {
                ts: p.next()?.parse().ok()?,
                by: p.next()?.into(),
            },
        })
    })();
    r.filter(|_| p.next().is_none())
        .ok_or(NodeError::Files(FilesError::Invalid))
}

fn parse_shown(s: Option<&str>) -> Result<Option<Ref>, NodeError> {
    s.map(parse_version).transpose()
}

impl Node {
    /// A space as every device in it sees it, and which members run an older Octo (their Public
    /// files come from their own list).
    pub async fn files_list(&self, space: Space) -> Result<SpaceList, NodeError> {
        let (lines, available) = self
            .sh
            .on(space, false, |s| Ok((s.list()?, s.available()?)))
            .await?;
        let older = self.sh.membership();
        let older = older
            .members()
            .iter()
            .filter(|m| space == Space::Public && self.sh.is_old(&m.node_id));
        Ok(SpaceList {
            available,
            no_space: self.sh.files.no_space(space).load(Ordering::Relaxed),
            older: older.map(|m| m.node_id.to_string()).collect(),
            entries: lines
                .into_iter()
                .map(|l| SpaceEntry {
                    path: l.path,
                    kind: l.kind,
                    size: l.size,
                    modified: l.modified,
                    version: l.shown.as_ref().map(version_id),
                    here: l.here,
                    on: l.holders,
                })
                .collect(),
        })
    }

    pub async fn files_rename(
        &self,
        space: Space,
        path: &str,
        version: Option<&str>,
        to: &str,
    ) -> Result<(), NodeError> {
        let (path, to, shown) = (path.to_string(), to.to_string(), parse_shown(version)?);
        self.sh
            .on(space, true, move |s| s.rename(&path, shown.as_ref(), &to))
            .await
    }

    /// Delete everywhere.
    pub async fn files_delete(
        &self,
        space: Space,
        path: &str,
        version: Option<&str>,
    ) -> Result<(), NodeError> {
        let (path, shown) = (path.to_string(), parse_shown(version)?);
        self.sh
            .on(space, true, move |s| s.delete(&path, shown.as_ref()))
            .await
    }

    /// Remove from this device; copies nobody else has stay.
    pub async fn files_remove(
        &self,
        space: Space,
        path: &str,
        version: Option<&str>,
    ) -> Result<RemovedCopies, NodeError> {
        let (path, shown) = (path.to_string(), parse_shown(version)?);
        let r = self
            .sh
            .on(space, true, move |s| s.remove(&path, shown.as_ref()))
            .await?;
        let kept = match r {
            Removed::Done => 0,
            Removed::Ask(asks) => ask_holders(&self.sh, space, asks).await?,
        };
        Ok(RemovedCopies {
            kept: u32::try_from(kept).unwrap_or(u32::MAX),
        })
    }

    /// Whether the content is on a device that is on, and else the names of those that have it.
    fn reach(&self, holders: &[String], net: &Net) -> (bool, Vec<String>) {
        if holders.iter().any(|h| net.online.contains(h)) {
            return (true, vec![]);
        }
        let names = holders.iter().filter_map(|h| self.sh.device_name(h));
        (false, names.collect())
    }

    pub async fn files_deleted(&self, space: Space) -> Result<Vec<DeletedFile>, NodeError> {
        let all = self.sh.on(space, false, |s| s.deleted()).await?;
        let net = self.sh.files_net(space);
        let row = |(path, g): (String, Vec<Old>)| {
            let is_file = |o: &&Old| o.kind == FileKind::File;
            let mut only_on: BTreeSet<String> = BTreeSet::new();
            let mut available = true;
            for o in g.iter().filter(is_file) {
                let (ok, names) = self.reach(&o.holders, &net);
                available &= ok;
                only_on.extend(names);
            }
            DeletedFile {
                path,
                kind: match &g[..] {
                    [one] => one.kind,
                    _ => FileKind::Dir,
                },
                files: g.iter().filter(is_file).count() as u32,
                size: g.iter().map(|o| o.size).sum(),
                deleted_at: g
                    .iter()
                    .filter_map(|o| Some(o.deleted.as_ref()?.1))
                    .min()
                    .unwrap_or(0),
                device: g
                    .iter()
                    .find_map(|o| self.sh.device_name(&o.deleted.as_ref()?.0))
                    .unwrap_or_else(|| "a removed device".into()),
                left: g.iter().filter_map(|o| o.left).min().unwrap_or(0),
                available,
                only_on: only_on.into_iter().collect(),
                versions: g.iter().map(|o| version_id(&o.shown)).collect(),
            }
        };
        // an empty folder alone is nothing to bring back
        let groups = deleted_together(all).into_iter();
        let groups = groups.filter(|(_, g)| g.iter().any(|o| o.kind == FileKind::File));
        Ok(groups.map(row).collect())
    }

    pub async fn files_versions(
        &self,
        space: Space,
        path: &str,
    ) -> Result<Vec<FileVersion>, NodeError> {
        let path = path.to_string();
        let all = self.sh.on(space, false, move |s| s.versions(&path)).await?;
        let net = self.sh.files_net(space);
        let row = |o: Old| {
            let (available, only_on) = self.reach(&o.holders, &net);
            FileVersion {
                version: version_id(&o.shown),
                size: o.size,
                made_at: o.ts,
                device: self.sh.device_name(&o.by).unwrap_or(o.device),
                left: o.left,
                available,
                only_on,
            }
        };
        Ok(all.into_iter().map(row).collect())
    }

    /// Brings back deleted files, or an earlier version of the file at `onto` (path and the
    /// version shown there). The content comes here first.
    pub async fn files_restore(
        &self,
        space: Space,
        versions: &[String],
        onto: Option<(&str, &str)>,
    ) -> Result<(), NodeError> {
        let refs: Vec<Ref> = versions
            .iter()
            .map(|v| parse_version(v))
            .collect::<Result<_, _>>()?;
        let onto = match onto {
            Some((p, v)) => Some((p.to_string(), parse_version(v)?)),
            None => None,
        };
        let r = refs.clone();
        let missing = self
            .sh
            .on(space, false, move |s| {
                let mut out = BTreeSet::new();
                for r in &r {
                    let (hash, _) = s.version(r)?.ok_or(FilesError::NotFound)?;
                    if !hash.is_empty() && !s.has(&hash)? {
                        out.insert(hash);
                    }
                }
                Ok(out)
            })
            .await?;
        let mut got = vec![];
        for hash in missing {
            self.bring(space, &hash).await?;
            got.push(hash);
        }
        if !got.is_empty() {
            take_stored(&self.sh, space, got).await?;
        }
        self.sh
            .on(space, true, move |s| {
                let onto = onto.as_ref().map(|(p, r)| (p.as_str(), r));
                s.restore(&refs, onto)
            })
            .await
    }

    /// Get of the file the list shows at `path`, waiting for it; false if there is none.
    pub(super) async fn get_shown(
        &self,
        space: Space,
        path: &str,
        from: &[String],
    ) -> Result<bool, NodeError> {
        let from = transfers::holders(&self.sh, space, from).unwrap_or_default();
        let Some(v) = find(&self.sh, space, path, &from).await? else {
            return Ok(false);
        };
        let p = path.to_string();
        let sh = self.sh.clone();
        let hash = self
            .sh
            .on(space, true, move |s| {
                let (hash, _) = s.version(&v)?.ok_or(FilesError::NotFound)?;
                let coming = Coming::new(&sh, space, &hash);
                s.get(&p, Some(&v))?;
                Ok((!s.has(&hash)?).then_some((hash, coming)))
            })
            .await?;
        if let Some((hash, _coming)) = hash {
            self.bring(space, &hash).await?;
            take_stored(&self.sh, space, vec![hash]).await?;
        }
        Ok(true)
    }

    /// Fetches content from any holder.
    async fn bring(&self, space: Space, hash: &str) -> Result<(), NodeError> {
        let h = hash.to_string();
        let holders = self.sh.on(space, false, move |s| s.holders(&h)).await?;
        let (_keep, cancel) = pull::no_cancel();
        let mut bad = Ok(());
        for peer in online_first(&self.sh, &holders) {
            let p = Progress::default();
            match pull_blob(
                &self.sh,
                (peer, space),
                hash,
                &p,
                cancel.clone(),
                Duration::ZERO,
            )
            .await
            {
                Ok(()) => return Ok(()),
                Err(e) if e.is_bad_copy() => bad = Err(e),
                Err(PullError::Files(e)) => return Err(NodeError::Files(e)),
                Err(_) => {}
            }
        }
        match bad {
            Err(PullError::Files(e)) => Err(NodeError::Files(e)),
            _ => Err(NodeError::NobodyOn),
        }
    }

    // ------------------------------------------------------------ settings

    pub fn public_period(&self) -> u32 {
        self.sh.files.settings().period_days()
    }

    /// Deleted files and old versions that a shorter period takes now.
    pub async fn public_period_loses(&self, days: u32) -> Result<usize, NodeError> {
        let ms = u64::from(days) * octo_core::files::engine::DAY_MS;
        let mut n = 0;
        for space in SPACES {
            n += self.sh.on(space, false, move |s| s.lost_with(ms)).await?;
        }
        Ok(n)
    }

    fn may_decide(&self) -> Result<(), NodeError> {
        match self.sh.membership().is_guest() {
            true => Err(NodeError::GuestDecides),
            false => Ok(()),
        }
    }

    pub async fn set_public_period(&self, days: u32) -> Result<(), NodeError> {
        self.may_decide()?;
        let me = self.node_id().to_string();
        let r = self.sh.files.change(|s| s.set_period(days, &me, now_ms()));
        r.map_err(NodeError::Files)?;
        self.settings_changed().await;
        Ok(())
    }

    /// Turns the storage of Public on a device on or off. Off, its files stay there as
    /// ordinary files.
    pub async fn set_public_storage(&self, id: &str, on: bool) -> Result<(), NodeError> {
        self.may_decide()?;
        let peer = NodeId::parse(id).map_err(|_| NodeError::UnknownNode)?;
        let me = self.node_id();
        if peer != me {
            if !self.sh.is_member(&peer) {
                return Err(NodeError::UnknownNode);
            }
            if on && self.sh.is_old(&peer) {
                return Err(NodeError::OlderOcto(
                    self.sh.device_name(id).unwrap_or_default(),
                ));
            }
        }
        let r = self.sh.files.change(|s| {
            s.set_public(id, on, &me.to_string(), now_ms());
            Ok(())
        });
        r.map_err(NodeError::Files)?;
        self.settings_changed().await;
        Ok(())
    }

    async fn settings_changed(&self) {
        self.sh.files.wake.notify_one();
        self.sh.files.fetch.notify_one();
        for space in SPACES {
            let _ = self.sh.cmd.send(Cmd::FilesHint(space)).await;
        }
    }

    pub async fn public_storage(&self, id: &str) -> Result<PublicStorageView, NodeError> {
        let peer = NodeId::parse(id).map_err(|_| NodeError::UnknownNode)?;
        let here = peer == self.node_id();
        if !here && !self.sh.is_member(&peer) {
            return Err(NodeError::UnknownNode);
        }
        let node = id.to_string();
        let (done, total) = self
            .sh
            .on(Space::Public, false, move |s| s.progress(&node))
            .await?;
        let old_version = !here && self.sh.is_old(&peer);
        let free = if here {
            let files = self.sh.hub.files().clone();
            let free = tokio::task::spawn_blocking(move || files.free_space(Space::Public)).await;
            free.ok().and_then(Result::ok)
        } else if old_version {
            None
        } else {
            let r = call::<Room>(&self.sh, (peer, Space::Public), "GET", "room", &());
            let r = tokio::time::timeout(ASK_TIMEOUT / 4, r).await;
            r.ok().and_then(Result::ok).map(|r| r.free)
        };
        Ok(PublicStorageView {
            on: self.sh.files.settings().stores_public(id),
            old_version,
            free,
            done,
            total,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// They are asked for at the same time, the large one first.
    #[tokio::test]
    async fn a_file_that_does_not_fit_keeps_no_other_out() {
        let coming = tokio::sync::Mutex::new(0);
        let fits = async |all: u64| {
            tokio::task::yield_now().await;
            all <= 10
        };
        let r = tokio::join!(
            reserve(&coming, 14, fits),
            reserve(&coming, 4, fits),
            reserve(&coming, 6, fits),
            reserve(&coming, 1, fits)
        );
        assert_eq!(r, (false, true, true, false));
        assert_eq!(*coming.lock().await, 10);
    }

    #[test]
    fn older_devices_are_known_after_a_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let id =
            |n: u8| NodeId::parse(&crate::node::node_id(&tmp.path().join(n.to_string())).unwrap());
        let (a, b) = (id(1).unwrap(), id(2).unwrap());
        let old = |s: &State, p| s.peers().get(&p).and_then(|p| p.old);
        let s = State::load(tmp.path()).unwrap();
        s.set_old(a, true, None);
        s.set_old(b, true, None);
        s.set_old(b, false, None);
        let s = State::load(tmp.path()).unwrap();
        assert_eq!((old(&s, a), old(&s, b)), (Some(true), None));
        s.leave();
        assert_eq!(old(&State::load(tmp.path()).unwrap(), a), None);
    }
}
