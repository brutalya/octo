//! Public between devices (`docs/files.md`): what each knows and has goes through the file
//! engine in core; here it is told to the others, asked from them and fetched.
//!
//! A device tells the others that something changed (`files_hint`); they ask for the records
//! that changed since they asked last (`POST changes`) and fetch what they lack by content
//! (`GET blob/<hash>`). Before a copy is removed another holder confirms its own
//! (`POST confirm`). A device that refuses these questions runs an older Octo: it is read as a
//! plain holder through `GET /api/files/public`, and nothing there is changed by itself.
use super::pull::{Progress, PullError};
use super::*;
use octo_core::files::engine::{Ask, Net, Ref, Ver};
use octo_core::files::net_settings::NetSettings as FileSettings;
use octo_core::files::public::PublicFiles;
use octo_core::files::space::{Changes, Old, Removed, Since, Space as PublicSpace};
use octo_core::files::{FileKind, space::deleted_together};
use octo_core::nodes::{
    DeletedFile, FileVersion, PublicEntry, PublicList, PublicStorageView, RemovedCopies,
};
use octo_core::storage::Space;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const PREFIX: &str = "/api/public-sync/";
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
const HINT: &[u8] = br#"{"t":"files_hint"}"#;

pub(super) fn hint() -> &'static [u8] {
    HINT
}

pub(super) fn is_route(uri: &str) -> bool {
    uri.starts_with(PREFIX)
}

/// What this device keeps about Public and the others.
pub(super) struct State {
    file: octo_core::files::net_settings::NetSettingsFile,
    settings: Mutex<FileSettings>,
    peers: Mutex<HashMap<NodeId, Peer>>,
    /// Content that comes for the user now, and for how many: see [`Coming`].
    fetching: Mutex<HashMap<String, usize>>,
    /// Look at the folder and the network again.
    pub(super) wake: tokio::sync::Notify,
    fetch: tokio::sync::Notify,
    /// The devices with an older Octo, also known while they are away after a restart.
    older: std::path::PathBuf,
}

