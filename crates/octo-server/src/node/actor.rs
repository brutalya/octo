//! The node actor: relay link, IK sessions, control messages and per-peer muxes.
use super::lan::{Dialled, Nets};
use super::*;
use octo_core::storage::Space;
use octo_net::direct::{DirectEvent, DirectLink};
use std::collections::{BTreeMap, HashSet};

// ---------------------------------------------------------------- actor

const CONNECT_RETRY: Duration = Duration::from_secs(3);
/// How often peers with waiting requests and no session are dialled again. The relay drops a
/// session frame for a peer that is not on it yet (`ERR_PEER_UNAVAILABLE`, which does not name
/// the peer), so a request waits for a re-dial; `maybe_connect` keeps it to one per `CONNECT_RETRY`.
const REDIAL_EVERY: Duration = Duration::from_secs(1);
/// How often the addresses of this device are looked at.
const NETS_EVERY: Duration = Duration::from_secs(5);
/// First and longest wait between two tries to connect directly.
const DIRECT_RETRY: Duration = Duration::from_secs(2);
const DIRECT_RETRY_MAX: Duration = Duration::from_secs(60);
/// A peer that dials through the relay although a direct link is up lost its end of it, unless
/// the link is this young (the dial was on its way before).
const DIRECT_YOUNG: Duration = Duration::from_secs(5);
/// How long frames that overtook others on a faster way wait for those, and how many.
const HOLD: Duration = Duration::from_secs(3);
const MAX_HELD: usize = 4096;
const MAX_HELD_BYTES: usize = 32 << 20;
const PLAIN_MUX: u8 = 0;
const PLAIN_CTL: u8 = 1;

struct PeerEntry {
    in_tx: mpsc::Sender<Vec<u8>>,
    link: Link,
    task: AbortHandle,
}

/// The way a frame came.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Via {
    Relay,
    Direct(u64),
}

/// The direct link frames to a peer go over.
struct Direct {
    link: DirectLink,
    id: u64,
    /// Made by this device (else by the peer).
    ours: bool,
    since: Instant,
}

/// Frames of a session that came before earlier ones: after a change of the way, those sent
/// last over the old one may still be under way.
struct Held {
    frames: BTreeMap<u64, (Via, Vec<u8>)>,
    bytes: usize,
    since: Instant,
}

/// When to try the next direct connection to a peer.
struct Retry {
    at: Instant,
    wait: Duration,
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
    direct: HashMap<NodeId, Direct>,
    next_link: u64,
    direct_tx: mpsc::Sender<DirectEvent>,
    dialled_tx: mpsc::Sender<Dialled>,
    dialling: HashSet<NodeId>,
    retry: HashMap<NodeId, Retry>,
    listener: Option<AbortHandle>,
    nets: Nets,
    nets_at: Instant,
    /// The way the last frame of the session came.
    last_via: HashMap<NodeId, Via>,
    /// Set while this device is told over the relay where to connect, though the user just chose
    /// Wi-Fi only for it.
    last_word: Option<NodeId>,
    /// Peers whose direct link failed while sending: connected again within a second.
    lost: Vec<NodeId>,
    held: HashMap<NodeId, Held>,
}

impl Drop for Actor {
    fn drop(&mut self) {
        if let Some(l) = &self.listener {
            l.abort();
        }
    }
}

async fn next_event(r: &mut Option<RelayHandle>) -> Option<Event> {
    match r {
        Some(h) => h.recv().await,
        None => std::future::pending().await,
    }
}

