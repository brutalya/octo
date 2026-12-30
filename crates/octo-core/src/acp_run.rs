//! One turn of Antigravity in `confirm` mode: `agy acp` under the `ProcessRegistry`, driven
//! over ACP. Tool permission requests go to the `ApprovalBroker` (UI card, timeout, cancel);
//! anything not explicitly allowed is answered as rejected.
use crate::approvals::ApprovalBroker;
use crate::held::Entry;
use crate::providers::AgentEvent;
use crate::providers::acp::{self, Incoming};
use crate::registry::{Limits, ProcEvent, ProcessRegistry, RunHandle};
use crate::run::STOPPED;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;

/// What one turn sends over the protocol. Kept with a held run, for the Octo that takes it over.
#[derive(Clone, Serialize, Deserialize)]
pub struct AcpTurn {
    pub prompt: String,
    /// The agy conversation to continue (`session/load`); a new one otherwise.
    pub session: Option<String>,
    pub cwd: PathBuf,
    pub model: Option<String>,
}

/// How long the process may linger after the turn ended before it is cancelled.
const EXIT_GRACE: Duration = Duration::from_secs(2);

/// Upper bound on waiting for a cancelled process to be reaped (SIGTERM grace + SIGKILL).
const REAP_WAIT: Duration = Duration::from_secs(5);

/// One ACP message per line: a longer line (or an agent that stops reading its stdin)
/// ends the run, which denies every open request.
pub const LIMITS: Limits = Limits {
    max_line: 4 * 1024 * 1024,
    write_timeout: Duration::from_secs(30),
};

const INIT: u64 = 1;
const SESSION: u64 = 2;
const MODEL: u64 = 3;
const PROMPT: u64 = 4;

/// What tells one message of ours from another: its id, and whether it is a request.
fn message_key(line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line).ok()?;
    let id = v.get("id")?;
    Some(format!("{} {id}", v.get("method").is_some()))
}

/// Runs the turn with a process of the registry (an `agy acp` command line) that runs under
/// `key`. `past` is what was said before this Octo came to it: the turn is gone through again,
/// without writing or asking again what was written or answered then.
pub fn start(
    registry: &ProcessRegistry,
    broker: ApprovalBroker,
    key: &str,
    past: Vec<Entry>,
    handle: RunHandle,
    stdin: mpsc::Sender<String>,
    turn: AcpTurn,
) -> mpsc::Receiver<AgentEvent> {
    let (tx, rx) = mpsc::channel(64);
    let mut driver = Driver {
        broker,
        thread: key.to_string(),
        stdin: Some(stdin),
        out: tx,
        turn,
        session: None,
        prompting: false,
        pending: HashMap::new(),
        registry: registry.clone(),
        written: past
            .iter()
            .filter_map(|e| match e {
                Entry::In(l) => message_key(l),
                _ => None,
            })
            .collect(),
    };
    let registry = registry.clone();
    let key = key.to_string();
    tokio::spawn(async move {
        let mut events = handle.events;
        let finished = driver.run(past, &mut events).await;
        driver.forget_pending().await;
        // close stdin: agy ends; a process that does not is cancelled. The event stream
        // stays open until then, so the thread is not free while the process still runs.
        let out = driver.out.clone();
        drop(driver);
        if finished {
            let drain = async { while events.recv().await.is_some() {} };
            if tokio::time::timeout(EXIT_GRACE, drain).await.is_err() {
                registry.cancel(&key);
            }
        } else {
            registry.cancel(&key);
        }
        // the registry closes the events once the process is reaped
        let reaped = async { while events.recv().await.is_some() {} };
        let _ = tokio::time::timeout(REAP_WAIT, reaped).await;
        drop(out);
    });
    rx
}

/// An open permission request of the agent.
struct Open {
    rpc_id: Value,
    options: Value,
    summary: String,
}

struct Driver {
    broker: ApprovalBroker,
    thread: String,
    stdin: Option<mpsc::Sender<String>>,
    out: mpsc::Sender<AgentEvent>,
    turn: AcpTurn,
    session: Option<String>,
    /// Updates are shown only once the prompt was sent (not the replay of `session/load`).
    prompting: bool,
    /// Broker approval id -> request.
    pending: HashMap<String, Open>,
    registry: ProcessRegistry,
    /// Keys of the messages an earlier Octo wrote, until the turn comes past them.
    written: Vec<String>,
}

