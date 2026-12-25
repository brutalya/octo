//! The vault (network v2): every full device keeps a sealed copy of its Private on each device
//! whose storage is on, and such a device keeps those copies for the others.
//!
//! The pusher runs one task per storage device: after a change of Private, when the device
//! connects, every `vault_every`, and at once when storage is turned on. It asks which blobs
//! are missing (`POST missing`), sends each sealed as it streams (`PUT blob/<id>`), then the
//! sealed index (`PUT index`); meanwhile it says how far it is (`POST progress`). Files deleted or
//! replaced here stay in the index, marked (`VaultIndex::carry`).
//!
//! The keeper takes uploads only while its storage is on, only from a member with full access
//! that manages, and only into the caller's own vault. Such a member may read any vault kept
//! here, storage on or off (`GET owners`, `GET index`, `GET blob/<id>`, `?owner=`, default its
//! own; `GET storage` for space and progress): it holds the key every vault is sealed with, so
//! a device restores another one's Private.
//!
//! Nothing here deletes stored content but `DELETE stored`, sent when the user asks for it and
//! refused while storage is on. Older pushers end with `POST retain` (keep only these blobs):
//! it is answered and does nothing.
use super::*;
use octo_core::crypto::stream::encrypted_len;
use octo_core::files::FileKind;
use octo_core::files::private::copy_hashed;
use octo_core::nodes::{StorageOwner, StorageView, UploadState, WaitReason};
use octo_core::storage::Space;
use octo_core::vault::{
    OwnerProgress, VaultEntry, VaultError, VaultIndex, VaultKeys, VaultStore, valid_blob_id,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) const VAULT_PREFIX: &str = "/api/sync/vault/";
/// Largest sealed index a keeper takes.
pub(super) const MAX_INDEX: u64 = 256 << 20;
/// Blob ids per `missing` request (well under the buffered body limit).
const BATCH: usize = 50_000;
/// A change of Private goes out this long after it, with whatever changed meanwhile.
const CHANGE_DEBOUNCE: Duration = Duration::from_secs(1);
/// How often a running upload tells the storage device how far it is.
const TELL_EVERY: Duration = Duration::from_secs(2);
/// An unfinished upload of another device not heard of for this long stands still.
const STALE_MS: u64 = 15_000;

pub(super) fn is_vault_route(uri: &str) -> bool {
    uri.starts_with(VAULT_PREFIX)
}

/// A vault upload (a blob or the index) streams in like a file upload.
pub(super) fn streams(head: &ReqHead) -> bool {
    head.method == "PUT" && is_vault_route(&head.uri)
}

