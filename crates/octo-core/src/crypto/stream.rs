//! Chunked authenticated encryption (the STREAM construction, as in age): XChaCha20-Poly1305
//! over 64 KiB plaintext segments, so files of any size are sealed and opened with bounded
//! memory.
//!
//! Layout: `MAGIC(8) || prefix(19) || segment*`, each segment `ciphertext || tag(16)`. The
//! nonce of segment `i` is `prefix || i as u32 BE || last`, where `last` is 1 only on the
//! final segment; every segment authenticates `header || aad`. Every segment but the last
//! holds exactly `SEGMENT` bytes of plaintext; the last holds 0..=SEGMENT (0 only for an
//! empty file). So truncation (the last segment is missing its flag), reordering (counter),
//! appending (data after the flagged segment) and mixing segments of two files (random
//! prefix, in nonce and AAD) all fail to open.
use super::Key;
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::{Tag, XChaCha20Poly1305, XNonce};
use std::io::{self, Read, Seek, SeekFrom, Write};

/// Plaintext bytes per segment.
pub const SEGMENT: usize = 64 * 1024;
pub const TAG: usize = 16;
const MAGIC: &[u8; 8] = b"octoSTv2";
const PREFIX_LEN: usize = 19;
pub const HEADER_LEN: usize = MAGIC.len() + PREFIX_LEN;
const CT_SEGMENT: usize = SEGMENT + TAG;

/// Whether `data` starts like a stream (a one-shot blob starts with a random nonce instead).
pub fn is_stream(data: &[u8]) -> bool {
    data.starts_with(MAGIC)
}

/// Size of the sealed form of `plain` bytes.
pub fn encrypted_len(plain: u64) -> u64 {
    let seg = SEGMENT as u64;
    let segments = plain.div_ceil(seg).max(1);
    HEADER_LEN as u64 + plain + segments * TAG as u64
}

fn bad() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "decryption failed (wrong key or corrupted data)",
    )
}

fn nonce(prefix: &[u8; PREFIX_LEN], counter: u32, last: bool) -> XNonce {
    let mut n = [0u8; 24];
    n[..PREFIX_LEN].copy_from_slice(prefix);
    n[PREFIX_LEN..PREFIX_LEN + 4].copy_from_slice(&counter.to_be_bytes());
    n[23] = u8::from(last);
    XNonce::from(n)
}

/// Seals everything written to it into `inner`; `finish` writes the last segment.
pub struct Encryptor<W: Write> {
    cipher: XChaCha20Poly1305,
    prefix: [u8; PREFIX_LEN],
    ad: Vec<u8>,
    buf: Vec<u8>,
    counter: u32,
    inner: W,
}

impl<W: Write> Encryptor<W> {
    /// Writes the header to `inner` right away.
    pub fn new(key: &Key, aad: &[u8], mut inner: W) -> io::Result<Self> {
        let mut prefix = [0u8; PREFIX_LEN];
        rand::fill(&mut prefix[..]);
        let mut ad = Vec::with_capacity(HEADER_LEN + aad.len());
        ad.extend_from_slice(MAGIC);
        ad.extend_from_slice(&prefix);
        inner.write_all(&ad)?;
        ad.extend_from_slice(aad);
        Ok(Self {
            cipher: XChaCha20Poly1305::new((&key.0).into()),
            prefix,
            ad,
            buf: Vec::with_capacity(CT_SEGMENT),
            counter: 0,
            inner,
        })
    }

    fn seal(&mut self, last: bool) -> io::Result<()> {
        let n = nonce(&self.prefix, self.counter, last);
        let tag = self
            .cipher
            .encrypt_inout_detached(&n, &self.ad, self.buf.as_mut_slice().into())
            .map_err(|_| io::Error::other("encryption failed"))?;
        self.inner.write_all(&self.buf)?;
        self.inner.write_all(&tag)?;
        self.buf.clear();
        self.counter = self
            .counter
            .checked_add(1)
            .ok_or_else(|| io::Error::other("file too large to encrypt"))?;
        Ok(())
    }

    /// Seals the last segment and returns the inner writer (flushed).
    pub fn finish(mut self) -> io::Result<W> {
        self.seal(true)?;
        self.inner.flush()?;
        Ok(self.inner)
    }
}

