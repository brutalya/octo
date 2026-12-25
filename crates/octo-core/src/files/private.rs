use super::path::normalize;
use super::{FileEntry, FileKind, FilesError, HashedEntry};
use crate::crypto::stream::{Decryptor, Encryptor};
use crate::crypto::{CryptoError, Key, decrypt, encrypt};
use crate::fsutil::now_ms;
use blake2::{Blake2s256, Digest};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tokio::sync::watch;

const INDEX_AAD: &[u8] = b"octo-private-index-v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    /// Random blob name for files; empty for directories.
    id: String,
    path: String,
    kind: FileKind,
    size: u64,
    created_at: i64,
    modified: i64,
    /// BLAKE2s-256 hex of the plaintext (files only).
    #[serde(default)]
    hash: String,
    /// Tombstone of the removed whole-space sync (4b); dropped when an index is opened.
    #[serde(default, skip_serializing)]
    deleted: bool,
    /// Blob format: 0/1 = one-shot (`nonce || ciphertext`), 2 = chunked stream.
    #[serde(default)]
    v: u8,
}

/// Format of the blobs written now (see `crypto::stream`).
const BLOB_V2: u8 = 2;

#[derive(Serialize, Deserialize, Default)]
struct Index {
    entries: Vec<Entry>,
}

impl Index {
    fn find(&self, path: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.path == path)
    }

    fn has_children(&self, path: &str) -> bool {
        let prefix = format!("{path}/");
        self.entries.iter().any(|e| e.path.starts_with(&prefix))
    }

    fn take(&mut self, path: &str) -> Option<Entry> {
        let i = self.entries.iter().position(|e| e.path == path)?;
        Some(self.entries.remove(i))
    }

    /// Adds the missing ancestor directories of `path`. Nothing changes on error.
    fn ensure_parents(&mut self, path: &str, now: i64) -> Result<(), FilesError> {
        let mut cur = String::new();
        let parts: Vec<&str> = path.split('/').collect();
        let mut missing = vec![];
        for part in &parts[..parts.len() - 1] {
            if !cur.is_empty() {
                cur.push('/');
            }
            cur.push_str(part);
            match self.find(&cur) {
                Some(e) if e.kind == FileKind::File => return Err(FilesError::NotDir),
                Some(_) => {}
                None => missing.push(cur.clone()),
            }
        }
        for m in missing {
            self.entries.push(dir_entry(&m, now));
        }
        Ok(())
    }
}

fn dir_entry(path: &str, now: i64) -> Entry {
    Entry {
        id: String::new(),
        path: path.into(),
        kind: FileKind::Dir,
        size: 0,
        created_at: now,
        modified: now,
        hash: String::new(),
        deleted: false,
        v: 0,
    }
}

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

/// Encrypted file store. Blobs are named by random id; names, sizes and the tree live
/// only in the encrypted `index.bin`. Plaintext is never written to disk.
pub struct PrivateFiles {
    root: PathBuf,
    key: Key,
    index: Mutex<Index>,
    /// Told after every change of the index.
    changed: watch::Sender<()>,
}

impl PrivateFiles {
    /// Opening also removes leftovers of interrupted writes (a stale `index.bin.tmp`, blobs no
    /// index entry refers to) and the tombstones of the removed whole-space sync.
    pub fn open(root: &Path, key: Key) -> Result<Self, FilesError> {
        Self::open_telling(root, key, watch::Sender::new(()))
    }

