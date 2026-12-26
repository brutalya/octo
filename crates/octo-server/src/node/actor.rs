//! The node actor: relay link, IK sessions, control messages and per-peer muxes.
use super::*;

// ---------------------------------------------------------------- actor

const CONNECT_RETRY: Duration = Duration::from_secs(3);
/// How often peers with waiting requests and no session are dialled again. The relay drops a
/// session frame for a peer that is not on it yet (`ERR_PEER_UNAVAILABLE`, which does not name
/// the peer), so a request waits for a re-dial; `maybe_connect` keeps it to one per `CONNECT_RETRY`.
const REDIAL_EVERY: Duration = Duration::from_secs(1);
const PLAIN_MUX: u8 = 0;
const PLAIN_CTL: u8 = 1;

struct PeerEntry {
    in_tx: mpsc::Sender<Vec<u8>>,
    link: Link,
    task: AbortHandle,
}

/// Control messages waiting for a session with an offline peer. A newer message replaces an
/// older one of the same kind (a stale `member_name` is worthless once a newer one exists), so
/// the queue stays small however long the peer is away.
#[derive(Default)]
struct CtlQueue {
    q: HashMap<NodeId, Vec<(String, Vec<u8>)>>,
}

impl CtlQueue {
    /// Messages of one kind supersede each other; announcements and member decisions are keyed
    /// by the member too.
    fn key(bytes: &[u8]) -> String {
        let v: serde_json::Value = serde_json::from_slice(bytes).unwrap_or_default();
        let t = v.get("t").and_then(|t| t.as_str()).unwrap_or("");
        let member = v
            .pointer("/member/node_id")
            .or_else(|| v.get("node_id"))
            .or_else(|| v.get("unit"))
            .and_then(|m| m.as_str());
        match member {
            Some(m) => format!("{t}:{m}"),
            None => t.to_string(),
        }
    }

    fn push(&mut self, peer: NodeId, bytes: Vec<u8>) {
        let key = Self::key(&bytes);
        let list = self.q.entry(peer).or_default();
        match list.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = bytes,
            None => list.push((key, bytes)),
        }
    }

    fn take(&mut self, peer: &NodeId) -> Vec<Vec<u8>> {
        self.q
            .remove(peer)
            .unwrap_or_default()
            .into_iter()
            .map(|(_, b)| b)
            .collect()
    }

    fn clear(&mut self, peer: &NodeId) {
        self.q.remove(peer);
    }

    /// Drops queued share messages for `peer` (it left Private: nothing about units may reach
    /// it any more, except the notices sent after this).
    fn clear_shares(&mut self, peer: &NodeId) {
        if let Some(list) = self.q.get_mut(peer) {
            list.retain(|(k, _)| !k.starts_with("share_"));
        }
    }

    fn peers(&self) -> impl Iterator<Item = &NodeId> {
        self.q.keys()
    }
}

struct Actor {
    sh: Arc<Shared>,
    sessions: Sessions,
    relay: Option<RelayHandle>,
    current: Option<(String, [u8; 32])>,
    peers: HashMap<NodeId, PeerEntry>,
    waiters: HashMap<NodeId, Vec<oneshot::Sender<Result<Link, NetError>>>>,
    ctl: CtlQueue,
    connecting: HashMap<NodeId, Instant>,
    out_tx: mpsc::Sender<(NodeId, Vec<u8>)>,
    /// One for all peers: they share the relay's queue for this device.
    windows: Budget,
}

async fn next_event(r: &mut Option<RelayHandle>) -> Option<Event> {
    match r {
        Some(h) => h.recv().await,
        None => std::future::pending().await,
    }
}

