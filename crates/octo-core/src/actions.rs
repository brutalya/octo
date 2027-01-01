//! Actions in a chat: what the model may call, the user's decision, and what was done.
use crate::approvals::{ApprovalBroker, summarize_input};
use crate::error::CoreError;
use crate::files::Files;
use crate::modules::{Action, BUILT_IN, Effect, Module, ModuleError, VERBS};
use crate::policy::ModelReader;
use crate::providers::AgentEvent;
use crate::storage::{Storage, Thread};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::mpsc;
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Mode {
    Ask,
    Auto,
    Off,
}

/// By module, the actions a chat may use and their modes. What is not named is off.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Tools(BTreeMap<String, BTreeMap<String, Mode>>);

impl Tools {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn check(&self) -> Result<(), CoreError> {
        for (module, modes) in &self.0 {
            if !BUILT_IN.iter().any(|t| t.key == module) {
                return Err(CoreError::Invalid("there is no such module"));
            }
            if modes.keys().any(|v| !VERBS.contains(&v.as_str())) {
                return Err(CoreError::Invalid("there is no such action"));
            }
        }
        Ok(())
    }

    fn mode(&self, module: &str, verb: &str) -> Mode {
        let mode = self.0.get(module).and_then(|m| m.get(verb));
        mode.copied().unwrap_or(Mode::Off)
    }

    /// Takes over the modes named in `change`; the others stay.
    pub(crate) fn merge(&mut self, change: &Self) {
        for (module, modes) in &change.0 {
            let mine = self.0.entry(module.clone()).or_default();
            mine.extend(modes.iter().map(|(verb, mode)| (verb.clone(), *mode)));
            mine.retain(|_, mode| *mode != Mode::Off);
        }
        self.0.retain(|_, modes| !modes.is_empty());
    }
}

/// How it was decided whether a call is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Decision {
    /// The action's mode is Auto.
    Auto,
    Allowed,
    Denied,
    /// Not available in this chat.
    Refused,
}

impl Decision {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Decision::Auto => "auto",
            Decision::Allowed => "allowed",
            Decision::Denied => "denied",
            Decision::Refused => "refused",
        }
    }
    pub(crate) fn parse(s: &str) -> Option<Self> {
        [
            Decision::Auto,
            Decision::Allowed,
            Decision::Denied,
            Decision::Refused,
        ]
        .into_iter()
        .find(|d| d.as_str() == s)
    }
}

/// One use of an action in a chat.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct Call {
    pub id: String,
    pub action: String,
    #[ts(type = "unknown")]
    pub input: Value,
    pub decision: Decision,
    /// `None`: Octo stopped before the action ended.
    #[ts(type = "unknown")]
    pub result: Option<Value>,
    #[ts(type = "number")]
    pub created_at: i64,
}

/// Earlier changes a model is reminded of.
const MAX_DONE: usize = 20;

/// The actions of one run of a chat.
pub(crate) struct Actions {
    files: Arc<Files>,
    storage: Arc<Storage>,
    broker: ApprovalBroker,
    thread: Thread,
    url: String,
    modules: Vec<(&'static str, Arc<Module>)>,
}

impl Actions {
    /// Opens the folders of the chat's modules in the chat's space. `url`: the model's address.
    pub(crate) fn open(
        files: Arc<Files>,
        storage: Arc<Storage>,
        broker: ApprovalBroker,
        thread: Thread,
        url: String,
    ) -> Result<Self, ModuleError> {
        let modules = BUILT_IN
            .iter()
            .filter(|t| thread.tools.0.contains_key(t.key))
            .map(|t| Ok((t.key, Arc::new(Module::open(&files, thread.space, t)?))))
            .collect::<Result<_, ModuleError>>()?;
        Ok(Self {
            files,
            storage,
            broker,
            thread,
            url,
            modules,
        })
    }

    /// What the model is told about the modules, and what it did in this chat: the history has
    /// only texts, and a turn that broke off after an action has none.
    pub(crate) fn instructions(&self) -> String {
        let mut all: Vec<String> = self
            .modules
            .iter()
            .map(|(_, m)| m.instructions().trim().to_string())
            .collect();
        let done = self.done();
        if !done.is_empty() {
            all.push(format!(
                "Already done in this chat, do not repeat it:\n{}",
                done.join("\n")
            ));
        }
        all.join("\n\n")
    }

    /// The latest changes made in this chat, one line each, oldest first.
    fn done(&self) -> Vec<String> {
        let calls = self
            .storage
            .list_calls(&self.thread.id)
            .unwrap_or_else(|e| {
                eprintln!("octo: cannot read the actions of a chat: {e}");
                vec![]
            });
        let made = |c: &Call| {
            let changes = self
                .find(&c.action)
                .is_some_and(|(_, _, a)| a.effect == Effect::Record);
            let done = matches!(c.decision, Decision::Auto | Decision::Allowed);
            let result = c.result.as_ref().filter(|r| r.get("error").is_none())?;
            (changes && done).then(|| format!("- {}: {result}", c.action))
        };
        let mut lines: Vec<_> = calls.iter().rev().filter_map(made).take(MAX_DONE).collect();
        lines.reverse();
        lines
    }

