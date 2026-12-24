//! Stream multiplexer carried over an ordered, reliable frame channel (a Noise session).
//!
//! Frame: `stream_id u32 BE || kind u8 || body`. Kinds: 0 open, 1 data, 2 end, 3 reset,
//! 4 window (body u32 BE = bytes of credit). The initiator opens odd ids, the responder even.
//! Flow control: each direction of each stream starts with `INITIAL_WINDOW` bytes of credit;
//! the receiver returns credit only when the application *reads* data, so a slow reader
//! stalls only its own stream's writer. The receiver grows the window (up to `MAX_WINDOW`) by
//! returning more than was read, and shrinks it by returning less (see `window`). Data beyond the window, or an empty data frame, resets
//! the stream; a data/end/window frame for an unknown stream is answered with RESET (once per id).
//! RESET and window frames never block the read loop: if the outgoing queue is full they wait in
//! an internal queue drained by a pump task.
use crate::error::{NetError, Result};
use crate::window::{Mark, Tuner};
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinHandle;

/// Largest data body in one frame (whole frame stays below the 64 KB session limit).
pub const MAX_DATA: usize = 64_000;
pub const INITIAL_WINDOW: u32 = 262_144;
/// Largest window a stream grows to.
pub const MAX_WINDOW: u32 = 2 << 20;
/// What all streams of a device together may hold beyond `INITIAL_WINDOW` each (`Budget`).
/// The queues on the way (relay client, relay) take 256 frames; a full one holds up everything
/// its sender sends, and what waits in them must pass well within a ping's timeout.
const MAX_EXTRA: u32 = MAX_WINDOW - INITIAL_WINDOW;
/// Those queues count frames, so a window holds at most this many (of the size seen lately).
const MAX_FRAMES: u32 = MAX_WINDOW / WRITE_CHUNK as u32;
const WRITE_CHUNK: usize = 16_384;
/// A stream with no frame in either direction for this long is reset.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// How often a peer that sent END hears that its data is still being read.
const SIGN_OF_LIFE: Duration = Duration::from_secs(1);
/// How often streams that went quiet are looked for (`Shared::release_quiet`).
const QUIET: Duration = Duration::from_secs(5);
const MAX_STREAMS: usize = 256;
const MAX_WINDOW_UPDATE: u32 = 1 << 24;
/// Remembered ids we already answered with RESET (bounded; cleared when full).
const MAX_RESET_MEMORY: usize = 4096;

const K_OPEN: u8 = 0;
const K_DATA: u8 = 1;
const K_END: u8 = 2;
const K_RESET: u8 = 3;
const K_WINDOW: u8 = 4;

enum Msg {
    Data(Vec<u8>),
    End,
    Reset,
}

/// Window bytes granted beyond the initial ones. Clones share one budget: give the same one to
/// every mux of a device.
#[derive(Clone, Default)]
pub struct Budget(Arc<AtomicU32>);

impl Budget {
    /// Takes up to `n` bytes; returns how many.
    fn reserve(&self, n: u32) -> u32 {
        let before = self.0.fetch_add(n, Ordering::SeqCst);
        let got = n.min(MAX_EXTRA.saturating_sub(before));
        self.release(n - got);
        got
    }

    fn release(&self, n: u32) {
        self.0.fetch_sub(n, Ordering::SeqCst);
    }
}

/// What a stream's window holds beyond `INITIAL_WINDOW`.
#[derive(Default)]
struct Extra {
    /// Taken from the budget.
    held: u32,
    /// Granted to the peer, but no longer in the budget: the stream went quiet and others may
    /// grow. Taken back from what it reads next.
    owed: u32,
    /// Read since the watchdog last looked for quiet streams.
    read: u64,
    /// The peer sends nothing more: no part of the budget any longer.
    over: bool,
}

struct StreamInner {
    id: u32,
    /// Changed together with the budget, under this lock only.
    extra: Mutex<Extra>,
    send_win: Semaphore,
    inbox: mpsc::UnboundedSender<Msg>,
    /// Bytes the peer may still send; goes down on arrival, up when the app reads.
    credit: AtomicI64,
    local_end: AtomicBool,
    remote_end: AtomicBool,
    dead: AtomicBool,
    /// Flips to true with `dead`; wakes writers blocked on the outgoing queue.
    dead_tx: watch::Sender<bool>,
    /// Last frame in either direction, in ms since `Shared::base`.
    last: AtomicU64,
}

