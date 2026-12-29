//! Liveness: pinging peers while tunnels are open and in the background.
use super::*;

/// One open tunneled request to `peer` (head and response body); dropped when it ends.
/// The first one starts a watcher that pings the peer while any of them is open.
pub(super) struct TunnelOpen {
    sh: Arc<Shared>,
    peer: NodeId,
}

impl TunnelOpen {
    pub(super) fn new(sh: &Arc<Shared>, peer: NodeId) -> Self {
        let first = {
            let mut g = sh.tunnels.lock().unwrap_or_else(|e| e.into_inner());
            let n = g.entry(peer).or_insert(0);
            *n += 1;
            *n == 1
        };
        if first {
            let sh2 = sh.clone();
            sh.spawn(async move { watch_tunnels(&sh2, peer).await });
        }
        Self {
            sh: sh.clone(),
            peer,
        }
    }
}

impl Drop for TunnelOpen {
    fn drop(&mut self) {
        let mut g = self.sh.tunnels.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = g.get_mut(&self.peer) {
            *n = n.saturating_sub(1);
        }
    }
}

/// Pings `peer` while tunneled requests to it are open: the offline verdict resets its
/// session, which ends those requests (an event stream with its error event).
async fn watch_tunnels(sh: &Arc<Shared>, peer: NodeId) {
    loop {
        tokio::time::sleep(TUNNEL_PING_EVERY).await;
        {
            let mut g = sh.tunnels.lock().unwrap_or_else(|e| e.into_inner());
            if g.get(&peer).is_none_or(|n| *n == 0) {
                g.remove(&peer);
                return;
            }
        }
        start_ping(sh, peer);
    }
}

/// Starts a background ping unless one is already running for `peer`.
pub(super) fn start_ping(sh: &Arc<Shared>, peer: NodeId) {
    if !claim(&sh.pinging, peer) {
        return;
    }
    sh.ping_started
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(peer, tokio::time::Instant::now());
    let sh2 = sh.clone();
    sh.spawn(async move {
        // A first miss of a member that was online is confirmed by the next ping at once, not
        // when the next list or tunnel tick comes: the verdict never depends on their cadence.
        while ping(&sh2, peer).await == Ping::Unsure {}
        sh2.pinging
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&peer);
    });
}

/// Keeps the `online` answers fresh while nobody asks: while the relay link is up, pings each
/// member when `ping_due` says so. Sleeps until the next one is due.
pub(super) async fn liveness(sh: Arc<Shared>) {
    loop {
        let up = sh
            .link
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(LinkStatus::online)
            || sh.lan.any_up();
        let now = tokio::time::Instant::now();
        let mut wake = now + LIVENESS_EVERY;
        if up {
            let known = sh.pings.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let started = sh
                .ping_started
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let heard = sh
                .pinged_by
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let running = sh.pinging.lock().unwrap_or_else(|e| e.into_inner()).clone();
            for mem in sh.membership().members() {
                let id = mem.node_id;
                if running.contains(&id) {
                    continue; // its end is not known yet: looked at again by `wake`
                }
                let online = known.get(&id).is_some_and(|p| p.0);
                let due = ping_due(
                    now,
                    online,
                    started.get(&id).copied(),
                    heard.get(&id).copied(),
                );
                if due <= now {
                    start_ping(&sh, id);
                } else {
                    wake = wake.min(due);
                }
            }
        }
        tokio::time::sleep_until(wake).await;
    }
}

impl Shared {
    /// `peer` asked or answered just now: it is online, without waiting for the next ping.
    pub(super) fn is_there(&self, peer: NodeId) {
        let mut g = self.pings.lock().unwrap_or_else(|e| e.into_inner());
        g.insert(peer, (true, 0));
    }

    pub(super) fn heard(&self) -> std::sync::MutexGuard<'_, HashMap<NodeId, u64>> {
        self.heard.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The next piece of a body from `peer`. `CHUNK_TIMEOUT` without one is an error, unless
    /// other data of the peer keeps coming that this one may wait behind (the mux resets a
    /// stream that stays silent for `IDLE_TIMEOUT`).
    pub(super) async fn next_chunk(
        &self,
        peer: &NodeId,
        f: &mut Framed,
    ) -> Result<Option<Vec<u8>>, NetError> {
        let next = f.next_body();
        tokio::pin!(next);
        loop {
            let before = self.frames_from(peer);
            match tokio::time::timeout(CHUNK_TIMEOUT, &mut next).await {
                Ok(r) => return r,
                Err(_) if self.frames_from(peer) - before >= ALIVE_FRAMES => {}
                Err(_) => return Err(NetError::Timeout),
            }
        }
    }

    fn frames_from(&self, peer: &NodeId) -> u64 {
        self.heard().get(peer).copied().unwrap_or(0)
    }
}

/// When the next background ping to a member is due: `LIVENESS_EVERY` after our last ping to
/// an online member (`started`, from any caller), or `PEER_PING_GRACE` more after its last
/// answered ping to us (`heard`), whichever is later, so two peers do not both ping each other; `LIVENESS_OFFLINE_EVERY`
/// after our last ping to a member not online. Never pinged: at once.
fn ping_due(
    now: tokio::time::Instant,
    online: bool,
    started: Option<tokio::time::Instant>,
    heard: Option<tokio::time::Instant>,
) -> tokio::time::Instant {
    let Some(started) = started else {
        return now;
    };
    if !online {
        return started + LIVENESS_OFFLINE_EVERY;
    }
    let mine = started + LIVENESS_EVERY;
    heard.map_or(mine, |h| mine.max(h + LIVENESS_EVERY + PEER_PING_GRACE))
}

