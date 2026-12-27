//! Public files of devices with an older Octo, over tunneled requests.
use super::*;

pub(super) const SYNC_EVERY: Duration = Duration::from_secs(60);
const MAX_LIST: usize = 32 * 1024 * 1024;
pub(super) const CHUNK_TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------- public files auto-sync

/// What a public file listing entry needs to say for a pull.
#[derive(serde::Deserialize)]
struct RemoteEntry {
    path: String,
    kind: octo_core::files::FileKind,
    size: u64,
}

/// Pulls Public files a peer with an older Octo has and this device lacks, when auto-sync is
/// on. Additive only: nothing here or there is overwritten or deleted, and a file that was in
/// the list before (it was deleted, renamed or changed) does not come back.
pub(super) async fn pull_from_older(sh: &Arc<Shared>, peer: NodeId) {
    use octo_core::files::FileKind;
    use octo_core::storage::Space;
    if !sh.net().public_sync || sh.hub.files().public_moving() {
        return; // paused: the next round after the move fetches into the new folder
    }
    let Some(list) = peer_get(sh, peer, "/api/files/public", MAX_LIST).await else {
        return;
    };
    let Ok(remote) = serde_json::from_slice::<Vec<RemoteEntry>>(&list) else {
        return;
    };
    let files = sh.hub.files().clone();
    let local = tokio::task::spawn_blocking(move || {
        let known = files.public_read(|s, d| s.knows(d))?;
        Ok::<_, FilesError>((files.list(Space::Public)?, known))
    });
    let Ok(Ok((local, known))) = local.await else {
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
        let seen = (e.path, e.size);
        if known.contains(&seen) {
            continue;
        }
        let e = RemoteEntry { path: seen.0, ..e };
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
            Duration::ZERO,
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
    let r = read_response(sh, &peer, stream, uri, cap).await;
    if matches!(r, Err(true)) {
        let _ = sh.cmd.send(Cmd::Reset(peer, Some(link))).await;
    }
    r.ok()
}

/// `Err(true)` = transport failure (the session may be dead), `Err(false)` = refused or too big.
async fn read_response(
    sh: &Shared,
    peer: &NodeId,
    stream: Stream,
    uri: &str,
    cap: usize,
) -> Result<Vec<u8>, bool> {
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
    while let Some(c) = sh.next_chunk(peer, &mut f).await.map_err(|_| true)? {
        out.extend_from_slice(&c);
        if out.len() > cap {
            return Err(false);
        }
    }
    Ok(out)
}
