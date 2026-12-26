//! Hashing and streaming of file content, for both spaces.
use super::FilesError;
use crate::crypto::CryptoError;
use blake2::{Blake2s256, Digest};
use std::io::{Read, Write};

/// BLAKE2s-256 hex of plaintext.
pub fn content_hash(data: &[u8]) -> String {
    hex(&Blake2s256::digest(data))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// `content_hash` computed while streaming.
#[derive(Default)]
pub struct Hasher {
    h: Blake2s256,
    len: u64,
}

impl Hasher {
    pub fn update(&mut self, data: &[u8]) {
        self.h.update(data);
        self.len += data.len() as u64;
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn finish(self) -> String {
        hex(&self.h.finalize())
    }
}

/// Copies `src` to `dst` in 64 KiB pieces, hashing the bytes; returns the hash and length.
pub fn copy_hashed(src: &mut dyn Read, dst: &mut dyn Write) -> std::io::Result<(String, u64)> {
    let mut h = Hasher::default();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        h.update(&buf[..n]);
        dst.write_all(&buf[..n])?;
    }
    let len = h.len();
    Ok((h.finish(), len))
}

/// A failed stream open (tampered, truncated, wrong key) is a crypto error, as for one-shot
/// blobs; other I/O errors stay I/O errors.
pub fn stream_err(e: std::io::Error) -> FilesError {
    if e.kind() == std::io::ErrorKind::InvalidData {
        FilesError::Crypto(CryptoError::Decrypt)
    } else {
        FilesError::Io(e)
    }
}

/// Plaintext of a blob, streamed.
pub type BlobReader = Box<dyn Read + Send>;
