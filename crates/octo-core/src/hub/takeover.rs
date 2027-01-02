//! Runs that outlive this Octo (see `held`): their folders, leaving them to the next Octo, and
//! taking them over from the last one.
use super::{Hub, RunApproval, RunEnd};
use crate::acp_run::{self, AcpTurn};
use crate::error::CoreError;
use crate::fsutil::create_new_private;
use crate::held::Hold;
use crate::registry::{Limits, RunHandle};
use crate::run::{RunCtl, cli_events};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::mpsc;

/// The folder with one folder per held run, under the data folder.
const RUNS: &str = "runs";
/// What Octo has to know to take a run over. The run is over once this is gone.
const RECORD: &str = "run.json";
/// How long `hand_over` and `end` wait for the runs.
const SETTLE: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
struct Record {
    thread: String,
    /// The secret of the approval address in the agent's arguments.
    token: Option<String>,
    /// Antigravity in `confirm` mode.
    turn: Option<AcpTurn>,
}

/// The folder of a held run.
pub(super) struct RunDir(PathBuf);

impl RunDir {
    fn new(data_dir: &Path, record: &Record) -> Result<Self, CoreError> {
        let dir = data_dir.join(RUNS).join(uuid::Uuid::new_v4().to_string());
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&dir)?;
        let dir = Self(dir);
        let written = create_new_private(&dir.0.join(RECORD))
            .and_then(|mut f| f.write_all(&serde_json::to_vec(record)?));
        if let Err(e) = written {
            dir.remove();
            return Err(e.into());
        }
        Ok(dir)
    }

    /// The same for every Octo that comes to this run.
    pub(super) fn id(&self) -> Option<String> {
        Some(self.0.file_name()?.to_str()?.to_string())
    }

    fn record(&self) -> Option<Record> {
        serde_json::from_slice(&std::fs::read(self.0.join(RECORD)).ok()?).ok()
    }

    /// The outcome is stored. What is left here (Windows keeps files that the holder still has
    /// open) goes at the next start.
    pub(super) fn remove(&self) {
        let _ = std::fs::remove_file(self.0.join(RECORD));
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) type Launched = (mpsc::Receiver<crate::providers::AgentEvent>, Option<RunDir>);

/// A run that was handed over to the next Octo.
pub(super) struct Left {
    pub(super) reply: String,
    /// The user stopped it since: it ends if this Octo takes it back.
    pub(super) stopped: bool,
}

impl Hub {
    /// Starts a CLI agent with a holder of its own, or as a child of this process when Octo has
    /// no holder. `input`: written once; `None` for an ACP turn.
    pub(super) async fn launch_cli(
        &self,
        thread: &crate::storage::Thread,
        command: Command,
        input: Option<String>,
        turn: Option<AcpTurn>,
        token: Option<&str>,
    ) -> Result<Launched, CoreError> {
        let limits = match &turn {
            Some(_) => acp_run::LIMITS,
            None => Limits {
                max_line: usize::MAX,
                ..Limits::default()
            },
        };
        let key = thread.id.as_str();
        let (run, stdin, dir) = match &self.config.holder {
            Some(program) => {
                let record = Record {
                    thread: thread.id.clone(),
                    token: token.map(String::from),
                    turn: turn.clone(),
                };
                let dir = RunDir::new(&self.config.data_dir, &record)?;
                let hold = Hold {
                    program,
                    dir: &dir.0,
                    api: self.config.local_api,
                };
                let held = self.registry.spawn_held(key, command, input, limits, &hold);
                match held.await {
                    Ok((run, stdin)) => (run, stdin, Some(dir)),
                    Err(e) => {
                        dir.remove();
                        return Err(e);
                    }
                }
            }
            None => match input {
                Some(text) => {
                    let run = self.registry.spawn(key, command, text)?;
                    (run, mpsc::channel(1).0, None)
                }
                None => {
                    let (run, stdin) =
                        self.registry.spawn_interactive_with(key, command, limits)?;
                    (run, stdin, None)
                }
            },
        };
        Ok((self.events(thread, vec![], run, stdin, turn), dir))
    }

    fn events(
        &self,
        thread: &crate::storage::Thread,
        past: Vec<crate::held::Entry>,
        run: RunHandle,
        stdin: mpsc::Sender<String>,
        turn: Option<AcpTurn>,
    ) -> mpsc::Receiver<crate::providers::AgentEvent> {
        match turn {
            Some(turn) => acp_run::start(
                &self.registry,
                self.approvals.clone_handle(),
                &thread.id,
                past,
                run,
                stdin,
                turn,
            ),
            None => cli_events(
                thread.provider,
                past,
                run,
                self.registry.clone(),
                thread.id.clone(),
            ),
        }
    }

