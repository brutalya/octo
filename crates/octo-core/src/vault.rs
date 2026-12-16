//! The vault: sealed copies of Private kept by devices that store encrypted (network v2).
//!
//! A full device seals its Private files with keys derived from the master key (so from the
//! recovery phrase) and sends them to every device that stores encrypted. The keeper holds,
//! per owner device, `<data>/vault/<owner>/index` and `blobs/<id>`: it sees sizes and counts,
//! never names, content or content hashes. A blob id is a keyed hash of the content hash, so
//! the same content is stored once and the keeper cannot test a guess. Blobs and the index
//! are sealed with the chunked stream of `crypto::stream`, each bound to its id (a blob) or
//! its owner (the index), so the keeper cannot swap them.

use crate::crypto::Key;
use crate::crypto::stream::{Decryptor, Encryptor};
use crate::files::FileKind;
use crate::recovery::MasterKey;
use blake2::{Blake2s256, Digest};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const BLOB_AAD: &[u8] = b"octo-vault-blob-v1:";
const INDEX_AAD: &[u8] = b"octo-vault-index-v1:";

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("bad vault id")]
    BadId,
    #[error("vault upload larger than announced")]
    TooLarge,
    #[error("vault upload shorter than announced")]
    Short,
    #[error("vault data does not open with this key")]
    Sealed,
    #[error("not in the vault")]
    NotFound,
    #[error("vault: {0}")]
    Io(#[from] io::Error),
}

/// One entry of an owner's Private, as the vault index records it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VaultEntry {
    pub path: String,
    pub kind: FileKind,
    pub size: u64,
    pub modified: i64,
    /// BLAKE2s-256 hex of the plaintext; empty for a directory.
    #[serde(default)]
    pub hash: String,
    /// The blob holding the content; empty for a directory.
    #[serde(default)]
    pub blob: String,
}

/// An owner's whole Private at time `ts` (Unix ms).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VaultIndex {
    pub owner: String,
    pub ts: u64,
    pub entries: Vec<VaultEntry>,
}

/// The keys sealing a vault, derived from the master key.
pub struct VaultKeys {
    seal: Key,
    ids: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for VaultKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VaultKeys(..)")
    }
}

impl VaultKeys {
    pub fn from_master(m: &MasterKey) -> Self {
        Self {
            seal: Key::from_bytes(*m.derive(b"vault-seal-v1")),
            ids: m.derive(b"vault-id-v1"),
        }
    }

    /// The blob id of content with hash `content_hash`: 64 lowercase hex digits.
    pub fn blob_id(&self, content_hash: &str) -> String {
        let mut h = Blake2s256::new();
        h.update(b"octo-vault-blob-id-v1");
        h.update(&self.ids[..]);
        h.update(content_hash.as_bytes());
        hex(&h.finalize())
    }

    /// Seals what is written to it as blob `id`; `finish` returns `w`.
    pub fn seal_blob<W: Write>(&self, id: &str, w: W) -> io::Result<Encryptor<W>> {
        Encryptor::new(&self.seal, &aad(BLOB_AAD, id), w)
    }

    /// Opens blob `id`; a read error of kind `InvalidData` means another key or id, or
    /// tampered data.
    pub fn open_blob<R: Read>(&self, id: &str, r: R) -> io::Result<Decryptor<R>> {
        Decryptor::new(&self.seal, &aad(BLOB_AAD, id), r)
    }

    pub fn seal_index(&self, idx: &VaultIndex) -> Result<Vec<u8>, VaultError> {
        let plain = Zeroizing::new(serde_json::to_vec(idx).map_err(io::Error::other)?);
        let mut enc = Encryptor::new(&self.seal, &aad(INDEX_AAD, &idx.owner), Vec::new())?;
        enc.write_all(&plain)?;
        Ok(enc.finish()?)
    }

    /// The index of `owner`: one sealed for another owner or with another key does not open.
    pub fn open_index(&self, owner: &str, sealed: &[u8]) -> Result<VaultIndex, VaultError> {
        let mut plain = Zeroizing::new(Vec::new());
        Decryptor::new(&self.seal, &aad(INDEX_AAD, owner), sealed)
            .and_then(|mut d| d.read_to_end(&mut plain))
            .map_err(|_| VaultError::Sealed)?;
        let idx: VaultIndex = serde_json::from_slice(&plain).map_err(|_| VaultError::Sealed)?;
        if idx.owner != owner {
            return Err(VaultError::Sealed);
        }
        Ok(idx)
    }
}

