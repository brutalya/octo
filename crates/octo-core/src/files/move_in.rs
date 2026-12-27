//! Takes over what this device had in Private before the common list: its own files, and what
//! it held of shared folders and files. One source at a time: its files join the list in one write
//! of the state, and only when that is read back its old data is removed. A crash before leaves
//! the old data, a crash after it repeats the removal: files the records know, also deleted
//! ones, are not taken again. What an older Octo adds later is new and taken, too. A source
//! that cannot be read in full keeps its old data.
//!
//! A shared folder goes to its name at the top of the list, not to where it was on this
//! device: every device had it somewhere else, and the common list has one place for it.
use super::engine::{Content, Found, new_id};
use super::path::normalize;
use super::private::{BlobReader, content_hash, stream_err};
use super::private_space::{Blob, PrivateSpace};
use super::{FileKind, FilesError};
use crate::crypto::stream::{Decryptor, is_stream};
use crate::crypto::{Key, decrypt};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, ErrorKind, Read};
use std::path::{Path, PathBuf};

const INDEX_AAD: &[u8] = b"octo-private-index-v1";
/// Name of this device's own files among the sources; shared ones go by their id.
const OWN: &str = "private";

#[derive(Deserialize)]
struct OwnIndex {
    entries: Vec<OwnEntry>,
}

#[derive(Deserialize)]
struct OwnEntry {
    id: String,
    path: String,
    kind: FileKind,
    size: u64,
    modified: i64,
    #[serde(default)]
    hash: String,
    #[serde(default)]
    deleted: bool,
    /// 2: a stream, below: in one piece.
    #[serde(default)]
    v: u8,
}