pub(super) async fn run(sh: Arc<Shared>, sessions: Sessions, mut cmd_rx: mpsc::Receiver<Cmd>) {
    let (out_tx, mut out_rx) = mpsc::channel::<(NodeId, Vec<u8>)>(256);
    let mut net_rx = sh.hub.watch_net();
    let mut a = Actor {
        sh,
        sessions,
        relay: None,
        current: None,
        peers: HashMap::new(),
        waiters: HashMap::new(),
        ctl: CtlQueue::default(),
        connecting: HashMap::new(),
        out_tx,
        windows: Budget::default(),
    };
    a.reconfigure();
    a.check_own_name().await;
    let mut net_open = true;
    let mut periodic = tokio::time::interval(SYNC_EVERY);
    periodic.tick().await;
    let mut redial = tokio::time::interval(REDIAL_EVERY);
    redial.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            ev = next_event(&mut a.relay) => match ev {
                Some(Event::Frame { from, payload }) => a.on_frame(from, payload).await,
                Some(Event::Connected) => a.on_connected().await,
                Some(_) => {}
                None => a.relay = None,
            },
            cmd = cmd_rx.recv() => match cmd {
                Some(c) => a.on_cmd(c).await,
                None => return,
            },
            Some((peer, plain)) = out_rx.recv() => a.send_plain(peer, &plain).await,
            _ = redial.tick() => a.redial().await,
            _ = periodic.tick() => {
                let online: Vec<NodeId> = a.peers.keys().copied().collect();
                for p in online {
                    trigger_sync(&a.sh, p);
                    files::trigger(&a.sh, p);
                }
                a.remind_guests().await;
            }
            r = net_rx.changed(), if net_open => {
                if r.is_err() {
                    net_open = false
                } else {
                    a.reconfigure();
                    a.check_own_name().await;
                    // Auto-sync may have just been turned on: pull from who is online now.
                    for p in a.peers.keys().copied() {
                        files::trigger(&a.sh, p);
                    }
                }
            }
        }
    }
}

impl Actor {
    fn reconfigure(&mut self) {
        let net = self.sh.net();
        let m = self.sh.membership();
        // Removed members keep the link up too: they are told when they connect.
        let want = net
            .relay_url
            .filter(|_| !m.members().is_empty() || !m.removed().is_empty())
            .map(|u| (u, m.network_id()));
        if want == self.current {
            return;
        }
        for (_, p) in self.peers.drain() {
            p.task.abort();
        }
        self.waiters.clear();
        self.connecting.clear();
        self.relay = None;
        self.current = want.clone();
        if let Ok(s) = Sessions::with_store(self.sh.key.clone(), &self.sh.ts_path) {
            self.sessions = s;
        }
        if let Some((url, network_id)) = want {
            self.relay = Some(RelayHandle::connect(RelayClientConfig {
                url,
                key: self.sh.key.clone(),
                network_id,
                backoff_base: Duration::from_millis(250),
                backoff_max: Duration::from_secs(10),
                listen: false,
            }));
        }
        *self.sh.link.lock().unwrap_or_else(|e| e.into_inner()) =
            self.relay.as_ref().map(RelayHandle::status);
    }

    async fn send(&self, to: NodeId, frame: Vec<u8>) {
        if let Some(r) = &self.relay {
            let _ = r.send(to, frame).await;
        }
    }

    async fn send_plain(&mut self, peer: NodeId, plain: &[u8]) {
        if let Ok(f) = self.sessions.encrypt(peer, plain) {
            self.send(peer, f).await;
        }
    }

    /// Dials `peer`: a handshake still pending is resent as is (its answer may only be slow),
    /// otherwise a fresh one starts.
    async fn start_connect(&mut self, peer: NodeId) {
        let connect = {
            let m = self.sh.members.read().unwrap_or_else(|e| e.into_inner());
            self.sessions.dial(&m, peer)
        };
        if let Ok(f) = connect {
            self.connecting.insert(peer, Instant::now());
            self.send(peer, f).await;
        }
    }

    async fn on_connected(&mut self) {
        for p in full_members(&self.sh.membership()) {
            trigger_sync(&self.sh, p);
        }
        let want: Vec<NodeId> = self
            .waiters
            .keys()
            .chain(self.ctl.peers())
            .filter(|p| !self.sessions.is_established(p))
            .copied()
            .collect();
        for p in want {
            self.start_connect(p).await;
        }
    }

