//! Restoring Private from a vault (network v2): a device with full access to Private holds
//! the master key, so it opens every vault a store keeps and copies the files back into its
//! own Private. A file already at a path here is kept; nothing is overwritten.
use super::pull::{Progress, PullError, pull_stream};
use super::vault::{MAX_INDEX, Owners, VAULT_PREFIX};
use super::*;
use octo_core::files::FileKind;
use octo_core::storage::Space;
use octo_core::vault::{VaultEntry, VaultIndex, VaultKeys, valid_blob_id};
use serde::Serialize;
use std::io::Read;

/// Largest list of owners read from a store.
const MAX_OWNERS: u64 = 1 << 20;

/// One vault a store keeps, as its index says.
#[derive(Serialize)]
pub struct VaultSummary {
    pub owner: String,
    /// The owner's name in this network, if it is (or was) a member here.
    pub name: Option<String>,
    pub ts: u64,
    pub files: u64,
    pub bytes: u64,
    /// The same on two stores that keep the same files; `ts` differs, it is when each got them.
    pub digest: String,
}

/// A file the owner deleted or replaced, whose content the vault still has.
#[derive(Serialize)]
pub struct RemovedFile {
    pub path: String,
    pub size: u64,
    pub modified: i64,
    /// When the owner noticed (Unix ms).
    pub removed_at: u64,
    pub blob: String,
}

/// Names one removed file of a vault to restore.
#[derive(serde::Deserialize)]
pub struct RemovedPick {
    pub path: String,
    pub blob: String,
}

/// Where a restore stands.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum RestoreState {
    Running,
    Done,
    Cancelled,
    /// Stopped early: `error` and `status` say why.
    Failed,
}

/// The restore running here, or the last one: what it does and how far it got.
#[derive(Serialize, Clone)]
pub struct RestoreStatus {
    pub keeper: String,
    pub owner: String,
    pub state: RestoreState,
    /// Files in the vault and their bytes.
    pub files: u64,
    pub bytes: u64,
    /// Files dealt with so far (restored, skipped or failed) and their bytes.
    pub files_done: u64,
    pub bytes_done: u64,
    pub restored: u64,
    /// Already at that path here: kept as it is.
    pub skipped: u64,
    pub failed: u64,
    /// Why it stopped, with the HTTP status the same error gets (failed only).
    pub error: Option<String>,
    pub status: Option<u16>,
}

pub(super) struct RestoreJob {
    status: RestoreStatus,
    /// The file being pulled now: its progress and size.
    current: Arc<Progress>,
    current_size: u64,
    cancel: tokio::sync::watch::Sender<bool>,
}

impl Node {
    /// The vaults `keeper` holds that open with this network's key.
    pub async fn vault_owners(&self, keeper: &str) -> Result<Vec<VaultSummary>, NodeError> {
        let (peer, keys) = self.sh.restore_from(keeper)?;
        let uri = format!("{VAULT_PREFIX}owners");
        let got = fetch_all(&self.sh, peer, &uri, MAX_OWNERS).await?;
        let owners: Owners = serde_json::from_slice(&got).map_err(|_| NodeError::Internal)?;
        let mut out = Vec::new();
        for owner in owners.owners {
            let idx = match fetch_index(&self.sh, peer, &keys, &owner).await {
                Ok(i) => i,
                Err(NodeError::Unreachable) => return Err(NodeError::Unreachable),
                // Sealed under another key (an older network), or gone meanwhile.
                Err(_) => continue,
            };
            let files = idx.entries.iter().filter(|e| e.kind == FileKind::File);
            out.push(VaultSummary {
                name: self.sh.member_name(&owner),
                ts: idx.ts,
                files: files.clone().count() as u64,
                bytes: files.map(|e| e.size).sum(),
                digest: super::vault::digest("", &idx.entries),
                owner,
            });
        }
        Ok(out)
    }

    /// The files of `owner` deleted or replaced there that `keeper` still has, by path.
    pub async fn vault_removed(
        &self,
        keeper: &str,
        owner: &str,
    ) -> Result<Vec<RemovedFile>, NodeError> {
        let (peer, keys) = self.sh.restore_from(keeper)?;
        let idx = fetch_index(&self.sh, peer, &keys, owner).await?;
        let file = |g: octo_core::vault::GoneEntry| RemovedFile {
            path: g.entry.path,
            size: g.entry.size,
            modified: g.entry.modified,
            removed_at: g.at,
            blob: g.entry.blob,
        };
        Ok(idx.gone.into_iter().map(file).collect())
    }

