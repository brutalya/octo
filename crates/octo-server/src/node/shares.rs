//! Share units over the network (`docs/private-folders.md`): control messages (`share_log`,
//! `share_key`, `share_hint`), pulls of sealed manifests, direct blob transfers from holders,
//! serving both to effective members, and the node side of the local `/api/shares` API.
use super::*;
use octo_core::files::private::content_hash;
use octo_core::shares::{
    Broadcast, Details, Fetch, Listed, Manifest, Peers, ShareError, Shares, UnitKey, UnitLog,
    UnitView, Ver, valid_id,
};
use std::collections::HashSet;

/// Work for the share worker, processed in order (a unit's log must be applied before the key
/// that follows it).
pub(super) enum ShareMsg {
    /// A `share_log` or `share_key` control message from a member.
    Ctl(NodeId, Vec<u8>),
    /// A device is no longer `full` here (downgraded or removed from the network).
    TrustLost(NodeId),
}

const SHARES_PREFIX: &str = "/api/sync/shares/";
/// Largest file in a share: share files are still sealed and moved whole in memory.
const MAX_BLOB: usize = crate::MAX_SHARE_FILE;

impl Shared {
    /// This device's view of the network for share decisions.
    pub(super) fn peers(&self) -> Peers {
        let me = self.key.node_id().to_string();
        let online = self
            .pings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, (on, _))| *on)
            .map(|(id, _)| id.to_string())
            .collect();
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        let mut full = HashSet::new();
        let mut names = HashMap::new();
        for m in g.members() {
            names.insert(m.node_id.to_string(), m.name.clone());
            if m.trust == Trust::Full {
                full.insert(m.node_id.to_string());
            }
        }
        drop(g);
        names.insert(me.clone(), self.name());
        Peers {
            me,
            full,
            online,
            names,
        }
    }

    pub(super) fn shares(&self) -> Result<Arc<Shares>, NodeError> {
        self.hub
            .files()
            .shares()
            .map_err(|e| NodeError::Share(ShareError::Files(e)))
    }

    /// A unit changed here: its online members are told to pull (debounced).
    pub(super) fn share_changed(&self, unit: &str) {
        self.hint_units
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(unit.to_string());
        self.hint.notify_one();
    }
}

/// Runs share work (disk and crypto) off the async runtime.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ShareError> + Send + 'static,
) -> Result<T, NodeError> {
    match tokio::task::spawn_blocking(f).await {
        Ok(r) => r.map_err(NodeError::Share),
        Err(e) => {
            eprintln!("octo: share task failed: {e}");
            Err(NodeError::Internal)
        }
    }
}

pub(super) fn log_message(log: &UnitLog) -> Option<Vec<u8>> {
    serde_json::to_vec(&serde_json::json!({"t": "share_log", "unit": log.unit.id, "log": log})).ok()
}

pub(super) fn key_message(unit: &str, k: &UnitKey) -> Option<Vec<u8>> {
    serde_json::to_vec(&serde_json::json!({
        "t": "share_key", "unit": unit, "epoch": k.epoch, "minter": k.minter, "key": k.key,
        "members": k.members
    }))
    .ok()
}

pub(super) fn hint_message(unit: &str) -> Option<Vec<u8>> {
    serde_json::to_vec(&serde_json::json!({"t": "share_hint", "unit": unit})).ok()
}

/// Sends a broadcast's log and key over IK (queued for members offline now).
async fn send_broadcast(sh: &Shared, b: &Broadcast) {
    let send = |to: &str, msg: Option<Vec<u8>>| {
        let peer = NodeId::parse(to).ok();
        async move {
            if let (Some(peer), Some(msg)) = (peer, msg) {
                let _ = sh.cmd.send(Cmd::Control(peer, msg)).await;
            }
        }
    };
    for to in &b.to {
        send(to, log_message(&b.log)).await;
    }
    // a device that left or was removed hears only its own record
    for (to, log) in &b.notice {
        send(to, log_message(log)).await;
    }
    if let Some(k) = &b.key {
        for to in &b.key_to {
            send(to, key_message(&b.log.unit.id, k)).await;
        }
    }
}

