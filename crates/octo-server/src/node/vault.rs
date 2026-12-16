//! The vault (network v2): every full device keeps a sealed copy of its Private on each device
//! that stores encrypted, and such a device keeps those copies for the others.
//!
//! The pusher runs every `vault_every` and when a device is made a store. Per store: the blobs
//! it lacks (`POST missing`), each missing blob sealed as it streams (`PUT blob/<id>`), the
//! sealed index (`PUT index`), then the blobs no longer listed go (`POST retain`). The keeper
//! takes these only from a member with full access that manages, only while it stores
//! encrypted itself, and only into the caller's own vault. Such a member may also read any
//! vault kept here (`GET owners`, `GET index`, `GET blob/<id>`, `?owner=`, default its own):
//! it holds the key every vault is sealed with, so a device restores another one's Private.
use super::*;
use octo_core::crypto::stream::encrypted_len;
use octo_core::files::FileKind;
use octo_core::files::private::copy_hashed;
use octo_core::storage::Space;
use octo_core::vault::{VaultEntry, VaultError, VaultIndex, VaultKeys, VaultStore, valid_blob_id};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub(super) const VAULT_PREFIX: &str = "/api/sync/vault/";
/// Largest sealed index a keeper takes.
pub(super) const MAX_INDEX: u64 = 256 << 20;
/// Blob ids per `missing` request (well under the buffered body limit).
const BATCH: usize = 50_000;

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

impl Shared {
    fn vault_store(&self) -> VaultStore {
        VaultStore::new(&self.vault_root)
    }

    /// Whether this device stores encrypted (its own state in the network).
    fn keeps_vault(&self) -> bool {
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        g.own_state()
            .is_some_and(|c| c.state == MemberState::Stores)
    }

    /// May `peer` fill its vault here: this device stores encrypted and `peer` has full access
    /// and manages. (A guest serves no Private, so [`Shared::may`] says no to everyone here;
    /// the vault is sealed, so the member's own properties decide.)
    fn may_fill_vault(&self, peer: &NodeId) -> bool {
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        g.own_state()
            .is_some_and(|c| c.state == MemberState::Stores)
            && g.get(peer)
                .is_some_and(|m| access::authorize(m.caller(false), Action::Manage))
    }

    /// Deletes the vaults kept here unless this device stores encrypted.
    pub(super) async fn drop_vault_unless_kept(&self) {
        if self.keeps_vault() {
            return;
        }
        let store = self.vault_store();
        match tokio::task::spawn_blocking(move || store.clear()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => eprintln!("octo: deleting the vault: {e}"),
            Err(e) => eprintln!("octo: deleting the vault: {e}"),
        }
    }
}

// ---------------------------------------------------------------- keeper

