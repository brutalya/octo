use crate::held::Entry;
use crate::providers::{AgentEvent, ProviderKind, parse_line};
use crate::registry::{ProcEvent, ProcessRegistry, RunHandle};
use crate::storage::{Role, Storage};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// The error of a run whose agent was cut off: the UI offers to go on (`Feed.tsx`
/// knows this text).
pub const STOPPED: &str = "The agent stopped before it finished.";

/// Switches of one running thread, and its reply so far.
#[derive(Default)]
pub struct RunCtl {
    text: Mutex<String>,
    left: watch::Sender<bool>,
    held: std::sync::atomic::AtomicBool,
    cancelled: watch::Sender<bool>,
    ended: watch::Sender<bool>,
}

impl RunCtl {
    pub fn cancel(&self) {
        self.cancelled.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.cancelled.borrow()
    }

    /// Resolves when cancel was requested (also if it was requested earlier).
    pub async fn cancelled(&self) {
        // cannot fail: the sender lives as long as `self`
        let _ = self.cancelled.subscribe().wait_for(|c| *c).await;
    }

    /// The run goes on without this Octo.
    pub fn is_held(&self) -> bool {
        self.held.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn set_held(&self) {
        self.held.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// This Octo leaves the run to the next one: nothing more of it is stored here.
    pub fn leave(&self) {
        self.left.send_replace(true);
    }

    async fn left(&self) {
        let _ = self.left.subscribe().wait_for(|l| *l).await;
    }

    pub fn is_left(&self) -> bool {
        *self.left.borrow()
    }

    fn text(&self) -> MutexGuard<'_, String> {
        self.text.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The reply so far.
    pub fn reply(&self) -> String {
        self.text().clone()
    }

    /// The run is over: its outcome is stored and its thread is free.
    pub fn end(&self) {
        self.ended.send_replace(true);
    }

    /// Resolves once the run is over (also if it already is).
    pub async fn ended(&self) {
        let _ = self.ended.subscribe().wait_for(|e| *e).await;
    }
}

/// How long a process may linger after its terminal event before it is cancelled.
const EXIT_GRACE: Duration = Duration::from_secs(2);

/// Turns the raw process output of a CLI provider into agent events. After a terminal
/// event the process gets `EXIT_GRACE` to exit on its own, then `key` is cancelled. `past` is
/// what a held process said before this Octo came to it.
pub fn cli_events(
    kind: ProviderKind,
    past: Vec<Entry>,
    mut handle: RunHandle,
    registry: ProcessRegistry,
    key: String,
) -> mpsc::Receiver<AgentEvent> {
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        let mut finished = false;
        let mut past = past.into_iter();
        loop {
            let ev = match past.next() {
                Some(Entry::Out(l)) => ProcEvent::Line(l),
                Some(Entry::Note(text)) => {
                    if tx.send(AgentEvent::TextDelta { text }).await.is_err() {
                        return;
                    }
                    continue;
                }
                Some(_) => continue,
                None => match handle.events.recv().await {
                    Some(ev) => ev,
                    None => return,
                },
            };
            let events = match ev {
                ProcEvent::Line(l) => parse_line(kind, &l),
                ProcEvent::Exit { success, stderr } if !finished => {
                    let message = stderr.trim();
                    if !success || !message.is_empty() {
                        let message = if message.is_empty() {
                            "process exited with an error"
                        } else {
                            message
                        };
                        vec![AgentEvent::Error {
                            message: message.to_string(),
                        }]
                    } else {
                        vec![AgentEvent::Done]
                    }
                }
                ProcEvent::Exit { .. } => vec![],
                ProcEvent::Fault(message) if !finished => vec![AgentEvent::Error { message }],
                ProcEvent::Lost if !finished => vec![AgentEvent::Error {
                    message: STOPPED.into(),
                }],
                ProcEvent::Fault(_) | ProcEvent::Lost => vec![],
            };
            for e in events {
                finished |= matches!(e, AgentEvent::Done | AgentEvent::Error { .. });
                if tx.send(e).await.is_err() {
                    return;
                }
            }
            if finished {
                let drain = async { while handle.events.recv().await.is_some() {} };
                if tokio::time::timeout(EXIT_GRACE, drain).await.is_err() {
                    registry.cancel(&key);
                }
                return;
            }
        }
    });
    rx
}

