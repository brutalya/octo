//! Client of an OpenAI-compatible API: OpenRouter and the APIs of the settings.
use super::lines::{Pumped, pump};
use super::{
    AgentEvent, ChatMessage, ImageData, ModelInfo, b64, chat_body, join_url, last_message,
};
use crate::apis::Endpoint;
use crate::error::CoreError;
use serde_json::Value;
use std::time::Duration;
use tokio::sync::mpsc;

/// True for a data line that carries a `finish_reason`: the model finished, even if the
/// gateway then closes the stream without `[DONE]`.
fn is_finish(line: &str) -> bool {
    let Some(data) = line.strip_prefix("data:") else {
        return false;
    };
    serde_json::from_str::<Value>(data.trim())
        .is_ok_and(|v| v["choices"][0]["finish_reason"].as_str().is_some())
}

/// One SSE line of `/chat/completions`. Comments (`: ...`) and other fields are ignored.
pub fn parse_line(line: &str) -> Vec<AgentEvent> {
    let Some(data) = line.strip_prefix("data:") else {
        return vec![];
    };
    let data = data.trim();
    if data == "[DONE]" {
        return vec![AgentEvent::Done];
    }
    let Ok(v) = serde_json::from_str::<Value>(data) else {
        return vec![];
    };
    if !v["error"].is_null() {
        let message = v["error"]["message"].as_str().unwrap_or("error");
        return vec![AgentEvent::Error {
            message: message.into(),
        }];
    }
    let mut out: Vec<AgentEvent> = v["choices"][0]["delta"]["content"]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(|text| AgentEvent::TextDelta { text: text.into() })
        .into_iter()
        .collect();
    // the last chunk, with `stream_options.include_usage`: the next turn sends both
    if let Some(prompt) = v["usage"]["prompt_tokens"].as_u64() {
        let used = prompt + v["usage"]["completion_tokens"].as_u64().unwrap_or(0);
        out.push(AgentEvent::Usage { used, limit: None });
    }
    out
}

pub fn parse_models(body: &str) -> Vec<ModelInfo> {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return vec![];
    };
    v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m["id"].as_str()?;
            Some(ModelInfo {
                id: id.into(),
                name: m["name"].as_str().unwrap_or(id).into(),
                efforts: vec![],
                context: m["context_length"].as_u64(),
            })
        })
        .collect()
}

/// Message for a non-2xx response; never includes request headers.
pub fn error_message(status: u16, body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| format!("HTTP {status}"))
}

pub(crate) async fn models(
    http: &reqwest::Client,
    at: &Endpoint,
) -> Result<Vec<ModelInfo>, CoreError> {
    let mut req = http
        .get(join_url(&at.url, "/models"))
        .timeout(Duration::from_secs(15));
    if let Some(k) = &at.key {
        req = req.bearer_auth(k);
    }
    let resp = req
        .send()
        .await
        .map_err(|_| CoreError::Upstream(format!("cannot reach {}", at.name)))?;
    let ok = resp.status().is_success();
    let code = resp.status().as_u16();
    let body = resp
        .text()
        .await
        .map_err(|e| CoreError::Upstream(e.without_url().to_string()))?;
    if !ok {
        return Err(CoreError::Upstream(error_message(code, &body)));
    }
    let list = serde_json::from_str::<Value>(&body).is_ok_and(|v| v["data"].is_array());
    if !list {
        return Err(CoreError::Upstream(format!(
            "{} sent no list of models; is the address complete (often it ends in /v1)?",
            at.name
        )));
    }
    Ok(parse_models(&body))
}

/// Request body; with images the last message becomes `[text, image_url...]` content parts.
pub fn body(model: &str, history: &[ChatMessage], images: &[ImageData]) -> Value {
    let mut body = chat_body(model, history);
    body["stream_options"] = serde_json::json!({"include_usage": true});
    if !images.is_empty()
        && let Some(m) = last_message(&mut body)
    {
        let mut parts = vec![serde_json::json!({"type": "text", "text": m["content"]})];
        for i in images {
            let url = format!("data:{};base64,{}", i.mime, b64(&i.data));
            parts.push(serde_json::json!({"type": "image_url", "image_url": {"url": url}}));
        }
        m["content"] = Value::Array(parts);
    }
    body
}

