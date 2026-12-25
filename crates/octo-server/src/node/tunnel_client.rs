//! Tunnel client: forwarding a local request to a member and streaming the answer back.
use super::*;

impl Node {
    // ------------------------------------------------------------ forwarding

    /// Forwards a request to `id` (a member, or this node) and streams the response back.
    pub async fn forward(
        &self,
        id: &str,
        rest: &str,
        req: Request<Body>,
    ) -> Result<Response<Body>, NodeError> {
        let peer = NodeId::parse(id).map_err(|_| NodeError::UnknownNode)?;
        if rest.split('/').any(|s| s == ".." || s == ".") {
            return Err(NodeError::BadPath);
        }
        let (parts, body) = req.into_parts();
        let uri = match parts.uri.query() {
            Some(q) => format!("/api/{rest}?{q}"),
            None => format!("/api/{rest}"),
        };
        let headers = REQ_HEADERS
            .iter()
            .filter_map(|n| {
                let v = parts.headers.get(*n)?.to_str().ok()?;
                Some(((*n).to_string(), v.to_string()))
            })
            .collect();
        let head = ReqHead {
            method: parts.method.to_string(),
            uri,
            headers,
        };
        if peer == self.node_id() {
            return Ok(dispatch(&self.sh, Caller::Local, head, body).await);
        }
        if !self.sh.is_member(&peer) {
            return Err(NodeError::UnknownNode);
        }
        let upload = policy::is_upload(&head.method, &head.uri);
        let open = TunnelOpen::new(&self.sh, peer);
        let (mut f, link, early) = if upload {
            self.sh.send_streamed(peer, &head, body).await?
        } else {
            let body = axum::body::to_bytes(body, MAX_BODY)
                .await
                .map_err(|_| NodeError::TooLarge)?;
            let (f, link) = self.send_request(peer, &head, &body).await?;
            (f, link, None)
        };
        let wait = match upload {
            true => UPLOAD_ANSWER_TIMEOUT,
            false => self.sh.opts.answer_timeout,
        };
        let answer = match early {
            Some(h) => Ok(Ok(h)),
            None => tokio::time::timeout(wait, f.read_head()).await,
        };
        let resp: RespHead = match answer {
            Ok(Ok(h)) => h,
            r => {
                let why = match r {
                    Ok(Err(e)) => e.to_string(),
                    _ => "no answer in time".into(),
                };
                eprintln!(
                    "octo: tunnel to {peer}: {} {}: {why}",
                    head.method, head.uri
                );
                // A slow upload answer is that request's problem, not the session's (the ping
                // verdict resets a dead session anyway); dropping `f` resets just this stream.
                if !upload {
                    let _ = self.sh.cmd.send(Cmd::Reset(peer, Some(link))).await;
                }
                return Err(NodeError::Unreachable);
            }
        };
        let sse = resp.headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("content-type") && v.starts_with("text/event-stream")
        });
        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
        self.sh.spawn(async move {
            let _open = open;
            loop {
                // A lost peer (session reset after the ping verdict turns offline, or a new
                // session) drops the mux, which fails this read at once.
                match f.next_body().await {
                    Ok(Some(b)) => {
                        if tx.send(Ok(b.into())).await.is_err() {
                            return; // client went away: dropping the stream resets it
                        }
                    }
                    Ok(None) => return,
                    Err(e) => {
                        eprintln!("octo: tunnel to {peer}: {} {}: {e}", head.method, head.uri);
                        // An event stream ends with an error event the client can show.
                        let end = if sse {
                            Ok(Bytes::from_static(UNREACHABLE_EVENT))
                        } else {
                            Err(std::io::Error::other("node unreachable"))
                        };
                        let _ = tx.send(end).await;
                        return;
                    }
                }
            }
        });
        let mut b = Response::builder()
            .status(StatusCode::from_u16(resp.status).unwrap_or(StatusCode::BAD_GATEWAY));
        for (k, v) in policy::sanitize_forwarded_headers(&resp.headers) {
            b = b.header(k, v);
        }
        b.body(Body::from_stream(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        ))
        .map_err(|_| NodeError::Unreachable)
    }

    // ------------------------------------------------------------ trust

    /// Opens a stream to `peer` and sends the request. A send that stalls (a frame lost on the
    /// way) or breaks is retried once on a fresh session: the target only acts on a request
    /// once it has all of it, so a request that did not get through was never carried out.
    async fn send_request(
        &self,
        peer: NodeId,
        head: &ReqHead,
        body: &[u8],
    ) -> Result<(Framed, Link), NodeError> {
        let stall = self.sh.opts.stall_timeout;
        let within = |r: Result<Result<(), NetError>, tokio::time::error::Elapsed>| match r {
            Ok(r) => r,
            Err(_) => Err(NetError::Timeout),
        };
        for attempt in 1..=2 {
            let (stream, link) = self.sh.open(peer).await?;
            let f = Framed::new(stream);
            let sent = async {
                within(tokio::time::timeout(stall, f.send_head(head)).await)?;
                for piece in body.chunks(SEND_PIECE) {
                    within(tokio::time::timeout(stall, f.write(piece)).await)?;
                }
                within(tokio::time::timeout(stall, f.finish()).await)
            }
            .await;
            match sent {
                Ok(()) => return Ok((f, link)),
                Err(e) => {
                    eprintln!(
                        "octo: tunnel to {peer}: sending {} {} failed (attempt {attempt}): {e}",
                        head.method, head.uri
                    );
                    f.reset().await;
                    let _ = self.sh.cmd.send(Cmd::Reset(peer, Some(link))).await;
                }
            }
        }
        Err(NodeError::Unreachable)
    }
}