    async fn on_cmd(&mut self, c: Cmd) {
        match c {
            Cmd::Reconfigure => self.reconfigure(),
            Cmd::Wake => {
                if let Some(r) = &self.relay {
                    r.wake();
                }
            }
            Cmd::Reset(peer, link) => {
                if let (Some(l), Some(p)) = (&link, self.peers.get(&peer))
                    && !p.link.same_channel(l)
                {
                    return;
                }
                if link.is_none() {
                    // Removed member: nothing queued for it, no session or replay state kept.
                    self.ctl.clear(&peer);
                    if let Err(e) = self.sessions.forget(&peer) {
                        eprintln!("octo: forgetting session state failed: {e}");
                    }
                }
                self.drop_peer(&peer);
            }
            Cmd::Ensure(peer, reply) => {
                if let (Some(p), true) =
                    (self.peers.get(&peer), self.sessions.is_established(&peer))
                {
                    let _ = reply.send(Ok(p.link.clone()));
                    return;
                }
                if self.relay.is_none() || !self.sh.is_member(&peer) {
                    let _ = reply.send(Err(NetError::Offline));
                    return;
                }
                let w = self.waiters.entry(peer).or_default();
                w.retain(|s| !s.is_closed());
                w.push(reply);
                self.maybe_connect(peer).await;
            }
            Cmd::Hint => {
                let units: Vec<String> = self
                    .sh
                    .hint_units
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .drain()
                    .collect();
                // Members offline now pull when their session opens.
                for (p, msg) in shares::hint_targets(&self.sh, &units) {
                    if self.sessions.is_established(&p) {
                        self.send_ctl(p, &msg).await;
                    }
                }
            }
            Cmd::FilesHint => {
                // Members offline now ask when their session opens.
                let all = self.sh.membership();
                for m in all.members() {
                    if self.sessions.is_established(&m.node_id) {
                        self.send_ctl(m.node_id, files::hint()).await;
                    }
                }
            }
            Cmd::Downgraded(peer) => self.ctl.clear_shares(&peer),
            Cmd::Removed(peer) => {
                self.ctl.clear(&peer);
                if self.sessions.is_established(&peer) {
                    self.tell_removed(peer).await;
                } else {
                    // Told once the session is up (`open_peer`), now or when it connects.
                    self.drop_peer(&peer);
                    self.maybe_connect(peer).await;
                }
            }
            Cmd::Control(peer, bytes) => {
                if self.relay.is_none() || !self.sh.is_member(&peer) {
                    return;
                }
                if self.sessions.is_established(&peer) {
                    self.send_ctl(peer, &bytes).await;
                } else {
                    self.ctl.push(peer, bytes);
                    self.maybe_connect(peer).await;
                }
            }
            Cmd::Master(peer) => {
                if self.relay.is_none() || !self.sh.is_member(&peer) {
                    return;
                }
                if !self.sessions.is_established(&peer) {
                    return self.maybe_connect(peer).await;
                }
                if let Some(m) = self.sh.master_message(&peer) {
                    self.send_ctl(peer, &m).await;
                }
                if let Some(m) = self.sh.cert_message(&peer) {
                    self.send_ctl(peer, &m).await;
                }
            }
            Cmd::Recovery(peer) => {
                if self.relay.is_none() || !self.sh.is_member(&peer) {
                    return;
                }
                if !self.sessions.is_established(&peer) {
                    return self.maybe_connect(peer).await;
                }
                if let Some(m) = self.sh.recovery_message() {
                    self.send_ctl(peer, &m).await;
                }
            }
        }
    }

    /// Ends the session and the mux of `peer`.
    fn drop_peer(&mut self, peer: &NodeId) {
        self.sessions.reset(peer);
        if let Some(p) = self.peers.remove(peer) {
            p.task.abort();
        }
        self.connecting.remove(peer);
    }

