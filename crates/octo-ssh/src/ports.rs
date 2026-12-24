//! Web ports of servers: which ones there are, and streams to them.
//!
//! Everything about one server goes over one connection. It closes when nothing uses it for a
//! while. Only the server's own loopback address is reached, never another machine.
use crate::client::{Connection, Stay, Timeouts, sign_in_to};
pub use crate::listening::ListeningPort;
use crate::{CheckResult, Secret, Target, listening};
use russh::client::Msg;
use russh::{ChannelOpenFailure, ChannelStream, Error};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::{Instant, sleep, timeout};

/// A connection without streams or [`Host::keep`] closes after this.
const IDLE: Duration = Duration::from_secs(3 * 60);
/// A sign-in that failed is not tried again so soon: a page asks for many things at once.
const AGAIN: Duration = Duration::from_secs(5);
/// How long the server may take to reach its own port, or to list them. With a sign-in this
/// stays below the 30 s a tunneled request waits for its answer.
const DIAL: Duration = Duration::from_secs(5);
const LIST: Duration = Duration::from_secs(8);
/// What got no answer in time is asked about: a connection that answers this one is not lost.
const PING: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq, Eq)]
pub enum PortError {
    /// The sign-in did not work out.
    Check(CheckResult),
    /// Nothing listens there.
    Refused,
    /// The server's SSH setup allows no forwarding.
    Forbidden,
    /// There is no connection (any more): [`Host::connect`] first.
    Lost,
    /// The host was changed or removed meanwhile.
    Changed,
}

struct State {
    conn: Option<Arc<Connection>>,
    streams: usize,
    used: Instant,
    failed: Option<(Instant, CheckResult)>,
    /// The host was changed or removed.
    gone: bool,
}

/// The connection to one server.
pub struct Host {
    state: Mutex<State>,
    /// One sign-in at a time; the others use its connection.
    connecting: tokio::sync::Mutex<()>,
    idle: Duration,
}

