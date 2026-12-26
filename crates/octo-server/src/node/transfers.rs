//! Node-side file transfers ("Get here", "Move to Private"): this device pulls a file straight
//! from the holder, one transfer at a time, with progress the UI polls and a cancel. Done and
//! cancelled transfers are dropped from the list a little after a client saw how they ended
//! (an app in the background asks for the list only once it is back); a failed one stays
//! (with its reason) until it is dismissed or tried again, for at most a day or until restart.
use super::pull::{self, Progress, PullError};
use super::{NodeError, Shared, files};
use octo_core::files::FilesError;
use octo_core::files::engine::Ref;
use octo_core::storage::Space;
use octo_net::identity::NodeId;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, watch};

/// How long a done or cancelled transfer stays in the list once it was listed as ended.
const KEEP_ENDED: Duration = Duration::from_secs(10);
/// How long a failed transfer, or one whose end nobody saw, stays unless dismissed first.
/// The list lives in memory only, so a restart clears it too.
const KEEP_FAILED: Duration = Duration::from_secs(24 * 3600);

#[derive(Debug, Deserialize)]
pub struct FetchRequest {
    pub space: Space,
    pub path: String,
    /// Holders to pull from, in order; empty = any member (online ones first).
    #[serde(default)]
    pub from: Vec<String>,
    /// Where the file lands here (default: the same space and path).
    #[serde(default)]
    pub to_space: Option<Space>,
    #[serde(default)]
    pub to_path: Option<String>,
    /// What the caller knows of the size, shown until the holder announces it.
    #[serde(default)]
    pub size: Option<u64>,
    /// The version shown, which comes from any device that has it.
    #[serde(default)]
    pub version: Option<String>,
}

/// What a transfer brings.
#[derive(Clone)]
enum What {
    /// The file at this path of a holder.
    Path(String),
    /// This content of the space it comes from.
    Content(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TransferState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct TransferView {
    pub id: String,
    pub space: Space,
    pub path: String,
    pub to_space: Space,
    pub to_path: String,
    /// The holder pulled from (the current one while running).
    pub from: String,
    pub from_name: String,
    pub bytes_done: u64,
    /// Size announced by the holder, before that the one the request named; 0 = not known.
    pub total: u64,
    pub state: TransferState,
    /// Why it failed, for the UI (e.g. "beta went offline").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

struct Entry {
    view: TransferView,
    progress: Arc<Progress>,
    cancel: watch::Sender<bool>,
    ended: Option<Instant>,
    /// When a client first got to see that it ended.
    seen: Option<Instant>,
}

impl Entry {
    fn active(&self) -> bool {
        self.ended.is_none()
    }

    fn now(&self) -> TransferView {
        let mut v = self.view.clone();
        v.bytes_done = self.progress.done.load(Ordering::Relaxed);
        v.total = self.progress.total.load(Ordering::Relaxed);
        v
    }
}

pub(super) struct Registry {
    list: Mutex<Vec<Entry>>,
    /// One transfer runs at a time; the rest wait their turn.
    gate: Arc<Semaphore>,
    next: AtomicU64,
    /// Changes whenever a transfer is added or ends.
    changed: watch::Sender<()>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            list: Mutex::new(Vec::new()),
            gate: Arc::new(Semaphore::new(1)),
            next: AtomicU64::new(1),
            changed: watch::channel(()).0,
        }
    }
}

impl Registry {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Entry>> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Entry)) {
        if let Some(e) = self.lock().iter_mut().find(|e| e.view.id == id) {
            f(e);
        }
    }

    fn end(&self, id: &str, state: TransferState, reason: Option<String>) {
        self.update(id, |e| {
            e.view.state = state;
            e.view.reason = reason;
            e.ended = Some(Instant::now());
        });
        self.changed.send_replace(());
    }

    pub(super) fn changes(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    /// The list as it is, for this device itself: nothing counts as seen by a client.
    pub(super) fn peek(&self) -> Vec<TransferView> {
        self.lock().iter().map(Entry::now).collect()
    }

    pub(super) fn views(&self) -> Vec<TransferView> {
        self.views_at(Instant::now())
    }

    fn views_at(&self, now: Instant) -> Vec<TransferView> {
        let mut g = self.lock();
        g.retain(|e| {
            let within = |t: Option<Instant>, keep| {
                t.is_none_or(|t| now.saturating_duration_since(t) < keep)
            };
            within(e.ended, KEEP_FAILED)
                && (e.view.state == TransferState::Failed || within(e.seen, KEEP_ENDED))
        });
        for e in g.iter_mut().filter(|e| !e.active()) {
            e.seen.get_or_insert(now);
        }
        g.iter().map(Entry::now).collect()
    }

    /// Cancels a waiting or running transfer, or dismisses one that ended.
    pub(super) fn cancel(&self, id: &str) -> Result<(), NodeError> {
        let mut g = self.lock();
        let i = g
            .iter()
            .position(|e| e.view.id == id)
            .ok_or(NodeError::UnknownTransfer)?;
        if g[i].active() {
            g[i].cancel.send_replace(true); // stored even before the run subscribes
        } else {
            g.remove(i);
        }
        Ok(())
    }
}

