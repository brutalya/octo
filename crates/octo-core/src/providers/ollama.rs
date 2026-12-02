use super::lines::{Pumped, pump};
use super::{
    AgentEvent, ChatMessage, ImageData, ModelInfo, b64, chat_body, join_url, last_message,
};
use crate::error::CoreError;
use serde_json::Value;
use std::time::Duration;
use tokio::sync::mpsc;

/// Detect: the tags endpoint answers within 1s.
pub async fn reachable(http: &reqwest::Client, base: &str) -> bool {
    http.get(join_url(base, "/api/tags"))
        .timeout(Duration::from_secs(1))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}

pub fn parse_models(body: &str) -> Vec<ModelInfo> {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return vec![];
    };
    v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["name"].as_str().or(m["model"].as_str()))
        .map(|n| ModelInfo {
            id: n.into(),
            name: n.into(),
            efforts: vec![],
            context: None,
        })
        .collect()
}

pub async fn models(http: &reqwest::Client, base: &str) -> Result<Vec<ModelInfo>, CoreError> {
    let resp = http
        .get(join_url(base, "/api/tags"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|_| CoreError::Upstream(format!("cannot reach Ollama at {base}")))?;
    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        return Err(CoreError::Upstream(format!("Ollama answered HTTP {code}")));
    }
    let body = resp
        .text()
        .await
        .map_err(|e| CoreError::Upstream(e.without_url().to_string()))?;
    Ok(parse_models(&body))
}

/// One NDJSON line of `/api/chat`.
pub fn parse_line(line: &str) -> Vec<AgentEvent> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return vec![];
    };
    if let Some(message) = v["error"].as_str() {
        return vec![AgentEvent::Error {
            message: message.into(),
        }];
    }
    let mut out = vec![];
    if let Some(text) = v["message"]["content"].as_str().filter(|t| !t.is_empty()) {
        out.push(AgentEvent::TextDelta { text: text.into() });
    }
    if v["done"] == true {
        // the next turn sends this prompt plus this reply
        if let Some(prompt) = v["prompt_eval_count"].as_u64() {
            let used = prompt + v["eval_count"].as_u64().unwrap_or(0);
            out.push(AgentEvent::Usage { used, limit: None });
        }
        out.push(AgentEvent::Done);
    }
    out
}

/// `/api/chat` body; the images ride on the last (current) user message.
pub fn body(model: &str, history: &[ChatMessage], images: &[ImageData]) -> Value {
    let mut body = chat_body(model, history);
    if !images.is_empty()
        && let Some(m) = last_message(&mut body)
    {
        m["images"] = images.iter().map(|i| b64(&i.data)).collect();
    }
    body
}

/// `POST /api/show`: the model's details.
async fn show(http: &reqwest::Client, base: &str, model: &str) -> Result<Value, CoreError> {
    let resp = http
        .post(join_url(base, "/api/show"))
        .json(&serde_json::json!({"model": model}))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| CoreError::Upstream(format!("cannot reach Ollama at {base}")))?;
    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        return Err(CoreError::Upstream(format!("Ollama answered HTTP {code}")));
    }
    resp.json()
        .await
        .map_err(|_| CoreError::Upstream("unreadable answer from Ollama".into()))
}

/// Whether the model reports the `vision` capability.
pub async fn has_vision(
    http: &reqwest::Client,
    base: &str,
    model: &str,
) -> Result<bool, CoreError> {
    let v = show(http, base, model).await?;
    Ok(v["capabilities"]
        .as_array()
        .is_some_and(|c| c.iter().any(|x| x == "vision")))
}

/// The context window Ollama loaded the model with, from a `/api/ps` body.
pub fn parse_loaded_context(body: &str, model: &str) -> Option<u64> {
    let v: Value = serde_json::from_str(body).ok()?;
    let tagged = if model.contains(':') {
        model.to_owned()
    } else {
        format!("{model}:latest")
    };
    v["models"]
        .as_array()?
        .iter()
        .find(|m| m["model"] == model || m["model"] == tagged.as_str())
        .and_then(|m| m["context_length"].as_u64())
}

/// `GET /api/ps`: the window of the loaded model; `None` when it is not loaded or unknown.
pub async fn context_length(http: &reqwest::Client, base: &str, model: &str) -> Option<u64> {
    let body = http
        .get(join_url(base, "/api/ps"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .text()
        .await
        .ok()?;
    parse_loaded_context(&body, model)
}

/// Streams a chat turn. Always ends with `Done` or `Error` unless the receiver is gone.
pub async fn stream_chat(
    http: &reqwest::Client,
    base: &str,
    model: &str,
    history: &[ChatMessage],
    images: &[ImageData],
    tx: &mpsc::Sender<AgentEvent>,
) {
    let sent = http
        .post(join_url(base, "/api/chat"))
        .json(&body(model, history, images))
        .send()
        .await;
    let resp = match sent {
        Ok(r) => r,
        Err(_) => {
            let message = format!("cannot reach Ollama at {base}");
            let _ = tx.send(AgentEvent::Error { message }).await;
            return;
        }
    };
    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        let message = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_string))
            .unwrap_or_else(|| format!("HTTP {code}"));
        let _ = tx.send(AgentEvent::Error { message }).await;
        return;
    }
    let end = pump(resp, parse_line, |_| false, tx).await;
    if end == (Pumped::Eof { complete: false }) {
        let message = "stream ended before completion".to_string();
        let _ = tx.send(AgentEvent::Error { message }).await;
    }
}
