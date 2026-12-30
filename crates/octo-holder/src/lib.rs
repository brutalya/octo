//! Holds one agent while Octo comes and goes; see `octo_core::held` for the other side.
mod callback;

use octo_core::fsutil::create_new_private;
use octo_core::held::{
    ADDRESS_FILE, Address, CALLBACK_HOST, Enter, Entry, Hello, LOG_FILE, Order, Spec, Started,
    Welcome, proof, random_hex, receive, same, send,
};
use octo_core::registry::{Limits, ProcEvent, ProcessRegistry, RunHandle};
use std::fs::File;
use std::io::{Error, ErrorKind, Result, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

/// The only process of this registry.
const AGENT: &str = "agent";
/// How long a connection may take to prove itself.
const MEET: Duration = Duration::from_secs(5);
/// How long an Octo may take to read the end of the log.
const LINGER: Duration = Duration::from_secs(30);

/// How far the log is written.
#[derive(Clone, Copy, Default)]
struct Written {
    entries: u64,
    ended: bool,
}

/// The Octo that is connected now.
#[derive(Clone, Copy, Default, PartialEq)]
struct Client {
    /// Counts connections: an answer of an earlier one is not taken.
    turn: u64,
    here: bool,
    api: Option<SocketAddr>,
}

struct Holder {
    registry: ProcessRegistry,
    dir: PathBuf,
    key: String,
    log: Mutex<File>,
    written: watch::Sender<Written>,
    client: watch::Sender<Client>,
    /// The agent was ended because no Octo came.
    alone: AtomicBool,
    /// To the agent; `None` closes its stdin.
    input: mpsc::UnboundedSender<Option<String>>,
}

/// Runs as the holder of the run folder `dir`: takes a `Spec` on stdin, answers `Started` on
/// stdout, and returns when the agent has ended.
pub fn run(dir: &Path) -> Result<()> {
    // Not in the session of the terminal or the program that started it.
    #[cfg(unix)]
    let _ = nix::unistd::setsid();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(hold(dir))
}

async fn hold(dir: &Path) -> Result<()> {
    let spec: Option<Spec> = receive(&mut BufReader::new(tokio::io::stdin())).await?;
    let spec = spec.ok_or(Error::from(ErrorKind::UnexpectedEof))?;
    let away = Duration::from_millis(spec.away_ms);
    let (started, held) = match start(dir, spec).await {
        Ok((pid, held)) => (Started::Ok { pid }, Some(held)),
        Err(e) => {
            let failed = Started::Failed {
                os: e.raw_os_error(),
                message: e.to_string(),
            };
            (failed, None)
        }
    };
    let said = send(&mut tokio::io::stdout(), &started).await;
    let Some((holder, events, listener)) = held else {
        return Ok(());
    };
    said?;
    tokio::spawn(accept(holder.clone(), listener));
    tokio::spawn(end_when_alone(holder.clone(), away));
    tokio::select! {
        r = holder.record(events) => r?,
        // The computer shuts down: the log stays without its end, which tells that the agent
        // was cut off.
        () = told_to_end() => {
            holder.registry.cancel(AGENT);
            while holder.registry.is_running(AGENT) {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            return Ok(());
        }
    }
    if holder.alone.load(SeqCst) {
        return Ok(());
    }
    let mut client = holder.client.subscribe();
    // Also until the Octo that started it has come: the agent may be quicker.
    let read = client.wait_for(|c| c.turn > 0 && !c.here);
    let _ = tokio::time::timeout(LINGER, read).await;
    Ok(())
}

type Held = (Arc<Holder>, RunHandle, TcpListener);

async fn start(dir: &Path, mut spec: Spec) -> Result<(Option<u32>, Held)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let (client, clients) = watch::channel(Client::default());
    if spec.callback {
        let own = callback::serve(clients).await?.to_string();
        for a in &mut spec.args {
            *a = a.replace(CALLBACK_HOST, &own);
        }
    }
    let log = create_new_private(&dir.join(LOG_FILE))?;
    let address = Address {
        port: listener.local_addr()?.port(),
        key: random_hex(),
    };
    create_new_private(&dir.join(ADDRESS_FILE))?.write_all(&serde_json::to_vec(&address)?)?;

    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args);
    if let Some(d) = &spec.cwd {
        cmd.current_dir(d);
    }
    let limits = Limits {
        max_line: spec.max_line,
        write_timeout: Duration::from_millis(spec.write_timeout_ms),
    };
    let registry = ProcessRegistry::default();
    let io = |e| match e {
        octo_core::CoreError::Io(e) => e,
        e => Error::other(e.to_string()),
    };
    let (run, stdin) = match spec.input {
        Some(text) => (registry.spawn(AGENT, cmd, text).map_err(io)?, None),
        None => {
            let (run, stdin) = registry
                .spawn_interactive_with(AGENT, cmd, limits)
                .map_err(io)?;
            (run, Some(stdin))
        }
    };
    let (input, orders) = mpsc::unbounded_channel();
    let holder = Arc::new(Holder {
        registry,
        dir: dir.to_path_buf(),
        key: address.key,
        log: Mutex::new(log),
        written: watch::channel(Written::default()).0,
        client,
        alone: AtomicBool::new(false),
        input,
    });
    if let Some(stdin) = stdin {
        tokio::spawn(feed(holder.clone(), orders, stdin));
    }
    Ok((run.pid, (holder, run, listener)))
}

