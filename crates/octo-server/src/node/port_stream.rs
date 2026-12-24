//! Raw streams to web ports of SSH servers through the tunnel: one per TCP connection.
//!
//! After the heads (`CONNECT /api/ssh/hosts/{id}/ports/{port}`, 200) both sides send pieces,
//! `u16 BE len || bytes`, and end their direction with the stream's end. An empty piece says the
//! connection is still there: the mux resets streams that are silent for long, a WebSocket may be.
use super::*;
use octo_net::mux::MAX_DATA;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const ALIVE: Duration = Duration::from_secs(15);
/// With its length in front it fills one mux frame.
const PIECE: usize = 16 * 1024 - 2;
const _: () =
    assert!(ALIVE.as_secs() * 3 < octo_net::mux::IDLE_TIMEOUT.as_secs() && PIECE < MAX_DATA);

/// A stream to a port of a server of member `peer`, still to be carried.
pub(crate) struct RemotePort {
    f: Framed,
    _open: TunnelOpen,
}

impl RemotePort {
    pub(crate) async fn carry(self, io: impl AsyncRead + AsyncWrite) {
        carry(self.f, io, ALIVE, || true).await;
    }
}

impl Node {
    pub(crate) async fn dial_port(
        &self,
        peer: &str,
        host: &str,
        port: u16,
    ) -> Result<RemotePort, NodeError> {
        let peer = NodeId::parse(peer).map_err(|_| NodeError::UnknownNode)?;
        if !self.sh.is_member(&peer) {
            return Err(NodeError::UnknownNode);
        }
        let open = TunnelOpen::new(&self.sh, peer);
        let (stream, _) = self.sh.open(peer).await?;
        let mut f = Framed::new(stream);
        let head = ReqHead {
            method: "CONNECT".into(),
            uri: format!("/api/ssh/hosts/{host}/ports/{port}"),
            headers: vec![],
        };
        f.send_head(&head).await?;
        let answer = tokio::time::timeout(self.sh.opts.answer_timeout, f.read_head::<RespHead>());
        match answer.await {
            Ok(Ok(h)) if h.status == 200 => Ok(RemotePort { f, _open: open }),
            _ => {
                f.reset().await;
                Err(NodeError::Unreachable)
            }
        }
    }
}

/// Serves member `peer` a stream to a port of one of this device's servers.
pub(super) async fn serve(sh: &Arc<Shared>, peer: NodeId, f: Framed, host: &str, port: u16) {
    let answer = |status| RespHead {
        status,
        headers: vec![],
    };
    let refuse = async |status: u16| {
        let _ = f.send_head(&answer(status)).await;
        let _ = f.finish().await;
    };
    let may = || sh.may(&peer, Action::RemoteShell);
    if !may() || host.contains('%') {
        return refuse(403).await;
    }
    let Some(ports) = sh.ports.get() else {
        return refuse(503).await;
    };
    let Ok(Ok(io)) = ports.dial(host, port, None).await else {
        return refuse(502).await;
    };
    if f.send_head(&answer(200)).await.is_ok() {
        carry(f, io, ALIVE, may).await;
    }
}

/// Carries bytes both ways until both directions ended, one broke, or `allowed` says no.
async fn carry(
    mut f: Framed,
    io: impl AsyncRead + AsyncWrite,
    alive: Duration,
    allowed: impl Fn() -> bool,
) {
    let w = f.writer();
    let (mut read, mut write) = tokio::io::split(io);
    let check = || allowed().then_some(()).ok_or(NetError::Closed);
    let out = async {
        let mut buf = vec![0; 2 + PIECE];
        loop {
            let got = tokio::time::timeout(alive, read.read(&mut buf[2..])).await;
            check()?;
            let n = match got {
                Ok(Ok(0)) => return w.finish().await,
                Ok(Ok(n)) => n,
                Ok(Err(_)) => return Err(NetError::Closed),
                Err(_) => 0,
            };
            buf[..2].copy_from_slice(&(n as u16).to_be_bytes());
            w.write(&buf[..2 + n]).await?;
        }
    };
    let into = async {
        let mut left = Vec::new();
        while let Some(data) = f.next_body().await? {
            check()?;
            left.extend_from_slice(&data);
            let mut at = 0;
            while let Some((len, rest)) = left[at..].split_first_chunk::<2>() {
                let len = usize::from(u16::from_be_bytes(*len));
                let Some(piece) = rest.get(..len) else {
                    break;
                };
                write.write_all(piece).await.map_err(|_| NetError::Closed)?;
                at += 2 + len;
            }
            left.drain(..at);
            write.flush().await.map_err(|_| NetError::Closed)?;
        }
        if !left.is_empty() {
            return Err(NetError::Malformed);
        }
        // The other side is done; ours may still have something to say.
        let _ = write.shutdown().await;
        Ok(())
    };
    let done = tokio::try_join!(out, into);
    if done.is_err() {
        w.reset().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: Duration = Duration::from_millis(400);

    /// Two ends of a tunnel stream, on muxes that reset silent streams after [`IDLE`].
    async fn pair() -> (Mux, Mux, Framed, Framed) {
        let (a_out, b_in) = mpsc::channel(64);
        let (b_out, a_in) = mpsc::channel(64);
        let a = Mux::with_idle(a_out, a_in, true, IDLE);
        let mut b = Mux::with_idle(b_out, b_in, false, IDLE);
        let x = a.open().await.unwrap();
        let y = b.accept().await.unwrap();
        (a, b, Framed::new(x), Framed::new(y))
    }

    #[tokio::test]
    async fn bytes_both_ways_after_a_long_silence_and_a_half_close() {
        let (_a, _b, x, y) = pair().await;
        let (mut near, x_io) = tokio::io::duplex(1024);
        let (mut far, y_io) = tokio::io::duplex(1024);
        let alive = IDLE / 8;
        tokio::spawn(carry(x, x_io, alive, || true));
        tokio::spawn(carry(y, y_io, alive, || true));
        tokio::time::sleep(IDLE * 3).await;
        let sent: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
        let data = sent.clone();
        let sending = tokio::spawn(async move {
            near.write_all(&data).await.unwrap();
            near.shutdown().await.unwrap();
            let mut answer = String::new();
            near.read_to_string(&mut answer).await.unwrap();
            answer
        });
        let mut got = Vec::new();
        far.read_to_end(&mut got).await.unwrap();
        assert!(got == sent);
        tokio::time::sleep(IDLE * 2).await;
        far.write_all(b"late answer").await.unwrap();
        drop(far);
        assert_eq!(sending.await.unwrap(), "late answer");
    }

    #[tokio::test]
    async fn access_taken_back_ends_a_silent_stream() {
        let (_a, _b, x, y) = pair().await;
        let (mut near, x_io) = tokio::io::duplex(1024);
        let (_far, y_io) = tokio::io::duplex(1024);
        let may = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let m = may.clone();
        tokio::spawn(carry(x, x_io, IDLE / 8, || true));
        tokio::spawn(carry(y, y_io, IDLE / 8, move || {
            m.load(std::sync::atomic::Ordering::SeqCst)
        }));
        may.store(false, std::sync::atomic::Ordering::SeqCst);
        let mut buf = [0; 1];
        let end = tokio::time::timeout(Duration::from_secs(5), near.read(&mut buf)).await;
        assert!(matches!(end.expect("it went on"), Ok(0) | Err(_)));
    }
}
