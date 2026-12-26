//! Pulling one file from a peer: a tunneled GET streamed into the file store (temp file,
//! then an atomic rename), with progress and cancellation. Memory stays bounded whatever the
//! size; a pull that does not finish leaves nothing behind.
use super::{CHUNK_TIMEOUT, Cmd, HEAD_TIMEOUT, Link, Shared};
use crate::bridge;
use crate::tunnel::{Framed, ReqHead, RespHead};
use octo_core::files::{FileEntry, FilesError};
use octo_core::shares::ShareError;
use octo_core::storage::Space;
use octo_net::identity::NodeId;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

/// Largest error body read from a refusing peer.
const MAX_ERROR_BODY: usize = 64 * 1024;

/// Pause between two tries to reach a holder that went away.
const ASK_AGAIN: Duration = Duration::from_secs(2);

/// How often a transfer that waits looks whether the store is needed.
const FROZEN_EVERY: Duration = Duration::from_millis(200);

/// Bytes moved so far and the size announced by the holder (0 until known).
#[derive(Default)]
pub(crate) struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
}

#[derive(Debug)]
pub(crate) enum PullError {
    /// No session, or it broke; `moved` = some bytes had arrived.
    Offline {
        moved: bool,
    },
    /// The holder answered with an error status (and its message, if any).
    Refused {
        status: u16,
        msg: Option<String>,
    },
    /// The body ended before (or went past) the announced size.
    Cut,
    /// The transfer was cut, and the holder has another version of the file now.
    Changed,
    Cancelled,
    Files(FilesError),
    /// A share blob that did not unseal or verify, or could not be stored.
    Share(ShareError),
    Internal,
}

impl PullError {
    /// What the UI shows, naming the holder.
    pub fn reason(&self, name: &str) -> String {
        match self {
            Self::Offline { moved: false } => format!("{name} is offline"),
            Self::Offline { moved: true } => format!("{name} went offline"),
            Self::Refused { status: 404, .. } => format!("not found on {name}"),
            Self::Refused { status: 403, .. } => format!("{name} refused access"),
            Self::Refused { msg: Some(m), .. } => format!("{name}: {m}"),
            Self::Refused { status, .. } => format!("{name} answered {status}"),
            Self::Cut => format!("the file from {name} arrived incomplete"),
            Self::Changed => format!("the file changed on {name}"),
            Self::Cancelled => "cancelled".into(),
            Self::Files(FilesError::NoSpace { needed, free }) => {
                format!("not enough space here: {needed} bytes needed, {free} free")
            }
            Self::Files(e @ (FilesError::Moving | FilesError::Unavailable)) => e.to_string(),
            Self::Files(e) => format!("saving failed: {e}"),
            Self::Share(e) => format!("the file from {name} was refused: {e}"),
            Self::Internal => "internal error".into(),
        }
    }
}

/// `uri` of a file's content on a peer.
pub(crate) fn content_uri(space: Space, path: &str) -> String {
    let q: String = url::form_urlencoded::byte_serialize(path.as_bytes()).collect();
    let s = match space {
        Space::Public => "public",
        Space::Private => "private",
    };
    format!("/api/files/{s}/content?path={q}")
}

/// GETs `uri` from `peer` and stores it as `path` in `space`. `cancel` turning true stops it.
/// Cut on the way, it goes on where it stopped if the holder is back within `wait`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn pull_file(
    sh: &Arc<Shared>,
    peer: NodeId,
    uri: &str,
    space: Space,
    path: &str,
    progress: &Progress,
    cancel: watch::Receiver<bool>,
    wait: Duration,
) -> Result<FileEntry, PullError> {
    let files = sh.hub.files().clone();
    let dest = path.to_string();
    // A move of the Public folder waits for writes to end, so none may wait for a holder.
    let store = files.clone();
    let frozen = move || space == Space::Public && store.public_moving();
    let sink = move |total: Option<u64>, mut reader: bridge::ChannelReader| {
        if let Some(t) = total {
            files.ensure_space(space, t).map_err(PullError::Files)?;
        }
        files
            .write_new_from(space, &dest, &mut reader)
            .map_err(PullError::Files)
    };
    pull_resuming(sh, peer, uri, progress, cancel, (wait, frozen), sink).await
}

/// GETs `uri` from `peer` and hands the body to `sink` on a blocking thread, with the
/// announced length. The reader fails when the transfer stops early (cut, cancelled,
/// offline), so `sink` never takes a short body for a whole one.
pub(crate) async fn pull_stream<T: Send + 'static>(
    sh: &Arc<Shared>,
    peer: NodeId,
    uri: &str,
    progress: &Progress,
    cancel: watch::Receiver<bool>,
    sink: impl FnOnce(Option<u64>, bridge::ChannelReader) -> Result<T, PullError> + Send + 'static,
) -> Result<T, PullError> {
    let once = (Duration::ZERO, || false);
    pull_resuming(sh, peer, uri, progress, cancel, once, sink).await
}