/// Holders for a file of `space`: the given members (this device too, for a local copy) or
/// all other members, online ones first; Private data is only taken from devices in Private.
pub(super) fn holders(
    sh: &Shared,
    space: Space,
    from: &[String],
) -> Result<Vec<NodeId>, NodeError> {
    let me = sh.key.node_id();
    let mut out: Vec<NodeId> = Vec::new();
    if from.is_empty() {
        let online = sh.pings.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut rest = Vec::new();
        let g = sh.membership();
        for m in g.members() {
            if m.node_id == me || (space == Space::Private && !g.in_private(&m.node_id)) {
                continue;
            }
            if online.get(&m.node_id).is_some_and(|p| p.0) {
                out.push(m.node_id);
            } else {
                rest.push(m.node_id);
            }
        }
        out.extend(rest);
    } else {
        for id in from {
            let peer = NodeId::parse(id).map_err(|_| NodeError::UnknownNode)?;
            if out.contains(&peer) {
                continue;
            }
            if peer == me {
                out.push(peer); // a copy within this device
                continue;
            }
            if !sh.is_member(&peer) {
                return Err(NodeError::UnknownNode);
            }
            if space == Space::Private && !sh.in_private(&peer) {
                return Err(NodeError::NotInPrivate);
            }
            out.push(peer);
        }
    }
    if out.is_empty() {
        return Err(NodeError::UnknownNode);
    }
    Ok(out)
}

fn member_name(sh: &Shared, peer: &NodeId) -> String {
    if *peer == sh.key.node_id() {
        return sh.name();
    }
    sh.members
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(peer)
        .map(|m| m.name.clone())
        .unwrap_or_else(|| peer.to_string().chars().take(8).collect())
}

/// Queues a pull of `req.path` and returns its id at once. Refused up front: a bad path, a
/// file already at the destination, an unknown holder, Private data from outside Private or
/// bound for Public.
pub(super) async fn start(sh: &Arc<Shared>, req: FetchRequest) -> Result<String, NodeError> {
    let norm = |p: &str| match octo_core::files::path::normalize(p) {
        Ok(n) if !n.is_empty() => Ok(n),
        _ => Err(NodeError::BadPath),
    };
    let path = norm(&req.path)?;
    let to_path = match &req.to_path {
        Some(p) => norm(p)?,
        None => path.clone(),
    };
    let to_space = req.to_space.unwrap_or(req.space);
    if req.space == Space::Private && to_space == Space::Public {
        return Err(NodeError::NotInPrivate);
    }
    // a path of the list means what the list shows there
    let version = match &req.version {
        Some(v) => Some(files::parse_version(v)?),
        None => {
            let from = holders(sh, req.space, &req.from).unwrap_or_default();
            files::find(sh, req.space, &path, &from).await?
        }
    };
    let get = to_space == req.space;
    let (what, peers, coming) = match version {
        Some(v) => {
            let (what, peers, coming) = content_of(sh, req.space, &path, v, get).await?;
            (what, peers, Some(coming))
        }
        None => {
            let peers = holders(sh, req.space, &req.from)?;
            (What::Path(path.clone()), peers, None)
        }
    };
    let files = sh.hub.files().clone();
    if to_space == Space::Public && files.public_moving() {
        return Err(NodeError::Files(FilesError::Moving));
    }
    let dest = to_path.clone();
    let here = tokio::task::spawn_blocking(move || files.size(to_space, &dest))
        .await
        .map_err(|_| NodeError::Internal)?;
    match here {
        // the version before stays until this one is here
        Ok(_) if matches!(what, What::Content(_)) && get => {}
        Ok(_) => return Err(NodeError::Files(FilesError::Exists)),
        Err(FilesError::NotFound | FilesError::NotHere) => {}
        Err(e) => return Err(NodeError::Files(e)),
    }
    let reg = &sh.transfers;
    let id = {
        let mut g = reg.lock();
        let same = |e: &Entry| e.view.to_space == to_space && e.view.to_path == to_path;
        if let Some(e) = g.iter().find(|e| e.active() && same(e)) {
            return Ok(e.view.id.clone()); // already on its way
        }
        g.retain(|e| !same(e)); // a retry replaces the failed one
        let id = format!("t{}", reg.next.fetch_add(1, Ordering::Relaxed));
        let (cancel, _) = watch::channel(false);
        g.push(Entry {
            view: TransferView {
                id: id.clone(),
                space: req.space,
                path: path.clone(),
                to_space,
                to_path: to_path.clone(),
                from: peers[0].to_string(),
                from_name: member_name(sh, &peers[0]),
                bytes_done: 0,
                total: 0,
                state: TransferState::Queued,
                reason: None,
            },
            progress: Arc::new(Progress {
                total: AtomicU64::new(req.size.unwrap_or(0)),
                ..Default::default()
            }),
            cancel,
            ended: None,
            seen: None,
        });
        id
    };
    reg.changed.send_replace(());
    let sh2 = sh.clone();
    let id2 = id.clone();
    sh.spawn(async move {
        run(&sh2, &id2, (req.space, &what), (to_space, &to_path), peers).await;
        drop(coming);
    });
    Ok(id)
}

