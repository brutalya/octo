//! Direct connections on the local network: what is known about the other devices' addresses,
//! the way the user chose to reach each, the listener, and dialling. The actor owns the links.
use super::*;
use octo_net::direct::{self, Conn, Timing};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

/// Most addresses of one device that are kept and tried.
const MAX_ADDRS: usize = 8;
/// Incoming connections that have not proven to be a member yet.
const MAX_PENDING: usize = 32;
/// Interfaces of containers and virtual machines: no other device is there.
const VIRTUAL: [&str; 6] = ["docker", "br-", "veth", "virbr", "vmnet", "vboxnet"];

/// Where a computer takes direct connections: every network it is in, though only callers with
/// an address of a local network are let in.
pub const LAN_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 7879);

#[derive(Debug, Clone, Copy, Default)]
pub struct LanOpts {
    /// Where direct connections are taken; `None`: this device only makes them. A port that is
    /// taken is replaced by a free one. A loopback address keeps everything on this machine.
    pub bind: Option<SocketAddr>,
    /// On unless the user turned it off (`Settings::lan`).
    pub on: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    over: ConnectOver,
    /// Whether it told anything about itself yet.
    told: bool,
    port: Option<u16>,
    addrs: Vec<Ipv4Addr>,
}

/// What a device tells the others about itself (`{"t": "lan", ...}` over a session).
#[derive(Serialize, Deserialize)]
struct Told {
    t: String,
    /// `null`: it takes no direct connections from the receiver.
    port: Option<u16>,
    #[serde(default)]
    addrs: Vec<Ipv4Addr>,
}

#[derive(Default)]
struct Inner {
    peers: HashMap<NodeId, Saved>,
    up: HashSet<NodeId>,
    problems: HashMap<NodeId, WifiProblem>,
    port: Option<u16>,
    error: Option<String>,
}

pub(super) struct State {
    path: PathBuf,
    pub(super) opts: LanOpts,
    inner: Mutex<Inner>,
}

/// A connection that came up, and whether this device made it.
pub(super) enum Dialled {
    Up(Conn, bool),
    Failed(NodeId),
}