struct Shared {
    out: mpsc::Sender<Vec<u8>>,
    /// Overflow queue for RESET/WINDOW frames when `out` is full.
    ctl: mpsc::UnboundedSender<Vec<u8>>,
    streams: Mutex<HashMap<u32, Arc<StreamInner>>>,
    /// Next id to hand out (u64 so exhaustion is detectable).
    next_id: AtomicU64,
    base: Instant,
    budget: Budget,
    tuner: Mutex<Tuner>,
}

impl StreamInner {
    fn extra(&self) -> std::sync::MutexGuard<'_, Extra> {
        self.extra.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Marks the stream dead and wakes its writers; true if this call did it.
    fn mark_dead(&self) -> bool {
        if self.dead.swap(true, Ordering::SeqCst) {
            return false;
        }
        self.send_win.close();
        self.dead_tx.send_replace(true);
        true
    }
}

fn frame(id: u32, kind: u8, body: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(5 + body.len());
    f.extend_from_slice(&id.to_be_bytes());
    f.push(kind);
    f.extend_from_slice(body);
    f
}

impl Shared {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Arc<StreamInner>>> {
        self.streams.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now_ms(&self) -> u64 {
        self.base.elapsed().as_millis() as u64
    }

    fn touch(&self, s: &StreamInner) {
        s.last.store(self.now_ms(), Ordering::Relaxed);
    }

    /// Registers a stream: the peer's `id`, or the next local id when `None`. The capacity
    /// check and the insert happen under one lock.
    fn new_stream(
        &self,
        id: Option<u32>,
    ) -> Result<(Arc<StreamInner>, mpsc::UnboundedReceiver<Msg>)> {
        let mut map = self.map();
        if map.len() >= MAX_STREAMS {
            return Err(NetError::TooLarge);
        }
        let id = match id {
            Some(id) if map.contains_key(&id) => return Err(NetError::Malformed),
            Some(id) => id,
            None => {
                let next = self.next_id.load(Ordering::SeqCst);
                if next > u64::from(u32::MAX) {
                    return Err(NetError::Closed);
                }
                self.next_id.store(next + 2, Ordering::SeqCst);
                next as u32
            }
        };
        let (tx, rx) = mpsc::unbounded_channel();
        let inner = Arc::new(StreamInner {
            id,
            extra: Mutex::default(),
            send_win: Semaphore::new(INITIAL_WINDOW as usize),
            inbox: tx,
            credit: AtomicI64::new(INITIAL_WINDOW as i64),
            local_end: AtomicBool::new(false),
            remote_end: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            dead_tx: watch::channel(false).0,
            last: AtomicU64::new(self.now_ms()),
        });
        map.insert(id, inner.clone());
        Ok((inner, rx))
    }

    /// Queues a RESET/WINDOW frame without ever waiting: `out` if it has room, else the
    /// overflow queue.
    fn send_ctl(&self, f: Vec<u8>) {
        if let Err(mpsc::error::TrySendError::Full(f)) = self.out.try_send(f) {
            let _ = self.ctl.send(f);
        }
    }

    /// Tears the stream down locally; optionally tells the peer.
    fn kill(&self, s: &StreamInner, tell_peer: bool) {
        if !s.mark_dead() {
            return;
        }
        self.release_extra(s);
        let _ = s.inbox.send(Msg::Reset);
        self.map().remove(&s.id);
        if tell_peer {
            self.send_ctl(frame(s.id, K_RESET, &[]));
        }
    }

    /// The peer sends nothing more on this stream: others may use its extra window.
    fn release_extra(&self, s: &StreamInner) {
        let mut x = s.extra();
        x.over = true;
        self.budget.release(std::mem::take(&mut x.held));
    }

    /// Streams that read less than one initial window since the last call give their part of
    /// the budget back, so one burst long ago does not slow down everybody else.
    fn release_quiet(&self) {
        let all: Vec<_> = self.map().values().cloned().collect();
        for s in all {
            let mut x = s.extra();
            if std::mem::take(&mut x.read) < u64::from(INITIAL_WINDOW) {
                let held = std::mem::take(&mut x.held);
                x.owed += held;
                self.budget.release(held);
            }
        }
    }