/// The content of `version`, shown at `path`, and the devices that have it, online ones first.
/// `get`: it belongs on this device from now on.
async fn content_of(
    sh: &Arc<Shared>,
    space: Space,
    path: &str,
    v: Ref,
    get: bool,
) -> Result<(What, Vec<NodeId>, files::Coming), NodeError> {
    let p = path.to_string();
    let me = sh.key.node_id();
    let sh2 = sh.clone();
    let (hash, holders, coming) = sh
        .on(space, get, move |s| {
            let (hash, _) = s.version(&v)?.ok_or(FilesError::NotFound)?;
            let coming = files::Coming::new(&sh2, space, &hash);
            if get {
                let there = s.has(&hash)? && s.shown_here(&p)?;
                s.get(&p, Some(&v))?;
                if there {
                    return Err(FilesError::Exists);
                }
                if s.has(&hash)? {
                    // it was here under another name
                    return Ok((hash, None, coming));
                }
            }
            let holders = s.holders(&hash)?;
            Ok((hash, Some(holders), coming))
        })
        .await?;
    let Some(holders) = holders else {
        return Ok((What::Content(hash), vec![me], coming));
    };
    let mut peers = files::online_first(sh, &holders);
    if !get && holders.contains(&me.to_string()) {
        peers.insert(0, me);
    }
    if peers.is_empty() {
        return Err(NodeError::NobodyOn);
    }
    Ok((What::Content(hash), peers, coming))
}