/// Forwards events to the client and persists the outcome. A completion that races with
/// a cancel is dropped: cancel never reports done, and the partial text is kept.
/// Returns false when the run was left to the next Octo, which stores it instead.
pub async fn drive(
    store: &Store<'_>,
    ctl: &RunCtl,
    mut session_saved: bool,
    mut events: mpsc::Receiver<AgentEvent>,
    out: &mpsc::Sender<AgentEvent>,
) -> bool {
    let mut finished = false;
    let (storage, thread_id) = (store.storage, store.thread_id);
    // agy repeats a step's usage on each of its updates: written once per change
    let mut saved_use = None;
    while let Some(mut e) = events.recv().await {
        if finished {
            break;
        }
        if ctl.is_left() {
            // until the holder let go: an end of the events before that would stop the agent
            continue;
        }
        if matches!(e, AgentEvent::Done | AgentEvent::Error { .. }) && ctl.is_cancelled() {
            break;
        }
        match &e {
            AgentEvent::Session { id } if !session_saved => {
                match storage.set_external_session(thread_id, id) {
                    Ok(()) => session_saved = true,
                    Err(err) => eprintln!("octo: cannot save session id: {err}"),
                }
            }
            AgentEvent::TextDelta { text: t } => ctl.text().push_str(t),
            AgentEvent::Usage { used, limit } if saved_use != Some((*used, *limit)) => {
                saved_use = Some((*used, *limit));
                if let Err(err) = storage.set_context(thread_id, *used, *limit) {
                    eprintln!("octo: cannot save context use: {err}");
                }
            }
            AgentEvent::Done => {
                finished = true;
                if let Err(err) = store.persist(Role::Assistant, &ctl.reply()) {
                    e = save_failed(&err);
                }
            }
            AgentEvent::Error { message } => {
                finished = true;
                if message == STOPPED
                    && let Err(err) = store.persist(Role::Assistant, &ctl.reply())
                {
                    eprintln!("octo: cannot save the reply so far: {err}");
                }
                if let Err(err) = store.persist(Role::Error, message) {
                    eprintln!("octo: cannot save error message: {err}");
                }
            }
            _ => {}
        }
        forward(ctl, out, e).await;
    }
    if !finished && ctl.is_left() {
        return false;
    }
    if !finished && let Err(err) = store.persist(Role::Assistant, &ctl.reply()) {
        // cancelled (or the source vanished): keep what was streamed so far
        forward(ctl, out, save_failed(&err)).await;
    }
    true
}

/// A client that stopped reading must not hold up a cancelled run: what does not fit into
/// its queue then is dropped (the text is stored anyway).
async fn forward(ctl: &RunCtl, out: &mpsc::Sender<AgentEvent>, e: AgentEvent) {
    tokio::select! {
        biased;
        _ = out.send(e) => {}
        () = ctl.cancelled() => {}
        () = ctl.left() => {}
    }
}

fn save_failed(err: &rusqlite::Error) -> AgentEvent {
    AgentEvent::Error {
        message: format!("could not save the reply: {err}"),
    }
}

/// Where a run's outcome goes.
pub struct Store<'a> {
    pub storage: &'a Storage,
    pub thread_id: &'a str,
    /// Of a held run: Octo may die between storing its outcome and forgetting the run, and the
    /// next one goes through it again.
    pub run_id: Option<&'a str>,
}

impl Store<'_> {
    fn persist(&self, role: Role, content: &str) -> rusqlite::Result<()> {
        let content = content.trim_end();
        if content.is_empty() {
            return Ok(());
        }
        match self.run_id {
            Some(run) => {
                let id = format!("{run}-{}", role.as_str());
                self.storage.add_outcome(&id, self.thread_id, role, content)
            }
            None => self
                .storage
                .add_message(self.thread_id, role, content)
                .map(drop),
        }
    }
}
