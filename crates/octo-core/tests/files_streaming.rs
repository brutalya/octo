//! Streamed writes and reads (bounded memory): chunked private blobs (v2), temp files that
//! never show up, cleanup after failures, free-space checks.
use octo_core::crypto::Key;
use octo_core::crypto::stream::{SEGMENT, encrypted_len, is_stream};
use octo_core::files::private::{PrivateFiles, content_hash};
use octo_core::files::public::PublicFiles;
use octo_core::files::{Files, FilesError};
use octo_core::storage::Space;
use std::io::Read;
use std::path::{Path, PathBuf};

fn key() -> Key {
    Key::from_bytes([9u8; 32])
}

fn sample(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 % 253) as u8).collect()
}

/// Fails after handing out `ok` bytes (a connection lost mid-transfer).
struct Broken {
    ok: usize,
}

impl Read for Broken {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.ok == 0 {
            return Err(std::io::Error::other("connection lost"));
        }
        let n = buf.len().min(self.ok);
        buf[..n].fill(b'x');
        self.ok -= n;
        Ok(n)
    }
}

fn all_files(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(root).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(all_files(&p));
        } else {
            out.push(p);
        }
    }
    out.sort();
    out
}

fn blob_files(root: &Path) -> Vec<PathBuf> {
    all_files(root)
        .into_iter()
        .filter(|p| p.file_name().unwrap() != "index.bin")
        .collect()
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

fn read_all(mut r: impl Read) -> Vec<u8> {
    let mut out = Vec::new();
    r.read_to_end(&mut out).unwrap();
    out
}

// ---------------------------------------------------------------- private

#[test]
fn private_streamed_writes_round_trip_at_chunk_boundaries() {
    let d = tempfile::tempdir().unwrap();
    let s = PrivateFiles::open(d.path(), key()).unwrap();
    for n in [0, SEGMENT, SEGMENT + 1, 3 * 1024 * 1024 + 5] {
        let data = sample(n);
        let e = s.write_from("big.bin", &mut &data[..]).unwrap();
        assert_eq!(e.size, n as u64);
        let (size, r) = s.open_read("big.bin").unwrap();
        assert_eq!(size, n as u64);
        assert_eq!(read_all(r), data, "size {n}");
        let blobs = blob_files(d.path());
        assert_eq!(blobs.len(), 1, "the old blob is removed");
        let on_disk = std::fs::read(&blobs[0]).unwrap();
        assert!(is_stream(&on_disk), "new writes are chunked (v2)");
        assert_eq!(on_disk.len() as u64, encrypted_len(n as u64));
        let reopened = PrivateFiles::open(d.path(), key()).unwrap();
        assert_eq!(reopened.read("big.bin").unwrap(), data);
    }
}

#[test]
fn private_streamed_writes_keep_the_content_hash() {
    let d = tempfile::tempdir().unwrap();
    let files = Files::open(d.path(), "node").unwrap();
    let data = sample(SEGMENT * 2 + 1);
    files
        .write_from(Space::Private, "a/b.bin", &mut &data[..])
        .unwrap();
    // a share made from it carries the plaintext hash computed while streaming
    let shares = files.shares().unwrap();
    let peers = octo_core::shares::Peers {
        me: "node".into(),
        ..Default::default()
    };
    let unit = shares.share_path("a", &peers).unwrap();
    let listed = shares.files(&unit.id, &peers).unwrap();
    let f = listed.iter().find(|l| l.path == "b.bin").unwrap();
    let details = shares.details(&unit.id, &f.file_id, &peers).unwrap();
    assert_eq!(details.versions[0].hash, content_hash(&data));
}

#[test]
fn v1_private_blobs_stay_readable() {
    use octo_core::crypto::encrypt;
    let d = tempfile::tempdir().unwrap();
    let id = "0123456789abcdef0123456789abcdef";
    let v1 = encrypt(&key(), b"old content", id.as_bytes()).unwrap();
    std::fs::write(d.path().join(id), &v1).unwrap();
    let index = format!(
        r#"{{"entries":[{{"id":"{id}","path":"old.txt","kind":"file","size":11,"created_at":1,"modified":1}}]}}"#
    );
    std::fs::write(
        d.path().join("index.bin"),
        encrypt(&key(), index.as_bytes(), b"octo-private-index-v1").unwrap(),
    )
    .unwrap();
    let s = PrivateFiles::open(d.path(), key()).unwrap();
    assert_eq!(s.read("old.txt").unwrap(), b"old content");
    let (size, r) = s.open_read("old.txt").unwrap();
    assert_eq!(size, 11);
    assert_eq!(read_all(r), b"old content");
    // no migration: the v1 blob is left as it is
    assert_eq!(std::fs::read(d.path().join(id)).unwrap(), v1);
    // a new version of the file is written chunked
    s.write("old.txt", b"new content").unwrap();
    let blob = blob_files(d.path()).remove(0);
    assert!(is_stream(&std::fs::read(blob).unwrap()));
    assert_eq!(s.read("old.txt").unwrap(), b"new content");
}

#[test]
fn a_failed_private_write_leaves_nothing_behind() {
    let d = tempfile::tempdir().unwrap();
    let s = PrivateFiles::open(d.path(), key()).unwrap();
    s.write("keep.txt", b"original").unwrap();
    let before = blob_files(d.path());
    assert!(
        s.write_from("keep.txt", &mut Broken { ok: 200_000 })
            .is_err()
    );
    assert_eq!(s.read("keep.txt").unwrap(), b"original");
    assert_eq!(blob_files(d.path()), before, "no partial blob is left");
    assert!(s.write_from("new.txt", &mut Broken { ok: 10 }).is_err());
    assert!(matches!(s.size("new.txt"), Err(FilesError::NotFound)));
    assert_eq!(blob_files(d.path()), before);
}

#[test]
fn leftover_partial_private_blobs_are_removed_on_open() {
    let d = tempfile::tempdir().unwrap();
    PrivateFiles::open(d.path(), key()).unwrap();
    let part = d.path().join("0123456789abcdef0123456789abcdef.part");
    std::fs::write(&part, b"half a blob").unwrap();
    PrivateFiles::open(d.path(), key()).unwrap();
    assert!(!part.exists());
}

#[test]
fn a_truncated_chunked_blob_is_detected() {
    let d = tempfile::tempdir().unwrap();
    let s = PrivateFiles::open(d.path(), key()).unwrap();
    s.write("a", &sample(2 * SEGMENT + 3)).unwrap();
    let blob = blob_files(d.path()).remove(0);
    let b = std::fs::read(&blob).unwrap();
    // cut exactly one segment off: what is left ends on a segment not marked last
    std::fs::write(&blob, &b[..b.len() - 19]).unwrap();
    assert!(matches!(s.read("a"), Err(FilesError::Crypto(_))));
}

// ---------------------------------------------------------------- public

#[test]
fn public_streamed_write_and_read_round_trip() {
    let d = tempfile::tempdir().unwrap();
    let s = PublicFiles::open(d.path()).unwrap();
    let data = sample(3_000_017);
    let e = s.write_from("dir/big.bin", &mut &data[..]).unwrap();
    assert_eq!(e.size, data.len() as u64);
    let (size, r) = s.open_read("dir/big.bin").unwrap();
    assert_eq!(size, data.len() as u64);
    assert_eq!(read_all(r), data);
    assert_eq!(names(&d.path().join("dir")), ["big.bin"]);
}

#[test]
fn a_failed_public_write_keeps_the_old_file_and_leaves_no_temp() {
    let d = tempfile::tempdir().unwrap();
    let s = PublicFiles::open(d.path()).unwrap();
    s.write("a.txt", b"original").unwrap();
    assert!(s.write_from("a.txt", &mut Broken { ok: 100_000 }).is_err());
    assert_eq!(s.read("a.txt").unwrap(), b"original");
    assert!(s.write_from("b.txt", &mut Broken { ok: 5 }).is_err());
    assert_eq!(names(d.path()), ["a.txt"]);
}

#[test]
fn partial_public_files_are_never_listed_and_are_removed_on_open() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("sub")).unwrap();
    std::fs::write(d.path().join(".octo-part-1234"), b"half").unwrap();
    std::fs::write(d.path().join("sub/.octo-part-5678"), b"half").unwrap();
    std::fs::write(d.path().join("sub/real.txt"), b"real").unwrap();
    let s = PublicFiles::open(d.path()).unwrap();
    let paths: Vec<String> = s.list().unwrap().into_iter().map(|e| e.path).collect();
    assert_eq!(paths, ["sub", "sub/real.txt"]);
    assert_eq!(names(d.path()), ["sub"]);
    assert_eq!(names(&d.path().join("sub")), ["real.txt"]);
    // one appearing later (a write in progress) is not listed either, nor addressable
    std::fs::write(d.path().join(".octo-part-9999"), b"half").unwrap();
    let paths: Vec<String> = s.list().unwrap().into_iter().map(|e| e.path).collect();
    assert_eq!(paths, ["sub", "sub/real.txt"]);
    assert!(matches!(
        s.size(".octo-part-9999"),
        Err(FilesError::Invalid)
    ));
    assert!(matches!(
        s.write("x/.octo-part-1", b"no"),
        Err(FilesError::Invalid)
    ));
}