    /// Starts copying the Private of `owner`, as `keeper` keeps it, into this device's
    /// Private, and returns at once; `vault_restore_status` follows it. One at a time.
    /// With `removed`, only those of the files the owner has no more.
    pub async fn vault_restore(
        &self,
        keeper: &str,
        owner: &str,
        removed: Option<&[RemovedPick]>,
    ) -> Result<RestoreStatus, NodeError> {
        if self.sh.restore_running() {
            return Err(NodeError::RestoreBusy);
        }
        let (peer, keys) = self.sh.restore_from(keeper)?;
        let mut idx = fetch_index(&self.sh, peer, &keys, owner).await?;
        if let Some(picks) = removed {
            let gone = std::mem::take(&mut idx.gone).into_iter().map(|g| g.entry);
            idx.entries = gone
                .filter(|e| picks.iter().any(|p| p.path == e.path && p.blob == e.blob))
                .collect();
        }
        let files = idx.entries.iter().filter(|e| e.kind == FileKind::File);
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        let status = RestoreStatus {
            keeper: keeper.to_owned(),
            owner: owner.to_owned(),
            state: RestoreState::Running,
            files: files.clone().count() as u64,
            bytes: files.map(|e| e.size).sum(),
            files_done: 0,
            bytes_done: 0,
            restored: 0,
            skipped: 0,
            failed: 0,
            error: None,
            status: None,
        };
        {
            let mut g = self.sh.restore.lock().unwrap_or_else(|e| e.into_inner());
            // Another one started while the index was read.
            if g.as_ref()
                .is_some_and(|j| j.status.state == RestoreState::Running)
            {
                return Err(NodeError::RestoreBusy);
            }
            *g = Some(RestoreJob {
                status: status.clone(),
                current: Arc::new(Progress::default()),
                current_size: 0,
                cancel,
            });
        }
        let (sh, owner) = (self.sh.clone(), owner.to_owned());
        // Owned by the node (aborted with it); the guard ends the job even on a panic or abort.
        self.sh.spawn(async move {
            let mut end = EndRestore {
                sh: sh.clone(),
                cancelled: cancelled.clone(),
                end: None,
            };
            end.end = Some(run_restore(&sh, peer, &keys, &owner, idx.entries, cancelled).await);
        });
        Ok(status)
    }

    /// The restore running here, or the last one; None before the first.
    pub fn vault_restore_status(&self) -> Option<RestoreStatus> {
        let g = self.sh.restore.lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref().map(|j| {
            let mut s = j.status.clone();
            let now = j
                .current
                .done
                .load(std::sync::atomic::Ordering::Relaxed)
                .min(j.current_size);
            s.bytes_done += now;
            s
        })
    }

    /// Stops the running restore; what is restored so far stays. No-op when none runs.
    pub fn vault_restore_cancel(&self) {
        let g = self.sh.restore.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(j) = g
            .as_ref()
            .filter(|j| j.status.state == RestoreState::Running)
        {
            j.cancel.send_replace(true);
        }
    }
}

/// Writes how the restore ended when the task does, however it does: without a result (a
/// panic, or aborted with the node) it is failed, so no job stays running.
struct EndRestore {
    sh: Arc<Shared>,
    cancelled: tokio::sync::watch::Receiver<bool>,
    end: Option<Result<(), NodeError>>,
}

impl Drop for EndRestore {
    fn drop(&mut self) {
        let mut g = self.sh.restore.lock().unwrap_or_else(|e| e.into_inner());
        let Some(j) = g.as_mut() else { return };
        j.current_size = 0;
        j.status.state = match self.end.take() {
            Some(Ok(())) => RestoreState::Done,
            _ if *self.cancelled.borrow() => RestoreState::Cancelled,
            Some(Err(e)) => {
                let (status, msg) = crate::node_error_parts(&e);
                j.status.status = Some(status.as_u16());
                j.status.error = Some(msg);
                RestoreState::Failed
            }
            None => {
                j.status.status = Some(500);
                j.status.error = Some("internal error".into());
                RestoreState::Failed
            }
        };
    }
}