impl Shared {
    /// Sends a request whose body is streamed as it arrives (a file upload of any size).
    /// Not retried: the body is gone once sent. The target may answer before the whole body
    /// is in (e.g. a refusal); that answer is returned and the rest is not sent.
    pub(super) async fn send_streamed(
        &self,
        peer: NodeId,
        head: &ReqHead,
        body: Body,
    ) -> Result<(Framed, Link, Option<RespHead>), NodeError> {
        let stall = self.opts.stall_timeout;
        let within = |r: Result<Result<(), NetError>, tokio::time::error::Elapsed>| match r {
            Ok(r) => r,
            Err(_) => Err(NetError::Timeout),
        };
        let (stream, link) = self.open(peer).await?;
        let mut f = Framed::new(stream);
        let w = f.writer();
        let sending = async move {
            within(tokio::time::timeout(stall, w.send_head(head)).await)?;
            let mut data = body.into_data_stream();
            while let Some(piece) = data.next().await {
                // The browser stopped sending: the target must not keep a partial file.
                let piece = piece.map_err(|_| NetError::Closed)?;
                // In pieces, so a large one on a slow link does not count as a stall.
                for p in piece.chunks(SEND_PIECE) {
                    within(tokio::time::timeout(stall, w.write(p)).await)?;
                }
            }
            within(tokio::time::timeout(stall, w.finish()).await)
        };
        tokio::pin!(sending);
        let sent = tokio::select! {
            r = &mut sending => r,
            h = f.read_head::<RespHead>() => match h {
                Ok(h) => return Ok((f, link, Some(h))),
                Err(e) => Err(e),
            },
        };
        match sent {
            Ok(()) => Ok((f, link, None)),
            Err(e) => {
                eprintln!(
                    "octo: tunnel to {peer}: sending {} {} failed: {e}",
                    head.method, head.uri
                );
                f.reset().await;
                if !matches!(e, NetError::Closed) {
                    let _ = self.cmd.send(Cmd::Reset(peer, Some(link))).await;
                }
                Err(NodeError::Unreachable)
            }
        }
    }
}