// ---------------------------------------------------------------- free space

#[test]
fn free_space_is_checked_with_a_margin() {
    let d = tempfile::tempdir().unwrap();
    let files = Files::open(d.path(), "node").unwrap();
    for space in [Space::Public, Space::Private] {
        let free = files.free_space(space).unwrap();
        assert!(free > 0);
        files.ensure_space(space, 1024).unwrap();
        match files.ensure_space(space, free) {
            Err(FilesError::NoSpace { needed, free: f }) => {
                assert!(needed >= free, "the margin is part of what is needed");
                assert!(f > 0);
            }
            other => panic!("expected NoSpace, got {other:?}"),
        }
        let msg = files
            .ensure_space(space, u64::MAX / 4)
            .unwrap_err()
            .to_string();
        assert!(msg.contains("insufficient space"), "{msg}");
    }
}

/// Hands out `data`, but once halfway puts another file at `path` (a file that appears at the
/// destination while a pull runs).
struct Racing<'a> {
    files: &'a Files,
    space: Space,
    path: &'static str,
    data: &'a [u8],
    raced: bool,
}

impl Read for Racing<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if !self.raced {
            self.raced = true;
            self.files
                .write(self.space, self.path, b"theirs")
                .map_err(std::io::Error::other)?;
        }
        let n = buf.len().min(self.data.len());
        buf[..n].copy_from_slice(&self.data[..n]);
        self.data = &self.data[n..];
        Ok(n)
    }
}