/// Copies every entry (sorted by path: a folder comes before what is in it), counting into
/// the job as it goes. Err when it stops early.
async fn run_restore(
    sh: &Arc<Shared>,
    peer: NodeId,
    keys: &Arc<VaultKeys>,
    owner: &str,
    entries: Vec<VaultEntry>,
    cancelled: tokio::sync::watch::Receiver<bool>,
) -> Result<(), NodeError> {
    let files = sh.hub.files().clone();
    for e in entries {
        if *cancelled.borrow() {
            return Err(NodeError::Internal);
        }
        // Taken out of Private, or the store left, meanwhile: stop.
        sh.may_restore(peer)?;
        if e.kind == FileKind::Dir {
            let (f, p) = (files.clone(), e.path.clone());
            let r = tokio::task::spawn_blocking(move || f.mkdir(Space::Private, &p)).await;
            match r {
                Ok(Ok(())) | Ok(Err(FilesError::Exists)) => {}
                Ok(Err(err)) => {
                    eprintln!("octo: restoring a folder: {err:?}");
                    sh.restore_count(None, |s| s.failed += 1);
                }
                Err(_) => return Err(NodeError::Internal),
            }
            continue;
        }
        let progress = Arc::new(Progress::default());
        sh.restore_start_file(&progress, e.size);
        let size = Some(e.size);
        if !valid_blob_id(&e.blob) || e.hash.is_empty() {
            sh.restore_count(size, |s| s.failed += 1);
            continue;
        }
        match restore_file(sh, peer, keys, owner, &e, &progress, cancelled.clone()).await {
            Ok(true) => sh.restore_count(size, |s| s.restored += 1),
            Ok(false) => sh.restore_count(size, |s| s.skipped += 1),
            Err(err) if stops_restore(&err) => return Err(pull_error(err)),
            Err(err) => {
                eprintln!("octo: restoring a file from {peer}: {err:?}");
                sh.restore_count(size, |s| s.failed += 1);
            }
        }
    }
    Ok(())
}

impl Shared {
    fn restore_running(&self) -> bool {
        let g = self.restore.lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref()
            .is_some_and(|j| j.status.state == RestoreState::Running)
    }

    fn restore_start_file(&self, progress: &Arc<Progress>, size: u64) {
        let mut g = self.restore.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(j) = g.as_mut() {
            j.current = progress.clone();
            j.current_size = size;
        }
    }

    /// Counts one entry as dealt with (`size`: a file of that many bytes).
    fn restore_count(&self, size: Option<u64>, f: impl FnOnce(&mut RestoreStatus)) {
        let mut g = self.restore.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(j) = g.as_mut() {
            f(&mut j.status);
            if let Some(n) = size {
                j.status.files_done += 1;
                j.status.bytes_done += n;
                j.current_size = 0;
            }
        }
    }

    /// The store to restore from and the vault keys, if this device may restore: it has full
    /// access to Private (so it holds the master key) and `keeper` is a member.
    fn restore_from(&self, keeper: &str) -> Result<(NodeId, Arc<VaultKeys>), NodeError> {
        let peer = NodeId::parse(keeper).map_err(|_| NodeError::UnknownNode)?;
        self.may_restore(peer)?;
        let master = self.master()?.ok_or(NodeError::NoPhrase)?;
        Ok((peer, Arc::new(VaultKeys::from_master(&master.key))))
    }

    /// This device has full access to Private and `peer` is a member.
    fn may_restore(&self, peer: NodeId) -> Result<(), NodeError> {
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        if g.is_guest() {
            return Err(NodeError::NotMine);
        }
        if g.get(&peer).is_none() {
            return Err(NodeError::UnknownNode);
        }
        Ok(())
    }

    fn member_name(&self, owner: &str) -> Option<String> {
        let id = NodeId::parse(owner).ok()?;
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        g.get(&id).map(|m| m.name.clone())
    }
}

/// Errors every further file would meet as well (the store is gone or refuses, the disk is
/// full): the restore stops instead of counting each file as failed.
fn stops_restore(e: &PullError) -> bool {
    match e {
        PullError::Refused { status, .. } => *status != 404,
        PullError::Files(f) => matches!(f, FilesError::NoSpace { .. }),
        PullError::Offline { .. } | PullError::Cancelled | PullError::Internal => true,
        PullError::Cut | PullError::Changed | PullError::Share(_) => false,
    }
}