pub(super) async fn run(sh: Arc<Shared>, sessions: Sessions, mut cmd_rx: mpsc::Receiver<Cmd>) {
    let (out_tx, mut out_rx) = mpsc::channel::<(NodeId, Vec<u8>)>(256);
    let (direct_tx, mut direct_rx) = mpsc::channel(1024);
    let (dialled_tx, mut dialled_rx) = mpsc::channel(64);
    let mut net_rx = sh.hub.watch_net();
    let nets = Nets::now(&sh.lan);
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
        direct: HashMap::new(),
        next_link: 0,
        direct_tx,
        dialled_tx,
        dialling: HashSet::new(),
        retry: HashMap::new(),
        listener: None,
        nets,
        nets_at: Instant::now(),
        last_via: HashMap::new(),
        last_word: None,
        lost: Vec::new(),
        held: HashMap::new(),
    };
    a.reconfigure();
    a.check_own_name().await;
    let mut lan_on = a.sh.lan_on();
    let mut net_open = true;
    let mut periodic = tokio::time::interval(SYNC_EVERY);
    periodic.tick().await;
    let mut redial = tokio::time::interval(REDIAL_EVERY);
    redial.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            ev = next_event(&mut a.relay) => match ev {
                Some(Event::Frame { from, payload }) => {
                    a.on_frame(Via::Relay, from, payload).await
                }
                Some(Event::Connected) => a.on_connected().await,
                Some(_) => {}
                None => a.relay = None,
            },
            cmd = cmd_rx.recv() => match cmd {
                Some(c) => a.on_cmd(c).await,
                None => return,
            },
            Some(ev) = direct_rx.recv() => a.on_direct(ev).await,
            Some(d) = dialled_rx.recv() => a.on_dialled(d).await,
            Some((peer, plain)) = out_rx.recv() => a.send_plain(peer, &plain).await,
            _ = redial.tick() => {
                a.redial().await;
                a.tend_direct().await;
            }
            _ = periodic.tick() => {
                let online: Vec<NodeId> = a.peers.keys().copied().collect();
                for p in online {
                    a.ask_files(p);
                }
                a.remind_guests().await;
            }
            r = net_rx.changed(), if net_open => {
                if r.is_err() {
                    net_open = false
                } else {
                    a.reconfigure();
                    a.check_own_name().await;
                    if std::mem::replace(&mut lan_on, a.sh.lan_on()) != a.sh.lan_on() {
                        a.retry.clear();
                        a.tell_lan_all().await;
                        a.tend_direct().await;
                    }
                    // Auto-sync may have just been turned on: pull from who is online now.
                    for p in a.peers.keys().copied() {
                        a.ask_files(p);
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
        self.listen(m.members().is_empty() && m.removed().is_empty());
        if want == self.current {
            return;
        }
        for (_, p) in self.peers.drain() {
            p.task.abort();
        }
        self.waiters.clear();
        self.connecting.clear();
        for (p, _) in self.direct.drain() {
            self.sh.lan.set_up(p, false);
        }
        self.retry.clear();
        self.held.clear();
        self.last_via.clear();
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

    /// Sends over the direct link when there is one, else through the relay unless the user
    /// chose Wi-Fi only.
    async fn send(&mut self, to: NodeId, frame: Vec<u8>) {
        if let Some(d) = self.direct.get(&to) {
            // Never waits: one device with bad Wi-Fi must not hold up the others.
            if d.link.try_send(frame).is_err() {
                self.lose_direct(&to);
                self.lost.push(to);
            }
            return;
        }
        if self.sh.lan.over(&to) == ConnectOver::Wifi && self.last_word != Some(to) {
            return;
        }
        if let Some(r) = &self.relay {
            let _ = r.send(to, frame).await;
        }
    }

    /// Whether frames to `peer` have a way at all.
    fn has_way(&self, peer: &NodeId) -> bool {
        self.direct.contains_key(peer)
            || (self.relay.is_some() && self.sh.lan.over(peer) != ConnectOver::Wifi)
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
        files::ask_private(&self.sh);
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
                // Back in front, maybe in another network: look and try at once.
                self.retry.clear();
                self.look_at_nets().await;
                self.tend_direct().await;
            }
            // Saved here: a frame encrypted before and dropped after would be a lost one.
            Cmd::ConnectOver(peer, over, done) => {
                let saved = self.sh.lan.set_over(peer, over);
                let ok = saved.is_ok();
                let _ = done.send(saved);
                if ok {
                    self.on_connect_over(peer).await;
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
                if !self.has_way(&peer) || !self.sh.is_member(&peer) {
                    let _ = reply.send(Err(NetError::Offline));
                    return;
                }
                let w = self.waiters.entry(peer).or_default();
                w.retain(|s| !s.is_closed());
                w.push(reply);
                self.maybe_connect(peer).await;
            }
            Cmd::FilesHint(space) => {
                // Members offline now ask when their session opens.
                let all = self.sh.membership();
                for m in all.members() {
                    let tell = self.sh.exchanges(space, &m.node_id);
                    if tell && self.sessions.is_established(&m.node_id) {
                        self.send_ctl(m.node_id, files::hint(space)).await;
                    }
                }
            }
            Cmd::StoreHint => {
                let all = self.sh.membership();
                for m in all.members().iter().filter(|m| m.in_private()) {
                    if self.sessions.is_established(&m.node_id) {
                        self.send_ctl(m.node_id, storage::hint()).await;
                    }
                }
            }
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
                if !self.has_way(&peer) || !self.sh.is_member(&peer) {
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
                if !self.has_way(&peer) || !self.sh.is_member(&peer) {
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
                if !self.has_way(&peer) || !self.sh.is_member(&peer) {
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
        self.held.remove(peer);
        self.last_via.remove(peer);
    }

    async fn maybe_connect(&mut self, peer: NodeId) {
        let stale = self
            .connecting
            .get(&peer)
            .is_none_or(|t| t.elapsed() > CONNECT_RETRY);
        let relay = self.relay.as_ref().is_some_and(|r| r.is_online())
            && self.sh.lan.over(&peer) != ConnectOver::Wifi;
        if stale && (relay || self.direct.contains_key(&peer)) {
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

    async fn on_frame(&mut self, via: Via, from: NodeId, payload: Vec<u8>) {
        if via == Via::Relay && self.sh.lan.over(&from) == ConnectOver::Wifi {
            return; // the user chose not to use the relay for this device
        }
        let Some(payload) = self.hold(via, from, payload) else {
            return;
        };
        let before = self.sessions.expects(&from);
        self.take_frame(via, from, payload).await;
        // What is waited for still comes in: a slow relay takes its time.
        if let Some(h) = self.held.get_mut(&from)
            && self.sessions.expects(&from) != before
        {
            h.since = Instant::now();
        }
        while let Some((via, payload)) = self.next_held(&from) {
            self.take_frame(via, from, payload).await;
        }
    }

    /// Keeps a frame that came before earlier ones over another way; gives back any other.
    fn hold(&mut self, via: Via, from: NodeId, payload: Vec<u8>) -> Option<Vec<u8>> {
        let Some(n) = Sessions::number(&payload) else {
            return Some(payload);
        };
        let early = match self.sessions.expects(&from) {
            Some(next) => {
                let moved = self.last_via.get(&from).is_some_and(|l| *l != via);
                n > next && (moved || self.held.contains_key(&from))
            }
            // The answer that opens the session is still on the slower way.
            None => via != Via::Relay && self.sessions.is_dialing(&from),
        };
        if !early {
            return Some(payload);
        }
        // The number is readable for everybody on the way: a forged frame is not kept. During
        // a handshake there is no key yet, but only the peer itself can send over a direct link.
        if self.sessions.is_established(&from) && !self.sessions.authentic(&from, &payload) {
            return None;
        }
        let h = self.held.entry(from).or_insert_with(|| Held {
            frames: BTreeMap::new(),
            bytes: 0,
            since: Instant::now(),
        });
        h.bytes += payload.len();
        h.frames.insert(n, (via, payload));
        if h.frames.len() > MAX_HELD || h.bytes > MAX_HELD_BYTES {
            eprintln!("octo: too many frames of a peer are out of order, resetting its session");
            self.drop_peer(&from);
        }
        None
    }

    /// The next frame held back whose turn it is now.
    fn next_held(&mut self, from: &NodeId) -> Option<(Via, Vec<u8>)> {
        let next = self.sessions.expects(from)?;
        let h = self.held.get_mut(from)?;
        let first = h.frames.first_entry()?;
        if *first.key() > next {
            return None;
        }
        let frame = first.remove();
        h.bytes = h.bytes.saturating_sub(frame.1.len());
        if h.frames.is_empty() {
            self.held.remove(from);
        } else {
            h.since = Instant::now();
        }
        Some(frame)
    }

    /// Frames that waited long enough: what is missing was lost, which the session finds out.
    async fn release_held(&mut self) {
        let due: Vec<NodeId> = self
            .held
            .iter()
            .filter(|(_, h)| h.since.elapsed() > HOLD)
            .map(|(p, _)| *p)
            .collect();
        for p in due {
            for (_, (via, payload)) in self.held.remove(&p).map(|h| h.frames).unwrap_or_default() {
                self.take_frame(via, p, payload).await;
            }
        }
    }

    async fn on_direct(&mut self, ev: DirectEvent) {
        match ev {
            DirectEvent::Frame {
                from,
                link,
                payload,
            } => {
                // Also from a link that was replaced: what it still brings was sent before.
                if self.sh.may_dial(&from) && self.sh.lan.over(&from) != ConnectOver::Relay {
                    self.on_frame(Via::Direct(link), from, payload).await;
                }
            }
            DirectEvent::Down { from, link } => {
                if self.direct.get(&from).is_some_and(|d| d.id == link) {
                    self.lose_direct(&from);
                    self.reconnect(from).await;
                }
            }
        }
    }

    async fn on_dialled(&mut self, d: Dialled) {
        let (conn, ours) = match d {
            Dialled::Failed(peer) => {
                self.dialling.remove(&peer);
                if !self.direct.contains_key(&peer) {
                    self.sh.lan.problem(peer, WifiProblem::NoAnswer);
                }
                return;
            }
            Dialled::Up(c, ours) => (c, ours),
        };
        let peer = conn.peer();
        if ours {
            self.dialling.remove(&peer);
        }
        let may = self.sh.lan_on() && self.sh.lan.over(&peer) != ConnectOver::Relay;
        if !may || !self.sh.may_dial(&peer) {
            return;
        }
        // Both devices may connect at the same time: each keeps the one the smaller id made.
        let kept = |ours: bool| ours == (self.sh.key.node_id() < peer);
        let better = |d: &Direct| d.link.is_up() && kept(d.ours) && !kept(ours);
        if self.direct.get(&peer).is_some_and(better) {
            return;
        }
        self.next_link += 1;
        let id = self.next_link;
        let link = conn.start(id, self.direct_tx.clone());
        let direct = Direct {
            link,
            id,
            ours,
            since: Instant::now(),
        };
        self.direct.insert(peer, direct);
        self.sh.lan.set_up(peer, true);
        // A session through the relay goes on over the direct link.
        if !self.sessions.is_established(&peer) {
            self.start_connect(peer).await;
        }
        start_ping(&self.sh, peer);
    }

    /// Closes the direct link to `peer` (what is queued still goes out); the session stays.
    fn forget_direct(&mut self, peer: &NodeId) {
        if self.direct.remove(peer).is_some() {
            self.sh.lan.set_up(*peer, false);
        }
    }

    /// The direct link broke: frames on it are lost, so the session starts over.
    fn lose_direct(&mut self, peer: &NodeId) {
        self.forget_direct(peer);
        self.drop_peer(peer);
    }

    async fn reconnect(&mut self, peer: NodeId) {
        self.maybe_connect(peer).await;
        start_ping(&self.sh, peer);
    }

    async fn on_connect_over(&mut self, peer: NodeId) {
        // Whether it may connect directly, over the way it is still reached by: with Wi-Fi only
        // this is the last thing the relay carries, as a phone cannot be connected to.
        self.last_word = Some(peer);
        self.tell_lan(peer).await;
        self.last_word = None;
        self.retry.remove(&peer);
        match self.sh.lan.over(&peer) {
            ConnectOver::Relay => self.forget_direct(&peer),
            ConnectOver::Wifi if !self.direct.contains_key(&peer) => self.drop_peer(&peer),
            _ => {}
        }
        self.tend_direct().await;
        if self.sessions.is_established(&peer) {
            start_ping(&self.sh, peer); // nothing changed for what is running
        } else {
            self.reconnect(peer).await;
        }
    }

    async fn tell_lan(&mut self, peer: NodeId) {
        if self.sessions.is_established(&peer) {
            let msg = self
                .sh
                .lan
                .message(&peer, self.sh.lan_on(), &self.nets.own());
            self.send_ctl(peer, &msg).await;
        }
    }

    async fn tell_lan_all(&mut self) {
        let peers: Vec<NodeId> = self.peers.keys().copied().collect();
        for p in peers {
            self.tell_lan(p).await;
        }
    }

    /// Another network, or another address in it: the others are told, and every device is
    /// tried again.
    async fn look_at_nets(&mut self) {
        self.nets_at = Instant::now();
        let now = Nets::now(&self.sh.lan);
        if now != self.nets {
            self.nets = now;
            self.retry.clear();
            self.tell_lan_all().await;
        }
    }

    /// Opens or closes the port for direct connections as the settings say.
    fn listen(&mut self, alone: bool) {
        let want = self.sh.lan_on() && !alone;
        if want && self.listener.is_none() {
            self.listener = self.sh.lan.listen(&self.sh, self.dialled_tx.clone());
        } else if !want && let Some(l) = self.listener.take() {
            l.abort();
            self.sh.lan.closed();
        }
    }

    /// Every second: closes direct links that may no longer be, connects to devices that have
    /// none, and gives up on frames that were waited for.
    async fn tend_direct(&mut self) {
        self.release_held().await;
        let (m, on) = (self.sh.membership(), self.sh.lan_on());
        self.sh.lan.keep(|p| m.get(p).is_some());
        let gone: Vec<NodeId> = self
            .direct
            .iter()
            // A removed member gets a moment to be told.
            .filter(|(p, d)| !on || m.get(p).is_none() && d.since.elapsed() > DIRECT_YOUNG)
            .map(|(p, _)| *p)
            .collect();
        for p in gone {
            self.forget_direct(&p);
        }
        for p in std::mem::take(&mut self.lost) {
            self.reconnect(p).await;
        }
        if !on {
            return;
        }
        // A link that comes up and breaks at once does not start the waiting time over.
        for (p, d) in &self.direct {
            if d.since.elapsed() > DIRECT_YOUNG {
                self.retry.remove(p);
            }
        }
        if self.nets_at.elapsed() > NETS_EVERY {
            self.look_at_nets().await;
            // The address to listen on may have come only now.
            if self.listener.is_none() {
                self.listen(m.members().is_empty() && m.removed().is_empty());
                if self.listener.is_some() {
                    self.tell_lan_all().await;
                }
            }
        }
        for x in m.members() {
            let p = x.node_id;
            let due = self.retry.get(&p).is_none_or(|r| r.at <= Instant::now());
            if !due
                || self.direct.contains_key(&p)
                || self.dialling.contains(&p)
                || self.sh.lan.over(&p) == ConnectOver::Relay
            {
                continue;
            }
            match self.sh.lan.targets(&p, &self.nets) {
                Err(why) => self.sh.lan.problem(p, why),
                Ok(to) => {
                    let wait = match self.retry.get(&p) {
                        _ if self.sh.lan.is_off(&p) => DIRECT_RETRY_MAX,
                        Some(r) => (r.wait * 2).min(DIRECT_RETRY_MAX),
                        None => DIRECT_RETRY,
                    };
                    let at = Instant::now() + wait;
                    self.retry.insert(p, Retry { at, wait });
                    self.dialling.insert(p);
                    let up = self.dialled_tx.clone();
                    self.sh.spawn(lan::dial(self.sh.clone(), p, to, up));
                }
            }
        }
    }

    async fn take_frame(&mut self, via: Via, from: NodeId, payload: Vec<u8>) {
        // Under the read lock only for the (synchronous) handling, never across an await.
        let handled = {
            let m = self.sh.members.read().unwrap_or_else(|e| e.into_inner());
            self.sessions.handle(&m, from, &payload)
        };
        match handled {
            Ok(Handled::Reply(f)) => {
                // The device itself (a stranger's frame is refused above) starts over through
                // the relay: it no longer has the direct link.
                let old = |d: &Direct| d.since.elapsed() > DIRECT_YOUNG;
                if via == Via::Relay && self.direct.get(&from).is_some_and(old) {
                    self.forget_direct(&from);
                }
                self.held.remove(&from); // of the session before
                self.last_via.insert(from, via);
                self.reply(via, from, f).await;
                self.open_peer(from).await;
            }
            Ok(Handled::Established) => {
                self.last_via.insert(from, via);
                // Some of what waited for this may be of the session before.
                if let Some(h) = self.held.get_mut(&from) {
                    h.frames.retain(|_, f| self.sessions.authentic(&from, &f.1));
                    h.bytes = h.frames.values().map(|f| f.1.len()).sum();
                    h.since = Instant::now();
                }
                self.held.retain(|_, h| !h.frames.is_empty());
                self.open_peer(from).await;
            }
            // Frames lost on the way (a relay that refused one as busy) leave holes in the
            // streams: their data would arrive cut or they would wait forever. Start over, so
            // requests fail cleanly and are sent again on a fresh session.
            Ok(Handled::Data(_)) if self.sessions.take_gap(&from) => {
                eprintln!("octo: frames from a peer were lost on the way, resetting its session");
                self.drop_peer(&from);
            }
            Ok(Handled::Data(d)) => match self.came(via, from, &d) {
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

    fn came<'a>(&mut self, via: Via, from: NodeId, d: &'a [u8]) -> Option<(&'a u8, &'a [u8])> {
        self.last_via.insert(from, via);
        d.split_first()
    }

    /// The answer to a dial goes back the way the dial came: that one works.
    async fn reply(&mut self, via: Via, to: NodeId, frame: Vec<u8>) {
        match (via, &self.relay) {
            (Via::Relay, Some(r)) => {
                let _ = r.send(to, frame).await;
            }
            _ => self.send(to, frame).await,
        }
    }

    async fn on_ctl(&mut self, from: NodeId, bytes: &[u8]) {
        let Ok(msg) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            return; // not a control message
        };
        match msg.get("t").and_then(|t| t.as_str()) {
            Some("files_hint") => files::trigger(&self.sh, from, Space::Public),
            Some("private_hint") => files::trigger(&self.sh, from, Space::Private),
            Some("store_hint") => self.sh.stores.wake.notify_one(),
            Some("lan") => {
                if self.sh.lan.told(from, bytes) {
                    if self.sh.lan.is_off(&from) {
                        let (at, wait) = (Instant::now() + DIRECT_RETRY_MAX, DIRECT_RETRY_MAX);
                        self.retry.insert(from, Retry { at, wait });
                    } else {
                        self.retry.remove(&from); // tried within a second
                    }
                }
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
                    self.sh.files.wake.notify_one();
                    self.sh.stores.wake.notify_one();
                    // Let into Private: it asks the others, and they ask for what it has.
                    files::ask_private(&self.sh);
                    let _ = self.sh.cmd.try_send(Cmd::FilesHint(Space::Private));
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
            } else if self.has_way(&p) {
                self.ctl.push(p, msg.clone());
                self.maybe_connect(p).await;
            }
        }
    }

    /// Member decisions received from another device take effect here. Every request checks
    /// trust when it arrives and open responses stop once the caller is no longer full
    /// (`serve_stream`).
    fn on_changes(&mut self, changed: &[(NodeId, MemberState)]) {
        let mut removed = false;
        for (id, state) in changed {
            match state {
                MemberState::Public => {
                    // The certificate of a storage device.
                    let _ = self.sh.cmd.try_send(Cmd::Master(*id));
                }
                MemberState::Removed => {
                    self.ctl.clear(id);
                    self.drop_peer(id);
                    removed = true;
                }
                MemberState::Full => {
                    files::trigger(&self.sh, *id, Space::Private);
                    // Whoever decided may not hold the key; every holder hands it over.
                    let _ = self.sh.cmd.try_send(Cmd::Master(*id));
                }
            }
        }
        if !changed.is_empty() {
            self.sh.files.wake.notify_one();
            self.sh.stores.wake.notify_one();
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
        self.tell_lan(peer).await;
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
        self.sh.stores.connected(&peer);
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
        self.ask_files(peer);
    }

    fn ask_files(&self, peer: NodeId) {
        for space in files::SPACES {
            files::trigger(&self.sh, peer, space);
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
}
