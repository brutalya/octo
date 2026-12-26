//! Octo's files root: a folder `<picked>/octo` that holds the Public folder (`public`) and,
//! later, other folders. Choosing it, counting what it holds, and moving the Public files.
//!
//! A move goes file by file: a rename on the same file system, else copy to a hidden temp
//! file, fsync, verify size and hash, rename into place, then delete the source. Symlinks are
//! never followed or moved; partial uploads (`.octo-part-*`) stay where they are.
use blake2::{Blake2s256, Digest};
use serde::Serialize;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use ts_rs::TS;

/// Name of Octo's folder inside the picked one, and of the Public folder inside that.
pub const ROOT_DIR: &str = "octo";
pub const PUBLIC_DIR: &str = "public";
/// Hidden in-progress files (uploads, copies): never counted, listed as content or moved.
pub const PART_PREFIX: &str = ".octo-part-";
/// In the Public folder: content kept for others and earlier versions, by hash (see
/// [`super::space`]). Never listed or counted, but moved with the folder.
pub const KEPT_DIR: &str = ".octo-versions";

#[derive(Debug, thiserror::Error)]
pub enum RootError {
    #[error("the folder must be an absolute path")]
    NotAbsolute,
    #[error("the folder does not exist")]
    Missing,
    #[error("the path is not a folder")]
    NotDir,
    #[error("a system folder cannot hold Octo's files")]
    System,
    #[error("the folder is a link; pick the folder it points to")]
    Symlink,
    #[error("the folder is inside Octo's data or holds it")]
    DataDir,
    #[error("this is already the Public folder")]
    Same,
    #[error("the new Public folder would be inside the current one, or hold it")]
    Nested,
    #[error("Octo cannot write to this folder")]
    NotWritable,
    #[error("files are being moved")]
    Moving,
    #[error("stop the running chats first")]
    Running,
    #[error("the copy of {0} does not match the original")]
    Verify(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// Number and total size of the regular files below a folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct Tally {
    #[ts(type = "number")]
    pub files: u64,
    #[ts(type = "number")]
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum MoveState {
    Idle,
    Moving,
    Done,
    Failed,
}

/// The last or running change of the files root. The setting switches only after every file
/// is moved; a failed or interrupted move leaves it on the old folder (moved files stay in
/// the new one, and choosing that folder again moves the rest).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct MoveStatus {
    pub state: MoveState,
    #[ts(type = "number")]
    pub done: u64,
    #[ts(type = "number")]
    pub total: u64,
    pub error: Option<String>,
}

impl Default for MoveStatus {
    fn default() -> Self {
        Self {
            state: MoveState::Idle,
            done: 0,
            total: 0,
            error: None,
        }
    }
}

/// A validated folder pick: nothing is created yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootCheck {
    /// The picked folder, as given.
    pub picked: PathBuf,
    /// The picked folder for people: `~/...` inside the home folder.
    pub display: String,
    /// `<picked>/octo`: the value of the `files_root` setting.
    pub root: PathBuf,
    /// `<picked>/octo/public`.
    pub public_dir: PathBuf,
    /// What the current Public folder holds.
    pub current: Tally,
    /// What the new Public folder already holds (it becomes Public either way).
    pub target: Tally,
}

/// The Public folder inside a files root.
pub fn public_of(root: &Path) -> PathBuf {
    root.join(PUBLIC_DIR)
}

fn is_part(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|n| n.starts_with(PART_PREFIX))
}

