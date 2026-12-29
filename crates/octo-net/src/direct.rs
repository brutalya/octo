//! Direct link between two devices of a network on the same local network: a TCP connection
//! that carries the same end-to-end encrypted session frames as the relay.
//!
//! Every message is `length u16 BE || noise bytes`. The handshake is Noise `IK` with the
//! prologue `"octo-direct-v1" || network_id`; both sides know each other's key from the
//! membership, so nothing on the wire names a device, and the listening side closes without a
//! single byte in answer unless the handshake comes from a member's key. The first transport
//! message comes from the caller: a recorded handshake alone gets an answer nobody but that
//! member can read, and never brings a link up.
//! Transport messages: `[0]` keepalive, `[1] || payload` a frame.
use crate::NOISE_MAX;
use crate::error::{NetError, Result};
use crate::identity::{NodeId, NodeKey};
pub use crate::relay::MAX_PAYLOAD;
use crate::relay::{Link, SharedLink, lock_link};
use snow::{Builder, HandshakeState};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;

const PROLOGUE: &[u8] = b"octo-direct-v1";
const T_KEEPALIVE: u8 = 0;
const T_FRAME: u8 = 1;
/// A write that takes longer than this ends the link.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// Frames waiting to be written.
const QUEUE: usize = 2048;

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// For connecting and the whole handshake.
    pub handshake: Duration,
    /// A side with nothing to send says so this often.
    pub keepalive: Duration,
    /// Nothing received for this long: the link is dead (the device left the network).
    pub idle: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(4),
            keepalive: Duration::from_secs(2),
            idle: Duration::from_secs(7),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DirectEvent {
    Frame {
        from: NodeId,
        link: u64,
        payload: Vec<u8>,
    },
    /// The last event of a link.
    Down { from: NodeId, link: u64 },
}

/// An authenticated connection that does not carry frames yet (see [`Conn::start`]).
pub struct Conn {
    peer: NodeId,
    rd: BufReader<OwnedReadHalf>,
    wr: OwnedWriteHalf,
    link: SharedLink,
    timing: Timing,
}

/// The sending side of a running link. Dropping it sends what is queued, then closes.
pub struct DirectLink {
    tx: mpsc::Sender<Vec<u8>>,
}

impl DirectLink {
    /// Queues a frame; waits while the queue is full.
    pub async fn send(&self, payload: Vec<u8>) -> Result<()> {
        if payload.len() > MAX_PAYLOAD {
            return Err(NetError::TooLarge);
        }
        self.tx.send(payload).await.map_err(|_| NetError::Closed)
    }

    /// Like `send`, but a full queue is an error: the link takes nothing.
    pub fn try_send(&self, payload: Vec<u8>) -> Result<()> {
        if payload.len() > MAX_PAYLOAD {
            return Err(NetError::TooLarge);
        }
        self.tx.try_send(payload).map_err(|_| NetError::Closed)
    }

    pub fn is_up(&self) -> bool {
        !self.tx.is_closed()
    }
}

fn prologue(network_id: &[u8; 32]) -> Vec<u8> {
    [PROLOGUE, network_id].concat()
}

async fn write_msg(wr: &mut OwnedWriteHalf, m: &[u8]) -> Result<()> {
    let len = u16::try_from(m.len()).map_err(|_| NetError::TooLarge)?;
    let mut out = Vec::with_capacity(m.len() + 2);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(m);
    wr.write_all(&out).await?;
    Ok(())
}

async fn read_msg(rd: &mut BufReader<OwnedReadHalf>) -> Result<Vec<u8>> {
    let len = rd.read_u16().await?;
    let mut m = vec![0; usize::from(len)];
    rd.read_exact(&mut m).await?;
    Ok(m)
}

fn conn(
    peer: NodeId,
    rd: BufReader<OwnedReadHalf>,
    wr: OwnedWriteHalf,
    hs: HandshakeState,
    timing: Timing,
) -> Result<Conn> {
    let link = Arc::new(Mutex::new(Link(hs.into_transport_mode()?)));
    Ok(Conn {
        peer,
        rd,
        wr,
        link,
        timing,
    })
}

/// [`begin`], then [`Conn::confirm`].
pub async fn connect(
    addr: SocketAddr,
    key: &NodeKey,
    peer: &[u8; 32],
    network_id: &[u8; 32],
    timing: Timing,
) -> Result<Conn> {
    let mut c = begin(addr, key, peer, network_id, timing).await?;
    c.confirm().await?;
    Ok(c)
}

/// Connects to the device with key `peer` at `addr`; anyone else there cannot answer. The
/// other side takes the connection only once it is confirmed: of several made at once, one is.
pub async fn begin(
    addr: SocketAddr,
    key: &NodeKey,
    peer: &[u8; 32],
    network_id: &[u8; 32],
    timing: Timing,
) -> Result<Conn> {
    let run = async {
        let s = TcpStream::connect(addr).await?;
        s.set_nodelay(true)?;
        let (rd, mut wr) = s.into_split();
        let mut rd = BufReader::new(rd);
        let pro = prologue(network_id);
        let mut hs = Builder::new(crate::session::IK_PARAMS.parse()?)
            .local_private_key(key.secret())?
            .remote_public_key(peer)?
            .prologue(&pro)?
            .build_initiator()?;
        let mut buf = vec![0; NOISE_MAX];
        let n = hs.write_message(&[], &mut buf)?;
        write_msg(&mut wr, &buf[..n]).await?;
        let m2 = read_msg(&mut rd).await?;
        hs.read_message(&m2, &mut buf)?;
        conn(NodeId::from_pubkey(peer), rd, wr, hs, timing)
    };
    tokio::time::timeout(timing.handshake, run)
        .await
        .map_err(|_| NetError::Timeout)?
}

