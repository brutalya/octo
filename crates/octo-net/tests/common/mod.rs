#![allow(dead_code)]
use octo_net::identity::NodeKey;
use octo_net::membership::{Member, Membership, NetworkKey};
use octo_net::relay::{Relay, RelayLimits, router};
use octo_net::relay_client::{RelayClientConfig, RelayHandle};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::task::JoinHandle;

pub async fn spawn_relay(limits: RelayLimits) -> (SocketAddr, JoinHandle<()>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    serve_on(l, limits)
}

pub fn serve_on(l: tokio::net::TcpListener, limits: RelayLimits) -> (SocketAddr, JoinHandle<()>) {
    let addr = l.local_addr().unwrap();
    let app = router(Relay::new(limits).unwrap());
    let h = tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    (addr, h)
}

/// Relay that admits only clients presenting `secret`.
pub async fn spawn_private_relay(secret: &str) -> (SocketAddr, JoinHandle<()>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let relay = Relay::with_secret(RelayLimits::default(), Some(secret.to_owned())).unwrap();
    let app = router(relay);
    let h = tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    (addr, h)
}

pub fn url(addr: SocketAddr) -> String {
    format!("ws://{addr}/relay")
}

/// Two memberships of one network, each listing the other node.
pub fn two_nodes() -> ((NodeKey, Membership), (NodeKey, Membership)) {
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let nk = NetworkKey::generate();
    let mut ma = Membership::ephemeral(nk.clone());
    let mut mb = Membership::ephemeral(nk);
    ma.add(Member::new(kb.public(), "b")).unwrap();
    mb.add(Member::new(ka.public(), "a")).unwrap();
    ((ka, ma), (kb, mb))
}

pub fn fast_cfg(addr: SocketAddr, key: &NodeKey, network_id: [u8; 32]) -> RelayClientConfig {
    RelayClientConfig {
        url: url(addr),
        key: key.clone(),
        network_id,
        backoff_base: Duration::from_millis(20),
        backoff_max: Duration::from_millis(200),
        listen: false,
    }
}

pub async fn online(addr: SocketAddr, key: &NodeKey, network_id: [u8; 32]) -> RelayHandle {
    let h = RelayHandle::connect(fast_cfg(addr, key, network_id));
    h.wait_online(Duration::from_secs(5)).await.unwrap();
    h
}

/// Relay on its own runtime: dropping/killing it closes every connection (unlike aborting
/// `axum::serve`, which leaves per-connection tasks running).
pub struct RelayProc(Option<tokio::runtime::Runtime>);

impl RelayProc {
    pub fn start(addr: &str) -> std::io::Result<(SocketAddr, Self)> {
        let std_l = std::net::TcpListener::bind(addr)?;
        std_l.set_nonblocking(true)?;
        let addr = std_l.local_addr()?;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let app = router(Relay::new(RelayLimits::default()).unwrap());
        rt.spawn(async move {
            let l = tokio::net::TcpListener::from_std(std_l).unwrap();
            let _ = axum::serve(l, app).await;
        });
        Ok((addr, Self(Some(rt))))
    }

    pub fn kill(&mut self) {
        if let Some(rt) = self.0.take() {
            rt.shutdown_background();
        }
    }
}

impl Drop for RelayProc {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Direction of traffic through a [`CutProxy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// From the device to the relay.
    ToRelay,
    /// From the relay to the device.
    ToClient,
}

/// Per-connection switches of a [`CutProxy`].
#[derive(Default)]
struct ConnCtl {
    drop_to_relay: std::sync::atomic::AtomicBool,
    drop_to_client: std::sync::atomic::AtomicBool,
    detach: tokio::sync::Notify,
}

/// TCP proxy in front of a relay that can cut one device off: `cut` closes every connection
/// through it and refuses new ones until `restore` (a phone app sent to the background).
/// `half_open` makes the open connections silently swallow one direction (a NAT or network
/// switch that left a dead socket without an error); `reconnect` then closes the device's end
/// only, so the relay keeps the stale connection until the device's new one replaces it.
pub struct CutProxy {
    pub addr: SocketAddr,
    blocked: std::sync::Arc<std::sync::atomic::AtomicBool>,
    cuts: tokio::sync::watch::Sender<u64>,
    conns: std::sync::Arc<std::sync::Mutex<Vec<std::sync::Arc<ConnCtl>>>>,
    task: JoinHandle<()>,
}

/// Copies `from` to `to`, swallowing the bytes while `drop` is set. Returns at EOF or error.
async fn pump<R, W>(mut from: R, mut to: W, drop: &std::sync::atomic::AtomicBool)
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if drop.load(std::sync::atomic::Ordering::SeqCst) {
            continue;
        }
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

impl CutProxy {
    pub async fn start(target: SocketAddr) -> Self {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let blocked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (cuts, _) = tokio::sync::watch::channel(0u64);
        let conns = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (b, c, cs) = (blocked.clone(), cuts.clone(), conns.clone());
        let task = tokio::spawn(async move {
            while let Ok((inbound, _)) = l.accept().await {
                if b.load(std::sync::atomic::Ordering::SeqCst) {
                    continue; // dropped at once: refused while cut off
                }
                let mut cut = c.subscribe();
                let ctl = std::sync::Arc::new(ConnCtl::default());
                cs.lock().unwrap().push(ctl.clone());
                tokio::spawn(async move {
                    let Ok(out) = tokio::net::TcpStream::connect(target).await else {
                        return;
                    };
                    let (ci, co) = inbound.into_split();
                    let (mut ri, mut ro) = out.into_split();
                    {
                        let up = pump(ci, &mut ro, &ctl.drop_to_relay);
                        let down = pump(&mut ri, co, &ctl.drop_to_client);
                        tokio::select! {
                            _ = up => return,
                            _ = down => return,
                            _ = cut.changed() => return,
                            _ = ctl.detach.notified() => {}
                        }
                    }
                    // Detached: the device's end is closed (both halves went with the pumps); the
                    // relay's end stays open and anything sent into it is lost.
                    let sink = std::sync::atomic::AtomicBool::new(true);
                    tokio::select! {
                        _ = pump(ri, tokio::io::sink(), &sink) => {}
                        _ = cut.changed() => {}
                    }
                    drop(ro);
                });
            }
        });
        Self {
            addr,
            blocked,
            cuts,
            conns,
            task,
        }
    }

    pub fn url(&self) -> String {
        url(self.addr)
    }

    /// Closes every connection through the proxy and refuses new ones until `restore`.
    pub fn cut(&self) {
        self.blocked
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.cuts.send_modify(|n| *n += 1);
    }

    pub fn restore(&self) {
        self.blocked
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// The connections open now swallow everything sent in `dir`, without an error on either
    /// side. Later connections are not affected.
    pub fn half_open(&self, dir: Dir) {
        for c in self.conns.lock().unwrap().iter() {
            let flag = match dir {
                Dir::ToRelay => &c.drop_to_relay,
                Dir::ToClient => &c.drop_to_client,
            };
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Closes the device's end of the connections open now (it notices and reconnects) and
    /// keeps the relay's end open: the relay drops it only when the new connection replaces it.
    pub fn reconnect(&self) {
        for c in self.conns.lock().unwrap().drain(..) {
            c.detach.notify_one();
        }
    }
}

impl Drop for CutProxy {
    fn drop(&mut self) {
        self.task.abort();
        self.cuts.send_modify(|n| *n += 1);
    }
}