/// Writes to the agent, one at a time: an agent that does not read must not hold up a cancel.
async fn feed(
    holder: Arc<Holder>,
    mut orders: mpsc::UnboundedReceiver<Option<String>>,
    stdin: mpsc::Sender<String>,
) {
    while let Some(Some(text)) = orders.recv().await {
        if holder.write(&Entry::In(text.clone())).is_err() || stdin.send(text).await.is_err() {
            return;
        }
    }
}

impl Holder {
    /// Adds an entry to the log, then tells whoever reads it.
    fn write(&self, e: &Entry) -> Result<()> {
        let mut line = serde_json::to_vec(e)?;
        line.push(b'\n');
        let mut log = self.log.lock().unwrap_or_else(|e| e.into_inner());
        if self.written.borrow().ended {
            return Ok(());
        }
        log.write_all(&line)?;
        self.written.send_modify(|w| {
            w.entries += 1;
            w.ended = e.is_last();
        });
        Ok(())
    }

    /// Logs what the agent says until it has ended.
    async fn record(&self, mut run: RunHandle) -> Result<()> {
        while let Some(e) = run.events.recv().await {
            let e = match e {
                ProcEvent::Line(l) => Entry::Out(l),
                ProcEvent::Exit { success, stderr } => Entry::Exit { success, stderr },
                ProcEvent::Fault(m) => Entry::Fault(m),
                ProcEvent::Lost => continue,
            };
            // A full disk: without a log nobody would hear of the agent's work.
            if let Err(e) = self.write(&e) {
                drop(run);
                while self.registry.is_running(AGENT) {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                return Err(e);
            }
        }
        // without an end the log tells that the agent was cut off
        if !self.written.borrow().ended && !self.alone.load(SeqCst) {
            self.write(&Entry::Cancelled)?;
        }
        Ok(())
    }

    /// Lets an Octo in, sends it the log from the start, and takes its orders.
    async fn serve(self: Arc<Self>, s: TcpStream) -> Result<()> {
        s.set_nodelay(true)?;
        let (read, mut write) = s.into_split();
        let mut read = BufReader::new(read);
        let meet = async {
            let gone = || Error::from(ErrorKind::UnexpectedEof);
            // An own program says little here; a stranger must not fill the memory.
            let hello: Hello = short(&mut read).await?.ok_or_else(gone)?;
            let nonce = random_hex();
            let mine = Hello {
                proof: proof(&self.key, "holder", &hello.nonce, &nonce),
                nonce,
            };
            send(&mut write, &mine).await?;
            let enter: Enter = short(&mut read).await?.ok_or_else(gone)?;
            if !same(
                &enter.proof,
                &proof(&self.key, "octo", &hello.nonce, &mine.nonce),
            ) {
                return Err(Error::from(ErrorKind::PermissionDenied));
            }
            Ok(enter.api)
        };
        let api = tokio::time::timeout(MEET, meet)
            .await
            .map_err(|_| Error::from(ErrorKind::TimedOut))??;

        let mut turn = 0;
        self.client.send_modify(|c| {
            turn = c.turn + 1;
            *c = Client {
                turn,
                here: true,
                api,
            };
        });
        let mut now = self.client.subscribe();
        tokio::select! {
            r = self.tell(&mut write) => { let _ = r; }
            () = self.obey(&mut read) => {}
            // the next Octo is here
            _ = now.wait_for(|c| c.turn != turn) => {}
        }
        self.client.send_if_modified(|c| {
            let mine = c.turn == turn;
            if mine {
                (c.here, c.api) = (false, None);
            }
            mine
        });
        Ok(())
    }

    async fn tell(&self, write: &mut (impl tokio::io::AsyncWrite + Unpin)) -> Result<()> {
        let mut written = self.written.subscribe();
        let past = written.borrow_and_update().entries;
        send(write, &Welcome { past }).await?;
        let mut log = BufReader::new(tokio::fs::File::open(self.dir.join(LOG_FILE)).await?);
        let mut sent = 0;
        let mut line = Vec::new();
        loop {
            let now = *written.borrow_and_update();
            while sent < now.entries {
                line.clear();
                log.read_until(b'\n', &mut line).await?;
                tokio::io::AsyncWriteExt::write_all(write, &line).await?;
                sent += 1;
            }
            if now.ended || written.changed().await.is_err() {
                // Octo hangs up once it has read the end.
                return std::future::pending().await;
            }
        }
    }

    /// Returns when this Octo leaves or its connection is lost.
    async fn obey(&self, read: &mut (impl tokio::io::AsyncBufRead + Unpin)) {
        while let Ok(Some(order)) = receive::<Order>(read).await {
            match order {
                Order::In(text) => drop(self.input.send(Some(text))),
                Order::CloseIn => drop(self.input.send(None)),
                Order::Note(text) => drop(self.write(&Entry::Note(text))),
                Order::Cancel => drop(self.registry.cancel(AGENT)),
                Order::Leave => return,
            }
        }
    }
}

/// `receive` for a line of at most 4 KiB.
async fn short<T: for<'a> serde::Deserialize<'a>>(
    read: &mut (impl tokio::io::AsyncBufRead + Unpin),
) -> Result<Option<T>> {
    use tokio::io::AsyncReadExt;
    receive(&mut read.take(4096)).await
}

async fn accept(holder: Arc<Holder>, listener: TcpListener) {
    loop {
        match listener.accept().await {
            Ok((s, _)) => drop(tokio::spawn(holder.clone().serve(s))),
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

/// Ends the agent when no Octo was here for `away`.
async fn end_when_alone(holder: Arc<Holder>, away: Duration) {
    let mut client = holder.client.subscribe();
    loop {
        if client.wait_for(|c| !c.here).await.is_err() {
            return;
        }
        if tokio::time::timeout(away, client.wait_for(|c| c.here))
            .await
            .is_err()
        {
            holder.alone.store(true, SeqCst);
            holder.registry.cancel(AGENT);
            return;
        }
    }
}

#[cfg(unix)]
async fn told_to_end() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut term) => drop(term.recv().await),
        Err(_) => std::future::pending().await,
    }
}

#[cfg(not(unix))]
async fn told_to_end() {
    std::future::pending().await
}