fn is_link(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

/// Folders that must never hold Octo's files: exactly these...
const SYSTEM_EXACT: &[&str] = &[
    "/home",
    "/var",
    "/run",
    "/mnt",
    "/media",
    "/tmp",
    "/opt",
    "/srv",
    "/storage",
    "/data",
    "/Users",
    "/Volumes",
    "/private",
    "/private/tmp",
    "/private/var",
];
/// ...and these with everything below them.
const SYSTEM_TREES: &[&str] = &[
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/proc",
    "/sbin",
    "/sys",
    "/usr",
    "/var/lib",
    "/var/log",
    "/var/cache",
    "/System",
    "/Library",
    "/Applications",
    "/private/etc",
    "/private/var/log",
    "/private/var/lib",
    "/private/var/db",
    "/private/var/cache",
    "/root",
];
/// Windows: top-level folders of a drive.
const WINDOWS_TREES: &[&str] = &[
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
];

/// `/`, a drive root, or a folder that belongs to the system.
pub fn is_system(p: &Path) -> bool {
    if p.parent().is_none() {
        return true;
    }
    if SYSTEM_EXACT.iter().any(|s| p == Path::new(s))
        || SYSTEM_TREES.iter().any(|s| p.starts_with(s))
    {
        return true;
    }
    // `C:\Windows\...`: a drive prefix, the root, then the folder
    let mut c = p.components();
    matches!(
        (c.next(), c.next(), c.next()),
        (Some(Component::Prefix(_)), Some(Component::RootDir), Some(Component::Normal(n)))
            if n.to_str().is_some_and(|n| WINDOWS_TREES.contains(&n.to_ascii_lowercase().as_str()))
    )
}

/// The deepest existing folder of `dirs` (deepest first) must accept a new file.
fn writable(dirs: &[&Path]) -> Result<(), RootError> {
    let Some(dir) = dirs.iter().find(|d| d.is_dir()) else {
        return Err(RootError::NotWritable);
    };
    let probe = dir.join(format!("{PART_PREFIX}probe-{}", uuid::Uuid::new_v4()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(_) => Err(RootError::NotWritable),
    }
}

/// Validates `picked` as the folder to hold `<picked>/octo`, without creating anything.
/// `home` shortens the picked folder for display.
pub fn check(
    picked: &Path,
    data_dir: &Path,
    current_public: &Path,
    home: Option<&Path>,
) -> Result<RootCheck, RootError> {
    if !picked.is_absolute() {
        return Err(RootError::NotAbsolute);
    }
    let md = match fs::symlink_metadata(picked) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(RootError::Missing),
        Err(e) => return Err(e.into()),
    };
    if md.file_type().is_symlink() {
        return Err(RootError::Symlink);
    }
    if !md.is_dir() {
        return Err(RootError::NotDir);
    }
    let real = picked.canonicalize()?;
    if is_system(&real) {
        return Err(RootError::System);
    }
    let root = picked.join(ROOT_DIR);
    let public_dir = public_of(&root);
    for p in [&root, &public_dir] {
        if is_link(p) {
            return Err(RootError::Symlink);
        }
        if p.exists() && !p.is_dir() {
            return Err(RootError::NotDir);
        }
    }
    let new_root = real.join(ROOT_DIR);
    let new_public = public_of(&new_root);
    let data = data_dir.canonicalize().unwrap_or_else(|_| data_dir.into());
    if new_root.starts_with(&data) || data.starts_with(&new_root) {
        return Err(RootError::DataDir);
    }
    let current = current_public
        .canonicalize()
        .unwrap_or_else(|_| current_public.into());
    if new_public == current {
        return Err(RootError::Same);
    }
    if new_public.starts_with(&current) || current.starts_with(&new_public) {
        return Err(RootError::Nested);
    }
    writable(&[&public_dir, &root, picked])?;
    Ok(RootCheck {
        picked: picked.into(),
        display: display_path(picked, home),
        current: tally(current_public)?,
        target: tally(&public_dir)?,
        root,
        public_dir,
    })
}

/// Creates `<root>/public` if missing; refuses links.
pub fn prepare(root: &Path) -> Result<PathBuf, RootError> {
    let public = public_of(root);
    fs::create_dir_all(&public)?;
    if is_link(root) || is_link(&public) {
        return Err(RootError::Symlink);
    }
    Ok(public)
}

/// `~/...` for paths in the home folder, the path itself otherwise.
pub fn display_path(p: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| p.strip_prefix(h).ok()) {
        Some(rel) if rel.as_os_str().is_empty() => "~".into(),
        Some(rel) => format!("~{}{}", std::path::MAIN_SEPARATOR, rel.display()),
        None => p.display().to_string(),
    }
}

/// Regular files below `dir` (links and partial files skipped); a missing folder is empty.
pub fn tally(dir: &Path) -> Result<Tally, RootError> {
    let mut t = Tally::default();
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(t),
        Err(e) => return Err(e.into()),
    };
    for e in rd {
        let e = e?;
        if is_part(&e.file_name()) || e.file_name() == KEPT_DIR {
            continue;
        }
        let md = fs::symlink_metadata(e.path())?;
        if md.is_dir() {
            let sub = tally(&e.path())?;
            t.files += sub.files;
            t.bytes += sub.bytes;
        } else if md.is_file() {
            t.files += 1;
            t.bytes += md.len();
        }
    }
    Ok(t)
}