    fn forget_if_done(&self, s: &StreamInner) {
        if s.local_end.load(Ordering::SeqCst) && s.remote_end.load(Ordering::SeqCst) {
            self.map().remove(&s.id);
        }
    }
}

pub struct Mux {
    shared: Arc<Shared>,
    accept_rx: mpsc::Receiver<Stream>,
    task: JoinHandle<()>,
    watchdog: JoinHandle<()>,
    pump: JoinHandle<()>,
}

impl Drop for Mux {
    fn drop(&mut self) {
        self.task.abort();
        self.watchdog.abort();
        self.pump.abort();
        // The link is gone (e.g. the session was replaced): fail pending reads and wake
        // blocked writers at once.
        let streams: Vec<_> = self.shared.map().drain().map(|(_, s)| s).collect();
        for s in streams {
            s.mark_dead();
            self.shared.release_extra(&s);
            let _ = s.inbox.send(Msg::Reset);
        }
    }
}

impl Mux {
    /// `out` receives frames to send; `inbound` yields frames received from the peer.
    /// Exactly one side must pass `initiator = true`. Needs a tokio runtime.
    pub fn new(
        out: mpsc::Sender<Vec<u8>>,
        inbound: mpsc::Receiver<Vec<u8>>,
        initiator: bool,
    ) -> Self {
        Self::with_idle(out, inbound, initiator, IDLE_TIMEOUT)
    }

    /// Like `new`, sharing `budget` with the device's other muxes.
    pub fn with_budget(
        out: mpsc::Sender<Vec<u8>>,
        inbound: mpsc::Receiver<Vec<u8>>,
        initiator: bool,
        budget: Budget,
    ) -> Self {
        Self::build(out, inbound, initiator, IDLE_TIMEOUT, budget)
    }

    /// Like `new`, with an explicit per-stream idle timeout.
    pub fn with_idle(
        out: mpsc::Sender<Vec<u8>>,
        inbound: mpsc::Receiver<Vec<u8>>,
        initiator: bool,
        idle: Duration,
    ) -> Self {
        Self::build(out, inbound, initiator, idle, Budget::default())
    }

    fn build(
        out: mpsc::Sender<Vec<u8>>,
        inbound: mpsc::Receiver<Vec<u8>>,
        initiator: bool,
        idle: Duration,
        budget: Budget,
    ) -> Self {
        let (ctl, ctl_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            out,
            ctl,
            streams: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(if initiator { 1 } else { 2 }),
            base: Instant::now(),
            budget,
            tuner: Mutex::new(Tuner::new(INITIAL_WINDOW, MAX_WINDOW)),
        });
        let (accept_tx, accept_rx) = mpsc::channel(64);
        let task = tokio::spawn(read_loop(shared.clone(), inbound, accept_tx, initiator));
        let watchdog = tokio::spawn(watchdog(shared.clone(), idle));
        let pump = tokio::spawn(pump(shared.out.clone(), ctl_rx));
        Self {
            shared,
            accept_rx,
            task,
            watchdog,
            pump,
        }
    }

    pub async fn open(&self) -> Result<Stream> {
        let (inner, inbox) = self.shared.new_stream(None)?;
        let id = inner.id;
        let s = Stream {
            inner,
            shared: self.shared.clone(),
            inbox,
            read_done: false,
            total: 0,
            frame: WRITE_CHUNK as u32,
            mark: Mark::default(),
            granted: tokio::time::Instant::now(),
        };
        self.shared
            .out
            .send(frame(id, K_OPEN, &[]))
            .await
            .map_err(|_| NetError::Closed)?;
        Ok(s)
    }

    /// Next stream opened by the peer; `None` when the link is closed.
    pub async fn accept(&mut self) -> Option<Stream> {
        self.accept_rx.recv().await
    }
}

/// Forwards overflowed control frames to `out`, off the read loop.
async fn pump(out: mpsc::Sender<Vec<u8>>, mut ctl: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(f) = ctl.recv().await {
        if out.send(f).await.is_err() {
            return;
        }
    }
}