#[derive(Deserialize)]
struct Unit {
    id: String,
    kind: String,
    name: String,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
struct Ver {
    ts: u64,
    by: String,
}

#[derive(Deserialize)]
struct Version {
    ver: Ver,
    path: String,
    size: u64,
    modified: i64,
    hash: String,
}

#[derive(Deserialize)]
struct UnitEntry {
    file_id: String,
    versions: Vec<Version>,
}

#[derive(Deserialize)]
struct Holding {
    node_id: String,
    files: BTreeMap<String, Ver>,
}

/// A file of a folder that was left, not yet back among the device's own files.
#[derive(Deserialize)]
struct Keep {
    path: String,
    hash: String,
}

#[derive(Deserialize)]
struct UnitIndex {
    unit: Unit,
    #[serde(default)]
    entries: Vec<UnitEntry>,
    #[serde(default)]
    holdings: Vec<Holding>,
    #[serde(default)]
    keep: Vec<Keep>,
}

/// Where a content is now.
enum Old {
    /// Opens with the key of this device as it is.
    Own {
        file: PathBuf,
        blob: Blob,
    },
    Shared {
        unit: String,
        file: PathBuf,
    },
}

struct OldFile {
    path: String,
    size: Option<u64>,
    modified: i64,
    /// Empty: a folder.
    hash: String,
    at: Option<Old>,
}

struct Source {
    name: String,
    files: Vec<OldFile>,
    /// What to remove once it is taken over.
    data: Vec<PathBuf>,
    /// Something in it could not be read.
    broken: bool,
}

/// Runs at every start; does nothing once everything is taken over. `old`: the folder of
/// Private as it was. Errors are logged: what could be taken over is there, the rest is tried
/// again at the next start.
pub(super) fn move_in(sp: &PrivateSpace, old: &Path, key: &Key, me: &str) {
    let mut names = vec![OWN.to_string()];
    if let Ok(rd) = fs::read_dir(old.join("shares")) {
        let l = rd.flatten().map(|e| e.file_name().to_string_lossy().into());
        names.extend(l.filter(|n: &String| crate::ids::valid_id(n)));
    }
    for name in names {
        let r = match name == OWN {
            true => own(old, key),
            false => shared(&old.join("shares").join(&name), &name, key, me),
        };
        let r = r.and_then(|s| s.map_or(Ok(()), |s| take(sp, key, s)));
        if let Err(e) = r {
            eprintln!("octo: Private: taking over {name}: {e}");
        }
    }
    // only if nothing is left in it
    let _ = fs::remove_dir(old.join("shares"));
}

fn take(sp: &PrivateSpace, key: &Key, s: Source) -> Result<(), FilesError> {
    let mut broken = s.broken;
    let (mut found, mut blobs, mut all) = (vec![], BTreeMap::<String, Blob>::new(), vec![]);
    let mut here = vec![];
    for f in s.files {
        let path = normalize(&f.path)?;
        all.push((path.clone(), f.hash.clone()));
        let known = sp.knows(&path, &f.hash);
        let listed = sp.listed(&path, &f.hash);
        // Known is not here: another device may have told of it. What the user removed from
        // this device since stays removed.
        if known && (f.at.is_none() || sp.has(&f.hash) || listed == Some(true)) {
            continue;
        }
        if let Some(at) = &f.at
            && !sp.has(&f.hash)
            && !blobs.contains_key(&f.hash)
        {
            match bring(sp, key, at, &f.hash) {
                Ok(b) => drop(blobs.insert(f.hash.clone(), b)),
                // gone or damaged: the others are not held up
                Err(e) if unreadable(&e) => {
                    eprintln!("octo: Private: a file of {} cannot be read: {e}", s.name);
                    broken = true;
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        if f.at.is_some() {
            here.push(f.hash.clone());
        }
        if known && listed.is_none() {
            continue; // an earlier version by now, or deleted: only its content counts
        }
        let size = match blobs.get(&f.hash) {
            Some(b) => b.size,
            None => sp.content_size(&f.hash).or(f.size).unwrap_or(0),
        };
        found.push(Found {
            path,
            content: Content {
                hash: f.hash,
                size,
                modified: f.modified,
            },
            base: None,
            id: new_id(),
        });
    }
    if !found.is_empty() || !blobs.is_empty() {
        sp.take_over(&found, blobs)?;
    }
    if broken {
        return Ok(());
    }
    // the state on the disk is what counts from here on
    sp.check_saved(&all, &here)?;
    for p in s.data {
        let r = match p.is_dir() {
            true => fs::remove_dir_all(&p),
            false => fs::remove_file(&p),
        };
        match r {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

fn unreadable(e: &FilesError) -> bool {
    match e {
        FilesError::Io(e) => matches!(
            e.kind(),
            ErrorKind::NotFound | ErrorKind::InvalidData | ErrorKind::UnexpectedEof
        ),
        FilesError::Crypto(_) | FilesError::Corrupt | FilesError::HashMismatch => true,
        _ => false,
    }
}

fn bring(sp: &PrivateSpace, key: &Key, at: &Old, hash: &str) -> Result<Blob, FilesError> {
    match at {
        Old::Own { file, blob } => {
            sp.adopt_blob(file, blob)?;
            Ok(blob.clone())
        }
        Old::Shared { unit, file } => {
            let mut r = open_shared(key, unit, file, hash)?;
            sp.store_checked(hash, &mut r)
        }
    }
}

fn read_index<T: DeserializeOwned>(
    f: &Path,
    key: &Key,
    aad: &[u8],
) -> Result<Option<T>, FilesError> {
    let b = match fs::read(f) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let plain = zeroize::Zeroizing::new(decrypt(key, &b, aad)?);
    serde_json::from_slice(&plain)
        .map(Some)
        .map_err(|_| FilesError::Corrupt)
}

fn own(old: &Path, key: &Key) -> Result<Option<Source>, FilesError> {
    let index = old.join("index.bin");
    let Some(i) = read_index::<OwnIndex>(&index, key, INDEX_AAD)? else {
        return Ok(None);
    };
    let (mut files, mut data, mut broken) = (vec![], vec![], false);
    for e in i.entries.into_iter().filter(|e| !e.deleted) {
        if e.kind == FileKind::Dir {
            files.push(folder(e.path, e.modified));
            continue;
        }
        if e.id.len() != 32 || !e.id.bytes().all(|b| b.is_ascii_hexdigit()) {
            broken = true;
            continue;
        }
        let file = old.join(&e.id);
        let mut hash = e.hash;
        if hash.is_empty() {
            let all = fs::read(&file).map_err(FilesError::from);
            match all.and_then(|ct| Ok(decrypt(key, &ct, e.id.as_bytes())?)) {
                Ok(plain) => hash = content_hash(&plain),
                Err(_) => {
                    broken = true;
                    continue;
                }
            }
        }
        data.push(file.clone());
        files.push(OldFile {
            path: e.path,
            size: Some(e.size),
            modified: e.modified,
            hash,
            at: Some(Old::Own {
                file,
                blob: Blob {
                    id: e.id,
                    size: e.size,
                    whole: e.v < 2,
                },
            }),
        });
    }
    // last: without it the rest is not found again
    data.push(index);
    Ok(Some(Source {
        name: OWN.into(),
        files,
        data,
        broken,
    }))
}

fn folder(path: String, modified: i64) -> OldFile {
    OldFile {
        path,
        size: None,
        modified,
        hash: String::new(),
        at: None,
    }
}

fn shared(dir: &Path, id: &str, key: &Key, me: &str) -> Result<Option<Source>, FilesError> {
    let aad = format!("octo-share-index-v1|{id}");
    let Some(i) = read_index::<UnitIndex>(&dir.join("index.bin"), key, aad.as_bytes())? else {
        return Ok(None);
    };
    if i.unit.id != id {
        return Err(FilesError::Corrupt);
    }
    let at = |path: &str| match i.unit.kind == "file" {
        true => path.to_string(),
        false => format!("{}/{path}", i.unit.name),
    };
    let file = |path, size, modified, hash: &str| OldFile {
        path,
        size,
        modified,
        hash: hash.into(),
        at: Some(Old::Shared {
            unit: id.into(),
            file: dir.join("blobs").join(hash),
        }),
    };
    let (mut files, mut broken) = (vec![], false);
    let held = i.holdings.iter().find(|h| h.node_id == me);
    for (fid, ver) in held.iter().flat_map(|h| &h.files) {
        let e = i.entries.iter().find(|e| e.file_id == *fid);
        let Some(v) = e.and_then(|e| e.versions.iter().find(|v| v.ver == *ver)) else {
            broken = true;
            continue;
        };
        let path = at(&v.path);
        // names come from other devices
        if normalize(&path).is_err() || !(v.hash.is_empty() || crate::ids::is_hash(&v.hash)) {
            broken = true;
            continue;
        }
        files.push(match v.hash.is_empty() {
            true => folder(path, v.modified),
            false => file(path, Some(v.size), v.modified, &v.hash),
        });
    }
    for k in &i.keep {
        if normalize(&k.path).is_err() || !crate::ids::is_hash(&k.hash) {
            broken = true;
            continue;
        }
        files.push(file(k.path.clone(), None, crate::fsutil::now_ms(), &k.hash));
    }
    Ok(Some(Source {
        name: id.into(),
        files,
        data: vec![dir.to_path_buf()],
        broken,
    }))
}

fn open_shared(key: &Key, unit: &str, file: &Path, hash: &str) -> Result<BlobReader, FilesError> {
    let mut r = std::io::BufReader::with_capacity(128 * 1024, fs::File::open(file)?);
    let mut head = [0u8; 8];
    r.read_exact(&mut head)?;
    let mut r = Cursor::new(head).chain(r);
    if is_stream(&head) {
        let aad = format!("octo-share-blob-v2|{unit}");
        let d = Decryptor::new(key, aad.as_bytes(), r).map_err(stream_err)?;
        return Ok(Box::new(d));
    }
    let mut ct = vec![];
    r.read_to_end(&mut ct)?;
    let aad = format!("octo-share-blob-v1|{hash}");
    Ok(Box::new(Cursor::new(decrypt(key, &ct, aad.as_bytes())?)))
}

#[cfg(test)]
#[path = "move_in_tests.rs"]
mod tests;
