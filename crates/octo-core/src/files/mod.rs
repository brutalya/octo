pub mod any_space;
mod changes;
pub mod engine;
mod move_in;
pub mod net_settings;
pub mod path;
pub mod private;
pub mod private_space;
pub mod public;
pub mod root;
pub mod sealed;
mod sealed_moves;
pub mod space;

use crate::crypto::{CryptoError, Key};
use crate::storage::Space;
use any_space::AnySpace;
use path::PathError;
use private::BlobReader;
use private_space::PrivateSpace;
use public::PublicFiles;
use serde::Serialize;
use space::Space as PublicSpace;
use std::io::{Read as _, Seek, SeekFrom};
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

/// A file opened to be read (see [`Files::open_from`]).
pub struct OpenFile {
    pub size: u64,
    /// Tag of this version of the file: another one once it was written again.
    pub version: String,
    /// The byte that `reader` begins at.
    pub start: u64,
    pub reader: BlobReader,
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
    /// The Public folder is being moved to a new files root: changes would be left behind.
    #[error("Public folder is moving")]
    Moving,
    /// The chosen files folder is missing (an unplugged drive): nothing is created instead.
    #[error("Public folder is not available")]
    Unavailable,
    /// Not the version the user saw.
    #[error("the file changed meanwhile")]
    Changed,
    /// The content is not here yet, or another device relies on this copy.
    #[error("the file is in use, try again")]
    Busy,
    /// In the list, but only other devices have the content.
    #[error("the file is not on this device")]
    NotHere,
    #[error("this device keeps every Public file")]
    KeepsAll,
}

/// Kept free on the target disk besides what a file needs (`Files::ensure_space`).
pub const SPACE_MARGIN: u64 = 256 * 1024 * 1024;

/// Writes a plain copy of a file for another app, `<dir>/<new folder>/<name>`. Copies made
/// before are removed: `dir` holds one at most, and none if this fails.
pub fn plain_copy(
    dir: &std::path::Path,
    name: &str,
    size: u64,
    from: &mut dyn std::io::Read,
) -> Result<PathBuf, FilesError> {
    drop_plain_copies(dir)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let at = dir.join(stamp.to_string());
    std::fs::create_dir_all(&at)?;
    let mut write = || {
        let (needed, free) = (
            size.saturating_add(SPACE_MARGIN),
            fs4::available_space(dir)?,
        );
        if needed > free {
            return Err(FilesError::NoSpace { needed, free });
        }
        let path = at.join(name);
        std::io::copy(from, &mut std::fs::File::create_new(&path)?)?;
        Ok(path)
    };
    let done = write();
    if done.is_err() {
        let _ = drop_plain_copies(dir);
    }
    done
}

