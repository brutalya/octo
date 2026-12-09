use super::path::{PathError, normalize};
use super::{FileEntry, FileKind, FilesError};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Name prefix of a file being written (temp next to its target, renamed into place when
/// complete). Never listed or addressable; leftovers are removed on open.
pub const PART_PREFIX: &str = ".octo-part-";

/// Plain files under a root directory. Symlinks are never followed or listed.
pub struct PublicFiles {
    root: PathBuf,
}

fn modified(md: &fs::Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl PublicFiles {
    /// Also removes the temp files of writes that were interrupted.
    pub fn open(root: &Path) -> Result<Self, FilesError> {
        fs::create_dir_all(root)?;
        sweep_parts(root);
        Ok(Self { root: root.into() })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Joins a normalized path to the root, refusing any existing symlink component.
    fn resolve(&self, norm: &str) -> Result<PathBuf, FilesError> {
        let mut p = self.root.clone();
        for c in norm.split('/').filter(|c| !c.is_empty()) {
            p.push(c);
            match fs::symlink_metadata(&p) {
                Ok(md) if md.file_type().is_symlink() => return Err(PathError::Invalid.into()),
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(p)
    }

    fn target(&self, path: &str) -> Result<(String, PathBuf), FilesError> {
        let norm = normalize(path)?;
        if norm.is_empty() || norm.split('/').any(|c| c.starts_with(PART_PREFIX)) {
            return Err(FilesError::Invalid);
        }
        let p = self.resolve(&norm)?;
        Ok((norm, p))
    }

    pub fn list(&self) -> Result<Vec<FileEntry>, FilesError> {
        let mut out = vec![];
        walk(&self.root, "", &mut out)?;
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
        fs::create_dir_all(parent).map_err(not_dir)?;
        let tmp = parent.join(format!("{PART_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        let written = (|| -> Result<(), FilesError> {
            let mut f = fs::File::create_new(&tmp)?;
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
                // Atomic and never replacing: fails if anything is at `p` by now.
                fs::hard_link(&tmp, &p).map_err(|e| match e.kind() {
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
            return Err(e);
        }
        let md = fs::metadata(&p)?;
        Ok(FileEntry {
            path: norm,
            kind: FileKind::File,
            size: md.len(),
            modified: modified(&md),
        })
    }

    /// The file's size and an open handle to stream it from.
    pub fn open_read(&self, path: &str) -> Result<(u64, fs::File), FilesError> {
        let (_, p) = self.target(path)?;
        match fs::metadata(&p) {
            Ok(md) if md.is_dir() => Err(FilesError::IsDir),
            Ok(_) => {
                let f = fs::File::open(&p).map_err(not_found)?;
                let len = f.metadata()?.len();
                Ok((len, f))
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
        fs::create_dir_all(&p).map_err(not_dir)?;
        Ok(())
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
            fs::create_dir_all(parent).map_err(not_dir)?;
        }
        fs::rename(&pf, &pt)?;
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

fn walk(dir: &Path, prefix: &str, out: &mut Vec<FileEntry>) -> Result<(), FilesError> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let md = e.metadata()?;
        if md.file_type().is_symlink() {
            continue;
        }
        // names that are not valid UTF-8 cannot be addressed through the API
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        if name.starts_with(PART_PREFIX) {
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