impl Host {
    fn new(idle: Duration) -> Self {
        Self {
            state: Mutex::new(State {
                conn: None,
                streams: 0,
                used: Instant::now(),
                failed: None,
                gone: false,
            }),
            connecting: tokio::sync::Mutex::default(),
            idle,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn close(&self) {
        let mut s = self.state();
        s.gone = true;
        s.conn = None;
    }

    fn live(&self) -> Option<Arc<Connection>> {
        let mut s = self.state();
        if s.conn.as_ref().is_some_and(|c| c.session.is_closed()) {
            s.conn = None;
        }
        s.used = Instant::now();
        s.conn.clone()
    }

    pub fn connected(&self) -> bool {
        self.live().is_some()
    }

    /// The connection is still wanted, though nothing goes over it. False when there is none.
    pub fn keep(&self) -> bool {
        self.connected()
    }

    /// Signs in unless that is done already. `target` must be read after this host was asked
    /// for, so that a change of it is noticed. `given` as in [`crate::client::check`].
    pub async fn connect(
        self: &Arc<Self>,
        target: Target,
        given: Option<Secret>,
        times: Timeouts,
    ) -> Result<(), PortError> {
        let _one = self.connecting.lock().await;
        if self.connected() {
            return Ok(());
        }
        if given.is_none()
            && let Some((at, why)) = &self.state().failed
            && at.elapsed() < AGAIN
        {
            return Err(PortError::Check(why.clone()));
        }
        let once = given.is_some();
        let done = sign_in_to(target, given, times, Stay::Ports).await;
        let mut s = self.state();
        if s.gone {
            return Err(PortError::Changed);
        }
        match done {
            Ok(c) => {
                let c = Arc::new(c);
                tokio::spawn(watch(Arc::downgrade(self), Arc::downgrade(&c), self.idle));
                s.conn = Some(c);
                s.used = Instant::now();
                s.failed = None;
                Ok(())
            }
            Err(why) => {
                // What the user typed once says nothing about the next try.
                if !once {
                    s.failed = Some((Instant::now(), why.clone()));
                }
                Err(PortError::Check(why))
            }
        }
    }

    /// Whether the connection still answers; one that does not is let go of. It takes a while to
    /// notice by itself, after a sleep say.
    async fn answers(&self, c: &Arc<Connection>) -> bool {
        let answered = timeout(PING, c.session.send_ping()).await;
        if matches!(answered, Ok(Ok(()))) && !c.session.is_closed() {
            return true;
        }
        let mut s = self.state();
        if s.conn.as_ref().is_some_and(|x| Arc::ptr_eq(x, c)) {
            s.conn = None;
        }
        false
    }

    /// The ports the server listens on; none when it has no way to tell.
    pub async fn listening(&self) -> Result<Vec<ListeningPort>, PortError> {
        let c = self.live().ok_or(PortError::Lost)?;
        let look = async {
            for command in [listening::UNIX, listening::WINDOWS] {
                let out = c.output(command).await?;
                if let Some(p) = listening::parse(&out) {
                    return Some(p);
                }
            }
            Some(Vec::new())
        };
        match timeout(LIST, look).await {
            Ok(Some(p)) => Ok(p),
            _ if self.answers(&c).await => Ok(Vec::new()),
            _ => Err(PortError::Lost),
        }
    }

    /// A stream to `port` on the server itself.
    pub async fn dial(self: &Arc<Self>, port: u16) -> Result<PortStream, PortError> {
        let c = self.live().ok_or(PortError::Lost)?;
        // Some development servers listen on the IPv6 one only.
        for address in ["127.0.0.1", "::1"] {
            let open = c
                .session
                .channel_open_direct_tcpip(address, port.into(), "127.0.0.1", 0);
            match timeout(DIAL, open).await {
                Ok(Ok(channel)) => {
                    self.state().streams += 1;
                    return Ok(PortStream {
                        io: channel.into_stream(),
                        host: self.clone(),
                    });
                }
                Ok(Err(Error::ChannelOpenFailure(
                    ChannelOpenFailure::AdministrativelyProhibited,
                ))) => return Err(PortError::Forbidden),
                Ok(Err(Error::ChannelOpenFailure(_))) => {}
                Ok(Err(_)) => return Err(PortError::Lost),
                Err(_) if self.answers(&c).await => break,
                Err(_) => return Err(PortError::Lost),
            }
        }
        Err(PortError::Refused)
    }
}

/// Lets go of the connection once it is lost or nothing uses it.
async fn watch(host: Weak<Host>, conn: Weak<Connection>, idle: Duration) {
    loop {
        sleep(idle / 4).await;
        let (Some(h), Some(c)) = (host.upgrade(), conn.upgrade()) else {
            return;
        };
        let mut s = h.state();
        if !s.conn.as_ref().is_some_and(|x| Arc::ptr_eq(x, &c)) {
            return;
        }
        if c.session.is_closed() || (s.streams == 0 && s.used.elapsed() >= idle) {
            s.conn = None;
            return;
        }
    }
}

/// Bytes to and from a port; it ends when its host is closed.
pub struct PortStream {
    io: ChannelStream<Msg>,
    host: Arc<Host>,
}

impl Drop for PortStream {
    fn drop(&mut self) {
        let mut s = self.host.state();
        s.streams -= 1;
        s.used = Instant::now();
    }
}

impl AsyncRead for PortStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for PortStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// The servers whose ports are in use. Dropping it closes all connections.
pub struct Ports {
    hosts: Mutex<HashMap<String, Arc<Host>>>,
    idle: Duration,
}

impl Default for Ports {
    fn default() -> Self {
        Self::new(IDLE)
    }
}

impl Drop for Ports {
    fn drop(&mut self) {
        for h in self.hosts().values() {
            h.close();
        }
    }
}

impl Ports {
    pub fn new(idle: Duration) -> Self {
        Self {
            hosts: Mutex::default(),
            idle,
        }
    }

    fn hosts(&self) -> MutexGuard<'_, HashMap<String, Arc<Host>>> {
        self.hosts.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn host(&self, id: &str) -> Arc<Host> {
        let mut all = self.hosts();
        let h = all
            .entry(id.into())
            .or_insert_with(|| Arc::new(Host::new(self.idle)));
        h.clone()
    }

    /// How the host is signed in to was changed: the next try does not wait.
    pub fn try_again(&self, id: &str) {
        if let Some(h) = self.hosts().get(id) {
            h.state().failed = None;
        }
    }

    /// The host was removed, or is another server now.
    pub fn close_host(&self, id: &str) {
        if let Some(h) = self.hosts().remove(id) {
            h.close();
        }
    }
}