#[derive(Default, Clone)]
struct Peer {
    since: Since,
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
            wake: tokio::sync::Notify::new(),
            fetch: tokio::sync::Notify::new(),
        })
    }

    fn settings(&self) -> FileSettings {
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

    fn fetching(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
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
    hash: String,
}

impl Coming {
    pub(super) fn new(sh: &Arc<Shared>, hash: &str) -> Self {
        *sh.files.fetching().entry(hash.into()).or_default() += 1;
        Self {
            sh: sh.clone(),
            hash: hash.into(),
        }
    }
}

impl Drop for Coming {
    fn drop(&mut self) {
        let mut g = self.sh.files.fetching();
        if let Some(n) = g.get_mut(&self.hash) {
            *n -= 1;
            if *n == 0 {
                g.remove(&self.hash);
            }
        }
    }
}

impl Shared {
    /// The network as the file engine needs it.
    fn files_net(&self) -> Net {
        let s = self.files.settings();
        let me = self.key.node_id();
        let mut net = Net {
            members: [me.to_string()].into(),
            online: [me.to_string()].into(),
            storage: BTreeSet::new(),
            period_ms: u64::from(s.period_days()) * octo_core::files::engine::DAY_MS,
        };
        let up = self.pings.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for m in self.membership().members() {
            net.members.insert(m.node_id.to_string());
            if up.get(&m.node_id).is_some_and(|p| p.0) {
                net.online.insert(m.node_id.to_string());
            }
        }
        net.storage = net.members.iter().cloned().collect();
        net.storage.retain(|n| s.stores_public(n));
        net
    }

    /// Runs `f` on Public with the network as it is now. `change`: refused while the folder
    /// moves.
    pub(super) async fn public<T: Send + 'static>(
        self: &Arc<Self>,
        change: bool,
        f: impl Fn(&PublicSpace, &PublicFiles) -> Result<T, FilesError> + Send + 'static,
    ) -> Result<T, NodeError> {
        let files = self.hub.files().clone();
        files.public_space().set_net(self.files_net());
        tokio::task::spawn_blocking(move || match change {
            true => files.public_at(f),
            false => files.public_read(f),
        })
        .await
        .map_err(|_| NodeError::Internal)?
        .map_err(NodeError::Files)
    }

    fn is_old(&self, peer: &NodeId) -> bool {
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

fn json_reply<T: Serialize>(v: &T) -> Response<Body> {
    match serde_json::to_vec(v) {
        Ok(b) => Response::builder()
            .header("content-type", "application/json")
            .body(Body::from(b))
            .unwrap_or_else(|_| Response::new(Body::empty())),
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    }
}

fn refuse(e: &NodeError) -> Response<Body> {
    let (status, msg) = crate::node_error_parts(e);
    reply(status, &msg)
}

/// Answers a member (tunnel only). Every member reads and changes Public.
pub(super) async fn serve(
    sh: &Arc<Shared>,
    peer: NodeId,
    head: &ReqHead,
    body: Body,
) -> Response<Body> {
    if !sh.may(&peer, Action::ReadPublic) || !sh.may(&peer, Action::ChangePublic) {
        return reply(StatusCode::FORBIDDEN, "not permitted through the tunnel");
    }
    sh.is_there(peer);
    let path = head.uri.split('?').next().unwrap_or_default();
    let rest = path.strip_prefix(PREFIX).unwrap_or_default();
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
            match sh.public(false, move |s, d| s.since(d, &q.since)).await {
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
            match confirm(sh, peer, ask).await {
                Ok(yes) => json_reply(&Confirmed { yes }),
                Err(e) => refuse(&e),
            }
        }
        ("GET", "room") => {
            let files = sh.hub.files().clone();
            let free = tokio::task::spawn_blocking(move || files.free_space(Space::Public)).await;
            match free {
                Ok(Ok(free)) => json_reply(&Room { free }),
                _ => reply(StatusCode::CONFLICT, "Public folder is not available"),
            }
        }
        ("GET", blob) => match blob.strip_prefix("blob/") {
            Some(hash) => serve_blob(sh, hash, head).await,
            None => reply(StatusCode::NOT_FOUND, "not found"),
        },
        _ => reply(StatusCode::NOT_FOUND, "not found"),
    }
}

/// Another device wants to remove its copy.
async fn confirm(sh: &Arc<Shared>, peer: NodeId, ask: Ask) -> Result<bool, NodeError> {
    let a = ask.clone();
    if sh.public(true, move |s, d| s.confirm(d, &a)).await? {
        return Ok(true);
    }
    // perhaps it knows a version that did not reach this device yet
    let news = tokio::time::timeout(ASK_TIMEOUT / 2, pull_changes(sh, peer)).await;
    if !matches!(news, Ok(Ok(()))) {
        return Ok(false);
    }
    sh.public(true, move |s, d| s.confirm(d, &ask)).await
}

async fn serve_blob(sh: &Arc<Shared>, hash: &str, head: &ReqHead) -> Response<Body> {
    use std::io::Seek;
    let header = |name: &str| {
        let h = head.headers.iter();
        let mut h = h.filter(|(k, _)| k.eq_ignore_ascii_case(name));
        h.next().map(|(_, v)| v.clone())
    };
    // content never changes under its hash: a cut transfer just goes on
    let from = header("range")
        .and_then(|r| {
            r.strip_prefix("bytes=")?
                .strip_suffix('-')?
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(0);
    let h = hash.to_string();
    let open = sh.public(false, move |s, d| {
        let mut f = std::fs::File::open(s.content(d, &h)?)?;
        let size = f.metadata()?.len();
        let start = if from < size { from } else { 0 };
        f.seek(std::io::SeekFrom::Start(start))?;
        Ok((f, size, start))
    });
    match open.await {
        Ok((f, size, start)) => Response::builder()
            .status(match start {
                0 => StatusCode::OK,
                _ => StatusCode::PARTIAL_CONTENT,
            })
            .header("content-type", "application/octet-stream")
            .header("content-length", size - start)
            .header("etag", format!("\"{hash}\""))
            .body(crate::bridge::reader_body(f))
            .unwrap_or_else(|_| Response::new(Body::empty())),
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
    peer: NodeId,
    method: &str,
    rest: &str,
    body: &impl Serialize,
) -> Result<T, CallError> {
    let head = ReqHead {
        method: method.into(),
        uri: format!("{PREFIX}{rest}"),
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
async fn pull_changes(sh: &Arc<Shared>, peer: NodeId) -> Result<(), CallError> {
    loop {
        let known = sh.public(false, |s, d| s.known(d)).await;
        let mut since = {
            let g = sh.files.peers();
            g.get(&peer).map(|p| p.since.clone()).unwrap_or_default()
        };
        since.holdings = known.map_err(|_| CallError::Failed)?;
        let q = AskChanges {
            since,
            settings: sh.files.settings(),
        };
        let told: Told = call(sh, peer, "POST", "changes", &q).await?;
        take_settings(sh, &peer, &told.settings);
        let (run, upto, more) = (
            told.changes.run.clone(),
            told.changes.upto,
            told.changes.more,
        );
        let changes = Mutex::new(Some(told.changes));
        let sh2 = sh.clone();
        sh.public(true, move |s, d| {
            let c = changes.lock().unwrap_or_else(|e| e.into_inner()).take();
            let still = || sh2.is_member(&peer);
            c.map_or(Ok(()), |c| s.merge(d, c, &still))
        })
        .await
        .map_err(|_| CallError::Failed)?;
        if !sh.is_member(&peer) {
            return Err(CallError::Failed);
        }
        sh.is_there(peer);
        let since = Since {
            run,
            upto,
            ..Default::default()
        };
        sh.files.set_old(peer, false, Some(since));
        if !more {
            return Ok(());
        }
    }
}

/// Asks `peer` for changes, unless that is running: then once more after it.
pub(super) fn trigger(sh: &Arc<Shared>, peer: NodeId) {
    {
        let mut g = sh.public_pulls.lock().unwrap_or_else(|e| e.into_inner());
        let slot = g.entry(peer).or_default();
        if slot.running {
            slot.dirty = true;
            return;
        }
        slot.running = true;
    }
    let sh2 = sh.clone();
    sh.spawn(async move {
        loop {
            match pull_changes(&sh2, peer).await {
                Ok(()) => sh2.files.fetch.notify_one(),
                Err(CallError::Old) => {
                    sh2.files.set_old(peer, true, None);
                    sync::pull_from_older(&sh2, peer).await;
                }
                Err(CallError::Failed) => {}
            }
            let mut g = sh2.public_pulls.lock().unwrap_or_else(|e| e.into_inner());
            let slot = g.entry(peer).or_default();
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
    path: &str,
    from: &[NodeId],
) -> Result<Option<Ref>, NodeError> {
    if let Some(v) = shown(sh, path).await? {
        return Ok(Some(v));
    }
    let up = sh.pings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let me = sh.key.node_id();
    let ask = from
        .iter()
        .filter(|p| **p != me && up.get(p).is_some_and(|p| p.0) && !sh.is_old(p))
        .filter(|p| sh.may(p, Action::ChangePublic))
        .map(|p| tokio::time::timeout(ASK_FIRST, pull_changes(sh, *p)));
    futures_util::future::join_all(ask).await;
    shown(sh, path).await
}

/// The version the list shows at `path`, if any device in it has the content.
async fn shown(sh: &Arc<Shared>, path: &str) -> Result<Option<Ref>, NodeError> {
    let p = path.to_string();
    sh.public(false, move |s, d| {
        let Some(v) = s.shown(d, &p)? else {
            return Ok(None);
        };
        let Some((hash, _)) = s.version(d, &v)? else {
            return Ok(None);
        };
        Ok((!s.holders(d, &hash)?.is_empty()).then_some(v))
    })
    .await
}

/// Fetches content from `peer` to this device; [`PublicSpace::stored`] then takes it.
pub(super) async fn pull_blob(
    sh: &Arc<Shared>,
    peer: NodeId,
    hash: &str,
    progress: &Progress,
    cancel: watch::Receiver<bool>,
    wait: Duration,
) -> Result<(), PullError> {
    let files = sh.hub.files().clone();
    let (store, h) = (files.clone(), hash.to_string());
    let frozen = move || store.public_moving();
    let sink = move |total: Option<u64>, mut reader: crate::bridge::ChannelReader| {
        if let Some(t) = total {
            let r = files.ensure_space(Space::Public, t);
            r.map_err(PullError::Files)?;
        }
        files
            .public_do(|s, d| s.arrived(d, &h, &mut reader))
            .map_err(PullError::Files)
    };
    let uri = blob_uri(hash);
    pull::pull_resuming(sh, peer, &uri, progress, cancel, (wait, frozen), sink).await
}

pub(super) fn blob_uri(hash: &str) -> String {
    format!("{PREFIX}blob/{hash}")
}

pub(super) async fn take_stored(sh: &Arc<Shared>, hashes: Vec<String>) -> Result<(), NodeError> {
    sh.public(true, move |s, d| s.stored(d, &hashes)).await
}

/// The user cancelled a Get: the file does not come by itself later.
pub(super) async fn no_longer_wanted(sh: &Arc<Shared>, path: &str) {
    let p = path.to_string();
    let r = sh.public(true, move |s, d| s.unwant(d, &p)).await;
    if let Err(e) = r {
        eprintln!("octo: cancelling a Public file: {e}");
    }
}

/// Brings here what belongs here.
async fn fetch_loop(sh: Arc<Shared>) {
    loop {
        let got = fetch_round(&sh).await;
        // with something fetched there may be more; else until something changes
        if !got {
            tokio::select! {
                _ = sh.files.fetch.notified() => {}
                _ = tokio::time::sleep(FETCH_AGAIN) => {}
            }
        }
    }
}

async fn fetch_round(sh: &Arc<Shared>) -> bool {
    use futures_util::StreamExt as _;
    let Ok(mut todo) = sh.public(false, |s, d| s.fetches(d)).await else {
        return false;
    };
    {
        let busy = sh.files.fetching();
        todo.retain(|f| !f.from.is_empty() && !busy.contains_key(&f.hash));
    }
    todo.truncate(1000);
    let (_keep, cancel) = pull::no_cancel();
    let wait = sh.opts.resume_wait.min(FETCH_AGAIN);
    let jobs = todo.into_iter().map(|f| {
        let cancel = cancel.clone();
        async move {
            if sh.files.fetching().contains_key(&f.hash) {
                return None; // the user asked for it meanwhile
            }
            for peer in online_first(sh, &f.from) {
                let p = Progress::default();
                match pull_blob(sh, peer, &f.hash, &p, cancel.clone(), wait).await {
                    Ok(()) => return Some(f.hash),
                    // no other holder changes that
                    Err(PullError::Files(
                        FilesError::NoSpace { .. } | FilesError::Moving | FilesError::Unavailable,
                    )) => return None,
                    Err(PullError::Offline { .. } | PullError::Refused { .. }) => {}
                    Err(e) => eprintln!("octo: a Public file from {peer}: {e:?}"),
                }
            }
            None
        }
    });
    let mut stream = futures_util::stream::iter(jobs).buffer_unordered(FETCH_AT_ONCE);
    let (mut got, mut any) = (vec![], false);
    let mut since = tokio::time::Instant::now();
    loop {
        let next = futures_util::StreamExt::next(&mut stream).await;
        let end = next.is_none();
        if let Some(Some(hash)) = next {
            got.push(hash);
        }
        if !got.is_empty() && (end || got.len() >= TAKE_FILES || since.elapsed() > TAKE_EVERY) {
            any |= take_stored(sh, std::mem::take(&mut got)).await.is_ok();
            since = tokio::time::Instant::now();
        }
        if end {
            return any;
        }
    }
}

/// Asks holders to confirm that they keep the content; how many copies must stay here.
async fn ask_holders(sh: &Arc<Shared>, asks: Vec<Ask>) -> Result<usize, NodeError> {
    use futures_util::StreamExt as _;
    let net = sh.files_net();
    let jobs = asks.into_iter().map(|a| {
        let net = &net;
        async move {
            let hash = a.hash.clone();
            let holders = sh.public(false, move |s, d| s.holders(d, &hash)).await;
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
                let r = call::<Confirmed>(sh, peer, "POST", "confirm", &a);
                if let Ok(Ok(Confirmed { yes: true })) = tokio::time::timeout(ASK_TIMEOUT, r).await
                {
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
    sh.public(true, move |s, d| s.answered(d, &all)).await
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
    sh.spawn(tell_loop(sh.clone()));
    let mut settings = sh.hub.watch_net();
    let mut watch = Watch::new();
    let mut told: Option<(String, bool)> = None;
    let mut asking: Option<AbortHandle> = None;
    loop {
        let start = tokio::time::Instant::now();
        let now = (sh.name(), sh.net().public_sync);
        if told.as_ref() != Some(&now) {
            let (name, on) = now.clone();
            let set = move |s: &PublicSpace, d: &PublicFiles| {
                s.set_device(d, &name)?;
                s.set_autosync(d, on)
            };
            if sh.public(true, set).await.is_ok() {
                told = Some(now);
                sh.files.fetch.notify_one();
            }
        }
        let hub = sh.hub.clone();
        hub.files().public_space().set_net(sh.files_net());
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
        if asking.as_ref().is_none_or(AbortHandle::is_finished)
            && let Ok(asks) = sh.public(true, |s, d| s.upkeep(d)).await
            && !asks.is_empty()
        {
            let sh2 = sh.clone();
            asking = Some(sh.spawn(async move {
                let _ = ask_holders(&sh2, asks).await;
            }));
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
async fn tell_loop(sh: Arc<Shared>) {
    let mut changes = sh.hub.files().public_space().changes();
    while changes.changed().await.is_ok() {
        tokio::time::sleep(DEBOUNCE).await;
        changes.mark_unchanged();
        sh.files.fetch.notify_one();
        let _ = sh.cmd.send(Cmd::FilesHint).await;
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
    async fn public<T: Send + 'static>(
        &self,
        change: bool,
        f: impl Fn(&PublicSpace, &PublicFiles) -> Result<T, FilesError> + Send + 'static,
    ) -> Result<T, NodeError> {
        self.sh.public(change, f).await
    }

    /// Public as every device sees it, and which members run an older Octo (their files come
    /// from their own list).
    pub async fn public_list(&self) -> Result<PublicList, NodeError> {
        let (lines, available) = self
            .public(false, |s, d| Ok((s.list(d)?, s.available(d)?)))
            .await?;
        let older = self.sh.membership();
        let older = older
            .members()
            .iter()
            .filter(|m| self.sh.is_old(&m.node_id));
        Ok(PublicList {
            available,
            older: older.map(|m| m.node_id.to_string()).collect(),
            entries: lines
                .into_iter()
                .map(|l| PublicEntry {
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

    pub async fn public_rename(
        &self,
        path: &str,
        version: Option<&str>,
        to: &str,
    ) -> Result<(), NodeError> {
        let (path, to, shown) = (path.to_string(), to.to_string(), parse_shown(version)?);
        self.public(true, move |s, d| s.rename(d, &path, shown.as_ref(), &to))
            .await
    }

    /// Delete everywhere.
    pub async fn public_delete(&self, path: &str, version: Option<&str>) -> Result<(), NodeError> {
        let (path, shown) = (path.to_string(), parse_shown(version)?);
        self.public(true, move |s, d| s.delete(d, &path, shown.as_ref()))
            .await
    }

    /// Remove from this device; copies nobody else has stay.
    pub async fn public_remove(
        &self,
        path: &str,
        version: Option<&str>,
    ) -> Result<RemovedCopies, NodeError> {
        let (path, shown) = (path.to_string(), parse_shown(version)?);
        let r = self
            .public(true, move |s, d| s.remove(d, &path, shown.as_ref()))
            .await?;
        let kept = match r {
            Removed::Done => 0,
            Removed::Ask(asks) => ask_holders(&self.sh, asks).await?,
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

    pub async fn public_deleted(&self) -> Result<Vec<DeletedFile>, NodeError> {
        let all = self.public(false, |s, d| s.deleted(d)).await?;
        let net = self.sh.files_net();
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

    pub async fn public_versions(&self, path: &str) -> Result<Vec<FileVersion>, NodeError> {
        let path = path.to_string();
        let all = self.public(false, move |s, d| s.versions(d, &path)).await?;
        let net = self.sh.files_net();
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
    pub async fn public_restore(
        &self,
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
            .public(false, move |s, d| {
                let mut out = BTreeSet::new();
                for r in &r {
                    let (hash, _) = s.version(d, r)?.ok_or(FilesError::NotFound)?;
                    if !hash.is_empty() && !s.has(d, &hash)? {
                        out.insert(hash);
                    }
                }
                Ok(out)
            })
            .await?;
        let mut got = vec![];
        for hash in missing {
            self.bring(&hash).await?;
            got.push(hash);
        }
        if !got.is_empty() {
            take_stored(&self.sh, got).await?;
        }
        self.public(true, move |s, d| {
            let onto = onto.as_ref().map(|(p, r)| (p.as_str(), r));
            s.restore(d, &refs, onto)
        })
        .await
    }

    /// Get of the file the list shows at `path`, waiting for it; false if there is none.
    pub(super) async fn get_shown(&self, path: &str, from: &[String]) -> Result<bool, NodeError> {
        let from = transfers::holders(&self.sh, Space::Public, from).unwrap_or_default();
        let Some(v) = find(&self.sh, path, &from).await? else {
            return Ok(false);
        };
        let p = path.to_string();
        let sh = self.sh.clone();
        let hash = self
            .public(true, move |s, d| {
                let (hash, _) = s.version(d, &v)?.ok_or(FilesError::NotFound)?;
                let coming = Coming::new(&sh, &hash);
                s.get(d, &p, Some(&v))?;
                Ok((!s.has(d, &hash)?).then_some((hash, coming)))
            })
            .await?;
        if let Some((hash, _coming)) = hash {
            self.bring(&hash).await?;
            take_stored(&self.sh, vec![hash]).await?;
        }
        Ok(true)
    }

    /// Fetches content from any holder.
    async fn bring(&self, hash: &str) -> Result<(), NodeError> {
        let h = hash.to_string();
        let holders = self.public(false, move |s, d| s.holders(d, &h)).await?;
        let (_keep, cancel) = pull::no_cancel();
        for peer in online_first(&self.sh, &holders) {
            let p = Progress::default();
            match pull_blob(&self.sh, peer, hash, &p, cancel.clone(), Duration::ZERO).await {
                Ok(()) => return Ok(()),
                Err(PullError::Files(e)) => return Err(NodeError::Files(e)),
                Err(_) => {}
            }
        }
        Err(NodeError::Share(ShareError::Offline))
    }

    // ------------------------------------------------------------ settings

    pub fn public_period(&self) -> u32 {
        self.sh.files.settings().period_days()
    }

    /// Deleted files and old versions that a shorter period takes now.
    pub async fn public_period_loses(&self, days: u32) -> Result<usize, NodeError> {
        let ms = u64::from(days) * octo_core::files::engine::DAY_MS;
        self.public(false, move |s, d| s.lost_with(d, ms)).await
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
        let _ = self.sh.cmd.send(Cmd::FilesHint).await;
    }

    pub async fn public_storage(&self, id: &str) -> Result<PublicStorageView, NodeError> {
        let peer = NodeId::parse(id).map_err(|_| NodeError::UnknownNode)?;
        let here = peer == self.node_id();
        if !here && !self.sh.is_member(&peer) {
            return Err(NodeError::UnknownNode);
        }
        let node = id.to_string();
        let (done, total) = self.public(false, move |s, d| s.progress(d, &node)).await?;
        let old_version = !here && self.sh.is_old(&peer);
        let free = if here {
            let files = self.sh.hub.files().clone();
            let free = tokio::task::spawn_blocking(move || files.free_space(Space::Public)).await;
            free.ok().and_then(Result::ok)
        } else if old_version {
            None
        } else {
            let r = call::<Room>(&self.sh, peer, "GET", "room", &());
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