/// What the loop does after a step.
enum Step {
    Continue,
    /// A terminal event was sent.
    Finished,
    /// The client went away or the run was cancelled.
    Stop,
}

impl Driver {
    /// Returns true if the turn ended with a terminal event.
    async fn run(&mut self, past: Vec<Entry>, events: &mut mpsc::Receiver<ProcEvent>) -> bool {
        let (decide_tx, mut decisions) = mpsc::channel::<(String, Option<bool>)>(16);
        self.write(acp::initialize(INIT)).await;
        for e in past {
            let step = match e {
                Entry::Out(l) => self.on_line(&l, &decide_tx).await,
                Entry::Note(text) => self.emit(AgentEvent::TextDelta { text }).await,
                _ => Step::Continue,
            };
            match step {
                Step::Continue => {}
                Step::Finished => return true,
                Step::Stop => return false,
            }
        }
        loop {
            let step = tokio::select! {
                ev = events.recv() => match ev {
                    Some(ProcEvent::Line(l)) => self.on_line(&l, &decide_tx).await,
                    Some(ProcEvent::Exit { stderr, .. }) => {
                        let msg = stderr.trim();
                        let msg = if msg.is_empty() { "agy exited before the reply" } else { msg };
                        self.finish(AgentEvent::Error { message: msg.to_string() }).await
                    }
                    Some(ProcEvent::Fault(m)) => {
                        let message = format!("agy was stopped: {m}");
                        self.finish(AgentEvent::Error { message }).await
                    }
                    Some(ProcEvent::Lost) => {
                        self.finish(AgentEvent::Error { message: STOPPED.into() }).await
                    }
                    None => Step::Stop,
                },
                Some((id, decision)) = decisions.recv() => self.on_decision(&id, decision).await,
                () = self.out.closed() => Step::Stop,
            };
            match step {
                Step::Continue => {}
                Step::Finished => return true,
                Step::Stop => return false,
            }
        }
    }

    /// Whether an earlier Octo wrote this message; true once per message.
    fn was_written(&mut self, line: &str) -> bool {
        if self.written.is_empty() {
            return false;
        }
        let key = message_key(line);
        match self.written.iter().position(|w| Some(w) == key.as_ref()) {
            Some(i) => {
                self.written.remove(i);
                true
            }
            None => false,
        }
    }

    async fn write(&mut self, line: String) {
        if self.was_written(&line) {
            return;
        }
        if let Some(s) = &self.stdin {
            // a process that is gone shows up as Exit (or Fault) on the event side; a stuck
            // write is bounded by `LIMITS.write_timeout`, after which the queue is dropped
            let _ = s.send(line).await;
        }
    }

    async fn emit(&self, e: AgentEvent) -> Step {
        if self.out.send(e).await.is_err() {
            Step::Stop
        } else {
            Step::Continue
        }
    }

    /// Clears the open requests, then sends the terminal event.
    async fn finish(&mut self, e: AgentEvent) -> Step {
        self.forget_pending().await;
        match self.emit(e).await {
            Step::Continue => Step::Finished,
            s => s,
        }
    }

    async fn forget_pending(&mut self) {
        for (id, _) in std::mem::take(&mut self.pending) {
            self.broker.forget(&self.thread, &id);
            let _ = self.out.send(AgentEvent::ApprovalDone { id }).await;
        }
    }

    async fn on_line(&mut self, line: &str, decide: &mpsc::Sender<(String, Option<bool>)>) -> Step {
        match acp::classify(line) {
            Incoming::Response { id, result } => self.on_response(id, result).await,
            Incoming::Update(u) if self.prompting => {
                for e in acp::update_events(&u) {
                    if let Step::Stop = self.emit(e).await {
                        return Step::Stop;
                    }
                }
                Step::Continue
            }
            Incoming::Update(_) | Incoming::Ignored => Step::Continue,
            Incoming::Permission {
                id,
                tool,
                title,
                input,
                options,
            } => {
                if !self.prompting {
                    self.write(acp::permission_reply(&id, None)).await;
                    return Step::Continue;
                }
                self.ask(id, &tool, title.as_deref(), &input, options, decide)
                    .await
            }
            Incoming::Request { id } => {
                self.write(acp::method_not_found(&id)).await;
                Step::Continue
            }
        }
    }