impl State {
    pub(super) fn load(data_dir: &Path, opts: LanOpts) -> Self {
        let path = data_dir.join("lan.json");
        // Nothing in it is needed to work: addresses are told again.
        let saved: HashMap<String, Saved> = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let peers = saved
            .into_iter()
            .filter_map(|(id, s)| Some((NodeId::parse(&id).ok()?, s)))
            .collect();
        Self {
            path,
            opts,
            inner: Mutex::new(Inner {
                peers,
                ..Default::default()
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, g: &Inner) -> std::io::Result<()> {
        use std::io::Write;
        let all: HashMap<String, &Saved> =
            g.peers.iter().map(|(k, v)| (k.to_string(), v)).collect();
        let tmp = self.path.with_extension("json.tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut f = octo_core::fsutil::create_new_private(&tmp)?;
        f.write_all(&serde_json::to_vec(&all)?)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &self.path)
    }

    fn local_only(&self) -> bool {
        self.opts.bind.is_some_and(|b| b.ip().is_loopback())
    }

    /// Addresses of the local network only: a member cannot make this device connect to
    /// anything on the internet, nor to itself.
    fn usable(&self, ip: Ipv4Addr) -> bool {
        match self.local_only() {
            true => ip.is_loopback(),
            false => ip.is_private(),
        }
    }

    pub(super) fn over(&self, peer: &NodeId) -> ConnectOver {
        self.lock()
            .peers
            .get(peer)
            .map(|s| s.over)
            .unwrap_or_default()
    }

    pub(super) fn set_over(&self, peer: NodeId, over: ConnectOver) -> std::io::Result<()> {
        let mut g = self.lock();
        let was = std::mem::replace(&mut g.peers.entry(peer).or_default().over, over);
        let saved = self.save(&g);
        if saved.is_err() {
            g.peers.entry(peer).or_default().over = was;
        }
        saved
    }

    /// Forgets devices that are no longer members.
    pub(super) fn keep(&self, member: impl Fn(&NodeId) -> bool) {
        let mut g = self.lock();
        let before = g.peers.len();
        g.peers.retain(|id, _| member(id));
        g.problems.retain(|id, _| member(id));
        if g.peers.len() != before
            && let Err(e) = self.save(&g)
        {
            eprintln!("octo: saving lan.json failed: {e}");
        }
    }

    /// Takes what `peer` told about itself; false when it says nothing new.
    pub(super) fn told(&self, peer: NodeId, msg: &[u8]) -> bool {
        let Ok(t) = serde_json::from_slice::<Told>(msg) else {
            return false;
        };
        let mut addrs = t.addrs;
        addrs.retain(|a| self.usable(*a));
        addrs.truncate(MAX_ADDRS);
        let port = t.port.filter(|p| *p >= 1024);
        let mut g = self.lock();
        let s = g.peers.entry(peer).or_default();
        if s.told && s.port == port && s.addrs == addrs {
            return false;
        }
        (s.told, s.port, s.addrs) = (true, port, addrs);
        if let Err(e) = self.save(&g) {
            eprintln!("octo: saving lan.json failed: {e}");
        }
        true
    }

    /// What this device tells `peer`; no address when it may not connect directly.
    pub(super) fn message(&self, peer: &NodeId, on: bool, own: &[Ipv4Addr]) -> Vec<u8> {
        let may = on && self.over(peer) != ConnectOver::Relay;
        let port = self.lock().port.filter(|_| may);
        let addrs = port.map(|_| own.iter().take(MAX_ADDRS).copied().collect());
        serde_json::to_vec(&Told {
            t: "lan".into(),
            port,
            addrs: addrs.unwrap_or_default(),
        })
        .unwrap_or_default()
    }

    /// Where to try to reach `peer`, or why there is no point. With Wi-Fi chosen by hand an
    /// address outside this device's networks is tried too (a routed network).
    pub(super) fn targets(
        &self,
        peer: &NodeId,
        nets: &Nets,
    ) -> Result<Vec<SocketAddr>, WifiProblem> {
        let s = self.lock().peers.get(peer).cloned().unwrap_or_default();
        if !s.told {
            return Err(WifiProblem::Unknown);
        }
        let Some(port) = s.port else {
            return Err(WifiProblem::OffThere);
        };
        let near: Vec<SocketAddr> = s
            .addrs
            .iter()
            .filter(|a| self.usable(**a))
            .filter(|a| s.over == ConnectOver::Wifi || nets.near(**a))
            .map(|a| SocketAddr::new(IpAddr::V4(*a), port))
            .collect();
        match near.is_empty() {
            true => Err(WifiProblem::Elsewhere),
            false => Ok(near),
        }
    }

    pub(super) fn problem(&self, peer: NodeId, p: WifiProblem) {
        self.lock().problems.insert(peer, p);
    }

    pub(super) fn set_up(&self, peer: NodeId, up: bool) {
        let mut g = self.lock();
        if up {
            g.up.insert(peer);
            g.problems.remove(&peer);
        } else {
            g.up.remove(&peer);
        }
    }

    pub(super) fn any_up(&self) -> bool {
        !self.lock().up.is_empty()
    }

    pub(super) fn link(&self, peer: &NodeId, online: bool, on: bool) -> LinkView {
        let g = self.lock();
        let s = g.peers.get(peer).cloned().unwrap_or_default();
        let wifi = g.up.contains(peer);
        LinkView {
            over: s.over,
            in_use: online.then_some(if wifi { Carrier::Wifi } else { Carrier::Relay }),
            wifi,
            wifi_problem: match (wifi, on) {
                (true, _) => None,
                (_, false) => Some(WifiProblem::OffHere),
                _ => g.problems.get(peer).copied(),
            },
            address: s.addrs.first().map(Ipv4Addr::to_string),
        }
    }

    pub(super) fn view(&self, on: bool) -> LanView {
        let g = self.lock();
        LanView {
            on,
            port: g.port,
            error: g.error.clone(),
        }
    }

    /// Opens the port. The listener ends with the task.
    pub(super) fn listen(
        &self,
        sh: &Arc<Shared>,
        up: mpsc::Sender<Dialled>,
    ) -> Option<AbortHandle> {
        let bind = self.opts.bind?;
        let open = std::net::TcpListener::bind(bind)
            .or_else(|_| std::net::TcpListener::bind(SocketAddr::new(bind.ip(), 0)))
            .and_then(|l| {
                l.set_nonblocking(true)?;
                let port = l.local_addr()?.port();
                Ok((tokio::net::TcpListener::from_std(l)?, port))
            });
        let mut g = self.lock();
        match open {
            Ok((l, port)) => {
                (g.port, g.error) = (Some(port), None);
                Some(sh.spawn(take(sh.clone(), l, up)))
            }
            Err(e) => {
                eprintln!("octo: cannot take connections on the local network: {e}");
                (g.port, g.error) = (None, Some(e.to_string()));
                None
            }
        }
    }

    pub(super) fn closed(&self) {
        let mut g = self.lock();
        (g.port, g.error) = (None, None);
    }
}

impl Shared {
    pub(super) fn lan_on(&self) -> bool {
        self.net().lan.unwrap_or(self.lan.opts.on)
    }
}

/// Takes connections; those that do not prove to be a member are closed without an answer.
async fn take(sh: Arc<Shared>, l: tokio::net::TcpListener, up: mpsc::Sender<Dialled>) {
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_PENDING));
    loop {
        let (s, from) = match l.accept().await {
            Ok(x) => x,
            Err(_) => {
                // e.g. out of file descriptors: not a reason to stop, nor to spin
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        // The port is for the local network, also on a machine with a public address.
        let near = match from.ip().to_canonical() {
            IpAddr::V4(ip) => sh.lan.usable(ip),
            IpAddr::V6(_) => false,
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        if !near {
            continue;
        }
        let (sh2, up) = (sh.clone(), up.clone());
        sh.spawn(async move {
            let _slot = slot;
            let network = sh2.membership().network_id();
            let known = |k: &[u8; 32]| {
                let m = sh2.membership();
                m.get(&NodeId::from_pubkey(k))
                    .is_some_and(|x| x.pubkey == *k)
            };
            if let Ok(c) = direct::accept(s, &sh2.key, &network, known, Timing::default()).await {
                let _ = up.send(Dialled::Up(c, false)).await;
            }
        });
    }
}

/// Tries every address of `peer` at once; the first that proves to be it wins.
pub(super) async fn dial(
    sh: Arc<Shared>,
    peer: NodeId,
    to: Vec<SocketAddr>,
    up: mpsc::Sender<Dialled>,
) {
    let (key, network) = {
        let m = sh.membership();
        (m.get(&peer).map(|x| x.pubkey), m.network_id())
    };
    let mut tries = tokio::task::JoinSet::new();
    if let Some(key) = key {
        for a in to {
            let own = sh.key.clone();
            tries.spawn(async move {
                direct::connect(a, &own, &key, &network, Timing::default()).await
            });
        }
    }
    while let Some(r) = tries.join_next().await {
        if let Ok(Ok(c)) = r {
            let _ = up.send(Dialled::Up(c, true)).await;
            return;
        }
    }
    let _ = up.send(Dialled::Failed(peer)).await;
}

/// The local networks this device is in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Nets(Vec<(Ipv4Addr, Ipv4Addr)>);

impl Nets {
    pub(super) fn now(st: &State) -> Self {
        let mut v: Vec<(Ipv4Addr, Ipv4Addr)> = if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter(|i| !VIRTUAL.iter().any(|v| i.name.starts_with(v)))
            .filter_map(|i| match i.addr {
                if_addrs::IfAddr::V4(a) => Some((a.ip, a.netmask)),
                if_addrs::IfAddr::V6(_) => None,
            })
            .filter(|(ip, _)| st.usable(*ip))
            .collect();
        v.sort();
        Self(v)
    }

    pub(super) fn own(&self) -> Vec<Ipv4Addr> {
        self.0.iter().map(|x| x.0).collect()
    }

    fn near(&self, a: Ipv4Addr) -> bool {
        self.0.iter().any(|(ip, mask)| *ip & *mask == a & *mask)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(bind: &str) -> (State, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let opts = LanOpts {
            bind: Some(bind.parse().unwrap()),
            on: true,
        };
        (State::load(dir.path(), opts), dir)
    }

    fn id() -> NodeId {
        NodeKey::generate().node_id()
    }

    #[test]
    fn only_addresses_of_the_local_network_are_ever_dialled() {
        let (st, dir) = state("0.0.0.0:0");
        let p = id();
        let nets = Nets(vec![([192, 168, 1, 5].into(), [255, 255, 255, 0].into())]);
        assert_eq!(st.targets(&p, &nets), Err(WifiProblem::Unknown));
        let msg = br#"{"t":"lan","port":7879,"addrs":["8.8.8.8","127.0.0.1","169.254.169.254","192.168.1.20","10.0.0.4"]}"#;
        assert!(st.told(p, msg));
        assert!(!st.told(p, msg), "nothing new");
        assert_eq!(
            st.targets(&p, &nets).unwrap(),
            ["192.168.1.20:7879".parse().unwrap()]
        );
        // Chosen by hand: a routed network is tried too, never the internet or this machine.
        st.set_over(p, ConnectOver::Wifi).unwrap();
        assert_eq!(st.targets(&p, &nets).unwrap().len(), 2);
        // Kept over a restart, with the choice.
        let again = State::load(dir.path(), st.opts);
        assert_eq!(again.over(&p), ConnectOver::Wifi);
        assert_eq!(again.targets(&p, &nets).unwrap().len(), 2);
        assert!(st.told(p, br#"{"t":"lan","port":22,"addrs":["192.168.1.20"]}"#));
        assert_eq!(st.targets(&p, &nets), Err(WifiProblem::OffThere));
        st.keep(|_| false);
        assert_eq!(st.targets(&p, &nets), Err(WifiProblem::Unknown));
    }

    #[test]
    fn away_from_home_nothing_is_dialled() {
        let (st, _d) = state("0.0.0.0:0");
        let p = id();
        st.told(p, br#"{"t":"lan","port":7879,"addrs":["192.168.1.20"]}"#);
        let away = Nets(vec![([10, 4, 0, 9].into(), [255, 255, 0, 0].into())]);
        assert_eq!(st.targets(&p, &away), Err(WifiProblem::Elsewhere));
    }

    #[test]
    fn a_device_told_to_use_the_relay_gets_no_address() {
        let (st, _d) = state("0.0.0.0:0");
        let (p, own) = (id(), [Ipv4Addr::new(192, 168, 1, 5)]);
        st.lock().port = Some(7879);
        let port = |m: Vec<u8>| serde_json::from_slice::<Told>(&m).unwrap();
        assert_eq!(port(st.message(&p, true, &own)).port, Some(7879));
        assert!(port(st.message(&p, false, &own)).addrs.is_empty());
        st.set_over(p, ConnectOver::Relay).unwrap();
        let m = port(st.message(&p, true, &own));
        assert!(m.port.is_none() && m.addrs.is_empty());
    }
}