/// Resets streams that saw no frame in either direction for `idle` (stalled or dead peer).
async fn watchdog(shared: Arc<Shared>, idle: Duration) {
    let tick = (idle / 4).min(QUIET).max(Duration::from_millis(10));
    let mut looked = tokio::time::Instant::now();
    loop {
        tokio::time::sleep(tick).await;
        if looked.elapsed() >= QUIET {
            looked = tokio::time::Instant::now();
            shared.release_quiet();
        }
        let now = shared.now_ms();
        let stale: Vec<_> = shared
            .map()
            .values()
            .filter(|s| {
                now.saturating_sub(s.last.load(Ordering::Relaxed)) >= idle.as_millis() as u64
            })
            .cloned()
            .collect();
        for s in stale {
            shared.kill(&s, true);
        }
    }
}

async fn read_loop(
    shared: Arc<Shared>,
    mut inbound: mpsc::Receiver<Vec<u8>>,
    accept: mpsc::Sender<Stream>,
    initiator: bool,
) {
    let mut answered: HashSet<u32> = HashSet::new();
    while let Some(f) = inbound.recv().await {
        let Some((id, rest)) = f.split_first_chunk::<4>() else {
            continue;
        };
        let [kind, body @ ..] = rest else { continue };
        let id = u32::from_be_bytes(*id);
        let existing = shared.map().get(&id).cloned();
        if let Some(s) = &existing {
            shared.touch(s);
        }
        // Answers a frame the peer should not have sent with RESET, at most once per id.
        let mut reset_unknown = |shared: &Shared| {
            if answered.len() >= MAX_RESET_MEMORY {
                answered.clear();
            }
            if answered.insert(id) {
                shared.send_ctl(frame(id, K_RESET, &[]));
            }
        };
        match *kind {
            K_OPEN => {
                // Peer ids have the opposite parity of ours (initiator = odd).
                let peer_parity_ok = id != 0 && (id % 2 == 1) != initiator;
                let created = if existing.is_some() || !peer_parity_ok {
                    None
                } else {
                    shared.new_stream(Some(id)).ok()
                };
                let Some((inner, inbox)) = created else {
                    reset_unknown(&shared);
                    continue;
                };
                let s = Stream {
                    inner: inner.clone(),
                    shared: shared.clone(),
                    inbox,
                    read_done: false,
                    total: 0,
                    frame: WRITE_CHUNK as u32,
                    mark: Mark::default(),
                    granted: tokio::time::Instant::now(),
                };
                if accept.try_send(s).is_err() {
                    shared.kill(&inner, true);
                }
            }
            K_DATA => {
                let Some(s) = existing else {
                    reset_unknown(&shared);
                    continue;
                };
                let over = body.is_empty()
                    || body.len() > MAX_DATA
                    || s.credit.fetch_sub(body.len() as i64, Ordering::SeqCst)
                        - (body.len() as i64)
                        < 0
                    || s.remote_end.load(Ordering::SeqCst);
                if over {
                    shared.kill(&s, true);
                } else {
                    let _ = s.inbox.send(Msg::Data(body.to_vec()));
                }
            }
            K_END => {
                let Some(s) = existing else {
                    reset_unknown(&shared);
                    continue;
                };
                s.remote_end.store(true, Ordering::SeqCst);
                shared.release_extra(&s);
                let _ = s.inbox.send(Msg::End);
                shared.forget_if_done(&s);
            }
            K_RESET => {
                if let Some(s) = existing {
                    shared.kill(&s, false);
                }
            }
            K_WINDOW => {
                let Some(s) = existing else {
                    reset_unknown(&shared);
                    continue;
                };
                match <[u8; 4]>::try_from(body).map(u32::from_be_bytes) {
                    Ok(n) if n <= MAX_WINDOW_UPDATE => s.send_win.add_permits(n as usize),
                    _ => shared.kill(&s, true),
                }
            }
            _ => {}
        }
    }
    // Link closed: fail every stream.
    let all: Vec<_> = shared.map().values().cloned().collect();
    for s in all {
        shared.kill(&s, false);
    }
}

pub struct Stream {
    inner: Arc<StreamInner>,
    shared: Arc<Shared>,
    inbox: mpsc::UnboundedReceiver<Msg>,
    read_done: bool,
    /// Bytes read so far.
    total: u64,
    /// Size of the frames read lately (moving average).
    frame: u32,
    /// See `Tuner::on_read`.
    mark: Mark,
    /// When credit was last returned.
    granted: tokio::time::Instant,
}

impl Stream {
    pub fn id(&self) -> u32 {
        self.inner.id
    }