/// Removes what [`plain_copy`] left in `dir`.
pub fn drop_plain_copies(dir: &std::path::Path) -> Result<(), FilesError> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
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
    private: Mutex<Option<Arc<PrivateSpace>>>,
    node_id: String,
    space: PublicSpace,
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
            node_id: node_id.into(),
            space: PublicSpace::new(data_dir, node_id),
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

    /// Points the Public space at `next`, chosen by the user, from the next operation on.
    /// `moved`: the files went along, some under other names; else the old folder keeps them
    /// and `next` starts with what is in it.
    pub fn set_public(
        &self,
        next: PublicFiles,
        moved: Option<&root::Renamed>,
    ) -> Result<(), FilesError> {
        let was = self.public_moving.swap(true, Ordering::SeqCst); // stops a scan
        let gate = self.public_gate.write().unwrap_or_else(|e| e.into_inner());
        let stood_in = self.public().is_stand_in();
        let next = Arc::new(next);
        *self.public.write().unwrap_or_else(|e| e.into_inner()) = next.clone();
        // what is known is about the chosen folder, not about the one that stood in for it
        let r = self.space.adopt(&next, moved.filter(|_| !stood_in));
        self.public_moving.store(was, Ordering::SeqCst);
        drop(gate);
        r
    }

    /// The chosen folder is back in place of the stand-in.
    pub fn public_is_back(&self, back: PublicFiles) {
        let _gate = self.public_gate.write().unwrap_or_else(|e| e.into_inner());
        *self.public.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(back);
    }

    /// Whether Octo's own folder stands in for the chosen one.
    pub fn public_stands_in(&self) -> bool {
        self.public().is_stand_in()
    }

    /// What the file engine knows about Public, to read.
    pub fn public_read<T>(
        &self,
        f: impl FnOnce(&PublicSpace, &PublicFiles) -> Result<T, FilesError>,
    ) -> Result<T, FilesError> {
        f(&self.space, &self.public())
    }

    /// A change of Public through the file engine; refused while a move runs.
    pub fn public_do<T>(
        &self,
        f: impl FnOnce(&PublicSpace, &PublicFiles) -> Result<T, FilesError>,
    ) -> Result<T, FilesError> {
        let (_gate, public) = self.public_change()?;
        f(&self.space, &public)
    }

    /// As [`Self::public_do`], for something at a path: what a program put there a moment ago
    /// is looked for first if Octo does not know it.
    pub fn public_at<T>(
        &self,
        f: impl Fn(&PublicSpace, &PublicFiles) -> Result<T, FilesError>,
    ) -> Result<T, FilesError> {
        self.public_do(|s, d| match f(s, d) {
            Err(FilesError::NotFound) => {
                s.scan(d, true, &|| self.public_moving())?;
                f(s, d)
            }
            r => r,
        })
    }

    /// Looks for what programs changed in Public (see [`PublicSpace::scan`]).
    pub fn public_scan(&self) -> Result<space::Scanned, FilesError> {
        self.public_do(|s, d| s.scan(d, false, &|| self.public_moving()))
    }

    pub fn public_space(&self) -> &PublicSpace {
        &self.space
    }

    /// The node id given at open (stamps share records; must be the network node id).
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// The Private list of this device's network, as the file engine knows it. What was here
    /// before it is taken over on the first use.
    pub fn private(&self) -> Result<Arc<PrivateSpace>, FilesError> {
        let mut slot = self.private.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = slot.as_ref() {
            return Ok(p.clone());
        }
        let key = || Key::load_or_create(&self.key_path);
        let p = PrivateSpace::open(&self.private_root.join("space"), key()?, &self.node_id)?;
        move_in::move_in(&p, &self.private_root, &key()?, &self.node_id);
        let p = Arc::new(p);
        *slot = Some(p.clone());
        Ok(p)
    }

    /// Runs `f` on a space. `change`: refused while the Public folder moves, and what a program
    /// put there a moment ago is looked for (as [`Self::public_at`]).
    pub fn on<T>(
        &self,
        space: Space,
        change: bool,
        f: impl Fn(&AnySpace) -> Result<T, FilesError>,
    ) -> Result<T, FilesError> {
        match (space, change) {
            (Space::Private, _) => f(&AnySpace::Private(&*self.private()?)),
            (Space::Public, true) => self.public_at(|s, d| f(&AnySpace::Public(s, d))),
            (Space::Public, false) => self.public_read(|s, d| f(&AnySpace::Public(s, d))),
        }
    }

    /// Reads a file for a model. The only way Private reaches one: `reader` says which, and
    /// [`crate::policy::check_model_read`] decides.
    pub fn read_for_model(
        &self,
        reader: &crate::policy::ModelReader,
        space: Space,
        path: &str,
    ) -> Result<Vec<u8>, crate::error::CoreError> {
        crate::policy::check_model_read(reader, space)?;
        Ok(self.read(space, path)?)
    }

    /// Files and folders whose content is on this device.
    pub fn list(&self, space: Space) -> Result<Vec<FileEntry>, FilesError> {
        match space {
            Space::Public => self.public().list(),
            Space::Private => Ok(self
                .private()?
                .list()?
                .into_iter()
                .filter(|l| l.here)
                .map(entry)
                .collect()),
        }
    }

    pub fn write(&self, space: Space, path: &str, data: &[u8]) -> Result<FileEntry, FilesError> {
        match space {
            Space::Public => self.write_from(space, path, &mut &data[..]),
            Space::Private => self.write_from(space, path, &mut &data[..]),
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
            Space::Public => self.public_stream(path, src, false),
            Space::Private => self.private()?.write(path, src, false).map(entry),
        }
    }

    /// A streamed Public change: refused while a move runs, like any change. One that is
    /// running when a move starts stops at its next read, so the move never waits for a
    /// slow upload, and ends with `Moving` (its temp file removed).
    fn public_stream(
        &self,
        path: &str,
        src: &mut dyn std::io::Read,
        new: bool,
    ) -> Result<FileEntry, FilesError> {
        let (_gate, public) = self.public_change()?;
        let mut src = Frozen {
            inner: src,
            moving: &self.public_moving,
        };
        match self.space.write(&public, path, &mut src, new) {
            Err(_) if self.public_moving() => Err(FilesError::Moving),
            r => r.map(entry),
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
            Space::Public => self.public_stream(path, src, true),
            Space::Private => self.private()?.write(path, src, true).map(entry),
        }
    }

    /// Where the Public file `path` is on disk.
    pub fn public_path(&self, path: &str) -> Result<PathBuf, FilesError> {
        self.public().file_path(&self.local(path))
    }

    /// The path on the disk of the Public file at `path` of the list: the same unless this
    /// system does not take that name.
    fn local(&self, path: &str) -> String {
        let norm = path::normalize(path).unwrap_or_default();
        let known = self.space.local(&self.public(), &norm);
        known.ok().flatten().unwrap_or_else(|| path.into())
    }

    /// The size and a reader of `path`; private files are decrypted as they are read.
    pub fn open_read(&self, space: Space, path: &str) -> Result<(u64, BlobReader), FilesError> {
        self.open_from(space, path, |_, _| 0)
            .map(|o| (o.size, o.reader))
    }

    /// Opens `path` to read it from the byte that `start` picks, given the size and the tag of
    /// the version found (at most the size): a cut transfer goes on where it stopped.
    pub fn open_from(
        &self,
        space: Space,
        path: &str,
        start: impl Fn(u64, &str) -> u64,
    ) -> Result<OpenFile, FilesError> {
        let (size, version, start, reader): (_, _, _, BlobReader) = match space {
            Space::Private => return self.private()?.open_from(path, start),
            Space::Public => {
                let (size, version, mut f) = self.public().open_version(&self.local(path))?;
                let start = start(size, &version).min(size);
                f.seek(SeekFrom::Start(start))?;
                let r = Box::new(std::io::BufReader::with_capacity(128 * 1024, f));
                (size, version, start, r)
            }
        };
        Ok(OpenFile {
            size,
            version,
            start,
            reader,
        })
    }

    fn space_dir(&self, space: Space) -> Result<std::path::PathBuf, FilesError> {
        match space {
            Space::Public => self.public().dir(),
            Space::Private => {
                std::fs::create_dir_all(&self.private_root)?;
                Ok(self.private_root.clone())
            }
        }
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
            Space::Public => self.public().size(&self.local(path)),
            Space::Private => self.private()?.size(path),
        }
    }

    /// Private files are decrypted in memory only.
    pub fn read(&self, space: Space, path: &str) -> Result<Vec<u8>, FilesError> {
        match space {
            Space::Public => self.public().read(&self.local(path)),
            Space::Private => {
                let mut o = self.private()?.open_from(path, |_, _| 0)?;
                let mut out = Vec::with_capacity(usize::try_from(o.size).unwrap_or(0));
                o.reader
                    .read_to_end(&mut out)
                    .map_err(private::stream_err)?;
                Ok(out)
            }
        }
    }

    pub fn mkdir(&self, space: Space, path: &str) -> Result<(), FilesError> {
        match space {
            Space::Public => self.public_do(|s, d| s.mkdir(d, path)),
            Space::Private => self.private()?.mkdir(path),
        }
    }

    pub fn rename(&self, space: Space, from: &str, to: &str) -> Result<(), FilesError> {
        match space {
            Space::Public => self.public_at(|s, d| s.rename(d, from, None, to)),
            Space::Private => self.private()?.rename(from, None, to),
        }
    }

    pub fn delete(&self, space: Space, path: &str) -> Result<(), FilesError> {
        match space {
            // a folder only when it is empty, as ever for callers that show no version
            Space::Public => self.public_at(|s, d| s.delete_empty(d, path)),
            Space::Private => self.private()?.delete_empty(path),
        }
    }
}

fn entry(l: space::Line) -> FileEntry {
    FileEntry {
        path: l.path,
        kind: l.kind,
        size: l.size,
        modified: l.modified,
    }
}

/// Component-wise order so a directory is immediately followed by its children.
pub(crate) fn sort_entries(v: &mut [FileEntry]) {
    v.sort_by(|a, b| a.path.split('/').cmp(b.path.split('/')));
}

/// Reads `inner` until a move of the Public folder starts, then fails.
struct Frozen<'a> {
    inner: &'a mut dyn std::io::Read,
    moving: &'a AtomicBool,
}

impl std::io::Read for Frozen<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.moving.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("Public folder is moving"));
        }
        self.inner.read(buf)
    }
}