/// The answer to a GET: its stream, the session it came on, and what its head says.
struct Answer {
    f: Framed,
    link: Link,
    status: u16,
    len: Option<u64>,
    /// The version of the file, if the holder tells it (older ones do not).
    etag: Option<String>,
}

/// Sends the GET; `from` = go on at this byte of that version.
async fn ask(
    sh: &Arc<Shared>,
    peer: NodeId,
    uri: &str,
    from: Option<(u64, &str)>,
) -> Result<Answer, PullError> {
    let (stream, link) = sh
        .open(peer)
        .await
        .map_err(|_| PullError::Offline { moved: false })?;
    let mut f = Framed::new(stream);
    let head = ReqHead {
        method: "GET".into(),
        uri: uri.into(),
        headers: from.map_or(vec![], |(at, etag)| {
            vec![
                ("range".into(), format!("bytes={at}-")),
                ("if-range".into(), etag.into()),
            ]
        }),
    };
    if f.send_head(&head).await.is_err() || f.finish().await.is_err() {
        return Err(lost(sh, peer, &link, false).await);
    }
    let resp: RespHead = match tokio::time::timeout(HEAD_TIMEOUT, f.read_head()).await {
        Ok(Ok(h)) => h,
        _ => return Err(lost(sh, peer, &link, false).await),
    };
    if !matches!(resp.status, 200 | 206) {
        let msg = error_message(&mut f).await;
        return Err(PullError::Refused {
            status: resp.status,
            msg,
        });
    }
    let header = |name: &str| {
        let h = resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name));
        h.map(|(_, v)| v.clone())
    };
    Ok(Answer {
        f,
        link,
        status: resp.status,
        len: header("content-length").and_then(|v| v.parse().ok()),
        etag: header("etag"),
    })
}

/// Drops the session a transfer broke on.
async fn lost(sh: &Shared, peer: NodeId, link: &Link, moved: bool) -> PullError {
    let _ = sh.cmd.send(Cmd::Reset(peer, Some(link.clone()))).await;
    PullError::Offline { moved }
}

/// Asks for the rest of a file from byte `got` until the holder answers or time is up.
async fn ask_rest(
    sh: &Arc<Shared>,
    peer: NodeId,
    uri: &str,
    (got, total, etag): (u64, u64, &str),
    give_up: Instant,
) -> Result<Answer, PullError> {
    loop {
        match ask(sh, peer, uri, Some((got, etag))).await {
            Ok(a) if a.status == 206 && a.len == Some(total - got) => return Ok(a),
            Ok(a) => {
                a.f.reset().await;
                return Err(PullError::Changed);
            }
            Err(PullError::Offline { .. }) if Instant::now() < give_up => {
                tokio::time::sleep(ASK_AGAIN).await;
            }
            Err(PullError::Offline { .. }) => return Err(PullError::Offline { moved: true }),
            Err(e) => return Err(e),
        }
    }
}