fn vault_reply(e: VaultError) -> Response<Body> {
    match e {
        VaultError::BadId => reply(StatusCode::NOT_FOUND, "not found"),
        VaultError::NotFound => reply(StatusCode::NOT_FOUND, "not found"),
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
    if !sh.may_fill_vault(&peer) {
        return reply(StatusCode::FORBIDDEN, "not permitted through the tunnel");
    }
    let owner = peer.to_string();
    let store = sh.vault_store();
    let path = head.uri.split('?').next().unwrap_or("");
    let rest = path.strip_prefix(VAULT_PREFIX).unwrap_or("");
    let parts: Vec<&str> = rest.split('/').collect();
    match (head.method.as_str(), parts.as_slice()) {
        ("POST", ["missing"]) => {
            let Some(b) = json_body::<Blobs>(body).await else {
                return reply(StatusCode::BAD_REQUEST, "bad request");
            };
            match blocking_vault(move || store.missing(&owner, &b.blobs)).await {
                Ok(missing) => json_reply(&Missing { missing }),
                Err(e) => vault_reply(e),
            }
        }
        ("POST", ["retain"]) => {
            let Some(b) = json_body::<Blobs>(body).await else {
                return reply(StatusCode::BAD_REQUEST, "bad request");
            };
            if !b.blobs.iter().all(|id| valid_blob_id(id)) {
                return reply(StatusCode::BAD_REQUEST, "bad request");
            }
            let keep: HashSet<String> = b.blobs.into_iter().collect();
            match blocking_vault(move || store.retain(&owner, &keep)).await {
                Ok(_) => no_content(),
                Err(e) => vault_reply(e),
            }
        }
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
            take(sh, body, size, move |r| store.put_index(&owner, r, size)).await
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
    let files = sh.hub.files().clone();
    // `size` is already sealed: no overhead to add, as for a Public file.
    match tokio::task::spawn_blocking(move || files.ensure_space(Space::Public, size)).await {
        Ok(Ok(())) => {}
        Ok(Err(FilesError::NoSpace { .. })) => {
            return reply(StatusCode::INSUFFICIENT_STORAGE, "not enough space");
        }
        _ => return reply(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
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
    // Stopped storing while this was written (the drop may have run before it landed).
    if !sh.keeps_vault() {
        sh.drop_vault_unless_kept().await;
        return reply(StatusCode::FORBIDDEN, "not permitted through the tunnel");
    }
    match done {
        Ok(Ok(())) => no_content(),
        Ok(Err(e)) => vault_reply(e),
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    }
}

// ---------------------------------------------------------------- pusher

/// Pushes this device's vault every `vault_every`, and at once when woken.
pub(super) async fn vault_loop(sh: Arc<Shared>) {
    sh.drop_vault_unless_kept().await;
    let mut pushed: HashMap<NodeId, String> = HashMap::new();
    let mut failed = false;
    loop {
        let wait = match failed {
            true => sh.opts.vault_retry.min(sh.opts.vault_every),
            false => sh.opts.vault_every,
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            // Woken when a device becomes a store: it may have dropped what it held before,
            // so what each store got last says nothing any more.
            _ = sh.vault_wake.notified() => pushed.clear(),
        }
        failed = !push_all(&sh, &mut pushed).await;
    }
}

/// The stores this device fills: none on a guest.
fn stores(sh: &Shared) -> Vec<NodeId> {
    let g = sh.members.read().unwrap_or_else(|e| e.into_inner());
    if g.is_guest() {
        return vec![];
    }
    g.members()
        .iter()
        .filter(|m| m.private == access::PrivateAccess::Stores)
        .map(|m| m.node_id)
        .collect()
}

/// What a vault holds, as one fingerprint: pushed again only when it changes.
fn digest(key_id: &str, idx: &VaultIndex) -> String {
    let mut all = key_id.as_bytes().to_vec();
    all.extend(serde_json::to_vec(&idx.entries).unwrap_or_default());
    octo_core::files::private::content_hash(&all)
}

/// Pushes to every store whose vault is behind; false when a push failed (tried again soon).
async fn push_all(sh: &Arc<Shared>, pushed: &mut HashMap<NodeId, String>) -> bool {
    let targets = stores(sh);
    pushed.retain(|p, _| targets.contains(p));
    if targets.is_empty() {
        return true;
    }
    let master = match sh.master() {
        Ok(Some(s)) => s,
        Ok(None) => return true,
        Err(e) => {
            eprintln!("octo: vault: master key: {e}");
            return true;
        }
    };
    let keys = Arc::new(VaultKeys::from_master(&master.key));
    let key_id = master.key.id();
    drop(master);
    let files = sh.hub.files().clone();
    let listed = tokio::task::spawn_blocking(move || files.private_hashed()).await;
    let entries = match listed {
        Ok(Ok(e)) => e,
        Ok(Err(e)) => {
            eprintln!("octo: vault: listing Private: {e}");
            return false;
        }
        Err(_) => return false,
    };
    let mut idx = VaultIndex {
        owner: sh.key.node_id().to_string(),
        ts: now_ms(),
        entries: entries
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
            .collect(),
    };
    idx.entries.sort_by(|a, b| a.path.cmp(&b.path));
    let now = digest(&key_id, &idx);
    let mut ok = true;
    for peer in targets {
        if pushed.get(&peer) == Some(&now) {
            continue;
        }
        match push_to(sh, &keys, peer, &idx).await {
            Ok(()) => {
                pushed.insert(peer, now.clone());
            }
            Err(e) => {
                eprintln!("octo: vault to {peer}: {e}");
                ok = false;
            }
        }
    }
    ok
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

async fn push_to(
    sh: &Arc<Shared>,
    keys: &Arc<VaultKeys>,
    peer: NodeId,
    idx: &VaultIndex,
) -> Result<(), PushError> {
    let mut seen = HashSet::new();
    let ids: Vec<String> = idx
        .entries
        .iter()
        .filter(|e| !e.blob.is_empty() && seen.insert(e.blob.clone()))
        .map(|e| e.blob.clone())
        .collect();
    let mut missing = Vec::new();
    for batch in ids.chunks(BATCH) {
        let body = serde_json::to_vec(&Blobs {
            blobs: batch.to_vec(),
        })
        .map_err(|_| NodeError::Internal)?;
        let got = call(sh, peer, "POST", "missing", Body::from(body)).await?;
        let m: Missing = serde_json::from_slice(&got).map_err(|_| NodeError::Internal)?;
        missing.extend(m.missing);
    }
    let by_blob: HashMap<&str, &VaultEntry> = idx
        .entries
        .iter()
        .filter(|e| !e.blob.is_empty())
        .map(|e| (e.blob.as_str(), e))
        .collect();
    let mut changed = false;
    for id in missing {
        let Some(&e) = by_blob.get(id.as_str()) else {
            continue; // not asked for: a keeper answering with others is ignored
        };
        match push_blob(sh, keys, peer, e).await {
            Ok(()) => {}
            // Replaced or deleted since it was listed: the next round sends the new state.
            Err(PushError::Changed) | Err(PushError::Node(NodeError::Files(_))) => changed = true,
            Err(e) => return Err(e),
        }
    }
    if changed {
        return Err(PushError::Changed);
    }
    let sealed = keys.seal_index(idx)?;
    let uri = format!("index?size={}", sealed.len());
    call(sh, peer, "PUT", &uri, Body::from(sealed)).await?;
    let keep = serde_json::to_vec(&Blobs { blobs: ids }).map_err(|_| NodeError::Internal)?;
    call(sh, peer, "POST", "retain", Body::from(keep)).await?;
    Ok(())
}

/// Seals the content of `e` as it is read and streams it to `peer`. The body is cut off (so
/// the keeper keeps nothing) if the file no longer has the listed content.
async fn push_blob(
    sh: &Arc<Shared>,
    keys: &Arc<VaultKeys>,
    peer: NodeId,
    e: &VaultEntry,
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
    let sealing = tokio::task::spawn_blocking(move || {
        let mut reader = reader;
        let sealed = keys.seal_blob(&id, w).and_then(|mut enc| {
            let (got, _) = copy_hashed(&mut reader, &mut enc)?;
            Ok((got, enc))
        });
        match sealed {
            Ok((got, enc)) => match enc.finish() {
                Ok(w) if got == hash => {
                    w.close();
                    true
                }
                // Ended with an error, not as a whole body: the keeper keeps nothing.
                Ok(w) => {
                    w.fail("the file changed");
                    false
                }
                Err(_) => false,
            },
            // The sealed size is announced: a body cut short is refused too.
            Err(_) => false,
        }
    });
    let uri = format!("blob/{}?size={}", e.blob, encrypted_len(size));
    let sent = call(sh, peer, "PUT", &uri, body).await;
    let sealed = sealing.await.unwrap_or(false);
    // A refusal stops the body early: it is the answer, not a changed file.
    sent?;
    if !sealed {
        return Err(PushError::Changed);
    }
    Ok(())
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
