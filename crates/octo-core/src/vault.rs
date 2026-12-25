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
    #[error("not enough space for the vault")]
    NoSpace,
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

/// A file, or a version of one, that its owner no longer has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoneEntry {
    #[serde(flatten)]
    pub entry: VaultEntry,
    /// When the owner noticed (Unix ms).
    pub at: u64,
}

/// An owner's whole Private at time `ts` (Unix ms).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VaultIndex {
    pub owner: String,
    pub ts: u64,
    pub entries: Vec<VaultEntry>,
    /// Files deleted or replaced on the owner, whose content the vault still has. Apart from
    /// `entries`, so an older node never takes them for files that are there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<GoneEntry>,
}

impl VaultIndex {
    /// Takes over from the index before this one what the owner has no more: files deleted or
    /// replaced since (marked `now`) and those gone before. A renamed file is not gone, and
    /// neither is one that is back.
    pub fn carry(&mut self, prev: VaultIndex, now: u64) {
        let is_file = |e: &&VaultEntry| e.kind == FileKind::File;
        let before: HashSet<&str> = prev.entries.iter().map(|e| e.path.as_str()).collect();
        let live: HashSet<(&str, &str)> = self
            .entries
            .iter()
            .filter(is_file)
            .map(|e| (e.path.as_str(), e.blob.as_str()))
            .collect();
        let moved: HashSet<&str> = self
            .entries
            .iter()
            .filter(is_file)
            .filter(|e| !before.contains(e.path.as_str()))
            .map(|e| e.blob.as_str())
            .collect();
        let fresh = prev
            .entries
            .iter()
            .filter(is_file)
            .filter(|e| !moved.contains(e.blob.as_str()))
            .map(|e| GoneEntry {
                entry: e.clone(),
                at: now,
            });
        let mut seen = HashSet::new();
        let mut gone: Vec<GoneEntry> = fresh
            .chain(prev.gone)
            .filter(|g| !live.contains(&(g.entry.path.as_str(), g.entry.blob.as_str())))
            .filter(|g| seen.insert((g.entry.path.clone(), g.entry.blob.clone())))
            .collect();
        gone.sort_by(|a, b| (&a.entry.path, a.at).cmp(&(&b.entry.path, b.at)));
        self.gone = gone;
    }
}

/// How far an owner's upload to a vault is, as the owner last said it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OwnerProgress {
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// When this was said, and when the vault last had everything (Unix ms, keeper's clock).
    pub at: u64,
    pub up_to_date_at: Option<u64>,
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

    /// How far each owner here is, sorted by owner. One that sent no progress (an older
    /// version) counts as up to date when its index came.
    pub fn progress(&self) -> Result<Vec<(String, OwnerProgress)>, VaultError> {
        let rd = match std::fs::read_dir(&self.root) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for e in rd {
            let name = e?.file_name().to_string_lossy().into_owned();
            if !valid_owner(&name) {
                continue;
            }
            let dir = self.root.join(&name);
            let sent = std::fs::read(dir.join("progress"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
            let known = sent.or_else(|| {
                let at = std::fs::metadata(dir.join("index")).ok()?.modified().ok()?;
                let ms = at.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
                Some(OwnerProgress {
                    at: ms,
                    up_to_date_at: Some(ms),
                    ..Default::default()
                })
            });
            if let Some(p) = known {
                out.push((name, p));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    /// Records how far `owner` is.
    pub fn put_progress(&self, owner: &str, p: &OwnerProgress) -> Result<(), VaultError> {
        let path = self.owner_dir(owner)?.join("progress");
        let b = serde_json::to_vec(p).map_err(io::Error::other)?;
        put(&path, &mut &b[..], b.len() as u64)
    }

    /// Bytes the vaults take here.
    pub fn used(&self) -> Result<u64, VaultError> {
        fn sum(dir: &Path) -> io::Result<u64> {
            let rd = match std::fs::read_dir(dir) {
                Ok(rd) => rd,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
                Err(e) => return Err(e),
            };
            let mut n = 0;
            for e in rd {
                let e = e?;
                n += match e.metadata() {
                    Ok(m) if m.is_dir() => sum(&e.path())?,
                    Ok(m) => m.len(),
                    // A temp file renamed meanwhile.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
                    Err(e) => return Err(e),
                };
            }
            Ok(n)
        }
        Ok(sum(&self.root)?)
    }

    /// Bytes free on the disk of the vaults (whose folder need not exist yet).
    pub fn free(&self) -> Result<u64, VaultError> {
        let dir = self.root.ancestors().find(|d| d.is_dir());
        Ok(fs4::available_space(dir.unwrap_or(&self.root))?)
    }

    /// Refuses (`NoSpace`) unless `size` more bytes fit and leave `reserve` free.
    pub fn ensure_space(&self, size: u64, reserve: u64) -> Result<(), VaultError> {
        match size.saturating_add(reserve) > self.free()? {
            true => Err(VaultError::NoSpace),
            false => Ok(()),
        }
    }

    /// Deletes what uploads cut off by a crash left (`tmp-*`). Only before any upload runs.
    pub fn sweep(&self) -> Result<(), VaultError> {
        let list = |dir: &Path| match std::fs::read_dir(dir) {
            Ok(rd) => rd.collect::<io::Result<Vec<_>>>(),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(vec![])
            }
            Err(e) => Err(e),
        };
        for owner in list(&self.root)? {
            if !valid_owner(&owner.file_name().to_string_lossy()) {
                continue;
            }
            let mut files = list(&owner.path())?;
            files.extend(list(&owner.path().join("blobs"))?);
            for f in files {
                if f.file_name().to_string_lossy().starts_with("tmp-") {
                    std::fs::remove_file(f.path())?;
                }
            }
        }
        Ok(())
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