/// Opens a mux stream on the session behind `link`.
pub(super) async fn open_stream(link: &Link) -> Result<Stream, NodeError> {
    let (tx, rx) = oneshot::channel();
    link.send(tx).await.map_err(|_| NodeError::Unreachable)?;
    match rx.await {
        Ok(Ok(s)) => Ok(s),
        _ => Err(NodeError::Unreachable),
    }
}

/// True when `peer` was not yet in the set (the caller now owns the slot).
fn claim(set: &Mutex<std::collections::HashSet<NodeId>>, peer: NodeId) -> bool {
    set.lock().unwrap_or_else(|e| e.into_inner()).insert(peer)
}

#[derive(Debug, PartialEq, Eq)]
enum Ping {
    Online,
    Offline,
    /// Missed once, still reported online: ping again to decide.
    Unsure,
}

/// One ping, `PING_TIMEOUT` at most once a session exists (opening the stream included, so
/// a session whose mux no longer moves counts as a miss instead of holding the ping).
async fn ping(sh: &Arc<Shared>, peer: NodeId) -> Ping {
    let Ok(link) = sh.ensure(peer).await else {
        sh.pings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(peer, (false, 0));
        return Ping::Offline;
    };
    let probe = async {
        let mut f = Framed::new(open_stream(&link).await.ok()?);
        f.send_head(&ReqHead {
            method: "PING".into(),
            uri: String::new(),
            headers: vec![],
        })
        .await
        .ok()?;
        f.finish().await.ok()?;
        let r: RespHead = f.read_head().await.ok()?;
        Some(r.status == 204)
    };
    let before = sh.frames_from(&peer);
    let ok = match tokio::time::timeout(PING_TIMEOUT, probe).await {
        Ok(answer) => answer == Some(true),
        // A slow link full of data: the answer waits its turn.
        Err(_) => sh.frames_from(&peer) - before >= ALIVE_FRAMES,
    };
    let (online, reset) = {
        let mut g = sh.pings.lock().unwrap_or_else(|e| e.into_inner());
        let (online, reset, next) = ping_verdict(g.get(&peer).copied(), ok);
        g.insert(peer, next);
        (online, reset)
    };
    if reset {
        let _ = sh.cmd.send(Cmd::Reset(peer, Some(link))).await;
    }
    match (ok, online) {
        (true, _) => Ping::Online,
        (false, true) => Ping::Unsure,
        (false, false) => Ping::Offline,
    }
}

/// One missed ping keeps the previous answer (a slow mobile link, a busy peer) and the
/// session; the second miss in a row reports offline and starts a fresh session.
/// Returns (online, reset the session, new state).
fn ping_verdict(prev: Option<(bool, u32)>, ok: bool) -> (bool, bool, (bool, u32)) {
    if ok {
        return (true, false, (true, 0));
    }
    let (was, misses) = prev.unwrap_or((false, 0));
    let misses = misses + 1;
    if misses >= 2 || !was {
        (false, true, (false, misses))
    } else {
        (true, false, (true, misses))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use octo_net::identity::NodeKey;

    fn id() -> NodeId {
        NodeKey::generate().node_id()
    }

    #[test]
    fn background_ping_is_deferred_while_the_peer_pings_us() {
        let t0 = tokio::time::Instant::now();
        let s = Duration::from_secs;
        println!("[Step 1/3] never pinged: due at once");
        assert_eq!(ping_due(t0, true, None, None), t0);
        println!("[Step 2/3] our last ping 3 s ago, the peer's ping 1 s ago: skipped");
        let h = t0 + s(2);
        let due = ping_due(t0 + s(3), true, Some(t0), Some(h));
        assert!(due > t0 + s(3), "skipped while the peer pinged us recently");
        // The peer pings every LIVENESS_EVERY: its next ping arrives before ours is due, so
        // only one of the two keeps pinging.
        assert!(ping_due(h + LIVENESS_EVERY, true, Some(t0), Some(h)) > h + LIVENESS_EVERY);
        // Peer silent since then: due a little over one interval after its last ping, which
        // keeps a stop under the R1 bound (this plus two ping timeouts < 15 s).
        let due = ping_due(t0 + s(5), true, Some(t0), Some(h));
        assert!(due - h + 2 * PING_TIMEOUT < s(15), "{:?}", due - h);
        println!("[Step 3/3] a member not online is not deferred by its pings");
        assert_eq!(ping_due(t0, false, Some(t0), Some(t0 + s(20))), t0 + s(30));
    }

    #[test]
    fn one_slow_ping_is_forgiven_two_are_not() {
        // A device that answered stays online through one miss; the session is kept.
        assert_eq!(
            ping_verdict(Some((true, 0)), false),
            (true, false, (true, 1))
        );
        // The second miss in a row: offline, fresh session.
        assert_eq!(
            ping_verdict(Some((true, 1)), false),
            (false, true, (false, 2))
        );
        // Never answered yet: a miss is offline right away.
        assert_eq!(ping_verdict(None, false), (false, true, (false, 1)));
        // An answer clears everything.
        assert_eq!(
            ping_verdict(Some((false, 5)), true),
            (true, false, (true, 0))
        );
    }

    #[test]
    fn a_peer_is_pinged_by_one_task_at_a_time() {
        let set = Mutex::new(std::collections::HashSet::new());
        let peer = id();
        assert!(claim(&set, peer));
        assert!(!claim(&set, peer), "second ping must not stack");
        assert!(claim(&set, id()), "another peer is independent");
        set.lock().unwrap().clear();
        assert!(claim(&set, peer));
    }
}
