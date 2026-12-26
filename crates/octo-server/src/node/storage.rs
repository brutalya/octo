//! Private on storage devices without access to it (`docs/files.md`). Such a device keeps
//! content and records sealed ([`SealedStore`]); devices with access do the thinking.
//!
//! One task per storage device runs a round after every change of Private, when the device
//! connects or says that something changed there (`store_hint`), and every `storage_every`: it
//! reads the records of the others kept there, puts its own, sends the content that is missing
//! and purges what is over. Content nobody else can bring is passed on from another storage
//! device, sealed as it is.
//!
//! The storage device takes requests only from members with access that manage, and writes only
//! while its storage is on. It deletes nothing by itself but what such a device purges by rule
//! 5, or everything at `DELETE stored`, sent when the user asks for it and refused while storage
//! is on.
use super::files::{self, blob_reply, json_reply, range_from, refuse};
use super::pull::{Progress, PullError};
use super::*;
use octo_core::crypto::stream::encrypted_len;
use octo_core::files::engine::{Ask, OnlyOn, Purge, Records};
use octo_core::files::sealed::{Kept, SealKeys, SealedStore, is_id};
use octo_core::nodes::{StorageView, WaitReason};
use octo_core::storage::Space;
use serde::{Deserialize, Serialize};

const PREFIX: &str = "/api/sync/private-store/";
/// Largest records or state of a storage device.
const MAX_STATE: u64 = 256 << 20;
/// What happens within this time goes out together.
const DEBOUNCE: Duration = Duration::from_secs(1);
/// Content sent to one storage device at the same time.
const SEND_AT_ONCE: usize = 3;
/// After so many sent files the list says where they are.
const TELL_AFTER: usize = 64;
/// How long a small question may take.
const ASK_TIMEOUT: Duration = Duration::from_secs(5);
const HINT: &[u8] = br#"{"t":"store_hint"}"#;

pub(super) fn is_route(uri: &str) -> bool {
    uri.starts_with(PREFIX)
}

/// An upload (content or records) streams in like a file upload.
pub(super) fn streams(head: &ReqHead) -> bool {
    head.method == "PUT" && is_route(&head.uri)
}

pub(super) fn hint() -> &'static [u8] {
    HINT
}

pub(super) struct Stores {
    /// What this device keeps for the others while it has no access itself.
    here: Arc<SealedStore>,
    /// Look at the storage devices, and at the access of this one, again.
    pub(super) wake: tokio::sync::Notify,
    /// The store here changed.
    changed: tokio::sync::Notify,
    /// Why the last round with a storage device did not end.
    waits: Mutex<HashMap<NodeId, WaitReason>>,
    /// Members that say they store Private while no device with access told this one what they
    /// are: it got back in with the recovery phrase through one of them.
    found: Mutex<std::collections::HashSet<NodeId>>,
    /// Members that answered that since they connected.
    asked: Mutex<std::collections::HashSet<NodeId>>,
    /// Changes when this device leaves Private: what a round remembers is void.
    left: std::sync::atomic::AtomicU64,
}

impl Stores {
    pub(super) fn new(data: &Path, me: &NodeId) -> Self {
        Self {
            here: Arc::new(SealedStore::new(
                &data.join("private-store"),
                &me.to_string(),
            )),
            wake: tokio::sync::Notify::new(),
            changed: tokio::sync::Notify::new(),
            waits: Mutex::default(),
            found: Mutex::default(),
            asked: Mutex::default(),
            left: Default::default(),
        }
    }