    /// A handle that writes to this stream while another task reads it (e.g. a request body
    /// still going out while the answer comes in).
    pub fn writer(&self) -> StreamWriter {
        StreamWriter {
            inner: self.inner.clone(),
            shared: self.shared.clone(),
        }
    }

    /// Writes all of `data`, waiting for peer credit as needed (backpressure).
    pub async fn write(&self, data: &[u8]) -> Result<()> {
        self.writer().write(data).await
    }

    /// Half-close: no more writes from this side.
    pub async fn finish(&self) -> Result<()> {
        self.writer().finish().await
    }

    pub async fn reset(&self) {
        self.shared.kill(&self.inner, true);
    }

    /// Next chunk; `Ok(None)` after the peer's `finish`. Reading returns credit to the peer.
    pub async fn read(&mut self) -> Result<Option<Vec<u8>>> {
        if self.read_done {
            return Ok(None);
        }
        match self.inbox.recv().await {
            Some(Msg::Data(b)) => {
                self.shared.touch(&self.inner);
                let ended = self.inner.remote_end.load(Ordering::SeqCst);
                let dead = self.inner.dead.load(Ordering::SeqCst);
                if !ended && !dead {
                    self.return_credit(b.len());
                } else if !dead
                    && !self.inner.local_end.load(Ordering::SeqCst)
                    && self.granted.elapsed() >= SIGN_OF_LIFE
                {
                    // The peer needs no more credit, only to hear that its data is still
                    // being read. (A stream both sides ended is forgotten there.)
                    self.grant(b.len() as u32);
                }
                Ok(Some(b))
            }
            Some(Msg::End) => {
                self.read_done = true;
                Ok(None)
            }
            Some(Msg::Reset) | None => {
                self.read_done = true;
                Err(NetError::Reset)
            }
        }
    }
}

impl Stream {
    /// The application read `n` bytes: the peer may send as many again, more while the window
    /// grows, fewer (at least a quarter) while it shrinks. Every read returns something, so the
    /// peer never takes a slow reader for a dead one.
    fn return_credit(&mut self, n: usize) {
        let n = n as u32; // at most `MAX_DATA`
        self.total += u64::from(n);
        self.frame = (self.frame * 31 + n).div_ceil(32);
        let inner = self.inner.clone();
        let mut x = inner.extra();
        if x.over {
            return; // ended meanwhile
        }
        x.read += u64::from(n);
        let window = INITIAL_WINDOW + x.held + x.owed;
        let size = {
            let mut t = self.shared.tuner.lock().unwrap_or_else(|e| e.into_inner());
            let now = tokio::time::Instant::now();
            t.on_read(now, n as usize, window, &mut self.mark);
            t.size()
        };
        // A stream that carries little (a chat) keeps the initial window.
        let want = u64::from(size.min(self.frame.saturating_mul(MAX_FRAMES)))
            .min(self.total)
            .max(u64::from(INITIAL_WINDOW)) as u32
            - INITIAL_WINDOW;
        let grant = if x.owed > 0 || want < x.held {
            // What is owed first: it is in nobody's budget.
            let most = n - n.div_ceil(4);
            let owed = x.owed.min(most);
            let less = x.held.saturating_sub(want).min(most - owed);
            x.owed -= owed;
            x.held -= less;
            self.shared.budget.release(less);
            n - owed - less
        } else {
            let more = self.shared.budget.reserve(want - x.held);
            x.held += more;
            n + more
        };
        self.grant(grant);
    }

    fn grant(&mut self, n: u32) {
        self.granted = tokio::time::Instant::now();
        // Before the frame goes out, so the data it allows is never over the window.
        self.inner.credit.fetch_add(i64::from(n), Ordering::SeqCst);
        self.shared
            .send_ctl(frame(self.inner.id, K_WINDOW, &n.to_be_bytes()));
    }
}

/// The writing side of a [`Stream`] (see [`Stream::writer`]); it does not keep the stream
/// open: dropping the `Stream` resets it as usual.
#[derive(Clone)]
pub struct StreamWriter {
    inner: Arc<StreamInner>,
    shared: Arc<Shared>,
}