/// Files and folders a move kept under a new name (`name (2)`), as paths relative to the old and the
/// new Public folder.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Renamed(pub Vec<(PathBuf, PathBuf)>);

impl Renamed {
    /// Where `rel` (relative to the old folder) is now, relative to the new one.
    pub fn place(&self, rel: &Path) -> PathBuf {
        let best = self
            .0
            .iter()
            .filter(|(from, _)| rel.starts_with(from))
            .max_by_key(|(from, _)| from.components().count());
        match best {
            Some((from, to)) => match rel.strip_prefix(from) {
                Ok(rest) if !rest.as_os_str().is_empty() => to.join(rest),
                _ => to.clone(),
            },
            None => rel.to_path_buf(),
        }
    }
}

/// Moves everything below `from` into `to` (created if missing). `progress(done, total)` is
/// called before the first file and after each one.
pub fn move_tree(
    from: &Path,
    to: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Renamed, RootError> {
    move_with(from, to, false, progress)
}

/// [`move_tree`] that always copies (as between file systems), never renames.
pub fn move_tree_copying(
    from: &Path,
    to: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Renamed, RootError> {
    move_with(from, to, true, progress)
}

struct Mover<'a> {
    copy: bool,
    done: u64,
    total: u64,
    progress: &'a mut dyn FnMut(u64, u64),
    renamed: Renamed,
}

fn move_with(
    from: &Path,
    to: &Path,
    copy: bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Renamed, RootError> {
    let total = tally(from)?.files;
    progress(0, total);
    fs::create_dir_all(to)?;
    clear_move_temps(to)?;
    let mut m = Mover {
        copy,
        done: 0,
        total,
        progress,
        renamed: Renamed::default(),
    };
    m.dir(from, to, Path::new(""), Path::new(""))?;
    move_kept(&from.join(KEPT_DIR), &to.join(KEPT_DIR), copy)?;
    Ok(m.renamed)
}

/// Moves the kept content: names are hashes, so equal names are equal files. The mark that
/// tells the folder is not content and goes with the old one.
fn move_kept(from: &Path, to: &Path, copy: bool) -> Result<(), RootError> {
    let entries = match fs::read_dir(from) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        r => r?.collect::<Result<Vec<_>, _>>()?,
    };
    fs::create_dir_all(to)?;
    for e in entries {
        let name = e.file_name();
        let content = name.to_str().is_some_and(crate::shares::is_hash);
        if !content || !e.file_type()?.is_file() {
            continue;
        }
        let dst = to.join(&name);
        if fs::symlink_metadata(&dst).is_ok() {
            fs::remove_file(e.path())?;
        } else {
            move_file(&e.path(), &dst, copy)?;
        }
    }
    let _ = fs::remove_file(from.join(super::space::MARK));
    // only when nothing else is in it
    let _ = fs::remove_dir(from);
    Ok(())
}

/// Removes the temp files an interrupted move left below `dir` (links are not followed).
fn clear_move_temps(dir: &Path) -> Result<(), RootError> {
    let move_temp = format!("{PART_PREFIX}move-");
    for e in fs::read_dir(dir)? {
        let e = e?;
        let md = fs::symlink_metadata(e.path())?;
        if md.is_dir() {
            clear_move_temps(&e.path())?;
        } else if md.is_file()
            && e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(&move_temp))
        {
            fs::remove_file(e.path())?;
        }
    }
    Ok(())
}

