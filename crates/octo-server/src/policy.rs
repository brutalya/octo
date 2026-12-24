//! Authorization of tunneled requests on the target node: each request is mapped to the
//! actions it does ([`tunnel_actions`]) and every one goes through [`authorize`]. Members
//! without Private access never touch the private space (threads, files, attachments,
//! creation, import).
use octo_core::providers::ProviderKind;
use octo_core::storage::Space;
use octo_net::access::{Action, Caller, authorize};
use octo_net::membership::Trust;
use serde_json::Value;

/// What the policy needs to know about a request (resolved by the caller from the path, the
/// thread store and the body).
pub struct TunnelReq<'a> {
    pub method: &'a str,
    /// Path with optional query, e.g. `/api/threads/abc/messages`.
    pub path: &'a str,
    /// Space of the thread addressed by the path, if any and if it exists.
    pub thread_space: Option<Space>,
    /// Provider of the thread addressed by the path, if any and if it exists.
    pub thread_provider: Option<ProviderKind>,
    /// The body names the private space (new thread, import target, attachment).
    pub body_private: bool,
    /// The body picks a CLI provider or sets approval / cwd (see [`body_agent_fields`]).
    pub body_agents: bool,
}

/// Routes reachable through the tunnel (allow-list by first path segment after `/api/`):
/// threads (incl. messages, cancel, run state), providers (incl. models), files, import, sync,
/// ssh (only for [`Action::RemoteShell`]), and `POST /api/shares/{id}/files/{fid}/fetch`. Everything else (settings, pairing, nodes,
/// other `/api/shares/*` routes, unknown paths) is denied, so new routes are private by default.
const TUNNEL_ROUTES: [&str; 6] = ["threads", "providers", "files", "import", "sync", "ssh"];

/// Path segments after `/api/` (query dropped); empty if the path is not under `/api/`.
fn segments(path: &str) -> Vec<&str> {
    let p = path.split('?').next().unwrap_or("");
    p.strip_prefix("/api/")
        .map(|r| r.split('/').collect())
        .unwrap_or_default()
}

/// True when `path` addresses `/api/threads/{id}/messages`.
pub fn is_thread_messages(path: &str) -> bool {
    let seg = segments(path);
    matches!(seg.as_slice(), ["threads", id, "messages"] if !id.is_empty())
}

/// True for a file upload (`POST /api/files/{space}`): its body is streamed through the
/// tunnel instead of buffered, and has no size limit besides the target's free space.
pub fn is_upload(method: &str, path: &str) -> bool {
    method == "POST" && matches!(segments(path).as_slice(), ["files", "public" | "private"])
}

/// Server id and port of a member's raw stream to a web port
/// (`CONNECT /api/ssh/hosts/{id}/ports/{port}`). There is no such HTTP route: the node serves it
/// itself, and only with [`Action::RemoteShell`].
pub fn port_stream<'a>(method: &str, path: &'a str) -> Option<(&'a str, u16)> {
    match segments(path).as_slice() {
        ["ssh", "hosts", id, "ports", port] if method == "CONNECT" && !id.is_empty() => {
            let port = port.parse().ok().filter(|p| *p > 0)?;
            Some((id, port))
        }
        _ => None,
    }
}

/// Collects every share unit id referenced in `attachments` of a `POST /api/threads/{id}/messages`
/// JSON body. Fails closed (`None`) if the body is not a JSON object, `attachments` is present and
/// not an array, or any attachment's `unit` field is not null/string.
pub fn message_share_units(body: &[u8]) -> Option<Vec<String>> {
    let v: Value = serde_json::from_slice(body).ok()?;
    if !v.is_object() {
        return None;
    }
    let Some(atts) = v.get("attachments") else {
        return Some(Vec::new());
    };
    let items = atts.as_array()?;
    let mut units = Vec::new();
    for item in items {
        let obj = item.as_object()?;
        match obj.get("unit") {
            None | Some(Value::Null) => {}
            Some(Value::String(u)) => units.push(u.clone()),
            Some(_) => return None,
        }
    }
    Some(units)
}

/// Share unit id when `uri` is `/api/shares/{id}/files/{fid}/fetch`.
pub fn share_fetch_unit(uri: &str) -> Option<&str> {
    let seg = segments(uri);
    match seg.as_slice() {
        ["shares", id, "files", fid, "fetch"] if !id.is_empty() && !fid.is_empty() => Some(id),
        _ => None,
    }
}

/// Whether the tunnel exposes this path at all. Percent-escapes are refused outright: the
/// private-space checks below compare raw segments, so `/api/files/%70rivate` must never reach
/// a router that decodes it.
pub fn path_allowed(uri: &str) -> bool {
    let seg = segments(uri);
    let route_ok =
        seg.first().is_some_and(|f| TUNNEL_ROUTES.contains(f)) || share_fetch_unit(uri).is_some();
    route_ok
        && seg
            .iter()
            .all(|s| *s != ".." && *s != "." && !s.contains('%'))
}

fn is_cli(p: ProviderKind) -> bool {
    !p.is_http()
}

