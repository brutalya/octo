//! Bridges between async byte streams and the blocking `Read` the file store uses, so files
//! move through the server in small chunks instead of whole in memory.
use axum::body::{Body, Bytes};
use std::io::{self, Read};
use tokio::sync::mpsc;

/// Chunks in flight between the two sides (each up to `CHUNK` or a network frame).
const DEPTH: usize = 8;
const CHUNK: usize = 64 * 1024;

/// The sending half: chunks go in, an `Err` (or dropping it early with [`Feed::fail`]) makes
/// the reader fail, so a cut transfer never ends as a complete short file.
pub struct Feed(mpsc::Sender<io::Result<Bytes>>);

impl Feed {
    /// `false` once the reader is gone (it failed or finished early).
    pub async fn send(&self, b: Bytes) -> bool {
        self.0.send(Ok(b)).await.is_ok()
    }

    /// Makes the reader fail with `why`.
    pub async fn fail(self, why: &str) {
        let _ = self.0.send(Err(io::Error::other(why.to_string()))).await;
    }
}

/// A blocking reader over chunks sent from async code; use it inside `spawn_blocking`.
pub struct ChannelReader {
    rx: mpsc::Receiver<io::Result<Bytes>>,
    cur: Bytes,
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.cur.is_empty() {
            match self.rx.blocking_recv() {
                Some(Ok(b)) => self.cur = b,
                Some(Err(e)) => return Err(e),
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.cur.len());
        buf[..n].copy_from_slice(&self.cur[..n]);
        self.cur = self.cur.slice(n..);
        Ok(n)
    }
}

/// A feed and the reader it fills.
pub fn channel() -> (Feed, ChannelReader) {
    let (tx, rx) = mpsc::channel(DEPTH);
    (
        Feed(tx),
        ChannelReader {
            rx,
            cur: Bytes::new(),
        },
    )
}

/// A response body read from `r` on a blocking thread; a read error cuts the body off (the
/// client sees an incomplete response, never a short file passed off as whole).
pub fn reader_body(mut r: impl Read + Send + 'static) -> Body {
    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(DEPTH);
    tokio::task::spawn_blocking(move || {
        loop {
            let mut buf = vec![0u8; CHUNK];
            match r.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => {
                    buf.truncate(n);
                    if tx.blocking_send(Ok(Bytes::from(buf))).is_err() {
                        return; // the client went away
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    eprintln!("octo: reading a file for a response failed: {e}");
                    let _ = tx.blocking_send(Err(e));
                    return;
                }
            }
        }
    });
    Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx))
}

/// A blocking writer whose bytes become a response body (use it inside `spawn_blocking`).
/// [`BodyWriter::close`] ends the body; dropping it unclosed cuts the body off with an error.
pub struct BodyWriter {
    tx: mpsc::Sender<io::Result<Bytes>>,
    closed: bool,
}

impl BodyWriter {
    /// Ends the body normally.
    pub fn close(mut self) {
        self.closed = true;
    }
}

impl io::Write for BodyWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tx
            .blocking_send(Ok(Bytes::copy_from_slice(buf)))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the client went away"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for BodyWriter {
    fn drop(&mut self) {
        if !self.closed {
            // Best effort (never blocks): a body cut off without it still ends early.
            let _ = self.tx.try_send(Err(io::Error::other("response cut off")));
        }
    }
}

/// A writer and the response body it fills.
pub fn writer_body() -> (BodyWriter, Body) {
    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(DEPTH);
    let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
    (BodyWriter { tx, closed: false }, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn chunks_arrive_in_order_and_an_error_reaches_the_reader() {
        let (feed, mut r) = channel();
        let reader = tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            let res = r.read_to_end(&mut out);
            (out, res.is_err())
        });
        assert!(feed.send(Bytes::from_static(b"abc")).await);
        assert!(feed.send(Bytes::from_static(b"def")).await);
        feed.fail("cut").await;
        let (out, failed) = reader.await.unwrap();
        assert_eq!(out, b"abcdef");
        assert!(failed);
    }

    #[tokio::test]
    async fn a_reader_becomes_a_body() {
        let data: Vec<u8> = (0..200_000).map(|i| (i % 7) as u8).collect();
        let body = reader_body(std::io::Cursor::new(data.clone()));
        let got = body.collect().await.unwrap().to_bytes();
        assert_eq!(got.to_vec(), data);
    }

    #[tokio::test]
    async fn a_writer_fills_a_body_and_an_unclosed_one_cuts_it_off() {
        use std::io::Write;
        let (mut w, body) = writer_body();
        tokio::task::spawn_blocking(move || {
            w.write_all(b"abc").unwrap();
            w.write_all(b"def").unwrap();
            w.close();
        });
        assert_eq!(body.collect().await.unwrap().to_bytes().as_ref(), b"abcdef");

        let (mut w, body) = writer_body();
        tokio::task::spawn_blocking(move || {
            w.write_all(b"abc").unwrap();
            drop(w);
        });
        assert!(body.collect().await.is_err());
    }
}
