use super::path::{PathError, normalize};
use super::{FileEntry, FileKind, FilesError};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Name prefix of a file being written (temp next to its target, renamed into place when
/// complete), shared with the temp files of a move (`.octo-part-move-*`). Never listed or
/// addressable; leftovers of writes are removed on open.
pub use super::root::PART_PREFIX;

/// A name Octo uses for itself in the Public folder, also as Windows understands it: without
/// dots and spaces at the end, or the short name it gives (`OCTO-V~1`, `OC1A2B~1`).
pub(super) fn is_own(name: &str) -> bool {
    let n = name.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    let short = n.split_once('~').is_some_and(|(a, b)| {
        let hex = |s: &str| s.len() == 4 && s.bytes().all(|c| c.is_ascii_hexdigit());
        b.starts_with(|c: char| c.is_ascii_digit())
            && (a == "octo-v" || a.strip_prefix("oc").is_some_and(hex))
    });
    short || n.starts_with(PART_PREFIX) || n == super::root::KEPT_DIR
}

/// Plain files under a root directory. Symlinks are never followed or listed.
pub struct PublicFiles {
    root: PathBuf,
    /// A chosen folder (maybe on a drive that gets unplugged): never created by Octo, and
    /// every operation fails while it is missing.
    fixed: bool,
    /// Used while the chosen folder is missing.
    stand_in: bool,
}

fn modified(md: &fs::Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl PublicFiles {
    /// `e`, or [`FilesError::Unavailable`] when the root vanished meanwhile.
    fn gone_root(&self, e: FilesError) -> FilesError {
        match self.present() {
            Err(FilesError::Unavailable) => FilesError::Unavailable,
            _ => e,
        }
    }

    /// Octo's own folder (`<data>/public`): created when missing. Also removes the temp
    /// files of writes that were interrupted.
    pub fn open(root: &Path) -> Result<Self, FilesError> {
        fs::create_dir_all(root)?;
        sweep_parts(root);
        Ok(Self {
            root: root.into(),
            fixed: false,
            stand_in: false,
        })
    }

    /// Octo's own folder in place of the chosen one, which is missing: what the engine knows
    /// is not about it.
    pub fn stand_in(root: &Path) -> Result<Self, FilesError> {
        Ok(Self {
            stand_in: true,
            ..Self::open(root)?
        })
    }

    pub fn is_stand_in(&self) -> bool {
        self.stand_in
    }

    /// Octo's own folder, on no drive that gets unplugged.
    pub(super) fn is_own_dir(&self) -> bool {
        !self.fixed
    }

    /// A chosen folder: it must exist and is never created again (see `fixed`). Also
    /// removes the temp files of writes that were interrupted.
    pub fn open_existing(root: &Path) -> Result<Self, FilesError> {
        let s = Self {
            root: root.into(),
            fixed: true,
            stand_in: false,
        };
        s.present()?;
        sweep_parts(root);
        Ok(s)
    }

    /// The root is there (a fixed one), or made again (Octo's own one).
    fn present(&self) -> Result<(), FilesError> {
        if !self.fixed {
            fs::create_dir_all(&self.root)?;
            return Ok(());
        }
        match fs::symlink_metadata(&self.root) {
            Ok(md) if md.is_dir() => Ok(()),
            Ok(_) => Err(FilesError::Unavailable),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(FilesError::Unavailable),
            Err(e) => Err(e.into()),
        }
    }

    /// Creates `dir` and its missing parents below the root, never the root itself.
    pub(super) fn make_dirs(&self, dir: &Path) -> Result<(), FilesError> {
        self.present()?;
        let rel = dir
            .strip_prefix(&self.root)
            .map_err(|_| FilesError::Invalid)?;
        let mut p = self.root.clone();
        for c in rel.components() {
            p.push(c);
            match fs::create_dir(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if !fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
                        return Err(FilesError::NotDir);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    self.present()?;
                    return Err(e.into());
                }
                Err(e) => return Err(not_dir(e)),
            }
        }
        Ok(())
    }

    /// The root, once it is there (`Unavailable` for a chosen folder that is gone).
    pub fn dir(&self) -> Result<PathBuf, FilesError> {
        self.present()?;
        Ok(self.root.clone())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Joins a normalized path to the root, refusing any existing symlink component.
    pub(super) fn resolve(&self, norm: &str) -> Result<PathBuf, FilesError> {
        let mut p = self.root.clone();
        for c in norm.split('/').filter(|c| !c.is_empty()) {
            p.push(c);
            match fs::symlink_metadata(&p) {
                Ok(md) if md.file_type().is_symlink() => return Err(PathError::Invalid.into()),
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound
                            | std::io::ErrorKind::NotADirectory
                            // a name this system does not take: nothing can be there
                            | std::io::ErrorKind::InvalidFilename
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(p)
    }

    fn target(&self, path: &str) -> Result<(String, PathBuf), FilesError> {
        self.present()?;
        let norm = normalize(path)?;
        if norm.is_empty() || norm.split('/').any(is_own) {
            return Err(FilesError::Invalid);
        }
        let p = self.resolve(&norm)?;
        Ok((norm, p))
    }

    pub fn list(&self) -> Result<Vec<FileEntry>, FilesError> {
        self.present()?;
        let mut out = vec![];
        let entries = match read_listing(&self.root) {
            Ok(entries) => entries,
            // gone since `present`: below the root a vanished folder is skipped, the root
            // itself is not
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && self.fixed => {
                return Err(FilesError::Unavailable);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        walk_entries(entries, "", &mut out)?;
        super::sort_entries(&mut out);
        Ok(out)
    }

    pub fn write(&self, path: &str, data: &[u8]) -> Result<FileEntry, FilesError> {
        self.write_from(path, &mut &data[..])
    }

    /// Streams `src` into a temp file next to the target, syncs it and renames it into place:
    /// a reader never sees a partial file, and a failed write leaves nothing behind.
    pub fn write_from(&self, path: &str, src: &mut dyn Read) -> Result<FileEntry, FilesError> {
        self.write_from_mode(path, src, false)
    }

    /// As [`Self::write_from`], but fails with `Exists` (and keeps nothing) when `path`
    /// exists at rename time: the temp file is linked into place, which never replaces a file.
    pub fn write_new_from(&self, path: &str, src: &mut dyn Read) -> Result<FileEntry, FilesError> {
        self.write_from_mode(path, src, true)
    }

    fn write_from_mode(
        &self,
        path: &str,
        src: &mut dyn Read,
        create_only: bool,
    ) -> Result<FileEntry, FilesError> {
        let (norm, p) = self.target(path)?;
        if p.is_dir() {
            return Err(FilesError::IsDir);
        }
        if create_only && p.exists() {
            return Err(FilesError::Exists);
        }
        let parent = p.parent().ok_or(FilesError::Invalid)?;
        self.make_dirs(parent)?;
        let tmp = parent.join(format!("{PART_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        let written = (|| -> Result<(), FilesError> {
            let mut f = fs::File::create_new(&tmp).map_err(not_dir)?;
            let mut w = std::io::BufWriter::with_capacity(256 * 1024, &mut f);
            std::io::copy(src, &mut w)?;
            w.flush()?;
            drop(w);
            f.sync_all()?;
            drop(f);
            if p.is_dir() {
                return Err(FilesError::IsDir);
            }
            if create_only {
                // Never replacing: fails if anything is at `p` by now.
                crate::fsutil::place_new(&tmp, &p).map_err(|e| match e.kind() {
                    std::io::ErrorKind::AlreadyExists => FilesError::Exists,
                    _ => e.into(),
                })?;
                let _ = fs::remove_file(&tmp);
            } else {
                fs::rename(&tmp, &p)?;
            }
            Ok(())
        })();
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(self.gone_root(e));
        }
        let md = fs::metadata(&p)?;
        Ok(FileEntry {
            path: norm,
            kind: FileKind::File,
            size: md.len(),
            modified: modified(&md),
        })
    }

    /// Where the file `path` is on disk.
    pub(super) fn file_path(&self, path: &str) -> Result<PathBuf, FilesError> {
        let (_, p) = self.target(path)?;
        if fs::metadata(&p).map_err(not_found)?.is_dir() {
            return Err(FilesError::IsDir);
        }
        Ok(p)
    }

    /// The file's size and an open handle to stream it from.
    pub fn open_read(&self, path: &str) -> Result<(u64, fs::File), FilesError> {
        self.open_version(path).map(|(len, _, f)| (len, f))
    }

    /// [`open_read`](Self::open_read) with a tag of the file's version: it differs once the
    /// file was written again.
    pub(super) fn open_version(&self, path: &str) -> Result<(u64, String, fs::File), FilesError> {
        let (_, p) = self.target(path)?;
        match fs::metadata(&p) {
            Ok(md) if md.is_dir() => Err(FilesError::IsDir),
            Ok(_) => {
                let f = fs::File::open(&p).map_err(not_found)?;
                let md = f.metadata()?;
                let nanos = md
                    .modified()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos());
                Ok((md.len(), format!("{}-{nanos}", md.len()), f))
            }
            Err(e) => Err(not_found(e)),
        }
    }

    /// Size in bytes from metadata, without reading the file.
    pub fn size(&self, path: &str) -> Result<u64, FilesError> {
        let (_, p) = self.target(path)?;
        match fs::metadata(&p) {
            Ok(md) if md.is_dir() => Err(FilesError::IsDir),
            Ok(md) => Ok(md.len()),
            Err(e) => Err(not_found(e)),
        }
    }

    pub fn read(&self, path: &str) -> Result<Vec<u8>, FilesError> {
        let (_, p) = self.target(path)?;
        match fs::metadata(&p) {
            Ok(md) if md.is_dir() => Err(FilesError::IsDir),
            Ok(_) => Ok(fs::read(&p)?),
            Err(e) => Err(not_found(e)),
        }
    }

    pub fn mkdir(&self, path: &str) -> Result<(), FilesError> {
        let (_, p) = self.target(path)?;
        if p.is_file() {
            return Err(FilesError::Exists);
        }
        self.make_dirs(&p)
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<(), FilesError> {
        let (nf, pf) = self.target(from)?;
        let (nt, pt) = self.target(to)?;
        if nt == nf || nt.starts_with(&format!("{nf}/")) {
            return Err(FilesError::Invalid);
        }
        if fs::symlink_metadata(&pf).is_err() {
            return Err(FilesError::NotFound);
        }
        if fs::symlink_metadata(&pt).is_ok() {
            return Err(FilesError::Exists);
        }
        if let Some(parent) = pt.parent() {
            self.make_dirs(parent)?;
        }
        fs::rename(&pf, &pt).map_err(|e| self.gone_root(e.into()))?;
        Ok(())
    }

    pub fn delete(&self, path: &str) -> Result<(), FilesError> {
        let (_, p) = self.target(path)?;
        let md = fs::symlink_metadata(&p).map_err(not_found)?;
        if md.is_dir() {
            fs::remove_dir(&p).map_err(|e| {
                if e.kind() == std::io::ErrorKind::DirectoryNotEmpty {
                    FilesError::NotEmpty
                } else {
                    e.into()
                }
            })
        } else {
            Ok(fs::remove_file(&p)?)
        }
    }
}

fn not_found(e: std::io::Error) -> FilesError {
    if e.kind() == std::io::ErrorKind::NotFound {
        FilesError::NotFound
    } else {
        e.into()
    }
}

/// Creating something below a regular file fails with NotADirectory/AlreadyExists.
fn not_dir(e: std::io::Error) -> FilesError {
    match e.kind() {
        std::io::ErrorKind::NotADirectory | std::io::ErrorKind::AlreadyExists => FilesError::NotDir,
        _ => e.into(),
    }
}

/// `Ok(None)` when the entry vanished meanwhile (a move empties and removes folders while the
/// UI lists them): it is simply not listed.
fn gone<T>(r: std::io::Result<T>) -> Result<Option<T>, FilesError> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The entries of `dir`. A folder being removed can refuse to be read for a moment before it
/// is gone (Windows: "Access is denied" while its delete is pending), so a failure other than
/// NotFound is retried briefly; one that lasts is a real error.
pub(super) fn read_listing(dir: &Path) -> std::io::Result<Vec<fs::DirEntry>> {
    let mut wait_ms = 1;
    loop {
        match fs::read_dir(dir).and_then(|r| r.collect::<std::io::Result<Vec<_>>>()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound && wait_ms <= 32 => {
                std::thread::sleep(std::time::Duration::from_millis(wait_ms));
                wait_ms *= 2;
            }
            r => return r,
        }
    }
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<FileEntry>) -> Result<(), FilesError> {
    let Some(entries) = gone(read_listing(dir))? else {
        return Ok(());
    };
    walk_entries(entries, prefix, out)
}

fn walk_entries(
    entries: Vec<fs::DirEntry>,
    prefix: &str,
    out: &mut Vec<FileEntry>,
) -> Result<(), FilesError> {
    for e in entries {
        let Some(md) = gone(e.metadata())? else {
            continue;
        };
        if md.file_type().is_symlink() {
            continue;
        }
        // names that are not valid UTF-8 cannot be addressed through the API
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        if is_own(&name) {
            continue;
        }
        let path = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if md.is_dir() {
            out.push(FileEntry {
                path: path.clone(),
                kind: FileKind::Dir,
                size: 0,
                modified: modified(&md),
            });
            walk(&e.path(), &path, out)?;
        } else if md.is_file() {
            out.push(FileEntry {
                path,
                kind: FileKind::File,
                size: md.len(),
                modified: modified(&md),
            });
        }
    }
    Ok(())
}

/// Removes `PART_PREFIX` files left by interrupted writes, in every folder below `dir`.
fn sweep_parts(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            sweep_parts(&e.path());
        } else if t.is_file() && e.file_name().to_string_lossy().starts_with(PART_PREFIX) {
            let _ = fs::remove_file(e.path());
        }
    }
}
