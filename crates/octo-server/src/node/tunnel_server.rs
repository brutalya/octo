//! Tunnel target side: authorizing and serving a member's request.
use super::*;

// ---------------------------------------------------------------- tunnel target side

/// The log line for a member's request this node refused or failed (4xx/5xx), so the serving
/// side shows why a remote panel stayed empty. The query (file paths) is left out.
fn tunnel_failure_line(method: &str, uri: &str, status: StatusCode) -> Option<String> {
    let path = uri.split('?').next().unwrap_or_default();
    (status.is_client_error() || status.is_server_error())
        .then(|| format!("octo: tunnel {method} {path}: {status}"))
}

pub(super) fn reply(status: StatusCode, msg: &str) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({"error": msg}).to_string()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// Who is calling the local API through the dispatcher.
#[derive(Clone, Copy)]
pub(super) enum Caller {
    /// This node itself (`/api/nodes/<own id>/...`): no trust restrictions.
    Local,
    Member {
        id: NodeId,
        access: access::Caller,
    },
}

/// Runs a request against the local router (no TCP, no bearer token).
pub(super) async fn dispatch(
    sh: &Shared,
    caller: Caller,
    head: ReqHead,
    body: Body,
) -> Response<Body> {
    // What the caller may do here; answered from the caller itself, never routed further.
    if head.method == "GET" && head.uri.split('?').next() == Some("/api/access") {
        let access = match caller {
            Caller::Local => AccessView {
                agents: true,
                private_files: true,
            },
            Caller::Member { access, .. } => AccessView {
                agents: access::authorize(access, Action::RunAgent),
                private_files: access::authorize(access, Action::ReadPrivate),
            },
        };
        let json = serde_json::to_vec(&access).unwrap_or_default();
        return Response::builder()
            .header("content-type", "application/json")
            .body(Body::from(json))
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }
    if !policy::path_allowed(&head.uri) {
        return reply(StatusCode::FORBIDDEN, "not available through the tunnel");
    }
    // A file upload goes on streaming (its space is in the path, checked below); any other
    // body is small and read whole for the checks.
    let (body, bytes) = if policy::is_upload(&head.method, &head.uri) {
        (body, Bytes::new())
    } else {
        match axum::body::to_bytes(body, MAX_BODY).await {
            Ok(b) => (Body::from(b.clone()), b),
            Err(_) => return reply(StatusCode::PAYLOAD_TOO_LARGE, "request body too large"),
        }
    };
    let access = match caller {
        Caller::Local => access::Caller::LOCAL,
        Caller::Member { id: peer, access } => {
            // Fail closed: if the thread cannot be looked up, nothing is decided from a guess.
            let meta = match policy::thread_id(&head.uri) {
                Some(id) => {
                    let hub = sh.hub.clone();
                    let id = id.to_owned();
                    match tokio::task::spawn_blocking(move || hub.thread_meta(&id)).await {
                        Ok(Ok(m)) => m,
                        Ok(Err(e)) => {
                            eprintln!("octo: thread lookup failed: {e}");
                            return reply(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
                        }
                        Err(e) => {
                            eprintln!("octo: thread lookup task failed: {e}");
                            return reply(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
                        }
                    }
                }
                None => None,
            };
            let req = TunnelReq {
                method: &head.method,
                path: &head.uri,
                thread_space: meta.map(|m| m.0),
                thread_provider: meta.map(|m| m.1),
                body_private: policy::body_touches_private(&bytes),
                body_agents: policy::body_agent_fields(&bytes),
            };
            if !policy::tunnel_allows_caller(access, &req) {
                return reply(StatusCode::FORBIDDEN, "not permitted through the tunnel");
            }
            let mut required_units = Vec::new();
            if let Some(unit_id) = policy::share_fetch_unit(&head.uri) {
                required_units.push(unit_id.to_owned());
            }
            if head.method == "POST" && policy::is_thread_messages(&head.uri) {
                let Some(units) = policy::message_share_units(&bytes) else {
                    return reply(StatusCode::FORBIDDEN, "not a member of this share");
                };
                required_units.extend(units);
            }
            if !required_units.is_empty() {
                let caller = peer.to_string();
                let peers = sh.peers();
                let ok = sh.shares().is_ok_and(|s| {
                    required_units
                        .iter()
                        .all(|u| s.is_effective_member(u, &caller, &peers))
                });
                if !ok {
                    return reply(StatusCode::FORBIDDEN, "not a member of this share");
                }
            }
            access
        }
    };
    let filter_list = !access::authorize(access, Action::ReadPrivate)
        && head.method == "GET"
        && head.uri.split('?').next() == Some("/api/threads");
    let Ok(method) = Method::from_bytes(head.method.as_bytes()) else {
        return reply(StatusCode::BAD_REQUEST, "bad method");
    };
    let mut b = Request::builder().method(method).uri(&head.uri);
    for (k, v) in &head.headers {
        let name = k.to_ascii_lowercase();
        if (REQ_HEADERS.contains(&name.as_str()) || RESUME_HEADERS.contains(&name.as_str()))
            && let (Ok(k), Ok(v)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            )
        {
            b = b.header(k, v);
        }
    }
    let Ok(req) = b.body(body) else {
        return reply(StatusCode::BAD_REQUEST, "bad request");
    };
    let Some(router) = sh.router.get() else {
        return reply(StatusCode::SERVICE_UNAVAILABLE, "not ready");
    };
    let resp = match router.clone().oneshot(req).await {
        Ok(r) => r,
        Err(never) => match never {},
    };
    if !filter_list || !resp.status().is_success() {
        return resp;
    }
    // Thread list for a public-trust member: private threads never leave this node.
    let (mut parts, body) = resp.into_parts();
    let filtered = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(b) => policy::filter_thread_list(&b),
        Err(_) => None,
    };
    match filtered {
        Some(out) => {
            parts.headers.remove("content-length");
            Response::from_parts(parts, Body::from(out))
        }
        None => reply(StatusCode::FORBIDDEN, "private space is not available"),
    }
}

pub(super) async fn serve_stream(sh: Arc<Shared>, peer: NodeId, stream: Stream) {
    let mut f = Framed::new(stream);
    let Ok(head) = f.read_head::<ReqHead>().await else {
        return;
    };
    let Some(caller) = sh.caller_of(&peer) else {
        let _ = f.send_head(&respond_status(403)).await;
        let _ = f.finish().await;
        return;
    };
    if head.method == "PING" {
        if f.send_head(&respond_status(204)).await.is_ok() && f.finish().await.is_ok() {
            sh.pinged_by
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(peer, tokio::time::Instant::now());
        }
        return;
    }
    if let Some((host, port)) = policy::port_stream(&head.method, &head.uri) {
        port_stream::serve(&sh, peer, f, host, port).await;
        return;
    }
    if (policy::is_upload(&head.method, &head.uri) && !shares::is_share_route(&head.uri))
        || vault::streams(&head)
    {
        // The body streams into the handler while it arrives; the answer may go out first.
        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
        let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
        let w = f.writer();
        let pump = async {
            // Owns the sender, so the body ends when the member's request does (a vault upload
            // reads to the end; a multipart upload knows its end from the body itself).
            let tx = tx;
            loop {
                match f.next_body().await {
                    Ok(Some(c)) => {
                        if tx.send(Ok(c.into())).await.is_err() {
                            return; // answered already
                        }
                    }
                    Ok(None) => return,
                    Err(_) => {
                        let cut = std::io::Error::other("upload cut off");
                        let _ = tx.send(Err(cut)).await;
                        return;
                    }
                }
            }
        };
        let answer = respond(&sh, peer, caller, head, body, &w);
        tokio::join!(pump, answer);
        return;
    }
    let mut body = Vec::new();
    loop {
        match f.next_body().await {
            Ok(Some(c)) => {
                if body.len() + c.len() > MAX_BODY {
                    let _ = f.send_head(&respond_status(413)).await;
                    let _ = f.finish().await;
                    return;
                }
                body.extend_from_slice(&c);
            }
            Ok(None) => break,
            Err(_) => return,
        }
    }
    let w = f.writer();
    respond(&sh, peer, caller, head, Body::from(body), &w).await;
}

fn respond_status(status: u16) -> RespHead {
    RespHead {
        status,
        headers: vec![],
    }
}

/// Runs a tunneled request here and writes the answer to the stream.
async fn respond(
    sh: &Arc<Shared>,
    peer: NodeId,
    caller: Caller,
    head: ReqHead,
    body: Body,
    f: &FramedWriter,
) {
    let was_full = matches!(
        caller,
        Caller::Member { access, .. } if access::authorize(access, Action::ReadPrivate)
    );
    let (method, uri) = (head.method.clone(), head.uri.clone());
    let resp = if vault::is_vault_route(&head.uri) {
        vault::serve_vault(sh, peer, &head, body).await
    } else if files::is_route(&head.uri) {
        files::serve(sh, peer, &head, body).await
    } else if shares::is_share_route(&head.uri) {
        shares::serve_share(sh, peer, &head).await
    } else {
        dispatch(sh, caller, head, body).await
    };
    if let Some(line) = tunnel_failure_line(&method, &uri, resp.status()) {
        eprintln!("{line}");
    }
    let out = RespHead {
        status: resp.status().as_u16(),
        headers: resp
            .headers()
            .iter()
            .filter(|(k, _)| RESP_HEADERS.contains(&k.as_str()))
            .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
            .collect(),
    };
    if f.send_head(&out).await.is_err() {
        return;
    }
    let mut data = resp.into_body().into_data_stream();
    while let Some(chunk) = data.next().await {
        // A response that may carry Private data (e.g. a private thread's event stream) stops
        // once the caller is taken out of Private or removed.
        if was_full && !sh.may(&peer, Action::ReadPrivate) {
            f.reset().await;
            return;
        }
        match chunk {
            Ok(c) => {
                if f.write(&c).await.is_err() {
                    return;
                }
            }
            Err(_) => {
                f.reset().await;
                return;
            }
        }
    }
    let _ = f.finish().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_tunnel_requests_are_logged_without_the_query() {
        let ok = StatusCode::OK;
        let forbidden = StatusCode::FORBIDDEN;
        println!("[Step 1/2] success: nothing logged");
        assert_eq!(
            tunnel_failure_line("GET", "/api/threads/t1/context", ok),
            None
        );
        println!("[Step 2/2] refusal: method, path and status; the query stays out");
        assert_eq!(
            tunnel_failure_line("GET", "/api/files/public/content?path=a/b.txt", forbidden)
                .as_deref(),
            Some("octo: tunnel GET /api/files/public/content: 403 Forbidden")
        );
    }
}