#[derive(Serialize, Deserialize)]
struct Blobs {
    blobs: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Owners {
    pub owners: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Missing {
    missing: Vec<String>,
}

/// What a pusher says about its upload.
#[derive(Serialize, Deserialize)]
struct Progress {
    bytes_done: u64,
    bytes_total: u64,
}

/// What a keeper answers about its storage (`GET storage`).
#[derive(Serialize, Deserialize)]
struct Kept {
    used: u64,
    free: u64,
    /// The keeper's clock (Unix ms), which the times below are by.
    now: u64,
    owners: Vec<KeptOwner>,
}

#[derive(Serialize, Deserialize)]
struct KeptOwner {
    owner: String,
    #[serde(flatten)]
    progress: OwnerProgress,
}

impl Shared {
    fn vault_store(&self) -> VaultStore {
        VaultStore::new(&self.vault_root)
    }

    /// Whether `peer` has full access and manages: it may read the vaults here, and fill its
    /// own while storage is on. (A guest serves no Private, so [`Shared::may`] says no to
    /// everyone here; the vault is sealed, so the member's own properties decide.)
    fn may_use_vault(&self, peer: &NodeId) -> bool {
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        g.get(peer)
            .is_some_and(|m| access::authorize(m.caller(false), Action::Manage))
    }

    fn stores_here(&self) -> bool {
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        g.stores_here()
    }
}

// ---------------------------------------------------------------- keeper

fn vault_reply(e: VaultError) -> Response<Body> {
    match e {
        VaultError::BadId => reply(StatusCode::NOT_FOUND, "not found"),
        VaultError::NotFound => reply(StatusCode::NOT_FOUND, "not found"),
        VaultError::NoSpace => reply(StatusCode::INSUFFICIENT_STORAGE, "not enough space"),
        VaultError::Io(e) if e.kind() == std::io::ErrorKind::StorageFull => {
            reply(StatusCode::INSUFFICIENT_STORAGE, "not enough space")
        }
        VaultError::TooLarge => reply(StatusCode::PAYLOAD_TOO_LARGE, "larger than announced"),
        VaultError::Short | VaultError::Sealed => reply(StatusCode::BAD_REQUEST, "bad upload"),
        VaultError::Io(e) => {
            eprintln!("octo: vault: {e}");
            reply(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

/// The value of `key` in the query of `uri`.
pub(super) fn query(uri: &str, key: &str) -> Option<String> {
    let (_, q) = uri.split_once('?')?;
    url::form_urlencoded::parse(q.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

fn size_of(uri: &str) -> Option<u64> {
    query(uri, "size").and_then(|v| v.parse().ok())
}

/// A sealed file of the vault, streamed.
fn file_reply(size: u64, f: std::fs::File) -> Response<Body> {
    Response::builder()
        .header("content-type", "application/octet-stream")
        .header("content-length", size)
        .body(crate::bridge::reader_body(f))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn json_body<T: serde::de::DeserializeOwned>(body: Body) -> Option<T> {
    let b = axum::body::to_bytes(body, MAX_BODY).await.ok()?;
    serde_json::from_slice(&b).ok()
}

/// Serves a member's vault request here (tunnel only).
pub(super) async fn serve_vault(
    sh: &Arc<Shared>,
    peer: NodeId,
    head: &ReqHead,
    body: Body,
) -> Response<Body> {
    if !sh.may_use_vault(&peer) {
        return reply(StatusCode::FORBIDDEN, "not permitted through the tunnel");
    }
    let owner = peer.to_string();
    let store = sh.vault_store();
    let path = head.uri.split('?').next().unwrap_or("");
    let rest = path.strip_prefix(VAULT_PREFIX).unwrap_or("");
    let parts: Vec<&str> = rest.split('/').collect();
    let route = (head.method.as_str(), parts.as_slice());
    let on = sh.stores_here();
    if !on && matches!(route, ("PUT", _) | ("POST", ["missing" | "progress"])) {
        return reply(StatusCode::CONFLICT, "storage is off");
    }
    match route {
        ("POST", ["missing"]) => {
            let Some(b) = json_body::<Blobs>(body).await else {
                return reply(StatusCode::BAD_REQUEST, "bad request");
            };
            match blocking_vault(move || store.missing(&owner, &b.blobs)).await {
                Ok(missing) => json_reply(&Missing { missing }),
                Err(e) => vault_reply(e),
            }
        }
        ("POST", ["progress"]) => {
            let Some(p) = json_body::<Progress>(body).await else {
                return reply(StatusCode::BAD_REQUEST, "bad request");
            };
            let saved = blocking_vault(move || {
                let now = now_ms();
                let last = store.progress()?.into_iter().find(|(o, _)| *o == owner);
                let p = OwnerProgress {
                    bytes_done: p.bytes_done.min(p.bytes_total),
                    bytes_total: p.bytes_total,
                    at: now,
                    up_to_date_at: last.and_then(|(_, l)| l.up_to_date_at),
                };
                store.put_progress(&owner, &p)
            });
            match saved.await {
                Ok(()) => no_content(),
                Err(e) => vault_reply(e),
            }
        }
        // An older pusher ends with the blobs to keep. Nothing is deleted because a list does
        // not name it.
        ("POST", ["retain"]) => no_content(),
        ("DELETE", ["stored"]) => {
            if on {
                return reply(StatusCode::CONFLICT, "storage is on");
            }
            match blocking_vault(move || store.clear()).await {
                Ok(()) => no_content(),
                Err(e) => vault_reply(e),
            }
        }
        ("GET", ["storage"]) => match blocking_vault(move || kept(&store)).await {
            Ok(k) => json_reply(&k),
            Err(e) => vault_reply(e),
        },
        ("GET", ["owners"]) => match blocking_vault(move || store.owners()).await {
            Ok(owners) => json_reply(&Owners { owners }),
            Err(e) => vault_reply(e),
        },
        ("GET", ["index"]) => {
            let owner = query(&head.uri, "owner").unwrap_or(owner);
            match blocking_vault(move || store.open_index(&owner)).await {
                Ok((size, f)) => file_reply(size, f),
                Err(e) => vault_reply(e),
            }
        }
        ("GET", ["blob", id]) => {
            let owner = query(&head.uri, "owner").unwrap_or(owner);
            let id = id.to_string();
            let opened = blocking_vault(move || {
                let f = store.open_blob(&owner, &id)?;
                Ok((f.metadata()?.len(), f))
            })
            .await;
            match opened {
                Ok((size, f)) => file_reply(size, f),
                Err(e) => vault_reply(e),
            }
        }
        ("PUT", ["index"]) => {
            let Some(size) = size_of(&head.uri).filter(|s| *s <= MAX_INDEX) else {
                return reply(StatusCode::PAYLOAD_TOO_LARGE, "index too large");
            };
            take(sh, body, size, move |r| {
                store.put_index(&owner, r, size)?;
                // The index comes last: with it everything is here.
                let last = store.progress()?.into_iter().find(|(o, _)| *o == owner);
                let total = last.map_or(0, |(_, l)| l.bytes_total);
                let now = now_ms();
                let p = OwnerProgress {
                    bytes_done: total,
                    bytes_total: total,
                    at: now,
                    up_to_date_at: Some(now),
                };
                store.put_progress(&owner, &p)
            })
            .await
        }
        ("PUT", ["blob", id]) => {
            let Some(size) = size_of(&head.uri) else {
                return reply(StatusCode::BAD_REQUEST, "size missing");
            };
            if !valid_blob_id(id) {
                return reply(StatusCode::NOT_FOUND, "not found");
            }
            let id = id.to_string();
            take(sh, body, size, move |r| {
                store.put_blob(&owner, &id, r, size)
            })
            .await
        }
        _ => reply(StatusCode::NOT_FOUND, "not found"),
    }
}

fn kept(store: &VaultStore) -> Result<Kept, VaultError> {
    let owners = store.progress()?.into_iter();
    Ok(Kept {
        used: store.used()?,
        free: store.free()?,
        now: now_ms(),
        owners: owners
            .map(|(owner, progress)| KeptOwner { owner, progress })
            .collect(),
    })
}

async fn blocking_vault<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, VaultError> + Send + 'static,
) -> Result<T, VaultError> {
    match tokio::task::spawn_blocking(f).await {
        Ok(r) => r,
        Err(e) => Err(VaultError::Io(std::io::Error::other(e.to_string()))),
    }
}

fn json_reply<T: Serialize>(v: &T) -> Response<Body> {
    Response::builder()
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(v).unwrap_or_default()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn no_content() -> Response<Body> {
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .body(Body::empty())
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// Streams `body` into `put` on a blocking thread, after checking there is room for `size`.
async fn take(
    sh: &Arc<Shared>,
    body: Body,
    size: u64,
    put: impl FnOnce(&mut dyn std::io::Read) -> Result<(), VaultError> + Send + 'static,
) -> Response<Body> {
    let (store, reserve) = (sh.vault_store(), sh.opts.storage_reserve);
    if let Err(e) = blocking_vault(move || store.ensure_space(size, reserve)).await {
        return vault_reply(e);
    }
    let (feed, mut reader) = crate::bridge::channel();
    let writer = tokio::task::spawn_blocking(move || put(&mut reader));
    let mut data = body.into_data_stream();
    loop {
        match data.next().await {
            Some(Ok(c)) => {
                if !feed.send(c).await {
                    break; // the writer failed: its error is the answer
                }
            }
            Some(Err(_)) => {
                feed.fail("upload cut off").await;
                let _ = writer.await;
                return reply(StatusCode::BAD_REQUEST, "upload cut off");
            }
            None => {
                feed.finish().await;
                break;
            }
        }
    }
    let done = writer.await;
    match done {
        Ok(Ok(())) => no_content(),
        Ok(Err(e)) => vault_reply(e),
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    }
}

// ---------------------------------------------------------------- uploads of this device

/// How far this device's upload to each storage device is.
pub(super) struct Uploads {
    /// When each last had everything (Unix ms), kept across restarts here.
    path: PathBuf,
    at: Mutex<BTreeMap<String, u64>>,
    now: Mutex<HashMap<NodeId, Upload>>,
}

#[derive(Clone)]
struct Upload {
    state: UploadState,
    reason: Option<WaitReason>,
    total: u64,
    /// Counts up while blobs go out.
    done: Arc<AtomicU64>,
}

impl Uploads {
    pub(super) fn load(path: &Path) -> Self {
        let at = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path: path.to_owned(),
            at: Mutex::new(at),
            now: Mutex::default(),
        }
    }

    fn update(&self, peer: NodeId, f: impl FnOnce(&mut Upload)) {
        let mut g = self.now.lock().unwrap_or_else(|e| e.into_inner());
        f(g.entry(peer).or_insert_with(|| Upload {
            state: UploadState::Waiting,
            reason: None,
            total: 0,
            done: Arc::default(),
        }));
    }

    /// The storage device has everything, as confirmed now.
    fn complete(&self, peer: NodeId) {
        self.update(peer, |u| {
            u.state = UploadState::UpToDate;
            u.reason = None;
            u.done.store(u.total, Ordering::Relaxed);
        });
        let mut at = self.at.lock().unwrap_or_else(|e| e.into_inner());
        at.insert(peer.to_string(), now_ms());
        let tmp = self.path.with_extension("json.tmp");
        let saved = serde_json::to_vec(&*at)
            .map_err(std::io::Error::other)
            .and_then(|b| std::fs::write(&tmp, b))
            .and_then(|()| std::fs::rename(&tmp, &self.path));
        if let Err(e) = saved {
            eprintln!("octo: saving the upload times: {e}");
        }
    }

    fn wait(&self, peer: NodeId, reason: Option<WaitReason>) {
        self.update(peer, |u| {
            u.state = UploadState::Waiting;
            u.reason = reason;
        });
    }

    fn keep_only(&self, targets: &[NodeId]) {
        let mut g = self.now.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|p, _| targets.contains(p));
    }

    fn of(&self, peer: &NodeId) -> (Option<Upload>, Option<u64>) {
        let now = self.now.lock().unwrap_or_else(|e| e.into_inner());
        let at = self.at.lock().unwrap_or_else(|e| e.into_inner());
        (now.get(peer).cloned(), at.get(&peer.to_string()).copied())
    }
}

/// Counts what is read into `done`, and takes it back unless the blob was kept.
struct Counted<R> {
    inner: R,
    read: u64,
    done: Arc<AtomicU64>,
    keep: bool,
}

impl<R: std::io::Read> std::io::Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        self.done.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl<R> Drop for Counted<R> {
    fn drop(&mut self) {
        if !self.keep {
            self.done.fetch_sub(self.read, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------- pusher

/// Asks the push tasks for another round.
#[derive(Clone, Copy, Default)]
struct Go {
    round: u64,
    /// Changes when the storage devices are asked again whether they have everything, also when
    /// nothing changed here: one may have lost files, or been emptied and turned on again.
    check: u64,
}

/// Keeps one push task per storage device and tells them when to look again.
pub(super) async fn vault_loop(sh: Arc<Shared>) {
    let mut changes = sh.hub.files().private_changes();
    let go = watch::Sender::new(Go::default());
    let mut tasks: HashMap<NodeId, AbortHandle> = HashMap::new();
    loop {
        let targets = stores(&sh);
        tasks.retain(|p, t| {
            let keep = targets.contains(p) && !t.is_finished();
            if !keep {
                t.abort();
            }
            keep
        });
        sh.uploads.keep_only(&targets);
        for p in targets {
            tasks
                .entry(p)
                .or_insert_with(|| sh.spawn(push_loop(sh.clone(), p, go.subscribe())));
        }
        let mut check = true;
        tokio::select! {
            _ = tokio::time::sleep(sh.opts.vault_every) => {}
            _ = sh.vault_wake.notified() => {}
            _ = changes.changed() => {
                check = false;
                tokio::time::sleep(CHANGE_DEBOUNCE).await;
                changes.mark_unchanged();
            }
        }
        go.send_modify(|g| {
            g.round += 1;
            g.check += u64::from(check);
        });
    }
}

/// The storage devices this device fills: none on a guest.
fn stores(sh: &Shared) -> Vec<NodeId> {
    let g = sh.members.read().unwrap_or_else(|e| e.into_inner());
    if g.is_guest() {
        return vec![];
    }
    g.members()
        .iter()
        .filter(|m| m.stores)
        .map(|m| m.node_id)
        .collect()
}

/// What a storage device has of this one, as last confirmed.
struct Held {
    /// The key it is sealed under.
    key_id: String,
    digest: String,
    idx: VaultIndex,
}

/// Pushes to `peer` in every round, and again soon when that failed.
async fn push_loop(sh: Arc<Shared>, peer: NodeId, mut go: watch::Receiver<Go>) {
    let mut held: Option<Held> = None;
    let mut checked = None;
    loop {
        let g = *go.borrow_and_update();
        let check = checked != Some(g.check);
        let ok = push_round(&sh, peer, &mut held, check).await;
        if ok {
            checked = Some(g.check);
        }
        let retry = sh.opts.vault_retry.min(sh.opts.vault_every);
        tokio::select! {
            r = go.changed() => if r.is_err() { return },
            _ = tokio::time::sleep(retry), if !ok => {}
        }
    }
}

/// What a vault holds, as one fingerprint: pushed again only when it changes.
pub(super) fn digest(key_id: &str, entries: &[VaultEntry]) -> String {
    let mut all = key_id.as_bytes().to_vec();
    all.extend(serde_json::to_vec(entries).unwrap_or_default());
    octo_core::files::private::content_hash(&all)
}

/// Brings `peer` up to date if it is behind, or may be (`check`); false when that failed (tried
/// again soon).
async fn push_round(sh: &Arc<Shared>, peer: NodeId, held: &mut Option<Held>, check: bool) -> bool {
    let master = match sh.master() {
        Ok(Some(s)) => s,
        // Making or getting the key wakes the loop.
        Ok(None) => {
            sh.uploads.wait(peer, Some(WaitReason::NoPhrase));
            return true;
        }
        Err(e) => {
            eprintln!("octo: vault: master key: {e}");
            sh.uploads.wait(peer, Some(WaitReason::Error));
            return true;
        }
    };
    let keys = Arc::new(VaultKeys::from_master(&master.key));
    let key_id = master.key.id();
    drop(master);
    let entries = match private_entries(sh, &keys).await {
        Ok(e) => e,
        Err(e) => {
            eprintln!("octo: vault: listing Private: {e}");
            sh.uploads.wait(peer, Some(WaitReason::Error));
            return false;
        }
    };
    let now = digest(&key_id, &entries);
    let total = blobs(&entries).values().map(|e| e.size).sum();
    // Another key names every blob anew: nothing held under the old one counts.
    held.take_if(|h| h.key_id != key_id);
    if !check && held.as_ref().is_some_and(|h| h.digest == now) {
        sh.uploads.update(peer, |u| {
            (u.state, u.reason, u.total) = (UploadState::UpToDate, None, total);
            u.done.store(total, Ordering::Relaxed);
        });
        return true;
    }
    let same = held.as_ref().is_some_and(|h| h.digest == now);
    let idx = held.as_ref().map(|h| h.idx.clone());
    match push_to(sh, &keys, peer, entries, total, idx, same).await {
        Ok(idx) => {
            *held = Some(Held {
                key_id,
                digest: now,
                idx,
            });
            true
        }
        // Away, but nothing changed since it had everything.
        Err(PushError::Node(NodeError::Unreachable)) if same => false,
        Err(e) => {
            eprintln!("octo: vault to {peer}: {e}");
            *held = None;
            let full = sh.in_private(&peer);
            sh.uploads.wait(peer, e.reason(full));
            false
        }
    }
}

/// This device's Private as vault entries, by path.
async fn private_entries(sh: &Arc<Shared>, keys: &VaultKeys) -> Result<Vec<VaultEntry>, NodeError> {
    let files = sh.hub.files().clone();
    let mut out: Vec<VaultEntry> = tokio::task::spawn_blocking(move || files.private_hashed())
        .await
        .map_err(|_| NodeError::Internal)?
        .map_err(NodeError::Files)?
        .into_iter()
        // A file without a hash cannot be named in the vault (never the case after open).
        .filter(|e| e.entry.kind == FileKind::Dir || !e.hash.is_empty())
        .map(|e| VaultEntry {
            blob: match e.entry.kind {
                FileKind::File => keys.blob_id(&e.hash),
                FileKind::Dir => String::new(),
            },
            path: e.entry.path,
            kind: e.entry.kind,
            size: e.entry.size,
            modified: e.entry.modified,
            hash: e.hash,
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// The content of `entries`, each blob once.
fn blobs(entries: &[VaultEntry]) -> BTreeMap<&str, &VaultEntry> {
    entries
        .iter()
        .filter(|e| !e.blob.is_empty())
        .map(|e| (e.blob.as_str(), e))
        .collect()
}

#[derive(Debug, thiserror::Error)]
enum PushError {
    #[error("{0}")]
    Node(#[from] NodeError),
    #[error("refused ({0})")]
    Refused(u16),
    #[error("{0}")]
    Vault(#[from] VaultError),
    #[error("a file changed while it was sent")]
    Changed,
}

impl PushError {
    /// Why the upload waits now; `full`: the storage device has full access as well.
    fn reason(&self, full: bool) -> Option<WaitReason> {
        Some(match self {
            // Goes on at once with what is there now.
            Self::Changed => return None,
            Self::Node(NodeError::Unreachable) => WaitReason::Offline,
            Self::Refused(507) => WaitReason::NoSpace,
            Self::Refused(409) => WaitReason::NotReady,
            // A version that knows storage as an access level stores nothing with full access.
            Self::Refused(403) if full => WaitReason::OldVersion,
            Self::Refused(403) => WaitReason::NotReady,
            Self::Node(_) | Self::Refused(_) | Self::Vault(_) => WaitReason::Error,
        })
    }
}

/// Sends what `peer` lacks of `entries`, then the index; the index it has now. `held`: the index
/// it had last, which lists the `same` entries or others.
async fn push_to(
    sh: &Arc<Shared>,
    keys: &Arc<VaultKeys>,
    peer: NodeId,
    entries: Vec<VaultEntry>,
    total: u64,
    held: Option<VaultIndex>,
    same: bool,
) -> Result<VaultIndex, PushError> {
    let owner = sh.key.node_id().to_string();
    let by_blob = blobs(&entries);
    // Everything is asked about every time: the index must not name what is not there.
    let ask: Vec<String> = by_blob.keys().map(|id| id.to_string()).collect();
    // An empty list is asked too: it tells whether the device takes uploads.
    let mut missing = Vec::new();
    for batch in ask.chunks(BATCH).chain(ask.is_empty().then_some(&[][..])) {
        let body = Blobs {
            blobs: batch.to_vec(),
        };
        let got = call(sh, peer, "POST", "missing", json(&body)?).await?;
        let m: Missing = serde_json::from_slice(&got).map_err(|_| NodeError::Internal)?;
        // A keeper answering with others than asked for is ignored.
        missing.extend(
            m.missing
                .iter()
                .filter_map(|id| by_blob.get(id.as_str()).copied()),
        );
    }
    // One that lost a file it had is not what it was: its own index says what it has.
    let held = held.filter(|h| {
        let had: HashSet<&str> = h.entries.iter().map(|e| e.blob.as_str()).collect();
        !missing.iter().any(|e| had.contains(e.blob.as_str()))
    });
    let prev = match held {
        // Without files there is nothing it could lack: only its index tells.
        Some(i) if same && !ask.is_empty() => {
            sh.uploads.update(peer, |u| u.total = total);
            sh.uploads.complete(peer);
            return Ok(i);
        }
        Some(i) if !same => Some(i),
        _ => match super::restore::fetch_index(sh, peer, keys, &owner).await {
            Ok(i) => Some(i),
            // Nothing there yet, or sealed under a phrase replaced since.
            Err(NodeError::NoVault | NodeError::VaultSealed) => None,
            Err(NodeError::VaultRefused) => return Err(PushError::Refused(403)),
            Err(e) => return Err(e.into()),
        },
    };
    let lacks: u64 = missing.iter().map(|e| e.size).sum();
    let done = Arc::new(AtomicU64::new(total.saturating_sub(lacks)));
    sh.uploads.update(peer, |u| {
        *u = Upload {
            state: UploadState::Uploading,
            reason: None,
            total,
            done: done.clone(),
        }
    });
    let stop = tokio::sync::Notify::new();
    let send = async {
        let mut changed = false;
        for e in missing {
            match push_blob(sh, keys, peer, e, &done).await {
                Ok(()) => {}
                // Replaced or deleted since it was listed: the next round sends the new state.
                Err(PushError::Changed) | Err(PushError::Node(NodeError::Files(_))) => {
                    changed = true
                }
                Err(e) => return Err(e),
            }
        }
        match changed {
            true => Err(PushError::Changed),
            false => Ok(()),
        }
    };
    let tell = async {
        loop {
            tell_progress(sh, peer, &done, total).await;
            tokio::select! {
                _ = tokio::time::sleep(TELL_EVERY) => {}
                _ = stop.notified() => return,
            }
        }
    };
    tokio::pin!(tell);
    tokio::select! {
        r = send => {
            r?;
            // The last word goes out before the index, which says that all is there.
            stop.notify_one();
            tell.await;
        }
        () = &mut tell => {}
    }
    let mut idx = VaultIndex {
        owner,
        ts: now_ms(),
        entries,
        gone: vec![],
    };
    if let Some(p) = prev {
        idx.carry(p, idx.ts);
    }
    let sealed = keys.seal_index(&idx)?;
    let uri = format!("index?size={}", sealed.len());
    call(sh, peer, "PUT", &uri, Body::from(sealed)).await?;
    sh.uploads.complete(peer);
    Ok(idx)
}

/// Tells `peer` how far this device's upload is. Only for show: an older one refuses it.
async fn tell_progress(sh: &Arc<Shared>, peer: NodeId, done: &AtomicU64, total: u64) {
    let p = Progress {
        bytes_done: done.load(Ordering::Relaxed).min(total),
        bytes_total: total,
    };
    if let Ok(b) = json(&p) {
        let _ = call(sh, peer, "POST", "progress", b).await;
    }
}

fn json<T: Serialize>(v: &T) -> Result<Body, NodeError> {
    let b = serde_json::to_vec(v).map_err(|_| NodeError::Internal)?;
    Ok(Body::from(b))
}

/// Seals the content of `e` as it is read and streams it to `peer`. The body is cut off (so
/// the keeper keeps nothing) if the file no longer has the listed content.
async fn push_blob(
    sh: &Arc<Shared>,
    keys: &Arc<VaultKeys>,
    peer: NodeId,
    e: &VaultEntry,
    done: &Arc<AtomicU64>,
) -> Result<(), PushError> {
    let files = sh.hub.files().clone();
    let path = e.path.clone();
    let (size, reader) =
        tokio::task::spawn_blocking(move || files.open_read(Space::Private, &path))
            .await
            .map_err(|_| NodeError::Internal)?
            .map_err(NodeError::Files)?;
    if size != e.size {
        return Err(PushError::Changed);
    }
    let (w, body) = crate::bridge::writer_body();
    let (keys, id, hash) = (keys.clone(), e.blob.clone(), e.hash.clone());
    let counted = Counted {
        inner: reader,
        read: 0,
        done: done.clone(),
        keep: false,
    };
    let sealing = tokio::task::spawn_blocking(move || {
        let mut reader = counted;
        let sealed = keys.seal_blob(&id, w).and_then(|mut enc| {
            let (got, _) = copy_hashed(&mut reader, &mut enc)?;
            Ok((got, enc))
        });
        match sealed {
            Ok((got, enc)) => match enc.finish() {
                Ok(w) if got == hash => {
                    w.close();
                    Some(reader)
                }
                // Ended with an error, not as a whole body: the keeper keeps nothing.
                Ok(w) => {
                    w.fail("the file changed");
                    None
                }
                Err(_) => None,
            },
            // The sealed size is announced: a body cut short is refused too.
            Err(_) => None,
        }
    });
    let uri = format!("blob/{}?size={}", e.blob, encrypted_len(size));
    let sent = call(sh, peer, "PUT", &uri, body).await;
    let sealed = sealing.await.unwrap_or(None);
    // A refusal stops the body early: it is the answer, not a changed file.
    sent?;
    match sealed {
        Some(mut read) => {
            read.keep = true;
            Ok(())
        }
        None => Err(PushError::Changed),
    }
}

/// One vault request to `peer`; the answer's body when it is a success.
async fn call(
    sh: &Arc<Shared>,
    peer: NodeId,
    method: &str,
    rest: &str,
    body: Body,
) -> Result<Vec<u8>, PushError> {
    let head = ReqHead {
        method: method.into(),
        uri: format!("{VAULT_PREFIX}{rest}"),
        headers: vec![],
    };
    let (mut f, _link, early) = sh.send_streamed(peer, &head, body).await?;
    let resp = match early {
        Some(h) => h,
        None => {
            // An upload is answered once stored; the small POSTs at once.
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
    while let Ok(Ok(Some(c))) = tokio::time::timeout(CHUNK_TIMEOUT, f.next_body()).await {
        if out.len() + c.len() > MAX_BODY {
            return Err(NodeError::TooLarge.into());
        }
        out.extend_from_slice(&c);
    }
    if !(200..300).contains(&resp.status) {
        return Err(PushError::Refused(resp.status));
    }
    Ok(out)
}

// ---------------------------------------------------------------- what the UI asks

/// What a storage device keeps, if it said so, and whether it is too old to know the question
/// (0.2.26 and before; one with full access refuses everything about vaults).
fn kept_answer(r: Result<Vec<u8>, PushError>, full: bool) -> (Option<Kept>, bool) {
    match r {
        Ok(b) => (serde_json::from_slice(&b).ok(), false),
        Err(e) => (
            None,
            matches!(e, PushError::Refused(404)) || full && matches!(e, PushError::Refused(403)),
        ),
    }
}

impl Node {
    /// The Private storage of `keeper` (a member, or this device): its space, and how far every
    /// owner is. Answers with this device's own upload when the keeper cannot be reached.
    pub async fn vault_storage(&self, keeper: &str) -> Result<StorageView, NodeError> {
        let me = self.node_id();
        let here = keeper == me.to_string();
        let (peer, on) = self.sh.storage_member(keeper)?;
        let (kept, old_version) = if here {
            let store = self.sh.vault_store();
            (blocking_vault(move || kept(&store)).await.ok(), false)
        } else {
            let full = self.sh.in_private(&peer);
            kept_answer(
                call(&self.sh, peer, "GET", "storage", Body::empty()).await,
                full,
            )
        };
        let mut owners = Vec::new();
        if on && !here {
            let (up, at) = self.sh.uploads.of(&peer);
            let (state, reason, total, done) = match &up {
                Some(u) => (
                    u.state,
                    u.reason,
                    u.total,
                    u.done.load(Ordering::Relaxed).min(u.total),
                ),
                None => (UploadState::Waiting, None, 0, 0),
            };
            owners.push(StorageOwner {
                node_id: me.to_string(),
                name: Some(self.sh.name()),
                is_self: true,
                state,
                reason,
                bytes_done: done,
                bytes_total: total,
                up_to_date_at: at,
            });
        }
        let reachable = kept.is_some();
        let (mut used, mut free) = (None, None);
        if let Some(k) = kept {
            (used, free) = (Some(k.used), Some(k.free));
            for o in k.owners {
                if on && o.owner == me.to_string() {
                    continue;
                }
                owners.push(self.sh.storage_owner(o, k.now));
            }
        }
        Ok(StorageView {
            on,
            reachable,
            old_version,
            used,
            free,
            owners,
        })
    }

    /// Deletes everything `keeper` (a member, or this device) stored for the others; only while
    /// its storage is off. Out of the network a device can still do so for itself.
    pub async fn vault_delete_stored(&self, keeper: &str) -> Result<(), NodeError> {
        let (peer, on) = self.sh.storage_member(keeper)?;
        if on {
            return Err(NodeError::StorageOn);
        }
        if peer == self.node_id() {
            let store = self.sh.vault_store();
            return blocking_vault(move || store.clear()).await.map_err(|e| {
                eprintln!("octo: deleting the vault: {e}");
                NodeError::Internal
            });
        }
        match call(&self.sh, peer, "DELETE", "stored", Body::empty()).await {
            Ok(_) => Ok(()),
            Err(PushError::Refused(409)) => Err(NodeError::StorageOn),
            Err(PushError::Refused(403)) => Err(NodeError::VaultRefused),
            Err(PushError::Node(e)) => Err(e),
            Err(_) => Err(NodeError::Internal),
        }
    }
}

impl Shared {
    /// Member `keeper` and whether its storage is on; only for a device with full access. Any
    /// device may ask about itself.
    fn storage_member(&self, keeper: &str) -> Result<(NodeId, bool), NodeError> {
        let peer = NodeId::parse(keeper).map_err(|_| NodeError::UnknownNode)?;
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        if peer == self.key.node_id() {
            return Ok((peer, g.stores_here()));
        }
        if g.is_guest() {
            return Err(NodeError::NotMine);
        }
        let m = g.get(&peer).ok_or(NodeError::UnknownNode)?;
        Ok((peer, m.stores))
    }

    /// Another device's row, from what it last told the keeper (whose clock says `now`).
    fn storage_owner(&self, o: KeptOwner, now: u64) -> StorageOwner {
        let id = NodeId::parse(&o.owner).ok();
        let p = o.progress;
        let whole = p.up_to_date_at.is_some_and(|t| t >= p.at);
        let state = match whole {
            true => UploadState::UpToDate,
            false if now.saturating_sub(p.at) < STALE_MS => UploadState::Uploading,
            false => UploadState::Waiting,
        };
        StorageOwner {
            name: id.and_then(|id| {
                let g = self.members.read().unwrap_or_else(|e| e.into_inner());
                g.get(&id).map(|m| m.name.clone())
            }),
            is_self: id == Some(self.key.node_id()),
            node_id: o.owner,
            state,
            reason: None,
            bytes_done: p.bytes_done,
            bytes_total: p.bytes_total,
            up_to_date_at: p.up_to_date_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_storage_device_that_does_not_know_the_question_is_an_older_one() {
        let old = |e, full| kept_answer(Err(e), full).1;
        assert!(old(PushError::Refused(404), false));
        assert!(!old(PushError::Refused(403), false));
        assert!(old(PushError::Refused(403), true));
        assert!(!old(PushError::Node(NodeError::Unreachable), true));
        let (kept, old) = kept_answer(
            Ok(br#"{"used":1,"free":2,"now":3,"owners":[]}"#.to_vec()),
            false,
        );
        assert!(kept.is_some_and(|k| k.used == 1) && !old);
    }

    #[test]
    fn a_failed_upload_says_why_it_waits() {
        let refused = PushError::Refused;
        assert_eq!(refused(507).reason(false), Some(WaitReason::NoSpace));
        assert_eq!(refused(409).reason(true), Some(WaitReason::NotReady));
        assert_eq!(refused(403).reason(true), Some(WaitReason::OldVersion));
        assert_eq!(refused(403).reason(false), Some(WaitReason::NotReady));
        assert_eq!(refused(500).reason(false), Some(WaitReason::Error));
        let offline = PushError::Node(NodeError::Unreachable);
        assert_eq!(offline.reason(false), Some(WaitReason::Offline));
        assert_eq!(PushError::Changed.reason(false), None);
    }
}