async fn run(
    sh: &Arc<Shared>,
    id: &str,
    (space, what): (Space, &What),
    (to_space, to_path): (Space, &str),
    peers: Vec<NodeId>,
) {
    let reg = &sh.transfers;
    // brought to where the list shows it, not copied elsewhere
    let get = matches!(what, What::Content(_)) && space == to_space;
    let found = reg
        .lock()
        .iter()
        .find(|e| e.view.id == id)
        .map(|e| (e.cancel.subscribe(), e.progress.clone()));
    let Some((mut cancel, progress)) = found else {
        return;
    };
    let gate = reg.gate.clone();
    let permit = tokio::select! {
        p = gate.acquire_owned() => p.ok(),
        _ = cancel.wait_for(|c| *c) => None,
    };
    let Some(_permit) = permit else {
        if get {
            files::no_longer_wanted(sh, space, to_path).await;
        }
        reg.end(id, TransferState::Cancelled, None);
        return;
    };
    let uri = match what {
        What::Path(p) => pull::content_uri(space, p),
        What::Content(h) => files::blob_uri(space, h),
    };
    let mut last: Option<(PullError, String)> = None;
    for peer in peers {
        let name = member_name(sh, &peer);
        reg.update(id, |e| {
            e.view.state = TransferState::Running;
            e.view.from = peer.to_string();
            e.view.from_name = name.clone();
        });
        progress.done.store(0, Ordering::Relaxed);
        let own = peer == sh.key.node_id();
        let res = if own && get {
            Ok(()) // the list shows it already
        } else if own {
            let src = match what {
                What::Path(p) => pull::Local::File(space, p.clone()),
                What::Content(h) => pull::Local::Content(space, h.clone()),
            };
            let dest = (to_space, to_path);
            pull::copy_local(sh, src, dest, &progress, cancel.clone()).await
        } else if let (What::Content(h), true) = (what, get) {
            let (stop, wait) = (cancel.clone(), sh.opts.resume_wait);
            match files::pull_blob(sh, (peer, space), h, &progress, stop, wait).await {
                Ok(()) => files::take_stored(sh, space, vec![h.clone()])
                    .await
                    .map_err(|e| match e {
                        NodeError::Files(e) => PullError::Files(e),
                        _ => PullError::Internal,
                    }),
                Err(e) => Err(e),
            }
        } else {
            let (stop, wait) = (cancel.clone(), sh.opts.resume_wait);
            pull::pull_file(sh, peer, &uri, to_space, to_path, &progress, stop, wait)
                .await
                .map(|_| ())
        };
        match res {
            Ok(()) => {
                reg.end(id, TransferState::Done, None);
                return;
            }
            // Nothing moved yet (offline, or it answered 404/403/5xx): the next holder may
            // have it. So may it when this copy is damaged. A cancel, a local store error or bytes already moved stop here.
            Err(e @ (PullError::Offline { moved: false } | PullError::Refused { .. })) => {
                last = Some((e, name))
            }
            Err(e) if e.is_bad_copy() => last = Some((e, name)),
            Err(e) => {
                last = Some((e, name));
                break;
            }
        }
    }
    match last {
        Some((PullError::Cancelled, _)) => {
            if get {
                files::no_longer_wanted(sh, space, to_path).await;
            }
            reg.end(id, TransferState::Cancelled, None)
        }
        Some((e, name)) => reg.end(id, TransferState::Failed, Some(e.reason(&name))),
        None => reg.end(id, TransferState::Failed, Some("no holder".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, state: TransferState, ended: Option<Instant>) -> Entry {
        Entry {
            view: TransferView {
                id: id.into(),
                space: Space::Public,
                path: "a.txt".into(),
                to_space: Space::Public,
                to_path: "a.txt".into(),
                from: "peer".into(),
                from_name: "peer".into(),
                bytes_done: 0,
                total: 0,
                state,
                reason: None,
            },
            progress: Arc::new(Progress::default()),
            cancel: watch::channel(false).0,
            ended,
            seen: None,
        }
    }

    fn ids(views: Vec<TransferView>) -> Vec<String> {
        views.into_iter().map(|v| v.id).collect()
    }

    #[test]
    fn a_failed_transfer_stays_a_day_and_an_ended_one_a_moment() {
        let reg = Registry::default();
        let t0 = Instant::now();
        reg.lock().extend([
            entry("failed", TransferState::Failed, Some(t0)),
            entry("done", TransferState::Done, Some(t0)),
            entry("cancelled", TransferState::Cancelled, Some(t0)),
            entry("running", TransferState::Running, None),
        ]);
        assert_eq!(
            ids(reg.views_at(t0 + Duration::from_secs(1))),
            ["failed", "done", "cancelled", "running"]
        );
        assert_eq!(
            ids(reg.views_at(t0 + Duration::from_secs(60))),
            ["failed", "running"]
        );
        assert_eq!(
            ids(reg.views_at(t0 + Duration::from_secs(23 * 3600))),
            ["failed", "running"]
        );
        assert_eq!(
            ids(reg.views_at(t0 + Duration::from_secs(24 * 3600 + 1))),
            ["running"]
        );
    }

    #[test]
    fn a_transfer_that_ended_in_the_background_waits_to_be_seen() {
        let reg = Registry::default();
        let t0 = Instant::now();
        reg.lock()
            .push(entry("done", TransferState::Done, Some(t0)));
        assert_eq!(ids(reg.peek()), ["done"], "a look by the device itself");
        let back = t0 + Duration::from_secs(3600);
        assert_eq!(ids(reg.views_at(back)), ["done"]);
        assert_eq!(ids(reg.views_at(back + Duration::from_secs(9))), ["done"]);
        assert!(reg.views_at(back + Duration::from_secs(10)).is_empty());
    }
}