    /// As [`Self::open`]; every change is told to `changed`.
    pub fn open_telling(
        root: &Path,
        key: Key,
        changed: watch::Sender<()>,
    ) -> Result<Self, FilesError> {
        std::fs::create_dir_all(root)?;
        let mut index: Index = match std::fs::read(root.join("index.bin")) {
            Ok(bytes) => {
                let plain = decrypt(&key, &bytes, INDEX_AAD)?;
                serde_json::from_slice(&plain).map_err(|_| FilesError::Corrupt)?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Index::default(),
            Err(e) => return Err(e.into()),
        };
        let before = index.entries.len();
        index.entries.retain(|e| !e.deleted);
        let mut stale = index.entries.len() != before;
        // v1 indexes have no hashes: compute them from the blobs (sharing needs them).
        for e in &mut index.entries {
            if e.kind == FileKind::File && e.hash.is_empty() {
                // (only v1 blobs lack a hash: they are one-shot and small)
                let plain = std::fs::read(root.join(&e.id))
                    .map_err(FilesError::from)
                    .and_then(|ct| Ok(decrypt(&key, &ct, e.id.as_bytes())?));
                if let Ok(plain) = plain {
                    e.hash = content_hash(&plain);
                    stale = true;
                }
            }
        }
        sweep(root, &index);
        let s = Self {
            root: root.into(),
            key,
            index: Mutex::new(index),
            changed,
        };
        if stale {
            s.save_index(&s.lock())?;
        }
        Ok(s)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn write_private(&self, path: &Path, data: &[u8]) -> Result<(), FilesError> {
        let mut f = crate::fsutil::create_new_private(path)?;
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    }

    fn save_index(&self, index: &Index) -> Result<(), FilesError> {
        let plain = serde_json::to_vec(index).map_err(|_| FilesError::Serialize)?;
        let ct = encrypt(&self.key, &plain, INDEX_AAD)?;
        let tmp = self.root.join("index.bin.tmp");
        let _ = std::fs::remove_file(&tmp);
        self.write_private(&tmp, &ct)?;
        std::fs::rename(&tmp, self.root.join("index.bin"))?;
        self.changed.send_replace(());
        Ok(())
    }

    fn blob(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// Opens blob `id` (format `v`) for reading from plaintext byte `at`. One-shot (v1) blobs
    /// are decrypted whole.
    fn open_blob(&self, id: &str, v: u8, at: u64) -> Result<BlobReader, FilesError> {
        let f = std::fs::File::open(self.blob(id))?;
        if v < BLOB_V2 {
            let mut ct = Vec::new();
            std::io::BufReader::new(f).read_to_end(&mut ct)?;
            let plain = decrypt(&self.key, &ct, id.as_bytes())?;
            let mut r = std::io::Cursor::new(plain);
            r.set_position(at);
            return Ok(Box::new(r));
        }
        let r = std::io::BufReader::with_capacity(128 * 1024, f);
        let mut r = Decryptor::new(&self.key, id.as_bytes(), r).map_err(stream_err)?;
        if at > 0 {
            r.skip_to(at).map_err(stream_err)?;
        }
        Ok(Box::new(r))
    }

    /// Encrypts `src` into a new chunked blob; returns its id, the plaintext hash and size.
    /// The blob is written to `<id>.part`, synced and renamed: nothing partial is left.
    fn store_blob(&self, src: &mut dyn Read) -> Result<(String, String, u64), FilesError> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let tmp = self.root.join(format!("{id}.part"));
        let r = (|| -> Result<(String, u64), FilesError> {
            let mut f = crate::fsutil::create_new_private(&tmp)?;
            let w = std::io::BufWriter::with_capacity(256 * 1024, &mut f);
            let mut enc = Encryptor::new(&self.key, id.as_bytes(), w)?;
            let (hash, len) = copy_hashed(src, &mut enc)?;
            enc.finish()?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, self.blob(&id))?;
            Ok((hash, len))
        })();
        match r {
            Ok((hash, len)) => Ok((id, hash, len)),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    fn remove_blob(&self, id: &str) {
        if !id.is_empty() {
            let _ = std::fs::remove_file(self.blob(id));
        }
    }

    pub fn list(&self) -> Result<Vec<FileEntry>, FilesError> {
        let mut out: Vec<FileEntry> = self
            .lock()
            .entries
            .iter()
            .map(|e| FileEntry {
                path: e.path.clone(),
                kind: e.kind,
                size: e.size,
                modified: e.modified,
            })
            .collect();
        super::sort_entries(&mut out);
        Ok(out)
    }

    /// Every entry with the content hash of files (empty for directories), unsorted.
    pub fn hashed(&self) -> Result<Vec<HashedEntry>, FilesError> {
        Ok(self
            .lock()
            .entries
            .iter()
            .map(|e| HashedEntry {
                entry: FileEntry {
                    path: e.path.clone(),
                    kind: e.kind,
                    size: e.size,
                    modified: e.modified,
                },
                hash: e.hash.clone(),
            })
            .collect())
    }

    pub fn write(&self, path: &str, data: &[u8]) -> Result<FileEntry, FilesError> {
        self.write_from(path, &mut &data[..])
    }

    /// Streams `src` into a new blob, then points `path` at it (replacing an older version).
    pub fn write_from(&self, path: &str, src: &mut dyn Read) -> Result<FileEntry, FilesError> {
        self.write_from_mode(path, src, false, None)
    }

    /// As [`Self::write_from`], but fails with `Exists` (and keeps nothing) when `path`
    /// exists by the time the blob is written: a pull never replaces a file put here meanwhile.
    pub fn write_new_from(&self, path: &str, src: &mut dyn Read) -> Result<FileEntry, FilesError> {
        self.write_from_mode(path, src, true, None)
    }

    /// As [`Self::write_new_from`], but keeps nothing (`HashMismatch`) unless the content
    /// hashes to `hash`: the file never shows up in the index with other content.
    pub fn write_new_checked(
        &self,
        path: &str,
        src: &mut dyn Read,
        hash: &str,
    ) -> Result<FileEntry, FilesError> {
        self.write_from_mode(path, src, true, Some(hash))
    }

    fn write_from_mode(
        &self,
        path: &str,
        src: &mut dyn Read,
        create_only: bool,
        expect: Option<&str>,
    ) -> Result<FileEntry, FilesError> {
        let path = non_root(path)?;
        let check = |index: &Index| -> Result<(), FilesError> {
            match index.find(&path) {
                Some(e) if e.kind == FileKind::Dir => return Err(FilesError::IsDir),
                Some(_) if create_only => return Err(FilesError::Exists),
                _ => {}
            }
            let mut probe = Index {
                entries: index.entries.clone(),
            };
            probe.ensure_parents(&path, 0)
        };
        // Fail early, before streaming; checked again once the blob is written.
        check(&self.lock())?;
        let (id, hash, size) = self.store_blob(src)?;
        if expect.is_some_and(|h| h != hash) {
            self.remove_blob(&id);
            return Err(FilesError::HashMismatch);
        }
        let mut index = self.lock();
        if let Err(e) = check(&index) {
            self.remove_blob(&id);
            return Err(e);
        }
        let now = now_ms();
        let mut next = Index {
            entries: index.entries.clone(),
        };
        next.ensure_parents(&path, now)?;
        let old = next.take(&path);
        let created_at = old.as_ref().map(|e| e.created_at).unwrap_or(now);
        let old_id = old.map(|e| e.id).unwrap_or_default();
        next.entries.push(Entry {
            id: id.clone(),
            path: path.clone(),
            kind: FileKind::File,
            size,
            created_at,
            modified: now,
            hash,
            deleted: false,
            v: BLOB_V2,
        });
        if let Err(e) = self.save_index(&next) {
            self.remove_blob(&id);
            return Err(e);
        }
        *index = next;
        self.remove_blob(&old_id);
        Ok(FileEntry {
            path,
            kind: FileKind::File,
            size,
            modified: now,
        })
    }

    /// Plaintext size from the index, without decrypting.
    pub fn size(&self, path: &str) -> Result<u64, FilesError> {
        let path = non_root(path)?;
        let index = self.lock();
        let e = index.find(&path).ok_or(FilesError::NotFound)?;
        if e.kind == FileKind::Dir {
            return Err(FilesError::IsDir);
        }
        Ok(e.size)
    }

    pub fn read(&self, path: &str) -> Result<Vec<u8>, FilesError> {
        let (size, mut r) = self.open_read(path)?;
        let mut out = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
        r.read_to_end(&mut out).map_err(stream_err)?;
        Ok(out)
    }

    /// The plaintext size and a reader that decrypts as it goes (bounded memory for chunked
    /// blobs). A read error of kind `InvalidData` means tampered or truncated data.
    pub fn open_read(&self, path: &str) -> Result<(u64, BlobReader), FilesError> {
        self.open_version(path, |_, _| 0)
            .map(|(size, _, _, r)| (size, r))
    }

    /// [`open_read`](Self::open_read) with a tag of the file's version (its blob's random id,
    /// new with every write), read from the byte that `start` picks.
    pub(super) fn open_version(
        &self,
        path: &str,
        start: impl Fn(u64, &str) -> u64,
    ) -> Result<(u64, String, u64, BlobReader), FilesError> {
        let path = non_root(path)?;
        let mut attempt = 0;
        loop {
            let (id, v, size) = {
                let index = self.lock();
                let e = index.find(&path).ok_or(FilesError::NotFound)?;
                if e.kind == FileKind::Dir {
                    return Err(FilesError::IsDir);
                }
                (e.id.clone(), e.v, e.size)
            };
            let from = start(size, &id).min(size);
            match self.open_blob(&id, v, from) {
                // The file was replaced between lookup and open (its old blob is gone):
                // look it up again once.
                Err(FilesError::Io(e))
                    if e.kind() == std::io::ErrorKind::NotFound && attempt == 0 =>
                {
                    attempt += 1;
                }
                r => return r.map(|r| (size, id, from, r)),
            }
        }
    }

    pub fn mkdir(&self, path: &str) -> Result<(), FilesError> {
        let path = non_root(path)?;
        let mut index = self.lock();
        match index.find(&path) {
            Some(e) if e.kind == FileKind::File => return Err(FilesError::Exists),
            Some(_) => return Ok(()),
            None => {}
        }
        let now = now_ms();
        let mut next = Index {
            entries: index.entries.clone(),
        };
        next.ensure_parents(&path, now)?;
        next.entries.push(dir_entry(&path, now));
        self.save_index(&next)?;
        *index = next;
        Ok(())
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<(), FilesError> {
        let from = non_root(from)?;
        let to = non_root(to)?;
        if to == from || to.starts_with(&format!("{from}/")) {
            return Err(FilesError::Invalid);
        }
        let mut index = self.lock();
        if index.find(&from).is_none() {
            return Err(FilesError::NotFound);
        }
        if index.find(&to).is_some() {
            return Err(FilesError::Exists);
        }
        let mut next = Index {
            entries: index.entries.clone(),
        };
        next.ensure_parents(&to, now_ms())?;
        let prefix = format!("{from}/");
        for e in &mut next.entries {
            if e.path == from {
                e.path = to.clone();
            } else if let Some(rest) = e.path.strip_prefix(&prefix) {
                e.path = format!("{to}/{rest}");
            }
        }
        self.save_index(&next)?;
        *index = next;
        Ok(())
    }

    pub fn delete(&self, path: &str) -> Result<(), FilesError> {
        let path = non_root(path)?;
        let mut index = self.lock();
        let e = index.find(&path).ok_or(FilesError::NotFound)?;
        if e.kind == FileKind::Dir && index.has_children(&path) {
            return Err(FilesError::NotEmpty);
        }
        let mut next = Index {
            entries: index.entries.clone(),
        };
        let old = next.take(&path).ok_or(FilesError::NotFound)?;
        self.save_index(&next)?;
        *index = next;
        self.remove_blob(&old.id);
        Ok(())
    }
}

/// Removes leftovers of interrupted writes: a stale `index.bin.tmp`, partial blobs
/// (`<id>.part`) and blob files (32 hex chars) that no index entry refers to. Unknown files
/// are left alone.
fn sweep(root: &Path, index: &Index) {
    let _ = std::fs::remove_file(root.join("index.bin.tmp"));
    let used: HashSet<&str> = index
        .entries
        .iter()
        .filter(|e| !e.id.is_empty())
        .map(|e| e.id.as_str())
        .collect();
    let Ok(dir) = std::fs::read_dir(root) else {
        return;
    };
    for e in dir.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        let is_id = |n: &str| n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit());
        let partial = name.strip_suffix(".part").is_some_and(is_id);
        let blob_like = is_id(name);
        if (partial || (blob_like && !used.contains(name)))
            && e.file_type().is_ok_and(|t| t.is_file())
        {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn non_root(path: &str) -> Result<String, FilesError> {
    let n = normalize(path)?;
    if n.is_empty() {
        Err(FilesError::Invalid)
    } else {
        Ok(n)
    }
}
