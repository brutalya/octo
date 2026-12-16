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
}

/// What a restore did, per file.
#[derive(Serialize, Default)]
pub struct Restored {
    pub restored: u64,
    /// Already at that path here: kept as it is.
    pub skipped: u64,
    pub failed: u64,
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
                owner,
            });
        }
        Ok(out)
    }

    /// Copies the Private of `owner`, as `keeper` keeps it, into this device's Private.
    pub async fn vault_restore(&self, keeper: &str, owner: &str) -> Result<Restored, NodeError> {
        let (peer, keys) = self.sh.restore_from(keeper)?;
        let idx = fetch_index(&self.sh, peer, &keys, owner).await?;
        let files = self.sh.hub.files().clone();
        let mut done = Restored::default();
        // Sorted by path: a folder comes before what is in it.
        for e in idx.entries {
            // Taken out of Private, or the store left, meanwhile: stop.
            self.sh.may_restore(peer)?;
            match e.kind {
                FileKind::Dir => {
                    let (f, p) = (files.clone(), e.path.clone());
                    let r = tokio::task::spawn_blocking(move || f.mkdir(Space::Private, &p)).await;
                    match r {
                        Ok(Ok(())) | Ok(Err(FilesError::Exists)) => {}
                        Ok(Err(err)) => {
                            eprintln!("octo: restoring a folder: {err:?}");
                            done.failed += 1;
                        }
                        Err(_) => return Err(NodeError::Internal),
                    }
                }
                FileKind::File if !valid_blob_id(&e.blob) || e.hash.is_empty() => done.failed += 1,
                FileKind::File => match restore_file(&self.sh, peer, &keys, owner, &e).await {
                    Ok(true) => done.restored += 1,
                    Ok(false) => done.skipped += 1,
                    Err(err) if stops_restore(&err) => return Err(pull_error(err)),
                    Err(err) => {
                        eprintln!("octo: restoring a file from {peer}: {err:?}");
                        done.failed += 1;
                    }
                },
            }
        }
        Ok(done)
    }
}

impl Shared {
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
        PullError::Cut | PullError::Share(_) => false,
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

async fn fetch_index(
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
    let (_cancel, never) = tokio::sync::watch::channel(false);
    let (keys, id, path, hash, size) = (
        keys.clone(),
        e.blob.clone(),
        e.path.clone(),
        e.hash.clone(),
        e.size,
    );
    pull_stream(
        sh,
        peer,
        &uri,
        &Progress::default(),
        never,
        move |_, reader| {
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
        },
    )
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