/// [`pull_stream`] that goes on where it stopped when the holder is back within `wait`.
/// `sink` keeps what it has and waits for the rest, unless
/// `frozen` (the store is needed for something else). Not after a restart of this app.
pub(super) async fn pull_resuming<T: Send + 'static>(
    sh: &Arc<Shared>,
    peer: NodeId,
    uri: &str,
    progress: &Progress,
    mut cancel: watch::Receiver<bool>,
    (wait, frozen): (Duration, impl Fn() -> bool),
    sink: impl FnOnce(Option<u64>, bridge::ChannelReader) -> Result<T, PullError> + Send + 'static,
) -> Result<T, PullError> {
    let mut a = ask(sh, peer, uri, None).await?;
    if a.status != 200 {
        a.f.reset().await;
        return Err(PullError::Cut);
    }
    let total = a.len;
    if let Some(t) = total {
        progress.total.store(t, Ordering::Relaxed);
    }
    let version = total.zip(a.etag.take()).filter(|_| !wait.is_zero());
    let (feed, reader) = bridge::channel();
    let writer = tokio::task::spawn_blocking(move || sink(total, reader));
    let cancelled = async {
        // A dropped sender never cancels.
        if cancel.wait_for(|c| *c).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::pin!(cancelled);
    let freeze = async {
        while !frozen() {
            tokio::time::sleep(FROZEN_EVERY).await;
        }
    };
    tokio::pin!(freeze);
    let mut got = 0u64;
    // Where the last cut was and until when to wait: only bytes that arrived buy more time.
    let mut cut: Option<(u64, Instant)> = None;
    let outcome: Result<(), PullError> = loop {
        tokio::select! {
            _ = &mut cancelled => break Err(PullError::Cancelled),
            _ = &mut freeze => break Err(PullError::Files(FilesError::Moving)),
            r = sh.next_chunk(&peer, &mut a.f) => match r {
                Ok(Some(c)) => {
                    got += c.len() as u64;
                    if total.is_some_and(|t| got > t) {
                        break Err(PullError::Cut);
                    }
                    if !feed.send(c.into()).await {
                        break Ok(()); // the writer failed: its error is the outcome
                    }
                    progress.done.store(got, Ordering::Relaxed);
                }
                Ok(None) => {
                    if total.is_some_and(|t| got != t) {
                        break Err(PullError::Cut);
                    }
                    break Ok(());
                }
                Err(_) => {
                    let gone = lost(sh, peer, &a.link, got > 0).await;
                    let Some((t, etag)) = version.as_ref().filter(|v| got > 0 && got < v.0) else {
                        break Err(gone);
                    };
                    let (again, give_up) = match cut {
                        Some((at, until)) if at == got => (true, until),
                        _ => (false, Instant::now() + wait),
                    };
                    cut = Some((got, give_up));
                    if again && Instant::now() >= give_up {
                        break Err(gone);
                    }
                    let rest = async {
                        if again {
                            tokio::time::sleep(ASK_AGAIN).await;
                        }
                        ask_rest(sh, peer, uri, (got, *t, etag), give_up).await
                    };
                    a = tokio::select! {
                        _ = &mut cancelled => break Err(PullError::Cancelled),
                        _ = &mut freeze => break Err(PullError::Files(FilesError::Moving)),
                        r = rest => match r {
                            Ok(a) => a,
                            Err(e) => break Err(e),
                        },
                    };
                }
            },
        }
    };
    match outcome {
        Ok(()) => {
            feed.finish().await;
            writer.await.map_err(|_| PullError::Internal)?
        }
        Err(e) => {
            a.f.reset().await;
            feed.fail("transfer stopped").await;
            let _ = writer.await; // removes the temp file
            Err(e)
        }
    }
}

/// A file on this device to copy.
pub(crate) enum Local {
    File(Space, String),
    /// Content of Public, by hash.
    Content(String),
}

/// Copies a file this device holds into `to_space`/`to_path` (Move to Private of a file
/// that is here), streamed with progress and cancellation like a pull.
pub(crate) async fn copy_local(
    sh: &Arc<Shared>,
    from: Local,
    (to_space, to_path): (Space, &str),
    progress: &Arc<Progress>,
    cancel: watch::Receiver<bool>,
) -> Result<(), PullError> {
    let files = sh.hub.files().clone();
    let dest = to_path.to_string();
    let progress = progress.clone();
    tokio::task::spawn_blocking(move || {
        let open = || -> Result<(u64, octo_core::files::private::BlobReader), FilesError> {
            match &from {
                Local::File(space, path) => files.open_read(*space, path),
                Local::Content(hash) => {
                    let f =
                        files.public_read(|s, d| Ok(std::fs::File::open(s.content(d, hash)?)?))?;
                    Ok((f.metadata()?.len(), Box::new(f)))
                }
            }
        };
        let (size, inner) = open().map_err(|e| match e {
            FilesError::NotFound => PullError::Refused {
                status: 404,
                msg: None,
            },
            e => PullError::Files(e),
        })?;
        progress.total.store(size, Ordering::Relaxed);
        files
            .ensure_space(to_space, size)
            .map_err(PullError::Files)?;
        let mut reader = Counting {
            inner,
            progress: &progress,
            cancel: &cancel,
        };
        files
            .write_new_from(to_space, &dest, &mut reader)
            .map(|_| ())
            .map_err(|e| match *cancel.borrow() {
                true => PullError::Cancelled,
                false => PullError::Files(e),
            })
    })
    .await
    .map_err(|_| PullError::Internal)?
}

/// A reader that counts what it hands out and stops once `cancel` turns true.
struct Counting<'a, R> {
    inner: R,
    progress: &'a Progress,
    cancel: &'a watch::Receiver<bool>,
}

impl<R: std::io::Read> std::io::Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if *self.cancel.borrow() {
            return Err(std::io::Error::other("cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.progress.done.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// The `error` of a refusing peer's JSON body, if it sends one in time.
async fn error_message(f: &mut Framed) -> Option<String> {
    let mut body = Vec::new();
    while let Ok(Ok(Some(c))) = tokio::time::timeout(CHUNK_TIMEOUT, f.next_body()).await {
        body.extend_from_slice(&c);
        if body.len() > MAX_ERROR_BODY {
            return None;
        }
    }
    let v: serde_json::Value = serde_json::from_slice(&body).ok()?;
    v.get("error")?.as_str().map(str::to_string)
}

/// A cancel receiver that never fires (and the sender that keeps it so).
pub(crate) fn no_cancel() -> (watch::Sender<bool>, watch::Receiver<bool>) {
    watch::channel(false)
}