    async fn maybe_connect(&mut self, peer: NodeId) {
        let stale = self
            .connecting
            .get(&peer)
            .is_none_or(|t| t.elapsed() > CONNECT_RETRY);
        if stale && self.relay.as_ref().is_some_and(|r| r.is_online()) {
            self.start_connect(peer).await;
        }
    }

    /// Dials again every peer a request is still waiting for (waiters that gave up are
    /// dropped), so a peer that joins the relay later is reached well before `connect_timeout`.
    async fn redial(&mut self) {
        self.waiters.retain(|_, w| {
            w.retain(|s| !s.is_closed());
            !w.is_empty()
        });
        let want: Vec<NodeId> = self
            .waiters
            .keys()
            .filter(|p| !self.sessions.is_established(p))
            .copied()
            .collect();
        for p in want {
            self.maybe_connect(p).await;
        }
    }

    async fn send_ctl(&mut self, peer: NodeId, bytes: &[u8]) {
        let plain = [&[PLAIN_CTL][..], bytes].concat();
        self.send_plain(peer, &plain).await;
    }

    async fn on_frame(&mut self, from: NodeId, payload: Vec<u8>) {
        // Under the read lock only for the (synchronous) handling, never across an await.
        let handled = {
            let m = self.sh.members.read().unwrap_or_else(|e| e.into_inner());
            self.sessions.handle(&m, from, &payload)
        };
        match handled {
            Ok(Handled::Reply(f)) => {
                self.send(from, f).await;
                self.open_peer(from).await;
            }
            Ok(Handled::Established) => self.open_peer(from).await,
            // Frames lost on the way (a relay that refused one as busy) leave holes in the
            // streams: their data would arrive cut or they would wait forever. Start over, so
            // requests fail cleanly and are sent again on a fresh session.
            Ok(Handled::Data(_)) if self.sessions.take_gap(&from) => {
                eprintln!("octo: frames from a peer were lost on the way, resetting its session");
                self.drop_peer(&from);
            }
            Ok(Handled::Data(d)) => match d.split_first() {
                Some((&PLAIN_MUX, rest)) => {
                    // Waits for room (the mux reader never blocks): a frame is never dropped.
                    let in_tx = self.peers.get(&from).map(|p| p.in_tx.clone());
                    *self.sh.heard().entry(from).or_default() += 1;
                    if let Some(in_tx) = in_tx
                        && in_tx.send(rest.to_vec()).await.is_err()
                    {
                        self.drop_peer(&from); // its mux is gone
                    }
                }
                Some((&PLAIN_CTL, rest)) => self.on_ctl(from, rest).await,
                _ => {}
            },
            // The peer is there now. If it did not know this device when our msg1 came, it
            // dropped it: the next redial sends it again instead of waiting for the retry.
            Ok(Handled::Ignored) => {
                self.connecting.remove(&from);
            }
            // Our msg1 may have been lost; the peer is reachable now, so send it again.
            Ok(Handled::Redial(f)) => {
                self.connecting.insert(from, Instant::now());
                self.send(from, f).await;
            }
            Ok(Handled::Rehandshake(f)) => {
                if let Some(p) = self.peers.remove(&from) {
                    p.task.abort();
                }
                self.send(from, f).await;
            }
            Err(_) => {}
        }
    }

