//! Share pulls and the public files auto-sync, over tunneled requests.
use super::*;

// ---------------------------------------------------------------- share pulls

pub(super) const SYNC_EVERY: Duration = Duration::from_secs(60);
const HINT_DEBOUNCE: Duration = Duration::from_secs(1);
pub(super) const MAX_MANIFEST: usize = 32 * 1024 * 1024;
const SYNC_RETRIES: u32 = 6;
pub(super) const CHUNK_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) async fn debounce_hints(sh: Arc<Shared>) {
    loop {
        sh.hint.notified().await;
        tokio::time::sleep(HINT_DEBOUNCE).await;
        let _ = sh.cmd.send(Cmd::Hint).await;
    }
}

/// Starts a share pull from `peer` (full members only) unless one is running; then it runs
/// once more.
pub(super) fn trigger_sync(sh: &Arc<Shared>, peer: NodeId) {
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
pub(super) fn trigger_public(sh: &Arc<Shared>, peer: NodeId) {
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
pub(super) async fn peer_get(
    sh: &Arc<Shared>,
    peer: NodeId,
    uri: &str,
    cap: usize,
) -> Option<Vec<u8>> {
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
