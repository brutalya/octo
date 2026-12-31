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

impl Effect {
    fn default_mode(self) -> Mode {
        match self {
            Effect::Read => Mode::Auto,
            Effect::Record => Mode::Ask,
        }
    }
}

/// The modules a chat may use, and for each the actions whose mode is not the default one.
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

    fn mode(&self, module: &str, action: &Action) -> Mode {
        match self.0.get(module) {
            Some(m) => m
                .get(action.verb)
                .copied()
                .unwrap_or(action.effect.default_mode()),
            None => Mode::Off,
        }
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

    /// What the model is told about the modules.
    pub(crate) fn instructions(&self) -> String {
        let all: Vec<_> = self
            .modules
            .iter()
            .map(|(_, m)| m.instructions().trim())
            .collect();
        all.join("\n\n")
    }

    /// The actions as an OpenAI-compatible API takes them.
    pub(crate) fn offered(&self) -> Vec<Value> {
        let all = self
            .modules
            .iter()
            .flat_map(|(key, m)| m.actions().into_iter().map(move |a| (key, a)));
        all.filter(|(key, a)| self.thread.tools.mode(key, a) != Mode::Off)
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
            Ok(Some(t)) => t.tools.mode(key, action),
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
                if let Err(e) = module.check(name, &input) {
                    return error(&told(&e));
                }
                let request = self
                    .broker
                    .request_titled(&self.thread.id, name, None, &input);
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
            return error("this could not be done");
        };
        let (files, storage) = (self.files.clone(), self.storage.clone());
        let (thread, url, name) = (self.thread.clone(), self.url.clone(), name.to_string());
        // goes on to its end when the run is stopped, so its result is stored here
        let done = tokio::task::spawn_blocking(move || {
            let reader = ModelReader {
                space: thread.space,
                provider: thread.provider,
                url: &url,
            };
            let out = module
                .call(&files, &reader, &name, &input)
                .unwrap_or_else(|e| error(&told(&e)));
            if let Err(e) = storage.end_call(&id, &out) {
                eprintln!("octo: cannot save the result of an action: {e}");
            }
            out
        });
        done.await
            .unwrap_or_else(|_| error("this could not be done"))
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