    async fn on_ctl(&mut self, from: NodeId, bytes: &[u8]) {
        let Ok(msg) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            return; // not a control message
        };
        match msg.get("t").and_then(|t| t.as_str()) {
            Some("share_hint") => {
                if self.sh.may(&from, Action::ChangePrivate) {
                    trigger_sync(&self.sh, from);
                }
            }
            Some("files_hint") => {
                if self.sh.may(&from, Action::ChangePublic) {
                    files::trigger(&self.sh, from);
                }
            }
            Some("share_log" | "share_key") => {
                let _ = self.sh.share_tx.send(ShareMsg::Ctl(from, bytes.to_vec()));
            }
            Some("master_key") => self.sh.on_master_message(&from, bytes),
            Some("recovery_key") => self.sh.on_recovery_message(&from, bytes),
            Some("member_cert") => self.sh.on_cert_message(&from, bytes),
            Some("admission") => self.sh.on_admission_message(&from, bytes),
            _ => {
                let applied = {
                    let mut g = self.sh.members.write().unwrap_or_else(|e| e.into_inner());
                    pairing::handle_control(&mut g, &from, bytes)
                };
                let Ok(applied) = applied else {
                    return; // not for us (unknown kind, or a sender that is not a member)
                };
                if let Some(by) = applied.removed_by {
                    return self.on_removed(from, by);
                }
                if applied.own_changed {
                    // Taken out of Private: the master key goes now (`master` forgets it).
                    let _ = self.sh.master();
                    self.sh.vault_wake.notify_one();
                }
                self.on_changes(&applied.changed);
            }
        }
    }

    /// Each online guest hears the decision about itself again (it got it when the decision
    /// was made, `set_trust`; this catches up one that missed it, e.g. across a restart of the
    /// device that made it). Full members get it in the log on session open.
    async fn remind_guests(&mut self) {
        let m = self.sh.membership();
        let msgs: Vec<(NodeId, Vec<u8>)> = self
            .peers
            .keys()
            .filter(|p| m.get(p).is_some() && !m.may(p, Action::Manage))
            .filter_map(|p| Some((*p, pairing::state_message(m.change_of(p)?).ok()?)))
            .collect();
        for (p, msg) in msgs {
            if self.sessions.is_established(&p) {
                self.send_ctl(p, &msg).await;
            }
        }
    }

    /// This device's name changed (settings): every member is told, now or when its session
    /// opens (`open_peer` sends it again, so members offline now catch up).
    async fn check_own_name(&mut self) {
        let name = self.sh.name();
        if !octo_net::membership::valid_display_name(&name) {
            return;
        }
        let changed = {
            let mut g = self.sh.members.write().unwrap_or_else(|e| e.into_inner());
            g.set_own_name(&name, now_ms())
        };
        let ts = match changed {
            Ok(Some(ts)) => ts,
            Ok(None) => return,
            Err(e) => return eprintln!("octo: saving the device name failed: {e}"),
        };
        let Ok(msg) = pairing::name_message(&name, ts) else {
            return;
        };
        let to: Vec<NodeId> = self
            .sh
            .membership()
            .members()
            .iter()
            .map(|m| m.node_id)
            .collect();
        for p in to {
            if self.sessions.is_established(&p) {
                self.send_ctl(p, &msg).await;
            } else if self.relay.is_some() {
                self.ctl.push(p, msg.clone());
                self.maybe_connect(p).await;
            }
        }
    }

    /// Member decisions received from another device take effect here. Every request checks
    /// trust when it arrives and open responses stop once the caller is no longer full
    /// (`serve_stream`); a device out of Private is also taken out of the share units.
    fn on_changes(&mut self, changed: &[(NodeId, MemberState)]) {
        let mut removed = false;
        for (id, state) in changed {
            match state {
                MemberState::Public => {
                    self.ctl.clear_shares(id);
                    let _ = self.sh.share_tx.send(ShareMsg::TrustLost(*id));
                    // The certificate of a storage device.
                    let _ = self.sh.cmd.try_send(Cmd::Master(*id));
                }
                MemberState::Removed => {
                    self.ctl.clear(id);
                    self.drop_peer(id);
                    removed = true;
                    let _ = self.sh.share_tx.send(ShareMsg::TrustLost(*id));
                }
                MemberState::Full => {
                    trigger_sync(&self.sh, *id);
                    // Whoever decided may not hold the key; every holder hands it over.
                    let _ = self.sh.cmd.try_send(Cmd::Master(*id));
                }
            }
        }
        if !changed.is_empty() {
            self.sh.vault_wake.notify_one();
        }
        if removed {
            self.reconfigure();
        }
    }

    /// A full member told this device that `by` removed it: leave the network and keep the
    /// remover's name for Settings.
    fn on_removed(&mut self, from: NodeId, by: NodeId) {
        let name = {
            let g = self.sh.members.read().unwrap_or_else(|e| e.into_inner());
            g.get(&by).or_else(|| g.get(&from)).map(|m| m.name.clone())
        };
        let name = name.unwrap_or_else(|| "another device".into());
        eprintln!("octo: removed from the network by {name}");
        match self.sh.leave_network(Some(name)) {
            Ok(peers) => {
                for p in peers {
                    self.ctl.clear(&p);
                    if let Err(e) = self.sessions.forget(&p) {
                        eprintln!("octo: forgetting session state failed: {e}");
                    }
                    self.drop_peer(&p);
                }
            }
            Err(e) => eprintln!("octo: leaving the network failed: {e}"),
        }
        self.reconfigure();
    }

    /// `peer` was removed: send it the `removed` notice over the session that is up, then end
    /// the session. Nothing else is ever sent to it.
    async fn tell_removed(&mut self, peer: NodeId) {
        let by = {
            let g = self.sh.members.read().unwrap_or_else(|e| e.into_inner());
            g.change_of(&peer)
                .filter(|c| c.state == MemberState::Removed)
                .map(|c| c.by)
        };
        if let Some(by) = by
            && let Ok(msg) = pairing::removed_message(&by)
        {
            self.send_ctl(peer, &msg).await;
        }
        self.drop_peer(&peer);
    }

    /// A fresh session replaces the mux (and with it every stream) of the peer.
    async fn open_peer(&mut self, peer: NodeId) {
        self.connecting.remove(&peer);
        if let Some(old) = self.peers.remove(&peer) {
            old.task.abort();
        }
        if !self.sh.is_member(&peer) {
            // A removed member: the session exists only to tell it so.
            return self.tell_removed(peer).await;
        }
        let (mux_out_tx, mux_out_rx) = mpsc::channel(64);
        let (in_tx, in_rx) = mpsc::channel(4096);
        let (open_tx, open_rx) = mpsc::channel(16);
        let initiator = self.sh.key.node_id() < peer;
        let mux = Mux::with_budget(mux_out_tx, in_rx, initiator, self.windows.clone());
        let task = self.sh.spawn(peer_task(
            self.sh.clone(),
            peer,
            mux,
            mux_out_rx,
            open_rx,
            self.out_tx.clone(),
        ));
        for w in self.waiters.remove(&peer).unwrap_or_default() {
            let _ = w.send(Ok(open_tx.clone()));
        }
        self.peers.insert(
            peer,
            PeerEntry {
                in_tx,
                link: open_tx,
                task,
            },
        );
        // Every member hears this device's current name when a session opens (catch-up).
        let own = self
            .sh
            .membership()
            .own_name()
            .and_then(|(n, ts)| pairing::name_message(n, ts).ok());
        if let Some(msg) = own {
            self.send_ctl(peer, &msg).await;
        }
        // Every member this device knows, so a peer that missed an announcement (offline, or
        // queued here and lost on a restart) catches up. Known members change nothing there.
        for m in member_catch_up(&self.sh.membership(), &peer) {
            self.send_ctl(peer, &m).await;
        }
        if self.sh.membership().get(&peer).is_some_and(|m| m.manages) {
            // Catch-up first: the decision log goes out before any queued key, so a member
            // never holds a key without the downgrades and removals that led to it. Every
            // managing member gets it, guests too, so they know who manages (#162).
            let log = pairing::log_messages(self.sh.membership().changes()).unwrap_or_default();
            for m in log {
                self.send_ctl(peer, &m).await;
            }
        }
        for c in self.ctl.take(&peer) {
            self.send_ctl(peer, &c).await;
        }
        if self.sh.membership().get(&peer).is_some_and(|m| m.stores) {
            self.sh.vault_wake.notify_one();
        }
        // After the decision log, so the peer knows it is in Private when the key comes.
        // Devices let in with the phrase here, for a peer that has not heard of them.
        for m in self.sh.admission_messages() {
            self.send_ctl(peer, &m).await;
        }
        if let Some(m) = self.sh.master_message(&peer) {
            self.send_ctl(peer, &m).await;
        }
        if let Some(m) = self.sh.cert_message(&peer) {
            self.send_ctl(peer, &m).await;
        }
        if let Some(m) = self.sh.recovery_message() {
            self.send_ctl(peer, &m).await;
        }
        // Share units: logs the peer has a record in, then the keys it should hold.
        for m in shares::catch_up(&self.sh, &peer) {
            self.send_ctl(peer, &m).await;
        }
        files::trigger(&self.sh, peer);
        if self.sh.in_private(&peer) {
            trigger_sync(&self.sh, peer);
        }
    }
}