impl Mover<'_> {
    /// `rel_src`/`rel_dst`: where `src`/`dst` are below the old/new Public folder.
    fn dir(
        &mut self,
        src: &Path,
        dst: &Path,
        rel_src: &Path,
        rel_dst: &Path,
    ) -> Result<(), RootError> {
        let mut entries = fs::read_dir(src)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name();
            if is_part(&name) || (rel_src.as_os_str().is_empty() && name == KEPT_DIR) {
                continue;
            }
            let from = e.path();
            let md = fs::symlink_metadata(&from)?;
            let wanted = dst.join(&name);
            if md.is_dir() {
                let target = match fs::symlink_metadata(&wanted) {
                    Ok(m) if m.is_dir() => wanted.clone(),
                    Ok(_) => free_name(dst, &name, false),
                    Err(e) if e.kind() == ErrorKind::NotFound => wanted.clone(),
                    Err(e) => return Err(e.into()),
                };
                fs::create_dir_all(&target)?;
                let sub_src = rel_src.join(&name);
                let sub_dst = rel_dst.join(target.file_name().unwrap_or(&name));
                if target != wanted {
                    self.renamed.0.push((sub_src.clone(), sub_dst.clone()));
                }
                self.dir(&from, &target, &sub_src, &sub_dst)?;
                // only succeeds when nothing stayed behind (links, partial files)
                let _ = fs::remove_dir(&from);
            } else if md.is_file() {
                let target = match fs::symlink_metadata(&wanted) {
                    Err(e) if e.kind() == ErrorKind::NotFound => wanted,
                    Err(e) => return Err(e.into()),
                    Ok(_) => {
                        let free = free_name(dst, &name, true);
                        let now = rel_dst.join(free.file_name().unwrap_or(&name));
                        self.renamed.0.push((rel_src.join(&name), now));
                        free
                    }
                };
                move_file(&from, &target, self.copy)?;
                self.done += 1;
                (self.progress)(self.done, self.total);
            }
        }
        Ok(())
    }
}

/// `name (2).ext`, `name (3).ext`, ... (a folder keeps its whole name as the stem).
fn free_name(dir: &Path, name: &std::ffi::OsStr, split_ext: bool) -> PathBuf {
    let p = Path::new(name);
    let (stem, ext) = match (split_ext, p.file_stem(), p.extension()) {
        (true, Some(s), Some(e)) => (s.to_string_lossy(), Some(e.to_string_lossy())),
        _ => (name.to_string_lossy(), None),
    };
    (2u64..)
        .map(|n| {
            let base = format!("{stem} ({n})");
            dir.join(match &ext {
                Some(e) => format!("{base}.{e}"),
                None => base,
            })
        })
        .find(|c| fs::symlink_metadata(c).is_err_and(|e| e.kind() == ErrorKind::NotFound))
        .unwrap_or_else(|| dir.join(name))
}

fn move_file(src: &Path, dst: &Path, copy: bool) -> Result<(), RootError> {
    if !copy {
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::CrossesDevices => {}
            Err(e) => return Err(e.into()),
        }
    }
    copy_verified(src, dst)?;
    fs::remove_file(src)?;
    Ok(())
}

fn hash_file(p: &Path) -> std::io::Result<(u64, Vec<u8>)> {
    let mut f = fs::File::open(p)?;
    let mut h = Blake2s256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut len = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        len += n as u64;
    }
    Ok((len, h.finalize().to_vec()))
}

/// Copies `src` to `dst` (which must not exist) through a hidden temp file next to it: the
/// copy is fsynced and read back, and only a copy with the same size and hash is put in
/// place. The modified time and the permissions are kept.
pub fn copy_verified(src: &Path, dst: &Path) -> Result<(), RootError> {
    let dir = dst.parent().ok_or(RootError::NotDir)?;
    let tmp = dir.join(format!("{PART_PREFIX}move-{}", uuid::Uuid::new_v4()));
    let r = copy_to_temp(src, &tmp).and_then(|(len, hash)| {
        if hash_file(&tmp)? != (len, hash) {
            let name = src.file_name().unwrap_or_default().to_string_lossy();
            return Err(RootError::Verify(name.into_owned()));
        }
        // after the read-back, which a write-only mode would refuse
        fs::set_permissions(&tmp, fs::metadata(src)?.permissions())?;
        if fs::symlink_metadata(dst).is_ok() {
            return Err(std::io::Error::from(ErrorKind::AlreadyExists).into());
        }
        fs::rename(&tmp, dst)?;
        Ok(())
    });
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
        return r;
    }
    // best effort: make the new directory entry durable
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Streams `src` into a new `tmp`, returning the source's length and hash.
fn copy_to_temp(src: &Path, tmp: &Path) -> Result<(u64, Vec<u8>), RootError> {
    let mut input = fs::File::open(src)?;
    let modified = input.metadata()?.modified().ok();
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)?;
    let mut h = Blake2s256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut len = 0u64;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        out.write_all(&buf[..n])?;
        len += n as u64;
    }
    if let Some(t) = modified {
        out.set_modified(t)?;
    }
    out.sync_all()?;
    Ok((len, h.finalize().to_vec()))
}