fn pull_error(e: PullError) -> NodeError {
    match e {
        PullError::Refused { status: 403, .. } => NodeError::VaultRefused,
        PullError::Refused { status: 404, .. } => NodeError::NoVault,
        PullError::Files(e) => NodeError::Files(e),
        PullError::Internal => NodeError::Internal,
        _ => NodeError::Unreachable,
    }
}

/// The whole body of a GET from `peer`, at most `max` bytes.
async fn fetch_all(
    sh: &Arc<Shared>,
    peer: NodeId,
    uri: &str,
    max: u64,
) -> Result<Vec<u8>, NodeError> {
    let (_cancel, never) = tokio::sync::watch::channel(false);
    let got = pull_stream(sh, peer, uri, &Progress::default(), never, move |_, r| {
        let mut out = Vec::new();
        r.take(max + 1)
            .read_to_end(&mut out)
            .map_err(|_| PullError::Cut)?;
        Ok((out.len() as u64 <= max).then_some(out))
    })
    .await
    .map_err(pull_error)?;
    got.ok_or(NodeError::TooLarge)
}

pub(super) async fn fetch_index(
    sh: &Arc<Shared>,
    peer: NodeId,
    keys: &VaultKeys,
    owner: &str,
) -> Result<VaultIndex, NodeError> {
    let q: String = url::form_urlencoded::byte_serialize(owner.as_bytes()).collect();
    let uri = format!("{VAULT_PREFIX}index?owner={q}");
    let sealed = fetch_all(sh, peer, &uri, MAX_INDEX).await?;
    let mut idx = keys
        .open_index(owner, &sealed)
        .map_err(|_| NodeError::VaultSealed)?;
    idx.entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(idx)
}

/// Restores one file unless its path is taken here; true when it was restored.
async fn restore_file(
    sh: &Arc<Shared>,
    peer: NodeId,
    keys: &Arc<VaultKeys>,
    owner: &str,
    e: &VaultEntry,
    progress: &Progress,
    cancel: tokio::sync::watch::Receiver<bool>,
) -> Result<bool, PullError> {
    let files = sh.hub.files().clone();
    let path = e.path.clone();
    let f = files.clone();
    let taken = tokio::task::spawn_blocking(move || match f.size(Space::Private, &path) {
        Ok(_) | Err(FilesError::IsDir) => Ok(true),
        Err(FilesError::NotFound) => Ok(false),
        Err(e) => Err(e),
    })
    .await
    .map_err(|_| PullError::Internal)?
    .map_err(PullError::Files)?;
    if taken {
        return Ok(false);
    }
    let q: String = url::form_urlencoded::byte_serialize(owner.as_bytes()).collect();
    let uri = format!("{VAULT_PREFIX}blob/{}?owner={q}", e.blob);
    let (keys, id, path, hash, size) = (
        keys.clone(),
        e.blob.clone(),
        e.path.clone(),
        e.hash.clone(),
        e.size,
    );
    pull_stream(sh, peer, &uri, progress, cancel, move |_, reader| {
        files
            .ensure_space(Space::Private, size)
            .map_err(PullError::Files)?;
        let mut src = keys.open_blob(&id, reader).map_err(|_| PullError::Cut)?;
        // Opened under this id with this key, so a store cannot swap content; the hash is
        // checked anyway before the file shows up.
        match files.write_private_checked(&path, &mut src, &hash) {
            Ok(_) => Ok(true),
            // Made here meanwhile: kept.
            Err(FilesError::Exists) | Err(FilesError::IsDir) => Ok(false),
            Err(e) => Err(PullError::Files(e)),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_store_gone_or_a_full_disk_stops_a_restore_a_bad_file_does_not() {
        let refused = |status| PullError::Refused { status, msg: None };
        assert!(stops_restore(&PullError::Offline { moved: true }));
        assert!(stops_restore(&refused(403)));
        assert!(stops_restore(&refused(500)));
        let full = FilesError::NoSpace { needed: 2, free: 1 };
        assert!(stops_restore(&PullError::Files(full)));
        assert!(!stops_restore(&refused(404)));
        assert!(!stops_restore(&PullError::Cut));
        assert!(!stops_restore(&PullError::Files(FilesError::HashMismatch)));
    }
}
