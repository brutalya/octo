pub mod path;
pub mod private;
pub mod public;

use crate::crypto::{CryptoError, Key};
use crate::shares::{ShareError, Shares};
use crate::storage::Space;
use path::PathError;
use private::{BlobReader, PrivateFiles};
use public::PublicFiles;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum FileKind {
    File,
    Dir,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct FileEntry {
    pub path: String,
    pub kind: FileKind,
    #[ts(type = "number")]
    pub size: u64,
    /// Unix milliseconds.
    #[ts(type = "number")]
    pub modified: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum FilesError {
    #[error(transparent)]
    Path(#[from] PathError),
    #[error("not found")]
    NotFound,
    #[error("already exists")]
    Exists,
    #[error("directory is not empty")]
    NotEmpty,
    #[error("is a directory")]
    IsDir,
    #[error("a parent is not a directory")]
    NotDir,
    #[error("content hash mismatch")]
    HashMismatch,
    #[error("invalid operation")]
    Invalid,
    #[error("private store: {0}")]
    Crypto(#[from] CryptoError),
    #[error("private index is corrupted")]
    Corrupt,
    #[error("cannot serialize the private index")]
    Serialize,
    #[error("insufficient space: {needed} bytes needed, {free} free")]
    NoSpace { needed: u64, free: u64 },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// Kept free on the target disk besides what a file needs (`Files::ensure_space`).
pub const SPACE_MARGIN: u64 = 256 * 1024 * 1024;

/// Both spaces on disk: `<data>/public` (plain) and `<data>/private` (encrypted).
pub struct Files {
    public: PublicFiles,
    private_root: PathBuf,
    key_path: PathBuf,
    /// Opened (and the key created) on first use.
    private: Mutex<Option<Arc<PrivateFiles>>>,
    shares: Mutex<Option<Arc<Shares>>>,
    node_id: String,
}

impl Files {
    pub fn open(data_dir: &std::path::Path, node_id: &str) -> Result<Self, FilesError> {
        Ok(Self {
            public: PublicFiles::open(&data_dir.join("public"))?,
            private_root: data_dir.join("private"),
            key_path: data_dir.join("keys").join("private.key"),
            private: Mutex::new(None),
            shares: Mutex::new(None),
            node_id: node_id.into(),
        })
    }

    pub fn public_dir(&self) -> &std::path::Path {
        self.public.root()
    }

    /// The node id given at open (stamps share records; must be the network node id).
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    fn private(&self) -> Result<Arc<PrivateFiles>, FilesError> {
        let mut slot = self.private.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = slot.as_ref() {
            return Ok(p.clone());
        }
        let key = Key::load_or_create(&self.key_path)?;
        let p = Arc::new(PrivateFiles::open(&self.private_root, key)?);
        *slot = Some(p.clone());
        Ok(p)
    }

    pub fn list(&self, space: Space) -> Result<Vec<FileEntry>, FilesError> {
        match space {
            Space::Public => self.public.list(),
            Space::Private => self.private()?.list(),
        }
    }

    pub fn write(&self, space: Space, path: &str, data: &[u8]) -> Result<FileEntry, FilesError> {
        match space {
            Space::Public => self.public.write(path, data),
            Space::Private => self.private()?.write(path, data),
        }
    }

    /// Streams `src` into `path` (temp file, then an atomic rename; nothing partial is kept).
    pub fn write_from(
        &self,
        space: Space,
        path: &str,
        src: &mut dyn std::io::Read,
    ) -> Result<FileEntry, FilesError> {
        match space {
            Space::Public => self.public.write_from(path, src),
            Space::Private => self.private()?.write_from(path, src),
        }
    }

    /// As [`Self::write_from`], but fails with `Exists` when `path` exists by the time the
    /// file would land (create-only): pulls and sync never replace a file put here meanwhile.
    pub fn write_new_from(
        &self,
        space: Space,
        path: &str,
        src: &mut dyn std::io::Read,
    ) -> Result<FileEntry, FilesError> {
        match space {
            Space::Public => self.public.write_new_from(path, src),
            Space::Private => self.private()?.write_new_from(path, src),
        }
    }

    /// The size and a reader of `path`; private files are decrypted as they are read.
    pub fn open_read(&self, space: Space, path: &str) -> Result<(u64, BlobReader), FilesError> {
        match space {
            Space::Public => {
                let (n, f) = self.public.open_read(path)?;
                Ok((
                    n,
                    Box::new(std::io::BufReader::with_capacity(128 * 1024, f)),
                ))
            }
            Space::Private => self.private()?.open_read(path),
        }
    }

    fn space_dir(&self, space: Space) -> Result<std::path::PathBuf, FilesError> {
        let dir = match space {
            Space::Public => self.public.root().to_path_buf(),
            Space::Private => self.private_root.clone(),
        };
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// Bytes available to this process on the disk that holds `space`.
    pub fn free_space(&self, space: Space) -> Result<u64, FilesError> {
        Ok(fs4::available_space(self.space_dir(space)?)?)
    }

    /// Refuses (`NoSpace`) unless `size` more bytes (plus encryption overhead for Private and
    /// `SPACE_MARGIN`) fit on the disk that holds `space`.
    pub fn ensure_space(&self, space: Space, size: u64) -> Result<(), FilesError> {
        let stored = match space {
            Space::Public => size,
            Space::Private => crate::crypto::stream::encrypted_len(size),
        };
        let needed = stored.saturating_add(SPACE_MARGIN);
        let free = self.free_space(space)?;
        if needed > free {
            return Err(FilesError::NoSpace { needed, free });
        }
        Ok(())
    }

    /// File size (plaintext for private files) without reading the content.
    pub fn size(&self, space: Space, path: &str) -> Result<u64, FilesError> {
        match space {
            Space::Public => self.public.size(path),
            Space::Private => self.private()?.size(path),
        }
    }

    /// Private files are decrypted in memory only.
    pub fn read(&self, space: Space, path: &str) -> Result<Vec<u8>, FilesError> {
        match space {
            Space::Public => self.public.read(path),
            Space::Private => self.private()?.read(path),
        }
    }

    /// The share units of this device (opened on first use, with the private store).
    pub fn shares(&self) -> Result<Arc<Shares>, FilesError> {
        let mut slot = self.shares.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = slot.as_ref() {
            return Ok(s.clone());
        }
        let private = self.private()?;
        let key = Key::load_or_create(&self.key_path)?;
        let s = Shares::open(
            &self.private_root.join("shares"),
            key,
            &self.node_id,
            private,
        )
        .map_err(|e| match e {
            ShareError::Files(f) => f,
            _ => FilesError::Corrupt,
        })?;
        let s = Arc::new(s);
        *slot = Some(s.clone());
        Ok(s)
    }

    pub fn mkdir(&self, space: Space, path: &str) -> Result<(), FilesError> {
        match space {
            Space::Public => self.public.mkdir(path),
            Space::Private => self.private()?.mkdir(path),
        }
    }

    pub fn rename(&self, space: Space, from: &str, to: &str) -> Result<(), FilesError> {
        match space {
            Space::Public => self.public.rename(from, to),
            Space::Private => self.private()?.rename(from, to),
        }
    }

    pub fn delete(&self, space: Space, path: &str) -> Result<(), FilesError> {
        match space {
            Space::Public => self.public.delete(path),
            Space::Private => self.private()?.delete(path),
        }
    }
}

/// Component-wise order so a directory is immediately followed by its children.
pub(crate) fn sort_entries(v: &mut [FileEntry]) {
    v.sort_by(|a, b| a.path.split('/').cmp(b.path.split('/')));
}