/// A call the model makes.
#[derive(Debug, Default)]
pub(crate) struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// The calls of an answer, put together from its pieces.
#[derive(Debug, Default)]
pub(crate) struct Calls(Vec<(Option<u64>, ToolCall)>);

impl Calls {
    fn take(&mut self, line: &str) {
        let Some(data) = line.strip_prefix("data:") else {
            return;
        };
        let Ok(v) = serde_json::from_str::<Value>(data.trim()) else {
            return;
        };
        let pieces = v["choices"][0]["delta"]["tool_calls"].as_array();
        for p in pieces.into_iter().flatten() {
            let index = p["index"].as_u64();
            let id = p["id"].as_str().filter(|i| !i.is_empty());
            // some servers number nothing: then an id begins a new call
            let known = match index {
                Some(_) => self.0.iter().position(|(i, _)| *i == index),
                None if id.is_none() => self.0.len().checked_sub(1),
                None => None,
            };
            let at = known.unwrap_or_else(|| {
                self.0.push((index, ToolCall::default()));
                self.0.len() - 1
            });
            let c = &mut self.0[at].1;
            if let Some(id) = id {
                c.id = id.into();
            }
            let f = &p["function"];
            if let Some(n) = f["name"].as_str().filter(|n| !n.is_empty()) {
                c.name = n.into();
            }
            match &f["arguments"] {
                Value::String(a) => c.arguments.push_str(a),
                Value::Object(o) => c.arguments = Value::Object(o.clone()).to_string(),
                _ => {}
            }
        }
    }

    pub(crate) fn finish(self) -> Vec<ToolCall> {
        let calls = self.0.into_iter().map(|(_, c)| c);
        calls
            .enumerate()
            .map(|(i, mut c)| {
                if c.id.is_empty() {
                    c.id = format!("call_{i}");
                }
                c
            })
            .collect()
    }
}

/// Streams a chat turn. Always ends with `Done` or `Error` unless the receiver is gone.
pub(crate) async fn stream_chat(
    http: &reqwest::Client,
    at: &Endpoint,
    model: &str,
    history: &[ChatMessage],
    images: &[ImageData],
    tx: &mpsc::Sender<AgentEvent>,
) {
    let body = body(model, history, images);
    stream(http, at, &body, &mut Calls::default(), tx).await;
}

/// One request with its answer; the calls in it go to `calls`. Ends like [`stream_chat`].
pub(crate) async fn stream(
    http: &reqwest::Client,
    at: &Endpoint,
    body: &Value,
    calls: &mut Calls,
    tx: &mpsc::Sender<AgentEvent>,
) {
    let mut req = http.post(join_url(&at.url, "/chat/completions")).json(body);
    if let Some(k) = &at.key {
        req = req.bearer_auth(k);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(_) => {
            let message = format!("cannot reach {}", at.name);
            let _ = tx.send(AgentEvent::Error { message }).await;
            return;
        }
    };
    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        let message = error_message(code, &body);
        let _ = tx.send(AgentEvent::Error { message }).await;
        return;
    }
    // Some gateways close the stream without [DONE]; that is complete only after a
    // finish_reason, otherwise the connection was cut.
    let parse = |l: &str| {
        calls.take(l);
        parse_line(l)
    };
    match pump(resp, parse, is_finish, tx).await {
        Pumped::Terminal => {}
        Pumped::Eof { complete: true } => {
            let _ = tx.send(AgentEvent::Done).await;
        }
        Pumped::Eof { complete: false } => {
            let message = "stream ended before completion".to_string();
            let _ = tx.send(AgentEvent::Error { message }).await;
        }
    }
}