impl StreamWriter {
    /// Writes all of `data`, waiting for peer credit as needed (backpressure).
    pub async fn write(&self, data: &[u8]) -> Result<()> {
        for chunk in data.chunks(WRITE_CHUNK) {
            if self.inner.dead.load(Ordering::SeqCst) {
                return Err(NetError::Reset);
            }
            if self.inner.local_end.load(Ordering::SeqCst) {
                return Err(NetError::Closed);
            }
            let permit = self
                .inner
                .send_win
                .acquire_many(chunk.len() as u32)
                .await
                .map_err(|_| NetError::Reset)?;
            permit.forget();
            self.shared.touch(&self.inner);
            let mut dead = self.inner.dead_tx.subscribe();
            tokio::select! {
                sent = self.shared.out.send(frame(self.inner.id, K_DATA, chunk)) => {
                    sent.map_err(|_| NetError::Closed)?;
                }
                _ = dead.wait_for(|d| *d) => return Err(NetError::Reset),
            }
        }
        Ok(())
    }

    /// Half-close: no more writes from this side.
    pub async fn finish(&self) -> Result<()> {
        if self.inner.dead.load(Ordering::SeqCst) {
            return Err(NetError::Reset);
        }
        if !self.inner.local_end.swap(true, Ordering::SeqCst) {
            self.shared.touch(&self.inner);
            self.shared
                .out
                .send(frame(self.inner.id, K_END, &[]))
                .await
                .map_err(|_| NetError::Closed)?;
            self.shared.forget_if_done(&self.inner);
        }
        Ok(())
    }