#[test]
fn a_create_only_write_never_replaces_a_file_that_appeared_meanwhile() {
    for space in [Space::Public, Space::Private] {
        let dir = tempfile::tempdir().unwrap();
        let files = Files::open(dir.path(), "n1").unwrap();
        let data = sample(300_000);
        let mut src = Racing {
            files: &files,
            space,
            path: "a/doc.bin",
            data: &data,
            raced: false,
        };
        let r = files.write_new_from(space, "a/doc.bin", &mut src);
        assert!(matches!(r, Err(FilesError::Exists)), "{space:?}: {r:?}");
        let (_, got) = files.open_read(space, "a/doc.bin").unwrap();
        assert_eq!(
            read_all(got),
            b"theirs",
            "{space:?}: the other file is kept"
        );
        let names: Vec<String> = all_files(dir.path())
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(
            !names
                .iter()
                .any(|n| n.contains(".octo-part-") || n.ends_with(".part")),
            "{space:?}: no temp left: {names:?}"
        );
        // With nothing in the way it lands as usual.
        let e = files
            .write_new_from(space, "b.bin", &mut &data[..])
            .unwrap();
        assert_eq!(e.size, data.len() as u64);
    }
}

#[test]
fn private_create_only_leaves_no_orphan_blob() {
    let dir = tempfile::tempdir().unwrap();
    let files = Files::open(dir.path(), "n1").unwrap();
    files.write(Space::Private, "x.bin", b"one").unwrap();
    let before = blob_files(&dir.path().join("private"));
    let r = files.write_new_from(Space::Private, "x.bin", &mut &b"two"[..]);
    assert!(matches!(r, Err(FilesError::Exists)), "{r:?}");
    assert_eq!(blob_files(&dir.path().join("private")), before);
}

#[test]
fn private_checked_write_keeps_nothing_on_a_wrong_hash() {
    let dir = tempfile::tempdir().unwrap();
    let files = Files::open(dir.path(), "n1").unwrap();
    files.write(Space::Private, "keep.bin", b"one").unwrap();
    let before = blob_files(&dir.path().join("private"));
    let wrong = content_hash(b"other");
    let r = files.write_private_checked("x.bin", &mut &b"two"[..], &wrong);
    assert!(matches!(r, Err(FilesError::HashMismatch)), "{r:?}");
    assert!(matches!(
        files.size(Space::Private, "x.bin"),
        Err(FilesError::NotFound)
    ));
    assert_eq!(blob_files(&dir.path().join("private")), before);
    // The right hash lands, create-only.
    let right = content_hash(b"two");
    let e = files
        .write_private_checked("x.bin", &mut &b"two"[..], &right)
        .unwrap();
    assert_eq!(e.size, 3);
    let r = files.write_private_checked("x.bin", &mut &b"two"[..], &right);
    assert!(matches!(r, Err(FilesError::Exists)), "{r:?}");
}