    fn waits(&self) -> std::sync::MutexGuard<'_, HashMap<NodeId, WaitReason>> {
        self.waits.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn found(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<NodeId>> {
        self.found.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn asked(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<NodeId>> {
        self.asked.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `peer` is here again.
    pub(super) fn connected(&self, peer: &NodeId) {
        self.asked().remove(peer);
        self.wake.notify_one();
    }

    pub(super) fn leave(&self) {
        self.left.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.waits().clear();
        self.found().clear();
        self.wake.notify_one();
    }
}

impl Shared {
    /// Whether `peer` has access and manages. (A device without access serves no Private, so
    /// [`Shared::may`] says no to everyone here; the store is sealed, so the member's own
    /// properties decide.)
    fn may_use_store(&self, peer: &NodeId) -> bool {
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        g.get(peer)
            .is_some_and(|m| access::authorize(m.caller(false), Action::Manage))
    }

    /// Whether this device keeps Private sealed now: with access it has the files themselves.
    fn seals_here(&self) -> bool {
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        g.is_guest() && g.stores_here()
    }

    /// Whether what `peer` has of Private is sealed, for this device to read: also what it
    /// kept before its storage was turned off.
    fn sealed_at(&self, peer: &NodeId) -> bool {
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        !g.is_guest() && g.get(peer).is_some_and(|m| !m.in_private())
    }

    /// Whether `peer` keeps Private sealed for this device now.
    fn stores_at(&self, peer: &NodeId) -> bool {
        self.sealed_at(peer) && {
            let g = self.members.read().unwrap_or_else(|e| e.into_inner());
            self.stores_private(&g, peer)
        }
    }

    /// Whether `node` has any Private content, as far as this device knows.
    pub(super) fn still_has(&self, node: &str) -> bool {
        self.hub.files().private().is_ok_and(|p| p.has_any(node))
    }

    /// Whether member `id` stores Private, as far as this device knows.
    pub(super) fn stores_private(&self, g: &Membership, id: &NodeId) -> bool {
        g.get(id).is_some_and(|m| m.stores)
            || (g.change_of(id).is_none() && self.stores.found().contains(id))
    }

    /// Members nobody told this device about, and which did not answer yet.
    fn unknown_members(&self) -> Vec<NodeId> {
        let g = self.membership();
        let asked = self.stores.asked().clone();
        let new = g
            .members()
            .iter()
            .filter(|m| !m.in_private() && !m.stores && g.change_of(&m.node_id).is_none());
        let ids = new.map(|m| m.node_id);
        ids.filter(|p| !asked.contains(p)).collect()
    }

    fn seal_keys(&self) -> Option<Arc<SealKeys>> {
        match self.master() {
            Ok(s) => s.map(|s| Arc::new(SealKeys::from_master(&s.key))),
            Err(e) => {
                eprintln!("octo: master key: {e}");
                None
            }
        }
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, FilesError> + Send + 'static,
) -> Result<T, NodeError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| NodeError::Internal)?
        .map_err(NodeError::Files)
}

// ---------------------------------------------------------------- the storage device

#[derive(Serialize, Deserialize)]
struct Room {
    /// It keeps Private sealed now.
    #[serde(default)]
    on: bool,
    used: u64,
    free: u64,
}

#[derive(Serialize, Deserialize)]
struct AskKept {
    id: String,
    rev: u64,
}

#[derive(Serialize, Deserialize)]
struct Yes {
    yes: bool,
}

#[derive(Serialize, Deserialize)]
struct Purges {
    what: Vec<Purge>,
    seen: u64,
}

#[derive(Serialize, Deserialize)]
struct Forget {
    node: String,
    seen: u64,
}

/// Records of a newer revision are here.
#[derive(Serialize, Deserialize)]
struct Newer {
    rev: u64,
}

fn room(store: &SealedStore, on: bool) -> Result<Room, FilesError> {
    Ok(Room {
        on,
        used: store.used()?,
        free: store.free()?,
    })
}

fn query(uri: &str, key: &str) -> Option<u64> {
    let (_, q) = uri.split_once('?')?;
    let mut all = url::form_urlencoded::parse(q.as_bytes());
    all.find(|(k, _)| k == key)?.1.parse().ok()
}

fn answer<T: Serialize>(r: Result<T, NodeError>) -> Response<Body> {
    match r {
        Ok(v) => json_reply(&v),
        Err(e) => refuse(&e),
    }
}

/// Serves a member's request to the store here (tunnel only).
pub(super) async fn serve(
    sh: &Arc<Shared>,
    peer: NodeId,
    head: &ReqHead,
    body: Body,
) -> Response<Body> {
    // Not 403, which an older Octo answers to a question it does not know: this device may
    // hear only later that the other one has access.
    if !sh.may_use_store(&peer) {
        return reply(StatusCode::CONFLICT, "not permitted");
    }
    let store = sh.stores.here.clone();
    let path = head.uri.split('?').next().unwrap_or_default();
    let rest = path.strip_prefix(PREFIX).unwrap_or_default();
    let parts: Vec<&str> = rest.split('/').collect();
    let writes = head.method != "GET" && head.method != "DELETE";
    if writes && !sh.seals_here() {
        return reply(StatusCode::CONFLICT, "storage is off");
    }
    if head.method == "PUT" {
        return put(sh, peer, head, &parts, body).await;
    }
    let bytes = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(b) => b,
        Err(_) => return reply(StatusCode::PAYLOAD_TOO_LARGE, "request body too large"),
    };
    let bad = || reply(StatusCode::BAD_REQUEST, "bad request");
    match (head.method.as_str(), parts.as_slice()) {
        ("GET", ["state"]) => answer(blocking(move || store.kept()).await),
        ("GET", ["space"]) => {
            let on = sh.seals_here();
            answer(blocking(move || room(&store, on)).await)
        }
        ("GET", ["records", node]) => {
            let node = node.to_string();
            match blocking(move || store.records(&node)).await {
                Ok((rev, b)) => {
                    blob_reply(&rev.to_string(), b.len() as u64, 0, std::io::Cursor::new(b))
                }
                Err(e) => refuse(&e),
            }
        }
        ("GET", ["blob", id]) => {
            use std::io::{Seek, SeekFrom};
            let (name, from) = (id.to_string(), range_from(head));
            let open = move || {
                let (size, mut f) = store.open_blob(&name)?;
                let start = if from < size { from } else { 0 };
                f.seek(SeekFrom::Start(start))?;
                Ok((size, start, f))
            };
            match blocking(open).await {
                Ok((size, start, f)) => blob_reply(id, size, start, f),
                Err(e) => refuse(&e),
            }
        }
        ("POST", ["confirm"]) => {
            let Ok(q) = serde_json::from_slice::<AskKept>(&bytes) else {
                return bad();
            };
            let node = peer.to_string();
            let yes = blocking(move || store.confirm(&q.id, &node, q.rev)).await;
            // still so: it was not turned off, and has not got access, meanwhile
            answer(yes.map(|yes| Yes {
                yes: yes && sh.seals_here(),
            }))
        }
        ("POST", ["purge"]) => {
            let Ok(q) = serde_json::from_slice::<Purges>(&bytes) else {
                return bad();
            };
            let r = blocking(move || store.purge(&q.what, q.seen)).await;
            sh.stores.changed.notify_one();
            answer(r.map(|r| Yes { yes: r.is_some() }))
        }
        ("POST", ["forget"]) => {
            let Ok(q) = serde_json::from_slice::<Forget>(&bytes) else {
                return bad();
            };
            // records of a device in the network are its own to write
            let there = NodeId::parse(&q.node).is_ok_and(|n| sh.is_member(&n));
            if there {
                return reply(StatusCode::CONFLICT, "that device is in the network");
            }
            let r = blocking(move || store.forget_records(&q.node, q.seen)).await;
            answer(r.map(|r| Yes { yes: r.is_some() }))
        }
        ("DELETE", ["stored"]) => {
            if sh.membership().stores_here() {
                return reply(StatusCode::CONFLICT, "storage is on");
            }
            let r = blocking(move || store.clear()).await;
            sh.stores.changed.notify_one();
            answer(r)
        }
        _ => reply(StatusCode::NOT_FOUND, "not found"),
    }
}

/// Takes content or the caller's own records.
async fn put(
    sh: &Arc<Shared>,
    peer: NodeId,
    head: &ReqHead,
    parts: &[&str],
    body: Body,
) -> Response<Body> {
    let Some(size) = query(&head.uri, "size") else {
        return reply(StatusCode::BAD_REQUEST, "size missing");
    };
    let store = sh.stores.here.clone();
    let reserve = sh.opts.storage_reserve;
    let room = store.clone();
    let room = blocking(move || {
        let (needed, free) = (size.saturating_add(reserve), room.free()?);
        match free < needed {
            true => Err(FilesError::NoSpace { needed, free }),
            false => Ok(()),
        }
    });
    if let Err(e) = room.await {
        return refuse(&e);
    }
    let r = match parts {
        ["blob", id] if is_id(id) => {
            let (s, x) = (store.clone(), id.to_string());
            let have = move || Ok(s.kept()?.state.contents().contains(&x));
            if matches!(blocking(have).await, Ok(true)) {
                return answer(Ok(())); // another device was first
            }
            let id = id.to_string();
            take(body, move |r| store.put_blob(&id, r, size).map(Ok)).await
        }
        ["records"] => {
            let Some(rev) = query(&head.uri, "rev").filter(|_| size <= MAX_STATE) else {
                return reply(StatusCode::BAD_REQUEST, "bad request");
            };
            let node = peer.to_string();
            take(body, move |r| store.put_records(&node, rev, r, size)).await
        }
        _ => return reply(StatusCode::NOT_FOUND, "not found"),
    };
    match r {
        Some(Ok(Ok(()))) => {
            sh.stores.changed.notify_one();
            answer(Ok(()))
        }
        Some(Ok(Err(rev))) => {
            let mut r = json_reply(&Newer { rev });
            *r.status_mut() = StatusCode::PRECONDITION_FAILED;
            r
        }
        Some(Err(FilesError::HashMismatch)) => reply(StatusCode::BAD_REQUEST, "not as announced"),
        Some(Err(e)) => refuse(&NodeError::Files(e)),
        None => reply(StatusCode::BAD_REQUEST, "upload cut off"),
    }
}

/// Streams `body` into `put` on a blocking thread. None: it was cut off.
async fn take<T: Send + 'static>(
    body: Body,
    put: impl FnOnce(&mut dyn std::io::Read) -> Result<T, FilesError> + Send + 'static,
) -> Option<Result<T, FilesError>> {
    let (feed, mut reader) = crate::bridge::channel();
    let writer = tokio::task::spawn_blocking(move || put(&mut reader));
    let mut data = body.into_data_stream();
    loop {
        match data.next().await {
            Some(Ok(c)) => {
                if !feed.send(c).await {
                    break; // the writer ended: its result is the answer
                }
            }
            Some(Err(_)) => {
                feed.fail("upload cut off").await;
                let _ = writer.await;
                return None;
            }
            None => {
                feed.finish().await;
                break;
            }
        }
    }
    writer.await.ok()
}

// ---------------------------------------------------------------- devices with access

#[derive(Debug, thiserror::Error)]
enum StoreError {
    #[error("{0}")]
    Node(#[from] NodeError),
    #[error("refused ({0})")]
    Refused(u16),
    /// It has newer records of this device.
    #[error("newer records there")]
    Newer(u64),
    #[error("out of Private")]
    Out,
    #[error("the content is not what it should be")]
    Content,
}

impl StoreError {
    fn reason(&self) -> WaitReason {
        match self {
            Self::Node(NodeError::Unreachable) => WaitReason::Offline,
            Self::Refused(507) => WaitReason::NoSpace,
            Self::Refused(409) => WaitReason::NotReady,
            Self::Refused(403 | 404) => WaitReason::OldVersion,
            _ => WaitReason::Error,
        }
    }
}

/// One request to the store of `peer`; the answer's body when it is a success.
async fn call(
    sh: &Arc<Shared>,
    peer: NodeId,
    method: &str,
    rest: &str,
    body: Body,
) -> Result<Vec<u8>, StoreError> {
    let head = ReqHead {
        method: method.into(),
        uri: format!("{PREFIX}{rest}"),
        headers: vec![],
    };
    let (mut f, _link, early) = sh.send_streamed(peer, &head, body).await?;
    let resp = match early {
        Some(h) => h,
        None => {
            // An upload is answered once stored.
            let wait = match method {
                "PUT" => UPLOAD_ANSWER_TIMEOUT,
                _ => sh.opts.answer_timeout,
            };
            match tokio::time::timeout(wait, f.read_head::<RespHead>()).await {
                Ok(Ok(h)) => h,
                _ => return Err(NodeError::Unreachable.into()),
            }
        }
    };
    let mut out = Vec::new();
    loop {
        match sh.next_chunk(&peer, &mut f).await {
            Ok(Some(c)) => out.extend_from_slice(&c),
            Ok(None) => break,
            // the status of a refused upload is enough
            Err(_) if resp.status != 200 => break,
            Err(_) => return Err(NodeError::Unreachable.into()),
        }
        if out.len() as u64 > MAX_STATE {
            return Err(NodeError::TooLarge.into());
        }
    }
    match resp.status {
        200 => Ok(out),
        412 => match serde_json::from_slice::<Newer>(&out) {
            Ok(n) => Err(StoreError::Newer(n.rev)),
            Err(_) => Err(StoreError::Refused(412)),
        },
        s => Err(StoreError::Refused(s)),
    }
}

async fn ask<T: serde::de::DeserializeOwned>(
    sh: &Arc<Shared>,
    peer: NodeId,
    method: &str,
    rest: &str,
    body: &impl Serialize,
) -> Result<T, StoreError> {
    let b = serde_json::to_vec(body).map_err(|_| NodeError::Internal)?;
    let got = call(sh, peer, method, rest, Body::from(b)).await?;
    Ok(serde_json::from_slice(&got).map_err(|_| NodeError::Internal)?)
}

/// What `peer` has. It may speak only for itself: said of another device, that one's files
/// would seem gone or safe.
async fn state_of(sh: &Arc<Shared>, peer: NodeId) -> Result<Kept, StoreError> {
    let kept: Kept = ask(sh, peer, "GET", "state", &()).await?;
    match kept.state.node() == peer.to_string() {
        true => Ok(kept),
        false => Err(StoreError::Content),
    }
}

/// Whether device `node` wrote the records with this proof.
fn signed(node: &str, msg: &[u8], proof: &[u8]) -> bool {
    NodeId::parse(node).is_ok_and(|n| n.signed(msg, proof))
}

fn sealed_uri(keys: &SealKeys, hash: &str) -> String {
    format!("{PREFIX}blob/{}", keys.id_of(hash))
}

/// Fetches content from the store of `peer` to this device and opens it.
pub(super) async fn pull(
    sh: &Arc<Shared>,
    peer: NodeId,
    hash: &str,
    progress: &Progress,
    cancel: watch::Receiver<bool>,
    wait: Duration,
) -> Result<(), PullError> {
    let Some(keys) = sh.seal_keys().filter(|_| sh.sealed_at(&peer)) else {
        return Err(PullError::Offline { moved: false });
    };
    let uri = sealed_uri(&keys, hash);
    let files = sh.hub.files().clone();
    let h = hash.to_string();
    let sink = move |total: Option<u64>, reader: crate::bridge::ChannelReader| {
        if let Some(t) = total {
            files
                .ensure_space(Space::Private, t)
                .map_err(PullError::Files)?;
        }
        let bad = |e| PullError::Files(octo_core::files::private::stream_err(e));
        let mut plain = keys.open(&keys.id_of(&h), reader).map_err(bad)?;
        files::arrived(&files, Space::Private, &h, &mut plain)
    };
    super::pull::pull_resuming(sh, peer, &uri, progress, cancel, (wait, || false), sink).await
}

/// Whether the storage device `peer` keeps the content this device wants to remove, and knows
/// what this device needs of it.
pub(super) async fn confirms(sh: &Arc<Shared>, peer: NodeId, a: &Ask) -> bool {
    let Some(keys) = sh.seal_keys().filter(|_| sh.stores_at(&peer)) else {
        return false;
    };
    if let Err(e) = put_records(sh, peer, &keys).await {
        eprintln!("octo: storage {peer}: {e}");
        return false;
    }
    let q = AskKept {
        id: keys.id_of(&a.hash),
        rev: a.rev,
    };
    let r = ask::<Yes>(sh, peer, "POST", "confirm", &q).await;
    r.is_ok_and(|r| r.yes)
}

/// Puts the records of this device there, as they are now.
async fn put_records(
    sh: &Arc<Shared>,
    peer: NodeId,
    keys: &Arc<SealKeys>,
) -> Result<(), StoreError> {
    let (files, keys, key) = (sh.hub.files().clone(), keys.clone(), sh.key.clone());
    let me = sh.key.node_id().to_string();
    let sealed = blocking(move || {
        let (rev, r) = files.private()?.records();
        Ok((rev, keys.seal_records(&me, rev, &r, &|m| key.sign(m))?))
    });
    let (rev, b) = sealed.await?;
    if !sh.stores_at(&peer) {
        return Err(StoreError::Out);
    }
    let uri = format!("records?rev={rev}&size={}", b.len());
    call(sh, peer, "PUT", &uri, Body::from(b)).await.map(|_| ())
}

/// What the rounds with one storage device remember.
#[derive(Default)]
struct Seen {
    /// The store, the key and the time in Private this is about.
    of: (String, String, u64),
    /// Revisions of the records merged here, and whether their device had access.
    revs: HashMap<String, (u64, bool)>,
    /// Content that another storage device has only spoiled.
    bad: std::collections::HashSet<(NodeId, String)>,
}

/// Keeps one task per storage device, and moves what is stored here when the access of this
/// device changes.
pub(super) async fn stores_loop(sh: Arc<Shared>) {
    sh.spawn(tell_loop(sh.clone()));
    let go = watch::Sender::new(0u64);
    let mut tasks: HashMap<NodeId, AbortHandle> = HashMap::new();
    // Kept for when this device loses access: the key on the disk is deleted at once then.
    let mut keys: Option<Arc<SealKeys>> = None;
    let mut finding: Option<AbortHandle> = None;
    loop {
        let all = sh.membership();
        if all.is_guest() {
            tasks.drain().for_each(|(_, t)| t.abort());
            out_of_private(&sh, keys.take()).await;
        } else {
            keys = sh.seal_keys();
            if let Some(k) = &keys {
                into_private(&sh, k).await;
                let ask = sh.unknown_members();
                if !ask.is_empty() && finding.as_ref().is_none_or(AbortHandle::is_finished) {
                    finding = Some(sh.spawn(find_stores(sh.clone(), ask)));
                }
            }
        }
        let sh2 = sh.clone();
        let targets = blocking(move || {
            let members = all.members().iter().map(|m| m.node_id);
            let holds = |p: &NodeId| {
                sh2.stores_at(p) || (sh2.sealed_at(p) && sh2.still_has(&p.to_string()))
            };
            Ok(members.filter(holds).collect::<Vec<NodeId>>())
        });
        let targets = targets.await.unwrap_or_default();
        tasks.retain(|p, t| {
            let keep = targets.contains(p) && !t.is_finished();
            if !keep {
                t.abort();
            }
            keep
        });
        sh.stores.waits().retain(|p, _| targets.contains(p));
        for p in targets {
            tasks
                .entry(p)
                .or_insert_with(|| sh.spawn(rounds(sh.clone(), p, go.subscribe())));
        }
        tokio::select! {
            _ = tokio::time::sleep(sh.opts.storage_every) => {}
            _ = sh.stores.wake.notified() => {}
        }
        go.send_modify(|n| *n += 1);
    }
}

/// Asks members whether they store Private.
async fn find_stores(sh: Arc<Shared>, ids: Vec<NodeId>) {
    let mut new = false;
    for p in ids {
        let r = ask::<Room>(&sh, p, "GET", "space", &());
        let on = match tokio::time::timeout(ASK_TIMEOUT, r).await {
            Ok(Ok(r)) => r.on,
            // an older Octo
            Ok(Err(StoreError::Refused(403 | 404))) => false,
            _ => continue,
        };
        sh.stores.asked().insert(p);
        if on {
            new |= sh.stores.found().insert(p);
        } else {
            sh.stores.found().remove(&p);
        }
    }
    if new {
        sh.files.wake.notify_one();
        sh.stores.wake.notify_one();
    }
}

/// This device has no access: what it knows of the others goes. If it stores, it first seals
/// what it has.
async fn out_of_private(sh: &Arc<Shared>, keys: Option<Arc<SealKeys>>) {
    let me = sh.key.node_id().to_string();
    let files = sh.hub.files().clone();
    let (store, reserve) = (sh.stores.here.clone(), sh.opts.storage_reserve);
    let keys = keys.filter(|_| sh.seals_here());
    let key = sh.key.clone();
    let left = blocking(move || {
        let sp = files.private()?;
        if !sp.known().keys().any(|n| *n != me) && keys.is_none() {
            return Ok(false);
        }
        if let Some(k) = keys
            && let Err(e) = store.take_from(&k, &sp, reserve, &|m| key.sign(m))
        {
            // the files stay on this device in any case
            eprintln!("octo: sealing Private for the other devices: {e}");
        }
        sp.leave_network()?;
        Ok(true)
    });
    match left.await {
        Ok(true) => {
            sh.files.forget_private();
            // let in again meanwhile: what was heard since is forgotten, too
            super::files::ask_private(sh);
            sh.stores.changed.notify_one();
        }
        Ok(false) => {}
        Err(e) => eprintln!("octo: leaving Private: {e}"),
    }
}

/// This device has access: what it kept sealed becomes its own copy.
async fn into_private(sh: &Arc<Shared>, keys: &Arc<SealKeys>) {
    let (files, keys) = (sh.hub.files().clone(), keys.clone());
    let (store, reserve) = (sh.stores.here.clone(), sh.opts.storage_reserve);
    let sh2 = sh.clone();
    let moved = blocking(move || {
        let kept = store.kept()?.state;
        if kept.contents().is_empty() && kept.records().is_empty() {
            return Ok(true);
        }
        let access =
            |n: &str| NodeId::parse(n).is_ok_and(|n| n == sh2.key.node_id() || sh2.in_private(&n));
        store.give_to(&keys, &*files.private()?, reserve, &signed, &access)
    });
    match moved.await {
        Ok(true) => {}
        Ok(false) => eprintln!("octo: stored Private files that do not open stay as they are"),
        Err(e) => eprintln!("octo: taking over the stored Private files: {e}"),
    }
}

/// Tells the devices with access that the store here changed.
async fn tell_loop(sh: Arc<Shared>) {
    loop {
        sh.stores.changed.notified().await;
        tokio::time::sleep(DEBOUNCE).await;
        let _ = sh.cmd.send(Cmd::StoreHint).await;
    }
}

async fn rounds(sh: Arc<Shared>, peer: NodeId, mut go: watch::Receiver<u64>) {
    let mut seen = Seen::default();
    let retry = sh.opts.storage_retry.min(sh.opts.storage_every);
    loop {
        go.borrow_and_update();
        let again = match round(&sh, peer, &mut seen).await {
            Ok(again) => {
                sh.stores.waits().remove(&peer);
                again.then_some(DEBOUNCE)
            }
            Err(why) => {
                let was = sh.stores.waits().insert(peer, why.reason());
                if was != Some(why.reason()) {
                    eprintln!("octo: storage {peer}: {why}");
                }
                Some(retry)
            }
        };
        tokio::select! {
            r = go.changed() => if r.is_err() { return },
            () = async {
                match again {
                    Some(t) => tokio::time::sleep(t).await,
                    None => std::future::pending().await,
                }
            } => {}
        }
    }
}

/// Brings this device and the store of `peer` in step. True: once more soon.
async fn round(sh: &Arc<Shared>, peer: NodeId, seen: &mut Seen) -> Result<bool, StoreError> {
    let Some(keys) = sh.seal_keys() else {
        // Making or getting the key wakes the loop.
        sh.stores.waits().insert(peer, WaitReason::NoPhrase);
        return std::future::pending().await;
    };
    let left = sh.stores.left.load(std::sync::atomic::Ordering::Relaxed);
    let kept = state_of(sh, peer).await?;
    let of = (kept.run.clone(), keys.key_id.clone(), left);
    if seen.of != of {
        *seen = Seen {
            of,
            ..Default::default()
        };
    }
    if !sh.stores_at(&peer) {
        // turned off: only what is still there matters
        merge(sh, peer, &keys, vec![], &kept).await?;
        return Ok(false);
    }
    let blind = read_records(sh, peer, &keys, &kept, seen).await?;
    // Listed first, then its own records, then content: what is complete there is also in the
    // records there, or nobody could find it once this device is off.
    let (todo, _) = work(sh, &keys, &kept).await?;
    let me = sh.key.node_id().to_string();
    let files = sh.hub.files().clone();
    let rev = blocking(move || Ok(files.private()?.records().0)).await?;
    if kept.state.records().get(&me).is_none_or(|r| r.rev < rev) {
        match put_records(sh, peer, &keys).await {
            Err(StoreError::Newer(rev)) => {
                sh.on(Space::Private, true, move |s| s.rev_above(rev))
                    .await?;
                return Ok(true);
            }
            r => r?,
        }
    }
    let changed = fill(sh, peer, &keys, todo, blind.is_empty(), seen).await?;
    // read again: records and content were added
    let kept = state_of(sh, peer).await?;
    merge(sh, peer, &keys, vec![], &kept).await?;
    for node in &blind {
        // Records of a device that left, under a phrase replaced since, would stop purging
        // for good.
        if NodeId::parse(node).is_ok_and(|n| n != sh.key.node_id() && !sh.is_member(&n)) {
            let q = Forget {
                node: node.clone(),
                seen: kept.state.rev(),
            };
            let _: Yes = ask(sh, peer, "POST", "forget", &q).await?;
            return Ok(true);
        }
    }
    let same = kept.state.records().iter();
    let same = same
        .filter(|(n, _)| **n != me)
        .all(|(n, r)| seen.revs.get(n).is_some_and(|x| x.0 == r.rev));
    if !blind.is_empty() || !same {
        return Ok(!same || changed);
    }
    let (_, purge) = work(sh, &keys, &kept).await?;
    if purge.is_empty() {
        return Ok(changed);
    }
    let q = Purges {
        what: purge,
        seen: kept.state.rev(),
    };
    let _: Yes = ask(sh, peer, "POST", "purge", &q).await?;
    Ok(true)
}

/// Merges the records kept there that this device has not seen, and what the store has. Returns
/// the devices whose records do not open.
async fn read_records(
    sh: &Arc<Shared>,
    peer: NodeId,
    keys: &Arc<SealKeys>,
    kept: &Kept,
    seen: &mut Seen,
) -> Result<Vec<String>, StoreError> {
    let me = sh.key.node_id().to_string();
    let (mut read, mut blind, mut revs) = (vec![], vec![], vec![]);
    for (node, r) in kept.state.records() {
        // Whoever had access once can still seal: records of a device without it, or that left,
        // only add files.
        let access = *node == me || NodeId::parse(node).is_ok_and(|n| sh.in_private(&n));
        let now = (r.rev, access);
        if seen.revs.get(node) == Some(&now) || (*node == me && seen.revs.contains_key(&me)) {
            continue;
        }
        let b = call(sh, peer, "GET", &format!("records/{node}"), Body::empty()).await?;
        let (k, n, rev) = (keys.clone(), node.clone(), r.rev);
        let opened = blocking(move || Ok(k.open_records(&n, rev, &b, &signed).ok())).await?;
        match opened {
            Some(x) => {
                read.push((x, access));
                revs.push((node.clone(), now));
            }
            // Under another phrase, or replaced since the state was read. Its own ones are
            // put again under a revision above.
            None if *node == me => {
                sh.on(Space::Private, true, move |s| s.rev_above(rev))
                    .await?;
                revs.push((node.clone(), now));
            }
            None => blind.push(node.clone()),
        }
    }
    merge(sh, peer, keys, read, kept).await?;
    seen.revs.extend(revs);
    Ok(blind)
}

async fn merge(
    sh: &Arc<Shared>,
    peer: NodeId,
    keys: &Arc<SealKeys>,
    others: Vec<(Records, bool)>,
    kept: &Kept,
) -> Result<(), StoreError> {
    let (sh2, k, state) = (sh.clone(), keys.clone(), kept.state.clone());
    let merged = sh.on(Space::Private, true, move |s| {
        s.merge_storage(&others, &state, &|h| k.id_of(h), &|| sh2.sealed_at(&peer))
    });
    match merged.await? {
        true => Ok(()),
        false => Err(StoreError::Out),
    }
}

type Work = (Vec<octo_core::files::engine::Fetch>, Vec<Purge>);

async fn work(sh: &Arc<Shared>, keys: &Arc<SealKeys>, kept: &Kept) -> Result<Work, StoreError> {
    let (k, state) = (keys.clone(), kept.state.clone());
    let r = sh.on(Space::Private, false, move |s| {
        s.storage_work(&state, &|h| k.id_of(h))
    });
    Ok(r.await?)
}

/// Sends `todo`, what the store lacks. True: something was sent, or could not be now.
async fn fill(
    sh: &Arc<Shared>,
    peer: NodeId,
    keys: &Arc<SealKeys>,
    todo: Vec<octo_core::files::engine::Fetch>,
    all_read: bool,
    seen: &mut Seen,
) -> Result<bool, StoreError> {
    let me = sh.key.node_id().to_string();
    let jobs = todo.into_iter().filter_map(|f| {
        let own = f.from.contains(&me);
        let ids: Vec<NodeId> = f
            .from
            .iter()
            .filter_map(|n| NodeId::parse(n).ok())
            .collect();
        // a device with access that has it sends it itself
        let others = ids.iter().any(|p| sh.in_private(p));
        // what is over by records that do not open here would only be sent in vain
        let spoiled = |p: &NodeId| seen.bad.contains(&(*p, f.hash.clone()));
        let mut from = ids.into_iter();
        let from = from.find(|p| *p != peer && sh.sealed_at(p) && !spoiled(p));
        match own {
            true => Some((f.hash, None)),
            false if !others && all_read => from.map(|p| (f.hash, Some(p))),
            false => None,
        }
    });
    let mut jobs: Vec<_> = jobs.collect();
    let any = !jobs.is_empty();
    while !jobs.is_empty() {
        let rest = jobs.split_off(jobs.len().min(TELL_AFTER));
        let part = std::mem::replace(&mut jobs, rest);
        let sends = part.into_iter().map(|(hash, from)| async move {
            match from {
                None => send(sh, peer, keys, &hash).await.map(|()| None),
                Some(p) => match pass_on(sh, p, peer, keys, &hash).await {
                    Ok(true) => Ok(None),
                    Ok(false) => Ok(Some((p, hash))),
                    Err(e) => Err(e),
                },
            }
        });
        let sends = futures_util::stream::iter(sends);
        let mut sends = futures_util::StreamExt::buffer_unordered(sends, SEND_AT_ONCE);
        let mut failed = None;
        while let Some(r) = futures_util::StreamExt::next(&mut sends).await {
            match r {
                Ok(bad) => seen.bad.extend(bad),
                // removed or purged since it was listed, or its holder went away
                Err(StoreError::Content | StoreError::Node(NodeError::Files(_))) => {}
                Err(e) => failed = Some(e),
            }
        }
        drop(sends);
        if let Some(e) = failed {
            return Err(e);
        }
        if !jobs.is_empty() {
            let kept = state_of(sh, peer).await?;
            merge(sh, peer, keys, vec![], &kept).await?;
        }
    }
    Ok(any)
}

/// Seals content of this device as it is read and streams it to `peer`.
async fn send(
    sh: &Arc<Shared>,
    peer: NodeId,
    keys: &Arc<SealKeys>,
    hash: &str,
) -> Result<(), StoreError> {
    let h = hash.to_string();
    let (size, _, mut reader) = sh
        .on(Space::Private, false, move |s| s.content(&h, 0))
        .await?;
    if !sh.stores_at(&peer) {
        return Err(StoreError::Out);
    }
    let (w, body) = crate::bridge::writer_body();
    let id = keys.id_of(hash);
    let uri = format!("blob/{id}?size={}", encrypted_len(size));
    let k = keys.clone();
    let sealing = tokio::task::spawn_blocking(move || {
        let sealed = k.seal(&id, w).and_then(|mut e| {
            std::io::copy(&mut reader, &mut e)?;
            e.finish()
        });
        // dropped without this, the body is cut off and the store keeps nothing
        sealed.map(crate::bridge::BodyWriter::close).is_ok()
    });
    let sent = call(sh, peer, "PUT", &uri, body).await;
    let sealed = sealing.await.unwrap_or(false);
    // An answer that came early stops the body: it is what counts.
    match sent {
        Ok(_) => Ok(()),
        Err(StoreError::Node(NodeError::Unreachable)) if !sealed => {
            let up = sh.pings.lock().unwrap_or_else(|e| e.into_inner());
            match up.get(&peer).is_some_and(|p| p.0) {
                true => Err(StoreError::Content),
                false => Err(NodeError::Unreachable.into()),
            }
        }
        Err(e) => Err(e),
    }
}

/// Passes sealed content on from one storage device to another.
/// False: what `from` has is not that content.
async fn pass_on(
    sh: &Arc<Shared>,
    from: NodeId,
    to: NodeId,
    keys: &Arc<SealKeys>,
    hash: &str,
) -> Result<bool, StoreError> {
    let (_keep, cancel) = super::pull::no_cancel();
    let (tx, rx) = oneshot::channel();
    let (mut w, body) = crate::bridge::writer_body();
    let id = keys.id_of(hash);
    let uri = format!("{PREFIX}blob/{id}");
    let (k, h) = (keys.clone(), hash.to_string());
    let progress = Progress::default();
    let sink = move |total: Option<u64>, mut r: crate::bridge::ChannelReader| {
        let size = total.ok_or(PullError::Internal)?;
        let _ = tx.send(size);
        // `to` cannot check it, and would keep it for good: it gets the end only of the right
        // content.
        match k.copy_checked(&h, &mut r, &mut w) {
            Ok(true) => {
                w.close();
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Ok(false),
            Err(_) => Err(PullError::Cut),
        }
    };
    let get = super::pull::pull_stream(sh, from, &uri, &progress, cancel, sink);
    let put = async {
        let Ok(size) = rx.await else {
            return Err(StoreError::Content);
        };
        call(sh, to, "PUT", &format!("blob/{id}?size={size}"), body).await
    };
    let (got, put) = tokio::join!(get, put);
    if matches!(got, Ok(false)) {
        eprintln!("octo: storage {from}: spoiled content is not passed on");
        return Ok(false);
    }
    match put {
        Ok(_) => Ok(true),
        Err(StoreError::Refused(400)) => Err(StoreError::Content), // cut off
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------- what the UI asks

impl Node {
    /// The Private storage of a device (a member, or this one).
    pub async fn private_storage(&self, id: &str) -> Result<StorageView, NodeError> {
        let (peer, on) = self.sh.storage_member(id)?;
        let here = peer == self.node_id();
        let node = id.to_string();
        let (done, total) = self
            .sh
            .on(Space::Private, false, move |s| s.progress(&node))
            .await?;
        let room = if here {
            let store = self.sh.stores.here.clone();
            blocking(move || room(&store, on)).await.ok()
        } else {
            let r = ask::<Room>(&self.sh, peer, "GET", "space", &());
            let r = tokio::time::timeout(ASK_TIMEOUT, r).await;
            r.ok().and_then(Result::ok)
        };
        Ok(StorageView {
            on,
            reachable: room.is_some(),
            old_version: !here && self.sh.is_old(&peer),
            used: room.as_ref().map(|r| r.used),
            free: room.map(|r| r.free),
            done,
            total,
            waits: self.sh.stores.waits().get(&peer).copied().filter(|_| on),
        })
    }

    /// What would be lost with everything a member keeps sealed: no other device has it.
    pub async fn stored_only(&self, id: &str) -> Result<OnlyOn, NodeError> {
        self.sh.storage_member(id)?;
        let node = id.to_string();
        let files = self.sh.hub.files().clone();
        self.sh.on(Space::Private, false, |_| Ok(())).await?; // the network as it is now
        blocking(move || Ok(files.private()?.only_on(&node))).await
    }

    /// Deletes everything a device (a member, or this one) keeps sealed; only while its storage
    /// is off. Out of the network a device can still do so for itself.
    pub async fn delete_stored(&self, id: &str) -> Result<(), NodeError> {
        let (peer, on) = self.sh.storage_member(id)?;
        if on {
            return Err(NodeError::StorageOn);
        }
        if peer == self.node_id() {
            let store = self.sh.stores.here.clone();
            return blocking(move || store.clear()).await;
        }
        match call(&self.sh, peer, "DELETE", "stored", Body::empty()).await {
            Ok(_) => {
                // Gone already: the list shows it at once if it can, else with the next round.
                if let Some(keys) = self.sh.seal_keys()
                    && let Ok(kept) = state_of(&self.sh, peer).await
                {
                    let _ = merge(&self.sh, peer, &keys, vec![], &kept).await;
                }
                Ok(())
            }
            Err(StoreError::Refused(409)) => Err(NodeError::StorageOn),
            Err(StoreError::Refused(403 | 404)) => Err(NodeError::OlderOcto(
                self.sh.device_name(id).unwrap_or_default(),
            )),
            Err(StoreError::Node(e)) => Err(e),
            Err(_) => Err(NodeError::Internal),
        }
    }
}

impl Shared {
    /// Member `id` and whether its storage is on; only for a device with access. Any device may
    /// ask about itself.
    fn storage_member(&self, id: &str) -> Result<(NodeId, bool), NodeError> {
        let peer = NodeId::parse(id).map_err(|_| NodeError::UnknownNode)?;
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        if peer == self.key.node_id() {
            return Ok((peer, g.stores_here()));
        }
        if g.is_guest() {
            return Err(NodeError::NotMine);
        }
        g.get(&peer).ok_or(NodeError::UnknownNode)?;
        Ok((peer, self.stores_private(&g, &peer)))
    }
}
