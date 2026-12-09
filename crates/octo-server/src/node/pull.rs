//! Pulling one file from a peer: a tunneled GET streamed into the file store (temp file,
//! then an atomic rename), with progress and cancellation. Memory stays bounded whatever the
//! size; a pull that does not finish leaves nothing behind.
use super::{CHUNK_TIMEOUT, Cmd, HEAD_TIMEOUT, Shared};
use crate::bridge;
use crate::tunnel::{Framed, ReqHead, RespHead};
use octo_core::files::{FileEntry, FilesError};
use octo_core::shares::ShareError;
use octo_core::storage::Space;
use octo_net::identity::NodeId;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::watch;

/// Largest error body read from a refusing peer.
const MAX_ERROR_BODY: usize = 64 * 1024;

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
pub(crate) async fn pull_file(
    sh: &Arc<Shared>,
    peer: NodeId,
    uri: &str,
    space: Space,
    path: &str,
    progress: &Progress,
    cancel: watch::Receiver<bool>,
) -> Result<FileEntry, PullError> {
    let files = sh.hub.files().clone();
    let dest = path.to_string();
    pull_stream(sh, peer, uri, progress, cancel, move |total, mut reader| {
        if let Some(t) = total {
            files.ensure_space(space, t).map_err(PullError::Files)?;
        }
        files
            .write_new_from(space, &dest, &mut reader)
            .map_err(PullError::Files)
    })
    .await
}

/// GETs `uri` from `peer` and hands the body to `sink` on a blocking thread, with the
/// announced length. The reader fails when the transfer stops early (cut, cancelled,
/// offline), so `sink` never takes a short body for a whole one.
pub(crate) async fn pull_stream<T: Send + 'static>(
    sh: &Arc<Shared>,
    peer: NodeId,
    uri: &str,
    progress: &Progress,
    mut cancel: watch::Receiver<bool>,
    sink: impl FnOnce(Option<u64>, bridge::ChannelReader) -> Result<T, PullError> + Send + 'static,
) -> Result<T, PullError> {
    let (stream, link) = sh
        .open(peer)
        .await
        .map_err(|_| PullError::Offline { moved: false })?;
    let lost = |moved: bool| {
        let sh = sh.clone();
        let link = link.clone();
        async move {
            let _ = sh.cmd.send(Cmd::Reset(peer, Some(link))).await;
            PullError::Offline { moved }
        }
    };
    let mut f = Framed::new(stream);
    let head = ReqHead {
        method: "GET".into(),
        uri: uri.into(),
        headers: vec![],
    };
    if f.send_head(&head).await.is_err() || f.finish().await.is_err() {
        return Err(lost(false).await);
    }
    let resp: RespHead = match tokio::time::timeout(HEAD_TIMEOUT, f.read_head()).await {
        Ok(Ok(h)) => h,
        _ => return Err(lost(false).await),
    };
    if resp.status != 200 {
        let msg = error_message(&mut f).await;
        return Err(PullError::Refused {
            status: resp.status,
            msg,
        });
    }
    let total = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<u64>().ok());
    if let Some(t) = total {
        progress.total.store(t, Ordering::Relaxed);
    }
    let (feed, reader) = bridge::channel();
    let writer = tokio::task::spawn_blocking(move || sink(total, reader));
    let cancelled = async {
        // A dropped sender never cancels.
        if cancel.wait_for(|c| *c).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::pin!(cancelled);
    let mut got = 0u64;
    let outcome: Result<(), PullError> = loop {
        tokio::select! {
            _ = &mut cancelled => break Err(PullError::Cancelled),
            r = tokio::time::timeout(CHUNK_TIMEOUT, f.next_body()) => match r {
                Ok(Ok(Some(c))) => {
                    got += c.len() as u64;
                    if total.is_some_and(|t| got > t) {
                        break Err(PullError::Cut);
                    }
                    if !feed.send(c.into()).await {
                        break Ok(()); // the writer failed: its error is the outcome
                    }
                    progress.done.store(got, Ordering::Relaxed);
                }
                Ok(Ok(None)) => {
                    if total.is_some_and(|t| got != t) {
                        break Err(PullError::Cut);
                    }
                    break Ok(());
                }
                _ => break Err(lost(got > 0).await),
            },
        }
    };
    match outcome {
        Ok(()) => {
            feed.finish().await;
            writer.await.map_err(|_| PullError::Internal)?
        }
        Err(e) => {
            f.reset().await;
            feed.fail("transfer stopped").await;
            let _ = writer.await; // removes the temp file
            Err(e)
        }
    }
}

/// Copies a file this device holds into `to_space`/`to_path` (Move to Private of a file
/// that is here), streamed with progress and cancellation like a pull.
pub(crate) async fn copy_local(
    sh: &Arc<Shared>,
    (space, path): (Space, &str),
    (to_space, to_path): (Space, &str),
    progress: &Arc<Progress>,
    cancel: watch::Receiver<bool>,
) -> Result<FileEntry, PullError> {
    let files = sh.hub.files().clone();
    let (src, dest) = (path.to_string(), to_path.to_string());
    let progress = progress.clone();
    tokio::task::spawn_blocking(move || {
        let (size, inner) = files.open_read(space, &src).map_err(|e| match e {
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