    pub async fn reset(&self) {
        self.shared.kill(&self.inner, true);
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.shared.release_extra(&self.inner);
        let i = &self.inner;
        let finished = i.local_end.load(Ordering::SeqCst) && i.remote_end.load(Ordering::SeqCst);
        if !finished && i.mark_dead() {
            self.shared.send_ctl(frame(i.id, K_RESET, &[]));
        }
        self.shared.map().remove(&i.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stream_id_exhaustion_is_an_error_not_a_wrap() {
        let (out, _out_rx) = mpsc::channel(8);
        let (_in_tx, inbound) = mpsc::channel(8);
        let m = Mux::new(out, inbound, true);
        m.shared
            .next_id
            .store(u64::from(u32::MAX) - 2, Ordering::SeqCst);
        assert_eq!(m.open().await.unwrap().id(), u32::MAX - 2);
        assert_eq!(m.open().await.unwrap().id(), u32::MAX);
        assert!(m.open().await.is_err());
    }

    #[test]
    fn a_budget_is_shared_by_its_clones_and_given_back() {
        let (a, b) = (Budget::default(), Budget::default());
        let a2 = a.clone();
        assert_eq!(a.reserve(MAX_EXTRA - 10), MAX_EXTRA - 10);
        assert_eq!(a2.reserve(11), 10, "only what is left");
        assert_eq!(a.reserve(1), 0);
        assert_eq!(b.reserve(5), 5, "another budget");
        a2.release(MAX_EXTRA);
        assert_eq!(a.reserve(MAX_EXTRA), MAX_EXTRA);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_that_is_over_gives_its_extra_window_back() {
        // Round trip 100 ms, no bandwidth limit: the window grows.
        fn delay() -> (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) {
            let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
            let (mid_tx, mut mid_rx) = mpsc::unbounded_channel();
            let (out_tx, out_rx) = mpsc::channel(4096);
            tokio::spawn(async move {
                while let Some(f) = rx.recv().await {
                    let at = tokio::time::Instant::now() + Duration::from_millis(50);
                    let _ = mid_tx.send((at, f));
                }
            });
            tokio::spawn(async move {
                while let Some((at, f)) = mid_rx.recv().await {
                    tokio::time::sleep_until(at).await;
                    let _ = out_tx.send(f).await;
                }
            });
            (tx, out_rx)
        }
        let ((a_tx, b_rx), (b_tx, a_rx)) = (delay(), delay());
        let a = Mux::new(a_tx, a_rx, true);
        let mut b = Mux::new(b_tx, b_rx, false);
        let s = a.open().await.unwrap();
        tokio::spawn(async move { while s.write(&[7; 65_536]).await.is_ok() {} });
        let mut r = b.accept().await.unwrap();
        let mut n = 0;
        while n < 64 << 20 {
            n += r.read().await.unwrap().unwrap().len();
        }
        let held = || b.shared.budget.0.load(Ordering::SeqCst);
        assert!(held() > 0);
        assert_eq!(held(), r.inner.extra().held);
        // Reset while its owner still holds it (a paused player): others get the window.
        r.reset().await;
        assert_eq!(held(), 0);
        drop(r);
        assert_eq!(held(), 0);
    }

    /// A stream the peer (driven by hand) opened, the frames sent to it and the way in.
    async fn accepted() -> (Mux, Stream, mpsc::Receiver<Vec<u8>>, mpsc::Sender<Vec<u8>>) {
        let (out_tx, out) = mpsc::channel(4096);
        let (inb, in_rx) = mpsc::channel(4096);
        let mut m = Mux::new(out_tx, in_rx, false);
        inb.send(frame(1, K_OPEN, &[])).await.unwrap();
        let r = m.accept().await.unwrap();
        (m, r, out, inb)
    }

    #[tokio::test]
    async fn every_read_returns_credit_while_the_window_shrinks() {
        let (m, mut r, mut out, inb) = accepted().await;
        // As if grown before; the session's window is the initial one again.
        let extra = m.shared.budget.reserve(MAX_EXTRA);
        r.inner.extra().held = extra;
        r.inner
            .credit
            .fetch_add(i64::from(MAX_EXTRA), Ordering::SeqCst);
        for _ in 0..60 {
            inb.send(frame(1, K_DATA, &[7; 16_384])).await.unwrap();
        }
        for _ in 0..60 {
            r.read().await.unwrap().unwrap();
            let f = out.try_recv().expect("a WINDOW frame for every read");
            assert_eq!(f[4], K_WINDOW);
            assert!(u32::from_be_bytes(f[5..].try_into().unwrap()) >= 4096);
        }
        assert!(r.inner.extra().held < MAX_EXTRA);
    }

    #[tokio::test(start_paused = true)]
    async fn a_peer_that_ended_hears_that_its_data_is_still_being_read() {
        let (_m, mut r, mut out, inb) = accepted().await;
        for _ in 0..10 {
            inb.send(frame(1, K_DATA, &[7; 16_384])).await.unwrap();
        }
        inb.send(frame(1, K_END, &[])).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        r.read().await.unwrap().unwrap();
        assert!(out.try_recv().is_err(), "read at once: nothing to say");
        for _ in 0..9 {
            tokio::time::sleep(Duration::from_secs(20)).await;
            r.read().await.unwrap().unwrap();
            assert_eq!(out.try_recv().expect("a sign of life")[4], K_WINDOW);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_stream_leaves_the_budget_to_others_and_pays_back_what_it_reads() {
        let (m, mut r, mut out, inb) = accepted().await;
        let extra = m.shared.budget.reserve(MAX_EXTRA);
        r.inner.extra().held = extra;
        r.inner
            .credit
            .fetch_add(i64::from(MAX_EXTRA), Ordering::SeqCst);
        assert_eq!(m.shared.budget.reserve(1), 0, "all taken");
        // Only a keepalive now and then.
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_secs(4)).await;
            inb.send(frame(1, K_DATA, &[0, 0])).await.unwrap();
            r.read().await.unwrap().unwrap();
        }
        assert_eq!(m.shared.budget.reserve(MAX_EXTRA), MAX_EXTRA, "free again");
        while out.try_recv().is_ok() {}
        // The next burst returns less than it reads until the window is the initial one.
        for _ in 0..200 {
            inb.send(frame(1, K_DATA, &[7; 16_384])).await.unwrap();
            r.read().await.unwrap().unwrap();
        }
        assert_eq!(r.inner.extra().owed, 0);
        assert_eq!(
            r.inner.credit.load(Ordering::SeqCst),
            i64::from(INITIAL_WINDOW)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn reading_what_is_left_of_an_ended_stream_takes_no_budget() {
        let (m, mut r, _out, inb) = accepted().await;
        inb.send(frame(1, K_DATA, &[7; 16_384])).await.unwrap();
        inb.send(frame(1, K_END, &[])).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        // As if END arrived between `read`'s check and the accounting.
        r.total = u64::from(MAX_WINDOW);
        r.return_credit(16_384);
        assert_eq!(m.shared.budget.0.load(Ordering::SeqCst), 0);
        assert_eq!(r.inner.extra().held, 0);
    }
}