async fn peer_task(
    sh: Arc<Shared>,
    peer: NodeId,
    mut mux: Mux,
    mut mux_out: mpsc::Receiver<Vec<u8>>,
    mut open_rx: mpsc::Receiver<OpenReq>,
    out: mpsc::Sender<(NodeId, Vec<u8>)>,
) {
    loop {
        tokio::select! {
            Some(f) = mux_out.recv() => {
                let plain = [&[PLAIN_MUX][..], &f].concat();
                if out.send((peer, plain)).await.is_err() {
                    return;
                }
            }
            s = mux.accept() => match s {
                Some(s) => {
                    sh.spawn(serve_stream(sh.clone(), peer, s));
                }
                None => return,
            },
            Some(req) = open_rx.recv() => {
                let _ = req.send(mux.open().await);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use octo_net::identity::NodeKey;

    fn id() -> NodeId {
        NodeKey::generate().node_id()
    }

    fn msg(t: &str, extra: &str) -> Vec<u8> {
        format!(r#"{{"t":"{t}"{extra}}}"#).into_bytes()
    }

    #[test]
    fn ctl_queue_keeps_only_the_latest_per_type() {
        let (a, b) = (id(), id());
        let mut q = CtlQueue::default();
        q.push(a, msg("member_name", r#","ts":1"#));
        q.push(a, msg("member_name", r#","ts":2"#));
        q.push(a, msg("member_name", r#","ts":3"#));
        q.push(b, msg("member_name", r#","ts":9"#));
        let got = q.take(&a);
        assert_eq!(got, vec![msg("member_name", r#","ts":3"#)]);
        assert!(q.take(&a).is_empty());
        // Announcements about different members are different messages.
        q.push(a, msg("member_added", r#","member":{"node_id":"x"}"#));
        q.push(a, msg("member_added", r#","member":{"node_id":"y"}"#));
        q.push(a, msg("member_added", r#","member":{"node_id":"x","n":2}"#));
        assert_eq!(q.take(&a).len(), 2);
        // Removal clears the peer's queue.
        q.clear(&b);
        assert!(q.take(&b).is_empty());
    }

    #[test]
    fn a_downgrade_drops_only_the_queued_share_messages() {
        let a = id();
        let mut q = CtlQueue::default();
        q.push(a, msg("share_log", r#","unit":"u1""#));
        q.push(a, msg("share_key", r#","unit":"u1""#));
        q.push(a, msg("share_log", r#","unit":"u2""#));
        q.push(a, msg("member_name", r#","name":"x""#));
        q.clear_shares(&a);
        assert_eq!(q.take(&a), vec![msg("member_name", r#","name":"x""#)]);
        // queued per unit: two units are two messages
        q.push(a, msg("share_log", r#","unit":"u1""#));
        q.push(a, msg("share_log", r#","unit":"u2""#));
        assert_eq!(q.take(&a).len(), 2);
    }
}