impl<W: Write> Write for Encryptor<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        // A full segment is sealed only once more data follows: the last one may be full.
        if self.buf.len() == SEGMENT {
            self.seal(false)?;
        }
        let n = data.len().min(SEGMENT - self.buf.len());
        self.buf.extend_from_slice(&data[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Opens a stream read from `inner`; a read fails with `InvalidData` on any tampering.
pub struct Decryptor<R: Read> {
    cipher: XChaCha20Poly1305,
    prefix: [u8; PREFIX_LEN],
    ad: Vec<u8>,
    inner: R,
    /// Ciphertext read ahead (up to one segment plus one byte, to tell the last one).
    ct: Vec<u8>,
    plain: Vec<u8>,
    pos: usize,
    counter: u32,
    done: bool,
}

impl<R: Read> Decryptor<R> {
    /// Reads and checks the header.
    pub fn new(key: &Key, aad: &[u8], mut inner: R) -> io::Result<Self> {
        let mut head = [0u8; HEADER_LEN];
        inner.read_exact(&mut head).map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => bad(),
            _ => e,
        })?;
        if !is_stream(&head) {
            return Err(bad());
        }
        let mut prefix = [0u8; PREFIX_LEN];
        prefix.copy_from_slice(&head[MAGIC.len()..]);
        let mut ad = head.to_vec();
        ad.extend_from_slice(aad);
        Ok(Self {
            cipher: XChaCha20Poly1305::new((&key.0).into()),
            prefix,
            ad,
            inner,
            ct: Vec::with_capacity(CT_SEGMENT + 1),
            plain: Vec::new(),
            pos: 0,
            counter: 0,
            done: false,
        })
    }

    /// Opens the next segment into `plain`.
    fn next_segment(&mut self) -> io::Result<()> {
        // Read until one byte past a full segment is buffered, or the end.
        let mut eof = false;
        while self.ct.len() <= CT_SEGMENT {
            let have = self.ct.len();
            self.ct.resize(CT_SEGMENT + 1, 0);
            let n = loop {
                match self.inner.read(&mut self.ct[have..]) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    r => break r,
                }
            };
            let n = match n {
                Ok(n) => n,
                Err(e) => {
                    self.ct.truncate(have);
                    return Err(e);
                }
            };
            self.ct.truncate(have + n);
            if n == 0 {
                eof = true;
                break;
            }
        }
        let last = eof;
        let take = if last { self.ct.len() } else { CT_SEGMENT };
        if take < TAG {
            return Err(bad());
        }
        let mut seg: Vec<u8> = self.ct.drain(..take).collect();
        let (body, tag) = seg.split_at_mut(take - TAG);
        let tag = Tag::try_from(&*tag).map_err(|_| bad())?;
        let n = nonce(&self.prefix, self.counter, last);
        self.cipher
            .decrypt_inout_detached(&n, &self.ad, body.into(), &tag)
            .map_err(|_| bad())?;
        seg.truncate(take - TAG);
        self.plain = seg;
        self.pos = 0;
        self.done = last;
        self.counter = self.counter.checked_add(1).ok_or_else(bad)?;
        Ok(())
    }
}

impl<R: Read + Seek> Decryptor<R> {
    /// Goes on at plaintext byte `at` (at most the length) of a stream just opened. The
    /// segments before it are skipped unread; the ones read are checked as always: each is
    /// bound to its number, the last one to being the last.
    pub fn skip_to(&mut self, at: u64) -> io::Result<()> {
        let segment = at.saturating_sub(1) / SEGMENT as u64;
        self.counter = u32::try_from(segment).map_err(|_| bad())?;
        self.inner.seek(SeekFrom::Start(
            HEADER_LEN as u64 + segment * CT_SEGMENT as u64,
        ))?;
        let rest = at - segment * SEGMENT as u64;
        if io::copy(&mut self.by_ref().take(rest), &mut io::sink())? != rest {
            return Err(bad());
        }
        Ok(())
    }
}

impl<R: Read> Read for Decryptor<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.plain.len() {
            if self.done || buf.is_empty() {
                return Ok(0);
            }
            self.next_segment()?;
        }
        let n = buf.len().min(self.plain.len() - self.pos);
        buf[..n].copy_from_slice(&self.plain[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