/// Takes an incoming connection from a device whose key `known` accepts; an error says
/// nothing to the other side.
pub async fn accept(
    s: TcpStream,
    key: &NodeKey,
    network_id: &[u8; 32],
    known: impl Fn(&[u8; 32]) -> bool,
    timing: Timing,
) -> Result<Conn> {
    let run = async {
        s.set_nodelay(true)?;
        let (rd, mut wr) = s.into_split();
        let mut rd = BufReader::new(rd);
        let pro = prologue(network_id);
        let mut hs = Builder::new(crate::session::IK_PARAMS.parse()?)
            .local_private_key(key.secret())?
            .prologue(&pro)?
            .build_responder()?;
        let m1 = read_msg(&mut rd).await?;
        let mut buf = vec![0; NOISE_MAX];
        hs.read_message(&m1, &mut buf)?;
        let peer: [u8; 32] = hs
            .get_remote_static()
            .and_then(|k| k.try_into().ok())
            .ok_or(NetError::Malformed)?;
        if !known(&peer) {
            return Err(NetError::NotMember);
        }
        let n = hs.write_message(&[], &mut buf)?;
        write_msg(&mut wr, &buf[..n]).await?;
        let mut c = conn(NodeId::from_pubkey(&peer), rd, wr, hs, timing)?;
        let first = read_msg(&mut c.rd).await?;
        if lock_link(&c.link).open(&first)? != [T_KEEPALIVE] {
            return Err(NetError::Malformed);
        }
        Ok(c)
    };
    tokio::time::timeout(timing.handshake, run)
        .await
        .map_err(|_| NetError::Timeout)?
}

impl Conn {
    pub fn peer(&self) -> NodeId {
        self.peer
    }

    /// Tells the other side, which waits for it, that this connection is the one to use.
    pub async fn confirm(&mut self) -> Result<()> {
        let ct = lock_link(&self.link).seal(&[T_KEEPALIVE])?;
        tokio::time::timeout(self.timing.handshake, write_msg(&mut self.wr, &ct))
            .await
            .map_err(|_| NetError::Timeout)?
    }

    /// Runs the link as number `link`; its frames and its end go to `events`.
    pub fn start(self, link: u64, events: mpsc::Sender<DirectEvent>) -> DirectLink {
        let (tx, rx) = mpsc::channel(QUEUE);
        tokio::spawn(async move {
            let from = self.peer;
            let writer = write_loop(self.wr, self.link.clone(), rx, self.timing.keepalive);
            let reader = read_loop(self.rd, self.link, &events, from, link, self.timing.idle);
            tokio::pin!(reader);
            tokio::select! {
                r = writer => {
                    // Closed from here: the other side ends the connection once it has read
                    // everything, and what it sent before that still arrives.
                    if let Ok(_open) = r {
                        let _ = tokio::time::timeout(WRITE_TIMEOUT, &mut reader).await;
                    }
                }
                _ = &mut reader => {}
            }
            let _ = events.send(DirectEvent::Down { from, link }).await;
        });
        DirectLink { tx }
    }
}

/// Ends with the still open write half (its sending direction is shut down) once the handle
/// is dropped.
async fn write_loop(
    mut wr: OwnedWriteHalf,
    link: SharedLink,
    mut rx: mpsc::Receiver<Vec<u8>>,
    keepalive: Duration,
) -> Result<OwnedWriteHalf> {
    loop {
        let pt = match tokio::time::timeout(keepalive, rx.recv()).await {
            Ok(Some(p)) => [&[T_FRAME][..], &p].concat(),
            Ok(None) => {
                wr.shutdown().await?;
                return Ok(wr);
            }
            Err(_) => vec![T_KEEPALIVE],
        };
        let ct = lock_link(&link).seal(&pt)?;
        tokio::time::timeout(WRITE_TIMEOUT, write_msg(&mut wr, &ct))
            .await
            .map_err(|_| NetError::Timeout)??;
    }
}

async fn read_loop(
    mut rd: BufReader<OwnedReadHalf>,
    link: SharedLink,
    events: &mpsc::Sender<DirectEvent>,
    from: NodeId,
    id: u64,
    idle: Duration,
) -> Result<()> {
    loop {
        let ct = tokio::time::timeout(idle, read_msg(&mut rd))
            .await
            .map_err(|_| NetError::Timeout)??;
        let mut pt = lock_link(&link).open(&ct)?;
        match pt.first() {
            Some(&T_KEEPALIVE) if pt.len() == 1 => {}
            Some(&T_FRAME) => {
                let payload = pt.split_off(1);
                let ev = DirectEvent::Frame {
                    from,
                    link: id,
                    payload,
                };
                events.send(ev).await.map_err(|_| NetError::Closed)?;
            }
            _ => return Err(NetError::Malformed),
        }
    }
}
