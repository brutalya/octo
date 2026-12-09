pub mod path;
pub mod private;
pub mod public;
pub mod root;

use crate::crypto::{CryptoError, Key};
use crate::shares::{ShareError, Shares};
use crate::storage::Space;
use path::PathError;
use private::PrivateFiles;
use public::PublicFiles;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};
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
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// The Public folder is being moved to a new files root: changes would be left behind.
    #[error("Public folder is moving")]
    Moving,
    /// The chosen files folder is missing (an unplugged drive): nothing is created instead.
    #[error("Public folder is not available")]
    Unavailable,
}

/// Both spaces on disk: the Public folder (plain; `<data>/public` unless the files root
/// setting moves it) and `<data>/private` (encrypted).
pub struct Files {
    /// Swapped at runtime when the files root changes; callers take a snapshot per operation.
    public: RwLock<Arc<PublicFiles>>,
    /// Set while a move job runs: Public changes are refused.
    public_moving: AtomicBool,
    /// Held (shared) by every Public change; taken once exclusively to wait out changes that
    /// started before a move.
    public_gate: RwLock<()>,
    private_root: PathBuf,
    key_path: PathBuf,
    /// Opened (and the key created) on first use.
    private: Mutex<Option<Arc<PrivateFiles>>>,
    shares: Mutex<Option<Arc<Shares>>>,
    node_id: String,
}

impl Files {
    pub fn open(data_dir: &std::path::Path, node_id: &str) -> Result<Self, FilesError> {
        let public = PublicFiles::open(&data_dir.join("public"))?;
        Ok(Self::open_with_public(data_dir, public, node_id))
    }

    /// Like [`Self::open`] with the given Public folder.
    pub fn open_with_public(
        data_dir: &std::path::Path,
        public: PublicFiles,
        node_id: &str,
    ) -> Self {
        Self {
            public: RwLock::new(Arc::new(public)),
            public_moving: AtomicBool::new(false),
            public_gate: RwLock::new(()),
            private_root: data_dir.join("private"),
            key_path: data_dir.join("keys").join("private.key"),
            private: Mutex::new(None),
            shares: Mutex::new(None),
            node_id: node_id.into(),
        }
    }

    fn public(&self) -> Arc<PublicFiles> {
        self.public
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The Public folder for a change, with the gate held for its duration; refused while a
    /// move runs.
    fn public_change(&self) -> Result<(RwLockReadGuard<'_, ()>, Arc<PublicFiles>), FilesError> {
        let gate = self.public_gate.read().unwrap_or_else(|e| e.into_inner());
        if self.public_moving.load(Ordering::SeqCst) {
            return Err(FilesError::Moving);
        }
        Ok((gate, self.public()))
    }

    /// Freezes (or thaws) Public changes; freezing returns once changes already running ended.
    pub fn set_public_moving(&self, moving: bool) {
        self.public_moving.store(moving, Ordering::SeqCst);
        if moving {
            drop(self.public_gate.write().unwrap_or_else(|e| e.into_inner()));
        }
    }

    /// Whether a move of the Public folder is running.
    pub fn public_moving(&self) -> bool {
        self.public_moving.load(Ordering::SeqCst)
    }

    /// The Public folder in use now.
    pub fn public_dir(&self) -> PathBuf {
        self.public().root().to_path_buf()
    }

    /// Points the Public space at `next` from the next operation on.
    pub fn set_public(&self, next: PublicFiles) {
        *self.public.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(next);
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
            Space::Public => self.public().list(),
            Space::Private => self.private()?.list(),
        }
    }

    pub fn write(&self, space: Space, path: &str, data: &[u8]) -> Result<FileEntry, FilesError> {
        match space {
            Space::Public => {
                let (_gate, public) = self.public_change()?;
                public.write(path, data)
            }
            Space::Private => self.private()?.write(path, data),
        }
    }

    /// File size (plaintext for private files) without reading the content.
    pub fn size(&self, space: Space, path: &str) -> Result<u64, FilesError> {
        match space {
            Space::Public => self.public().size(path),
            Space::Private => self.private()?.size(path),
        }
    }

    /// Private files are decrypted in memory only.
    pub fn read(&self, space: Space, path: &str) -> Result<Vec<u8>, FilesError> {
        match space {
            Space::Public => self.public().read(path),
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
            Space::Public => {
                let (_gate, public) = self.public_change()?;
                public.mkdir(path)
            }
            Space::Private => self.private()?.mkdir(path),
        }
    }

    pub fn rename(&self, space: Space, from: &str, to: &str) -> Result<(), FilesError> {
        match space {
            Space::Public => {
                let (_gate, public) = self.public_change()?;
                public.rename(from, to)
            }
            Space::Private => self.private()?.rename(from, to),
        }
    }

    pub fn delete(&self, space: Space, path: &str) -> Result<(), FilesError> {
        match space {
            Space::Public => {
                let (_gate, public) = self.public_change()?;
                public.delete(path)
            }
            Space::Private => self.private()?.delete(path),
        }
    }
}

/// Component-wise order so a directory is immediately followed by its children.
pub(crate) fn sort_entries(v: &mut [FileEntry]) {
    v.sort_by(|a, b| a.path.split('/').cmp(b.path.split('/')));
}