    /// Takes over the runs an earlier Octo left, also those that ended since. Called once,
    /// before anything can ask for a thread.
    pub async fn take_over(&self) {
        let Ok(dirs) = std::fs::read_dir(self.config.data_dir.join(RUNS)) else {
            return;
        };
        for dir in dirs.flatten() {
            let dir = RunDir(dir.path());
            let Some(record) = dir.record() else {
                dir.remove();
                continue;
            };
            if let Err(e) = self.take(dir, record).await {
                eprintln!("octo: cannot take over a run: {e}");
            }
        }
    }

    async fn take(&self, dir: RunDir, record: Record) -> Result<(), CoreError> {
        let id = record.thread;
        let api = self.config.local_api;
        let Some(thread) = self.storage.get_thread(&id)? else {
            // its chat is gone, so nobody can read or stop it
            if let Ok(run) = self.registry.attach(&id, &dir.0, api).await {
                self.registry.cancel(&id);
                let mut events = run.run.events;
                while events.recv().await.is_some() {}
            }
            dir.remove();
            return Ok(());
        };
        let ctl = Arc::new(RunCtl::default());
        {
            let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
            if runs.contains_key(&id) {
                return Err(CoreError::Busy);
            }
            runs.insert(id.clone(), ctl.clone());
        }
        // known before the holder passes a question on
        let injected = record.token.as_ref().map(|token| {
            let (events, rx) = mpsc::channel(16);
            let approval = RunApproval {
                thread: id.clone(),
                events,
            };
            self.run_tokens
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(token.clone(), approval);
            rx
        });
        let run = match self.registry.attach(&id, &dir.0, api).await {
            Ok(run) => run,
            Err(e) => {
                self.forget_run(&id, record.token.as_deref());
                ctl.end();
                return Err(e);
            }
        };
        if ctl.is_cancelled() {
            // stopped while this Octo was not connected yet (`take_back`)
            self.registry.cancel(&id);
        }
        let events = self.events(&thread, run.past, run.run, run.stdin, record.turn);
        let end = RunEnd {
            token: record.token,
            dir: Some(dir),
        };
        // nobody streams it: clients follow the run by asking
        drop(self.watch(&thread, ctl, events, injected, end));
        Ok(())
    }

    /// Leaves the running agents to the next Octo, which is about to start; no new run starts
    /// here from now on. False, and nothing changes, while a reply comes that only this Octo
    /// can receive (Ollama, OpenRouter, or an agent without a holder).
    pub async fn hand_over(&self) -> bool {
        self.leaving
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let runs = self.all_runs();
        if runs.iter().any(|(_, ctl)| !ctl.is_held()) {
            self.stay();
            return false;
        }
        *self.left.lock().unwrap_or_else(|e| e.into_inner()) = runs
            .iter()
            .map(|(id, ctl)| {
                let left = Left {
                    reply: ctl.reply(),
                    stopped: false,
                };
                (id.clone(), left)
            })
            .collect();
        for (id, ctl) in &runs {
            ctl.leave();
            self.registry.leave(id);
        }
        settled(&runs).await;
        true
    }

    /// The provider of a reply that only this Octo can receive, if one comes now.
    pub fn answers_here(&self) -> Option<crate::providers::ProviderKind> {
        let runs = self.all_runs();
        let (id, _) = runs.iter().find(|(_, ctl)| !ctl.is_held())?;
        self.storage.get_thread(id).ok()?.map(|t| t.provider)
    }

    /// How many agents work now that would go on without this Octo.
    pub fn agents_at_work(&self) -> usize {
        self.all_runs().iter().filter(|(_, c)| c.is_held()).count()
    }

    /// The next Octo did not come: runs start here again, and those left are taken back.
    pub async fn take_back(&self) {
        self.take_over().await;
        let left = std::mem::take(&mut *self.left.lock().unwrap_or_else(|e| e.into_inner()));
        for (id, _) in left.iter().filter(|(_, l)| l.stopped) {
            self.cancel(id);
        }
        self.stay();
    }

    fn stay(&self) {
        self.leaving
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Ends every run and waits until their agents are gone and their replies are stored.
    pub async fn end(&self) {
        // a device of the network may still ask for one
        self.leaving
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let runs = self.all_runs();
        self.shutdown();
        settled(&runs).await;
    }

    fn all_runs(&self) -> Vec<(String, Arc<RunCtl>)> {
        let runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        runs.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

async fn settled(runs: &[(String, Arc<RunCtl>)]) {
    let all = async {
        for (_, ctl) in runs {
            ctl.ended().await;
        }
    };
    if tokio::time::timeout(SETTLE, all).await.is_err() {
        eprintln!("octo: some runs did not end in time");
    }
}