    async fn ask(
        &mut self,
        rpc_id: Value,
        tool: &str,
        title: Option<&str>,
        input: &Value,
        options: Value,
        decide: &mpsc::Sender<(String, Option<bool>)>,
    ) -> Step {
        if self.was_written(&acp::permission_reply(&rpc_id, None)) {
            return Step::Continue;
        }
        let (p, rx) = self.broker.request_titled(&self.thread, tool, title, input);
        self.pending.insert(
            p.id.clone(),
            Open {
                rpc_id,
                options,
                summary: p.summary.clone(),
            },
        );
        let decide = decide.clone();
        let id = p.id.clone();
        // None: ended without a decision (Stop, run end), answered as cancelled
        tokio::spawn(async move {
            let _ = decide.send((id, rx.await.ok())).await;
        });
        self.emit(AgentEvent::Approval {
            id: p.id,
            tool: p.tool,
            summary: p.summary,
            detail: p.detail,
        })
        .await
    }

    async fn on_decision(&mut self, id: &str, decision: Option<bool>) -> Step {
        let Some(open) = self.pending.remove(id) else {
            return Step::Continue;
        };
        let Some(allow) = decision else {
            self.write(acp::permission_reply(&open.rpc_id, None)).await;
            return self.emit(AgentEvent::ApprovalDone { id: id.into() }).await;
        };
        let option = acp::pick_option(&open.options, allow);
        // an allow without a one-time option is answered as cancelled: not allowed
        let allowed = allow && option.is_some();
        self.write(acp::permission_reply(&open.rpc_id, option.as_deref()))
            .await;
        if let Step::Stop = self.emit(AgentEvent::ApprovalDone { id: id.into() }).await {
            return Step::Stop;
        }
        let word = if allowed { "Allowed" } else { "Denied" };
        let text = format!("\n\n> {word}: {}\n\n", open.summary);
        self.registry.note(&self.thread, &text);
        self.emit(AgentEvent::TextDelta { text }).await
    }

    async fn on_response(&mut self, id: u64, result: Result<Value, String>) -> Step {
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                let message = match id {
                    MODEL => format!("cannot use model: {e}"),
                    _ => e,
                };
                return self.finish(AgentEvent::Error { message }).await;
            }
        };
        match id {
            INIT => {
                let line = match self.turn.session.as_deref() {
                    Some(s) => acp::session_load(SESSION, s, &self.turn.cwd),
                    None => acp::session_new(SESSION, &self.turn.cwd),
                };
                self.write(line).await;
                Step::Continue
            }
            SESSION => self.on_session(&value).await,
            MODEL => self.send_prompt().await,
            PROMPT => self.finish(AgentEvent::Done).await,
            _ => Step::Continue,
        }
    }

    async fn on_session(&mut self, value: &Value) -> Step {
        if let Some(s) = self.turn.session.clone() {
            self.session = Some(s);
        } else {
            let Some(s) = value["sessionId"].as_str().filter(|s| !s.is_empty()) else {
                let message = "agy did not return a session id".to_string();
                return self.finish(AgentEvent::Error { message }).await;
            };
            self.session = Some(s.to_string());
            if let Step::Stop = self.emit(AgentEvent::Session { id: s.into() }).await {
                return Step::Stop;
            }
        }
        match (self.session.clone(), self.turn.model.clone()) {
            (Some(s), Some(m)) => {
                self.write(acp::set_model(MODEL, &s, &m)).await;
                Step::Continue
            }
            _ => self.send_prompt().await,
        }
    }

    async fn send_prompt(&mut self) -> Step {
        let Some(s) = self.session.clone() else {
            return Step::Continue;
        };
        self.prompting = true;
        self.write(acp::prompt(PROMPT, &s, &self.turn.prompt)).await;
        Step::Continue
    }
}