/// Processes share control messages and trust changes one at a time.
pub(super) async fn share_worker(sh: Arc<Shared>, mut rx: mpsc::UnboundedReceiver<ShareMsg>) {
    while let Some(msg) = rx.recv().await {
        let r = match msg {
            ShareMsg::Ctl(from, bytes) => on_share_ctl(&sh, from, &bytes).await,
            ShareMsg::TrustLost(node) => on_trust_lost(&sh, node).await,
        };
        if let Err(e) = r {
            eprintln!("octo: share message: {e}");
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum ShareCtl {
    ShareLog {
        log: UnitLog,
    },
    ShareKey {
        unit: String,
        epoch: u64,
        minter: String,
        key: String,
        #[serde(default)]
        members: Vec<String>,
    },
}

async fn on_share_ctl(sh: &Arc<Shared>, from: NodeId, bytes: &[u8]) -> Result<(), NodeError> {
    if sh.trust_of(&from) != Some(Trust::Full) {
        return Ok(());
    }
    let Ok(msg) = serde_json::from_slice::<ShareCtl>(bytes) else {
        return Ok(());
    };
    let shares = sh.shares()?;
    let p = sh.peers();
    let f = from.to_string();
    match msg {
        ShareCtl::ShareLog { log } => {
            let out = blocking(move || shares.apply_log(log, &f, &p)).await?;
            if let Some(b) = &out.broadcast {
                send_broadcast(sh, b).await;
            }
            if out.joined {
                trigger_sync(sh, from);
            }
            for n in &out.pull {
                if let Ok(peer) = NodeId::parse(n) {
                    trigger_sync(sh, peer);
                }
            }
        }
        ShareCtl::ShareKey {
            unit,
            epoch,
            minter,
            key,
            members,
        } => {
            let k = UnitKey {
                epoch,
                minter,
                key,
                members,
            };
            let out = blocking(move || shares.apply_key(&unit, k, &f, &p)).await?;
            if let Some(b) = &out.broadcast {
                send_broadcast(sh, b).await;
            }
            if out.adopted {
                trigger_sync(sh, from);
            }
        }
    }
    Ok(())
}

async fn on_trust_lost(sh: &Arc<Shared>, node: NodeId) -> Result<(), NodeError> {
    let shares = sh.shares()?;
    let p = sh.peers();
    let n = node.to_string();
    for b in blocking(move || shares.trust_lost(&n, &p)).await? {
        send_broadcast(sh, &b).await;
    }
    Ok(())
}

/// Catch-up for a peer whose session just opened: unit logs it has a record in, and the
/// current keys of the units it is an effective member of.
pub(super) fn catch_up(sh: &Shared, peer: &NodeId) -> Vec<Vec<u8>> {
    let Ok(shares) = sh.shares() else {
        return vec![];
    };
    let p = sh.peers();
    let id = peer.to_string();
    let mut out: Vec<Vec<u8>> = shares
        .logs_for(&id, &p)
        .iter()
        .filter_map(log_message)
        .collect();
    out.extend(
        shares
            .keys_for(&id, &p)
            .iter()
            .filter_map(|(u, k)| key_message(u, k)),
    );
    out
}

/// Units changed here, by online effective member to tell (`share_hint`).
pub(super) fn hint_targets(sh: &Shared, units: &[String]) -> Vec<(NodeId, Vec<u8>)> {
    let Ok(shares) = sh.shares() else {
        return vec![];
    };
    let p = sh.peers();
    let mut out = vec![];
    for u in units {
        for m in shares.effective(u, &p) {
            if m == p.me {
                continue;
            }
            if let (Ok(peer), Some(msg)) = (NodeId::parse(&m), hint_message(u)) {
                out.push((peer, msg));
            }
        }
    }
    out
}

// ---------------------------------------------------------------- pulls

/// One pull run from `peer`: for every unit it shares with this device, its sealed manifest,
/// merged here; then autosync. `Some` when nothing needs a retry.
pub(super) async fn shares_once(sh: &Arc<Shared>, peer: NodeId) -> Option<()> {
    // A session first, even with no unit in common: opening it carries the member log and
    // share catch-up both ways and the removal notice (retried with backoff while offline).
    sh.ensure(peer).await.ok()?;
    let shares = sh.shares().ok()?;
    let p = sh.peers();
    let units = shares.units_with(&peer.to_string(), &p);
    let mut complete = true;
    for unit in units {
        let uri = format!("{SHARES_PREFIX}{unit}/manifest");
        let Some(sealed) = peer_get(sh, peer, &uri, MAX_MANIFEST).await else {
            // a member only vouched for that keeps refusing is left alone for a while
            shares.pull_failed(&unit, &peer.to_string(), &sh.peers());
            complete = false;
            continue;
        };
        // Trust may have been withdrawn while the manifest was on its way.
        if sh.trust_of(&peer) != Some(Trust::Full) {
            return Some(());
        }
        let (s, u, from, p2) = (shares.clone(), unit.clone(), peer.to_string(), sh.peers());
        let merged = blocking(move || {
            let plain = s.unseal(&u, "manifest", &sealed)?;
            let m: Manifest =
                serde_json::from_slice(&plain).map_err(|_| ShareError::Invalid("bad manifest"))?;
            s.merge(&u, m, &from, &p2)
        })
        .await;
        let out = match merged {
            Ok(o) => o,
            Err(e) => {
                // Usually a key that has not arrived yet: retried.
                eprintln!("octo: share {unit} from {peer}: {e}");
                shares.pull_failed(&unit, &peer.to_string(), &sh.peers());
                complete = false;
                continue;
            }
        };
        if let Some(b) = &out.broadcast {
            send_broadcast(sh, b).await;
        }
        if out.departed {
            continue;
        }
        if autosync(sh, &shares, &unit).await {
            sh.share_changed(&unit);
        }
    }
    complete.then_some(())
}

/// Downloads what autosync wants (files not held here, not deleted here). Returns whether
/// anything was taken.
async fn autosync(sh: &Arc<Shared>, shares: &Arc<Shares>, unit: &str) -> bool {
    let (s, u, p) = (shares.clone(), unit.to_string(), sh.peers());
    let Ok(plans) = blocking(move || s.autosync_plans(&u, &p)).await else {
        return false;
    };
    let mut any = false;
    for f in plans {
        match get_version(sh, shares, unit, &f, false).await {
            Ok(true) => any = true,
            Ok(false) => {}
            Err(e) => eprintln!("octo: autosync of share {unit}: {e}"),
        }
    }
    any
}

/// Content of `f` from one of its holders (sealed with the unit key, hash verified). `None`
/// when nothing needs downloading.
async fn download(
    sh: &Arc<Shared>,
    shares: &Arc<Shares>,
    unit: &str,
    f: &Fetch,
) -> Result<Option<Vec<u8>>, NodeError> {
    if f.local || f.hash.is_empty() {
        return Ok(None);
    }
    if f.size > MAX_BLOB as u64 {
        return Err(NodeError::TooLarge);
    }
    for h in &f.holders {
        let Ok(peer) = NodeId::parse(h) else { continue };
        if peer == sh.key.node_id() || sh.trust_of(&peer) != Some(Trust::Full) {
            continue;
        }
        let uri = format!("{SHARES_PREFIX}{unit}/blob/{}", f.hash);
        let Some(sealed) = peer_get(sh, peer, &uri, MAX_BLOB + 1024).await else {
            continue;
        };
        let (s, u, hash) = (shares.clone(), unit.to_string(), f.hash.clone());
        let plain = blocking(move || s.unseal(&u, &hash, &sealed)).await;
        match plain {
            Ok(d) if content_hash(&d) == f.hash => return Ok(Some(d)),
            Ok(_) => eprintln!("octo: share {unit}: {peer} sent the wrong content"),
            Err(e) => eprintln!("octo: share {unit}: blob from {peer}: {e}"),
        }
    }
    Err(NodeError::Share(ShareError::Offline))
}

/// Brings `f` here (Get / autosync): never replaces a file held here.
async fn get_version(
    sh: &Arc<Shared>,
    shares: &Arc<Shares>,
    unit: &str,
    f: &Fetch,
    explicit: bool,
) -> Result<bool, NodeError> {
    let data = download(sh, shares, unit, f).await?;
    let (s, u, f, p) = (shares.clone(), unit.to_string(), f.clone(), sh.peers());
    blocking(move || s.hold(&u, &f, data.as_deref(), explicit, &p)).await
}

// ---------------------------------------------------------------- serving

fn sealed_response(status: StatusCode, body: Vec<u8>) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "application/octet-stream")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// `GET /api/sync/shares/:id/manifest` and `/blob/:hash`, answered only to a `full` caller
/// that is an effective member of the unit; everything is sealed with the unit key.
pub(super) fn is_share_route(uri: &str) -> bool {
    uri.starts_with(SHARES_PREFIX)
}

pub(super) async fn serve_share(sh: &Arc<Shared>, peer: NodeId, head: &ReqHead) -> Response<Body> {
    if sh.trust_of(&peer) != Some(Trust::Full) {
        return reply(StatusCode::FORBIDDEN, "not permitted through the tunnel");
    }
    if head.method != "GET" {
        return reply(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let path = head.uri.split('?').next().unwrap_or("");
    let rest = path.strip_prefix(SHARES_PREFIX).unwrap_or("");
    let parts: Vec<&str> = rest.split('/').collect();
    let (unit, what) = match parts.as_slice() {
        [u, "manifest"] => (u.to_string(), None),
        [u, "blob", h] => (u.to_string(), Some(h.to_string())),
        _ => return reply(StatusCode::NOT_FOUND, "not found"),
    };
    if !valid_id(&unit) {
        return reply(StatusCode::NOT_FOUND, "not found");
    }
    let shares = match sh.shares() {
        Ok(s) => s,
        Err(_) => return reply(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    };
    let (p, caller) = (sh.peers(), peer.to_string());
    let r = blocking(move || match what {
        None => {
            let m = shares.manifest_for(&unit, &caller, &p)?;
            let plain = serde_json::to_vec(&m).map_err(|_| ShareError::Invalid("manifest"))?;
            shares.seal(&unit, "manifest", &plain)
        }
        Some(hash) => {
            let data = shares.blob_for(&unit, &caller, &hash, &p)?;
            shares.seal(&unit, &hash, &data)
        }
    })
    .await;
    match r {
        Ok(body) => sealed_response(StatusCode::OK, body),
        Err(NodeError::Share(ShareError::NotMember)) => {
            reply(StatusCode::FORBIDDEN, "not a member of this share")
        }
        Err(NodeError::Share(ShareError::NotFound)) => reply(StatusCode::NOT_FOUND, "not found"),
        Err(e) => {
            eprintln!("octo: serving a share: {e}");
            reply(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

// ---------------------------------------------------------------- local API

fn check_id(id: &str) -> Result<(), NodeError> {
    if valid_id(id) {
        Ok(())
    } else {
        Err(NodeError::Share(ShareError::NotFound))
    }
}

impl Node {
    fn share_ctx(&self) -> Result<(Arc<Shares>, Peers), NodeError> {
        Ok((self.sh.shares()?, self.sh.peers()))
    }

    /// Starts pulls from the online members of a unit (autosync turned on, a member added).
    fn pull_unit(&self, unit: &str) {
        let Ok((s, p)) = self.share_ctx() else { return };
        for m in s.effective(unit, &p) {
            if let Ok(peer) = NodeId::parse(&m)
                && m != p.me
            {
                trigger_sync(&self.sh, peer);
            }
        }
    }

    pub async fn shares_list(&self) -> Result<Vec<UnitView>, NodeError> {
        let (s, p) = self.share_ctx()?;
        Ok(s.units(&p))
    }

    /// `from_path`: share a Private folder or file in place; else a new empty folder `name`.
    pub async fn share_create(
        &self,
        from_path: Option<String>,
        name: Option<String>,
    ) -> Result<UnitView, NodeError> {
        let (s, p) = self.share_ctx()?;
        blocking(move || match (from_path, name) {
            (Some(f), _) => s.share_path(&f, &p),
            (None, Some(n)) => s.create(&n, &p),
            (None, None) => Err(ShareError::Invalid("from_path or name is required")),
        })
        .await
    }

    pub async fn share_patch(
        &self,
        id: &str,
        name: Option<String>,
        autosync: Option<bool>,
        mount: Option<String>,
    ) -> Result<UnitView, NodeError> {
        check_id(id)?;
        let (s, p) = self.share_ctx()?;
        if let Some(n) = name {
            let (s, p, u) = (s.clone(), p.clone(), id.to_string());
            let b = blocking(move || s.rename_unit(&u, &n, &p)).await?;
            send_broadcast(&self.sh, &b).await;
        }
        let (s2, p2, u) = (s.clone(), p.clone(), id.to_string());
        let view = blocking(move || s2.set_local(&u, autosync, mount, &p2)).await?;
        if autosync == Some(true) {
            self.pull_unit(id);
        }
        Ok(view)
    }

    pub async fn share_add(&self, id: &str, node: &str) -> Result<(), NodeError> {
        check_id(id)?;
        let (s, p) = self.share_ctx()?;
        let (u, n) = (id.to_string(), node.to_string());
        let b = blocking(move || s.add_member(&u, &n, &p)).await?;
        send_broadcast(&self.sh, &b).await;
        Ok(())
    }

    pub async fn share_remove(&self, id: &str, node: &str) -> Result<(), NodeError> {
        check_id(id)?;
        let (s, p) = self.share_ctx()?;
        let (u, n) = (id.to_string(), node.to_string());
        let b = blocking(move || s.remove_member(&u, &n, &p)).await?;
        send_broadcast(&self.sh, &b).await;
        Ok(())
    }

    pub async fn share_leave(&self, id: &str) -> Result<(), NodeError> {
        check_id(id)?;
        let (s, p) = self.share_ctx()?;
        let u = id.to_string();
        let b = blocking(move || s.leave(&u, &p)).await?;
        send_broadcast(&self.sh, &b).await;
        Ok(())
    }

    /// Listed entries; holders are pinged in the background so `online` follows them.
    pub async fn share_files(&self, id: &str) -> Result<Vec<Listed>, NodeError> {
        check_id(id)?;
        let (s, p) = self.share_ctx()?;
        let u = id.to_string();
        let me = p.me.clone();
        let list = blocking(move || s.files(&u, &p)).await?;
        let holders: HashSet<&String> = list.iter().flat_map(|l| &l.holders).collect();
        for h in holders {
            if *h != me
                && let Ok(peer) = NodeId::parse(h)
                && self.sh.is_member(&peer)
            {
                start_ping(&self.sh, peer);
            }
        }
        Ok(list)
    }

    pub async fn share_details(&self, id: &str, fid: &str) -> Result<Details, NodeError> {
        check_id(id)?;
        let (s, p) = self.share_ctx()?;
        let (u, f) = (id.to_string(), fid.to_string());
        blocking(move || s.details(&u, &f, &p)).await
    }

    pub async fn share_upload(
        &self,
        id: &str,
        path: &str,
        data: Vec<u8>,
    ) -> Result<Listed, NodeError> {
        check_id(id)?;
        let (s, p) = self.share_ctx()?;
        let (u, path) = (id.to_string(), path.to_string());
        let l = blocking(move || s.upload(&u, &path, &data, &p)).await?;
        self.sh.share_changed(id);
        Ok(l)
    }

    pub async fn share_mkdir(&self, id: &str, path: &str) -> Result<(), NodeError> {
        check_id(id)?;
        let (s, p) = self.share_ctx()?;
        let (u, path) = (id.to_string(), path.to_string());
        blocking(move || s.mkdir(&u, &path, &p)).await?;
        self.sh.share_changed(id);
        Ok(())
    }

    pub async fn share_rename(&self, id: &str, fid: &str, to: &str) -> Result<(), NodeError> {
        check_id(id)?;
        let (s, p) = self.share_ctx()?;
        let (u, f, to) = (id.to_string(), fid.to_string(), to.to_string());
        blocking(move || s.rename(&u, &f, &to, &p)).await?;
        self.sh.share_changed(id);
        Ok(())
    }

    pub async fn share_delete(&self, id: &str, fid: &str) -> Result<(), NodeError> {
        check_id(id)?;
        let (s, p) = self.share_ctx()?;
        let (u, f) = (id.to_string(), fid.to_string());
        blocking(move || s.delete_local(&u, &f, &p)).await?;
        self.sh.share_changed(id);
        Ok(())
    }

    pub async fn share_keep(&self, id: &str, fid: &str, ver: Ver) -> Result<(), NodeError> {
        check_id(id)?;
        let s = self.sh.shares()?;
        let (u, f) = (id.to_string(), fid.to_string());
        blocking(move || s.keep(&u, &f, &ver)).await
    }

    pub async fn share_content(&self, id: &str, fid: &str) -> Result<Vec<u8>, NodeError> {
        check_id(id)?;
        let s = self.sh.shares()?;
        let (u, f) = (id.to_string(), fid.to_string());
        blocking(move || s.content(&u, &f)).await
    }

    /// Get: the newest held version, from a holder, unless this device holds the file.
    pub async fn share_fetch(&self, id: &str, fid: &str) -> Result<(), NodeError> {
        check_id(id)?;
        let (s, p) = self.share_ctx()?;
        let (s2, u, f) = (s.clone(), id.to_string(), fid.to_string());
        let Some(plan) = blocking(move || s2.fetch_plan(&u, &f, None, &p)).await? else {
            return Ok(());
        };
        if get_version(&self.sh, &s, id, &plan, true).await? {
            self.sh.share_changed(id);
        }
        Ok(())
    }

    /// Get all: every listed file at or below `path` not held here. Returns how many arrived.
    pub async fn share_fetch_dir(&self, id: &str, path: &str) -> Result<usize, NodeError> {
        check_id(id)?;
        let (s, p) = self.share_ctx()?;
        let (s2, u, path) = (s.clone(), id.to_string(), path.to_string());
        let plans = blocking(move || s2.fetch_plans_under(&u, &path, &p)).await?;
        let (mut n, mut any) = (0, false);
        let mut failed = None;
        for f in plans {
            match get_version(&self.sh, &s, id, &f, true).await {
                Ok(true) => {
                    any = true;
                    // folders come along; only files are counted
                    if !f.hash.is_empty() {
                        n += 1;
                    }
                }
                Ok(false) => {}
                Err(e) => failed = Some(e),
            }
        }
        if any {
            self.sh.share_changed(id);
        }
        match failed {
            Some(e) if n == 0 => Err(e),
            _ => Ok(n),
        }
    }

    /// Content needed for `ver` (downloaded from a holder unless it is already here).
    async fn version_data(
        &self,
        s: &Arc<Shares>,
        id: &str,
        fid: &str,
        ver: &Ver,
    ) -> Result<Option<Vec<u8>>, NodeError> {
        let (s2, u, f, v, p) = (
            s.clone(),
            id.to_string(),
            fid.to_string(),
            ver.clone(),
            self.sh.peers(),
        );
        let plan = blocking(move || s2.update_needs(&u, &f, &v, &p)).await?;
        download(&self.sh, s, id, &plan).await
    }

    /// Update / Apply: replaces or renames this device's copy to `ver`.
    pub async fn share_update(&self, id: &str, fid: &str, ver: Ver) -> Result<(), NodeError> {
        check_id(id)?;
        let s = self.sh.shares()?;
        let data = self.version_data(&s, id, fid, &ver).await?;
        let (u, f, p) = (id.to_string(), fid.to_string(), self.sh.peers());
        blocking(move || s.update(&u, &f, &ver, data.as_deref(), &p)).await?;
        self.sh.share_changed(id);
        Ok(())
    }

    /// Save as copy. Returns where the copy went (in the unit, or the Private path).
    pub async fn share_copy(&self, id: &str, fid: &str, ver: Ver) -> Result<String, NodeError> {
        check_id(id)?;
        let s = self.sh.shares()?;
        let data = self.version_data(&s, id, fid, &ver).await?;
        let (u, f, p) = (id.to_string(), fid.to_string(), self.sh.peers());
        let path = blocking(move || s.save_copy(&u, &f, &ver, data.as_deref(), &p)).await?;
        self.sh.share_changed(id);
        Ok(path)
    }
}