    /// The actions as an OpenAI-compatible API takes them.
    pub(crate) fn offered(&self) -> Vec<Value> {
        let all = self
            .modules
            .iter()
            .flat_map(|(key, m)| m.actions().into_iter().map(move |a| (key, a)));
        all.filter(|(key, a)| self.thread.tools.mode(key, a.verb) != Mode::Off)
            .map(|(_, a)| {
                json!({"type": "function", "function": {
                    "name": a.name, "description": a.description, "parameters": a.input,
                }})
            })
            .collect()
    }

    fn find(&self, name: &str) -> Option<(&'static str, Arc<Module>, Action)> {
        self.modules.iter().find_map(|(key, m)| {
            let a = m.actions().into_iter().find(|a| a.name == name)?;
            Some((*key, m.clone(), a))
        })
    }

    /// The mode as the user has it now: it may have changed since the run began.
    fn mode(&self, key: &str, action: &Action) -> Mode {
        match self.storage.get_thread(&self.thread.id) {
            Ok(Some(t)) => t.tools.mode(key, action.verb),
            _ => Mode::Off,
        }
    }

    /// Does one call of the model, after asking the user if its mode says so. The answer is for
    /// the model, whatever happens.
    pub(crate) async fn call(
        &self,
        name: &str,
        arguments: &str,
        events: &mpsc::Sender<AgentEvent>,
    ) -> Value {
        const FAILED: &str = "this could not be done";
        const REFUSED: &str = "this action is not available in this chat";
        let given = if arguments.trim().is_empty() {
            Ok(json!({}))
        } else {
            serde_json::from_str::<Value>(arguments)
        };
        let Ok(input) = given else {
            return error("the arguments are not valid JSON");
        };
        let refused = || {
            let e = error(REFUSED);
            self.record(name, &input, Decision::Refused, Some(&e));
            e
        };
        let Some((key, module, action)) = self.find(name) else {
            return refused();
        };
        let decision = match self.mode(key, &action) {
            Mode::Off => return refused(),
            Mode::Auto => Decision::Auto,
            Mode::Ask => {
                // nobody should be asked about what cannot be done
                let shown = {
                    let (module, name, input) = (module.clone(), name.to_string(), input.clone());
                    self.with_files(move |files, reader| module.shown(files, reader, &name, &input))
                };
                let shown = match shown.await {
                    Some(Ok(s)) => s,
                    Some(Err(e)) => return error(&told(&e)),
                    None => return error(FAILED),
                };
                let request = self
                    .broker
                    .request_titled(&self.thread.id, name, None, &shown);
                let allow = self.broker.ask(&self.thread.id, request, events).await;
                if allow != Some(true) {
                    let e = error("the user refused this action");
                    if allow.is_some() {
                        self.record(name, &input, Decision::Denied, Some(&e));
                    }
                    return e;
                }
                if self.mode(key, &action) == Mode::Off {
                    return refused();
                }
                Decision::Allowed
            }
        };
        let _ = events
            .send(AgentEvent::Tool {
                name: name.into(),
                summary: summarize_input("", &input),
            })
            .await;
        // stored before it is done: a change is never without its trace
        let Some(id) = self.record(name, &input, decision, None) else {
            return error(FAILED);
        };
        let (storage, name) = (self.storage.clone(), name.to_string());
        // goes on to its end when the run is stopped, so its result is stored here
        let done = self.with_files(move |files, reader| {
            let out = module
                .call(files, reader, &name, &input)
                .unwrap_or_else(|e| error(&told(&e)));
            if let Err(e) = storage.end_call(&id, &out) {
                eprintln!("octo: cannot save the result of an action: {e}");
            }
            out
        });
        done.await.unwrap_or_else(|| error(FAILED))
    }

    /// Runs `f` where it may wait for the disk, with this chat's model as the reader.
    async fn with_files<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Files, &ModelReader) -> T + Send + 'static,
    ) -> Option<T> {
        let (files, url) = (self.files.clone(), self.url.clone());
        let (space, provider) = (self.thread.space, self.thread.provider);
        let run = move || {
            let url = &url;
            f(
                &files,
                &ModelReader {
                    space,
                    provider,
                    url,
                },
            )
        };
        tokio::task::spawn_blocking(run).await.ok()
    }

    fn record(
        &self,
        action: &str,
        input: &Value,
        decision: Decision,
        result: Option<&Value>,
    ) -> Option<String> {
        self.storage
            .add_call(&self.thread.id, action, input, decision, result)
            .map_err(|e| eprintln!("octo: cannot save an action: {e}"))
            .ok()
    }
}

fn error(message: &str) -> Value {
    json!({"error": message})
}

/// What the model is told of a failure: nothing about this device.
fn told(e: &ModuleError) -> String {
    match e {
        ModuleError::Files(e) => {
            eprintln!("octo: a module cannot use its files: {e}");
            "the records cannot be used right now".into()
        }
        e => e.to_string(),
    }
}