/// What a tunneled request does here, as the actions [`authorize`] decides on. An empty list
/// means the tunnel never serves it (other `/api/shares/*` routes).
pub fn tunnel_actions(req: &TunnelReq) -> Vec<Action> {
    let seg = segments(req.path);
    if seg.first() == Some(&"shares") {
        return if req.method == "POST" && share_fetch_unit(req.path).is_some() {
            vec![Action::ReadPrivate]
        } else {
            Vec::new()
        };
    }
    if seg.first() == Some(&"ssh") {
        return vec![Action::RemoteShell];
    }
    let read = req.method == "GET";
    let mut out = vec![if read {
        Action::ReadPublic
    } else {
        Action::ChangePublic
    }];
    let cli_thread = req.thread_provider.is_some_and(is_cli);
    let sends = req.method == "POST" && seg.get(2) == Some(&"messages");
    let patches = req.method == "PATCH";
    let approvals = seg.get(2) == Some(&"approvals");
    // runs the agent CLI on the thread's session
    let context = seg.get(2) == Some(&"context");
    if seg.first() == Some(&"import")
        || approvals
        || context
        || req.body_agents
        || (cli_thread && (sends || patches))
    {
        out.push(Action::RunAgent);
    }
    let private_files = seg.first() == Some(&"files") && seg.get(1) == Some(&"private");
    let sync = seg.first() == Some(&"sync");
    if private_files || sync || req.thread_space == Some(Space::Private) || req.body_private {
        out.push(if read {
            Action::ReadPrivate
        } else {
            Action::ChangePrivate
        });
    }
    out
}

/// May `caller` make this tunneled request? Every action it does must be authorized.
pub fn tunnel_allows_caller(caller: Caller, req: &TunnelReq) -> bool {
    let actions = tunnel_actions(req);
    !actions.is_empty() && actions.into_iter().all(|a| authorize(caller, a))
}

/// [`tunnel_allows_caller`] for a member with today's `trust` and the local `agents` permission.
pub fn tunnel_allows(trust: Trust, agents: bool, req: &TunnelReq) -> bool {
    tunnel_allows_caller(Caller::from_trust(trust, agents), req)
}

/// True if a JSON body picks a CLI provider (`claude`, `antigravity`) or sets `approval` or
/// `cwd` (any non-null value): things that run or steer a local agent.
pub fn body_agent_fields(body: &[u8]) -> bool {
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let set = |k: &str| v.get(k).is_some_and(|x| !x.is_null());
    let cli = matches!(
        v.get("provider").and_then(Value::as_str),
        Some("claude" | "antigravity")
    );
    cli || set("approval") || set("cwd")
}

/// Id of the thread a path addresses (`/api/threads/{id}[/...]`).
pub fn thread_id(path: &str) -> Option<&str> {
    let seg = segments(path);
    match seg.as_slice() {
        ["threads", id, ..] if !id.is_empty() => Some(id),
        _ => None,
    }
}

/// True if a JSON body names the private space at top level (as `space` or `to_space`) or
/// in any attachment.
pub fn body_touches_private(body: &[u8]) -> bool {
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let is_private = |x: &Value| x.get("space").and_then(Value::as_str) == Some("private");
    is_private(&v)
        || v.get("to_space").and_then(Value::as_str) == Some("private")
        || v.get("attachments")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(is_private))
}

/// Drops private threads from a `GET /api/threads` body. `None` if the body is not a thread
/// array (it is then refused rather than passed through unfiltered).
pub fn filter_thread_list(body: &[u8]) -> Option<Vec<u8>> {
    let Value::Array(items) = serde_json::from_slice(body).ok()? else {
        return None;
    };
    let mut out = Vec::with_capacity(items.len());
    for t in items {
        match t.get("space").and_then(Value::as_str)? {
            "private" => {}
            "public" => out.push(t),
            _ => return None,
        }
    }
    serde_json::to_vec(&out).ok()
}

/// Content types that pass through a forward unchanged; anything else is served as opaque bytes
/// (a remote node must not be able to make this origin render HTML, SVG or script).
const SAFE_TYPES: [&str; 4] = [
    "application/json",
    "text/event-stream",
    "application/octet-stream",
    "text/plain",
];

/// Response headers of a forwarded (remote) response as this node serves them: content type
/// from a whitelist, `nosniff` and `Content-Security-Policy: sandbox` always (the remote's own
/// are dropped), `Content-Disposition` only in its `attachment` form, `Cache-Control` as sent.
pub fn sanitize_forwarded_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    let find = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    let ct = find("content-type")
        .filter(|v| {
            let essence = v
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            SAFE_TYPES.contains(&essence.as_str())
        })
        .unwrap_or("application/octet-stream");
    let mut out = vec![("content-type".to_string(), ct.to_string())];
    if let Some(v) = find("cache-control") {
        out.push(("cache-control".into(), v.into()));
    }
    if let Some(v) = find("content-disposition").filter(|v| {
        let t = v.trim_start().to_ascii_lowercase();
        t.strip_prefix("attachment")
            .is_some_and(|r| r.is_empty() || r.starts_with(';') || r.starts_with(' '))
    }) {
        out.push(("content-disposition".into(), v.into()));
    }
    out.push(("x-content-type-options".into(), "nosniff".into()));
    out.push(("content-security-policy".into(), "sandbox".into()));
    out
}