fn aad(prefix: &[u8], id: &str) -> Vec<u8> {
    [prefix, id.as_bytes()].concat()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// A device id as an owner directory: base32 lowercase, as `NodeId` prints it.
fn valid_owner(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'))
}

pub fn valid_blob_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The vaults this device keeps for others: `<root>/<owner>/{index, blobs/<id>}`.
pub struct VaultStore {
    root: PathBuf,
}

impl VaultStore {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }

    fn owner_dir(&self, owner: &str) -> Result<PathBuf, VaultError> {
        if !valid_owner(owner) {
            return Err(VaultError::BadId);
        }
        Ok(self.root.join(owner))
    }

    fn blob_path(&self, owner: &str, id: &str) -> Result<PathBuf, VaultError> {
        if !valid_blob_id(id) {
            return Err(VaultError::BadId);
        }
        Ok(self.owner_dir(owner)?.join("blobs").join(id))
    }

    /// The ids of `ids` not held for `owner`, in the order given.
    pub fn missing(&self, owner: &str, ids: &[String]) -> Result<Vec<String>, VaultError> {
        let mut out = Vec::new();
        for id in ids {
            if !self.blob_path(owner, id)?.is_file() {
                out.push(id.clone());
            }
        }
        Ok(out)
    }

    /// Stores blob `id` of `owner` from `src`, exactly `size` bytes. Nothing is kept unless
    /// all of it arrived.
    pub fn put_blob(
        &self,
        owner: &str,
        id: &str,
        src: &mut dyn Read,
        size: u64,
    ) -> Result<(), VaultError> {
        let path = self.blob_path(owner, id)?;
        put(&path, src, size)
    }

    /// Replaces the index of `owner` (exactly `size` bytes) atomically.
    pub fn put_index(&self, owner: &str, src: &mut dyn Read, size: u64) -> Result<(), VaultError> {
        let path = self.owner_dir(owner)?.join("index");
        put(&path, src, size)
    }

    pub fn index(&self, owner: &str) -> Result<Option<Vec<u8>>, VaultError> {
        match std::fs::read(self.owner_dir(owner)?.join("index")) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The sealed index of `owner` as a file, with its size.
    pub fn open_index(&self, owner: &str) -> Result<(u64, std::fs::File), VaultError> {
        let f = match std::fs::File::open(self.owner_dir(owner)?.join("index")) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(VaultError::NotFound),
            Err(e) => return Err(e.into()),
        };
        Ok((f.metadata()?.len(), f))
    }

    /// The owners whose index is kept here, sorted.
    pub fn owners(&self) -> Result<Vec<String>, VaultError> {
        let rd = match std::fs::read_dir(&self.root) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for e in rd {
            let name = e?.file_name().to_string_lossy().into_owned();
            if valid_owner(&name) && self.root.join(&name).join("index").is_file() {
                out.push(name);
            }
        }
        out.sort();
        Ok(out)
    }

    pub fn open_blob(&self, owner: &str, id: &str) -> Result<std::fs::File, VaultError> {
        match std::fs::File::open(self.blob_path(owner, id)?) {
            Ok(f) => Ok(f),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(VaultError::NotFound),
            Err(e) => Err(e.into()),
        }
    }

    /// Deletes the blobs of `owner` not in `keep`; returns how many.
    pub fn retain(&self, owner: &str, keep: &HashSet<String>) -> Result<usize, VaultError> {
        let dir = self.owner_dir(owner)?.join("blobs");
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        let mut dropped = 0;
        for e in rd {
            let e = e?;
            let name = e.file_name();
            let name = name.to_string_lossy();
            // Leftover temp files go too; they are never kept.
            if !keep.contains(name.as_ref()) {
                std::fs::remove_file(e.path())?;
                if valid_blob_id(&name) {
                    dropped += 1;
                }
            }
        }
        Ok(dropped)
    }

    /// Deletes every vault kept here.
    pub fn clear(&self) -> Result<(), VaultError> {
        match std::fs::remove_dir_all(&self.root) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

/// Writes `src` to a temp file beside `path` and renames it into place once all of it
/// (exactly `size` bytes) is written and synced.
fn put(path: &Path, src: &mut dyn Read, size: u64) -> Result<(), VaultError> {
    let dir = path.parent().ok_or(VaultError::BadId)?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let written = (|| {
        let mut f = crate::fsutil::create_new_private(&tmp)?;
        let n = io::copy(&mut src.take(size.saturating_add(1)), &mut f)?;
        if n > size {
            return Err(VaultError::TooLarge);
        }
        if n < size {
            return Err(VaultError::Short);
        }
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}
