//! Share files of any size (docs/private-folders.md, "Large files"): blobs are stored and
//! moved between members in 64 KiB sealed segments, so memory stays bounded; one-shot blobs
//! written before stay readable.
use octo_core::crypto::{Key, encrypt};
use octo_core::files::FilesError;
use octo_core::files::private::{PrivateFiles, content_hash};
use octo_core::shares::{Fetch, Peers, ShareError, Shares};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

struct Dev {
    id: String,
    private: Arc<PrivateFiles>,
    shares: Shares,
    dir: tempfile::TempDir,
}

fn dev(id: &str) -> Dev {
    let dir = tempfile::tempdir().unwrap();
    let private = Arc::new(
        PrivateFiles::open(&dir.path().join("private"), Key::from_bytes([7; 32])).unwrap(),
    );
    let shares = Shares::open(
        &dir.path().join("private").join("shares"),
        Key::from_bytes([7; 32]),
        id,
        private.clone(),
    )
    .unwrap();
    Dev {
        id: id.into(),
        private,
        shares,
        dir,
    }
}

fn p(d: &Dev) -> Peers {
    let full: HashSet<String> = ["a", "b", "c"]
        .into_iter()
        .filter(|x| *x != d.id)
        .map(str::to_string)
        .collect();
    Peers {
        me: d.id.clone(),
        online: full.clone(),
        names: HashMap::new(),
        full,
    }
}

/// a shares its folder `docs` (a.txt) with b; b has the index and the key.
fn shared_with_b(a: &Dev, b: &Dev) -> String {
    a.private.write("docs/a.txt", b"one").unwrap();
    let u = a.shares.share_path("docs", &p(a)).unwrap();
    let bc = a.shares.add_member(&u.id, "b", &p(a)).unwrap();
    b.shares.apply_log(bc.log.clone(), "a", &p(b)).unwrap();
    b.shares
        .apply_key(&u.id, bc.key.clone().unwrap(), "a", &p(b))
        .unwrap();
    pull(b, a, &u.id);
    u.id
}

fn pull(to: &Dev, from: &Dev, unit: &str) {
    let m = from.shares.manifest_for(unit, &to.id, &p(from)).unwrap();
    to.shares.merge(unit, m, &from.id, &p(to)).unwrap();
}

fn sample(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 251) as u8).collect()
}

/// Several segments and a short last one.
const SIZE: usize = 3 * 64 * 1024 + 5;

fn blobs(d: &Dev, unit: &str) -> PathBuf {
    d.dir.path().join("private/shares").join(unit).join("blobs")
}

fn blob_names(d: &Dev, unit: &str) -> Vec<String> {
    std::fs::read_dir(blobs(d, unit))
        .map(|r| {
            r.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn plan(b: &Dev, unit: &str, path: &str) -> Fetch {
    let l = b.shares.files(unit, &p(b)).unwrap();
    let fid = &l.iter().find(|e| e.path == path).unwrap().file_id;
    b.shares
        .fetch_plan(unit, fid, None, &p(b))
        .unwrap()
        .unwrap()
}

/// What a holder sends for `hash`: the blob, sealed for the unit as it is read.
fn sealed(from: &Dev, to: &Dev, unit: &str, hash: &str) -> Vec<u8> {
    let (size, mut r) = from
        .shares
        .blob_reader_for(unit, &to.id, hash, &p(from))
        .unwrap();
    let mut w = from.shares.seal_writer(unit, hash, Vec::new()).unwrap();
    assert_eq!(std::io::copy(&mut r, &mut w).unwrap(), size);
    w.finish().unwrap()
}

fn receive(
    to: &Dev,
    unit: &str,
    f: &Fetch,
    data: Vec<u8>,
) -> Result<octo_core::shares::Stored, ShareError> {
    let mut r = to
        .shares
        .unseal_reader(unit, &f.hash, std::io::Cursor::new(data))?;
    to.shares.put(unit, &mut r, Some(&f.hash))
}

#[test]
fn share_blobs_are_stored_in_segments_and_read_back() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let data = sample(SIZE);
    let l = a
        .shares
        .upload_from(&unit, "big.bin", &mut &data[..], &p(&a))
        .unwrap();
    assert_eq!(l.size, SIZE as u64);
    let raw = std::fs::read(blobs(&a, &unit).join(content_hash(&data))).unwrap();
    assert!(raw.starts_with(b"octoSTv2"), "a chunked blob");
    assert_eq!(a.shares.content(&unit, &l.file_id).unwrap(), data);
    let (n, mut r) = a.shares.content_reader(&unit, &l.file_id).unwrap();
    assert_eq!(n, SIZE as u64);
    let mut back = vec![];
    r.read_to_end(&mut back).unwrap();
    assert_eq!(back, data);
}

#[test]
fn a_file_streams_sealed_to_another_member() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let data = sample(SIZE);
    let l = a
        .shares
        .upload_from(&unit, "big.bin", &mut &data[..], &p(&a))
        .unwrap();
    pull(&b, &a, &unit);
    let f = plan(&b, &unit, "big.bin");
    let wire = sealed(&a, &b, &unit, &f.hash);
    assert!(
        wire.windows(8).any(|w| w == b"octoSTv2"),
        "sealed in segments"
    );
    let s = receive(&b, &unit, &f, wire).unwrap();
    assert_eq!((s.hash.as_str(), s.size), (f.hash.as_str(), SIZE as u64));
    assert!(b.shares.hold(&unit, &f, None, true, &p(&b)).unwrap());
    drop(s);
    assert_eq!(b.shares.content(&unit, &l.file_id).unwrap(), data);
}

#[test]
fn a_tampered_or_cut_transfer_is_refused_and_leaves_nothing() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let data = sample(SIZE);
    a.shares
        .upload_from(&unit, "big.bin", &mut &data[..], &p(&a))
        .unwrap();
    pull(&b, &a, &unit);
    let f = plan(&b, &unit, "big.bin");
    let wire = sealed(&a, &b, &unit, &f.hash);
    let before = blob_names(&b, &unit);

    let mut flipped = wire.clone();
    let mid = flipped.len() / 2;
    flipped[mid] ^= 1;
    assert!(receive(&b, &unit, &f, flipped).is_err());
    // cut inside a segment, and exactly before the last one
    assert!(receive(&b, &unit, &f, wire[..wire.len() - 10].to_vec()).is_err());
    assert!(receive(&b, &unit, &f, wire[..wire.len() - (5 + 16)].to_vec()).is_err());
    // appended bytes
    let mut longer = wire.clone();
    longer.extend_from_slice(&[0; 32]);
    assert!(receive(&b, &unit, &f, longer).is_err());

    assert_eq!(blob_names(&b, &unit), before, "no partial blob kept");
    assert!(b.shares.hold(&unit, &f, None, true, &p(&b)).is_err());
}

#[test]
fn content_other_than_the_announced_hash_is_refused() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    a.shares
        .upload_from(&unit, "big.bin", &mut &sample(SIZE)[..], &p(&a))
        .unwrap();
    pull(&b, &a, &unit);
    let f = plan(&b, &unit, "big.bin");
    // a member sealing other bytes under the right label
    let mut w = a.shares.seal_writer(&unit, &f.hash, Vec::new()).unwrap();
    w.write_all(b"evil").unwrap();
    let r = receive(&b, &unit, &f, w.finish().unwrap());
    assert!(matches!(
        r,
        Err(ShareError::Files(FilesError::HashMismatch))
    ));
    assert!(!blobs(&b, &unit).join(&f.hash).exists());
}

#[test]
fn a_one_shot_sealed_blob_from_an_older_member_is_accepted() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let f = plan(&b, &unit, "a.txt");
    let wire = a.shares.seal(&unit, &f.hash, b"one").unwrap();
    let s = receive(&b, &unit, &f, wire).unwrap();
    assert!(b.shares.hold(&unit, &f, None, true, &p(&b)).unwrap());
    drop(s);
    assert_eq!(b.shares.content(&unit, &f.file_id).unwrap(), b"one");
}

#[test]
fn one_shot_blobs_on_disk_stay_readable_and_servable() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let hash = content_hash(b"one");
    let old = encrypt(
        &Key::from_bytes([7; 32]),
        b"one",
        format!("octo-share-blob-v1|{hash}").as_bytes(),
    )
    .unwrap();
    std::fs::write(blobs(&a, &unit).join(&hash), old).unwrap();
    let f = plan(&b, &unit, "a.txt");
    assert_eq!(a.shares.content(&unit, &f.file_id).unwrap(), b"one");
    let s = receive(&b, &unit, &f, sealed(&a, &b, &unit, &hash)).unwrap();
    assert!(b.shares.hold(&unit, &f, None, true, &p(&b)).unwrap());
    drop(s);
    assert_eq!(b.shares.content(&unit, &f.file_id).unwrap(), b"one");
}

#[test]
fn a_blob_swapped_on_disk_does_not_read() {
    let a = dev("a");
    a.private.write("docs/a.txt", b"one").unwrap();
    let u = a.shares.share_path("docs", &p(&a)).unwrap();
    let x = a
        .shares
        .upload_from(&u.id, "x.bin", &mut &sample(SIZE)[..], &p(&a))
        .unwrap();
    let y = sample(SIZE + 1);
    a.shares
        .upload_from(&u.id, "y.bin", &mut &y[..], &p(&a))
        .unwrap();
    let dir = blobs(&a, &u.id);
    std::fs::copy(
        dir.join(content_hash(&y)),
        dir.join(content_hash(&sample(SIZE))),
    )
    .unwrap();
    assert!(a.shares.content(&u.id, &x.file_id).is_err());
}

#[test]
fn a_received_blob_is_kept_until_it_is_held_or_dropped() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    a.shares
        .upload_from(&unit, "big.bin", &mut &sample(SIZE)[..], &p(&a))
        .unwrap();
    pull(&b, &a, &unit);
    let f = plan(&b, &unit, "big.bin");
    let s = receive(&b, &unit, &f, sealed(&a, &b, &unit, &f.hash)).unwrap();
    // another change collects unused blobs meanwhile
    b.shares.mkdir(&unit, "x", &p(&b)).unwrap();
    assert!(blobs(&b, &unit).join(&f.hash).exists());
    drop(s);
    b.shares.mkdir(&unit, "y", &p(&b)).unwrap();
    assert!(
        !blobs(&b, &unit).join(&f.hash).exists(),
        "never held: collected"
    );
    assert!(b.shares.hold(&unit, &f, None, true, &p(&b)).is_err());
}

#[test]
fn update_and_save_copy_take_a_received_blob() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let f = plan(&b, &unit, "a.txt");
    let s = receive(&b, &unit, &f, sealed(&a, &b, &unit, &f.hash)).unwrap();
    assert!(b.shares.hold(&unit, &f, None, true, &p(&b)).unwrap());
    drop(s);
    let v2 = sample(SIZE);
    a.shares
        .upload_from(&unit, "a.txt", &mut &v2[..], &p(&a))
        .unwrap();
    pull(&b, &a, &unit);
    let d = b.shares.details(&unit, &f.file_id, &p(&b)).unwrap();
    let newest = d
        .versions
        .iter()
        .max_by_key(|v| v.ver.ts)
        .unwrap()
        .ver
        .clone();
    let need = b
        .shares
        .update_needs(&unit, &f.file_id, &newest, &p(&b))
        .unwrap();
    assert!(!need.local);

    let s = receive(&b, &unit, &need, sealed(&a, &b, &unit, &need.hash)).unwrap();
    let copy = b
        .shares
        .save_copy(&unit, &f.file_id, &newest, None, &p(&b))
        .unwrap();
    b.shares
        .update(&unit, &f.file_id, &newest, None, &p(&b))
        .unwrap();
    drop(s);
    assert_eq!(b.shares.content(&unit, &f.file_id).unwrap(), v2);
    let l = b.shares.files(&unit, &p(&b)).unwrap();
    let c = l.iter().find(|e| e.path == copy).unwrap();
    assert_eq!(b.shares.content(&unit, &c.file_id).unwrap(), v2);
}

/// Fails after handing out `ok` bytes.
struct Breaks {
    left: usize,
}

impl Read for Breaks {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 {
            return Err(std::io::Error::other("cut"));
        }
        let n = buf.len().min(self.left);
        buf[..n].fill(9);
        self.left -= n;
        Ok(n)
    }
}

#[test]
fn a_cut_upload_leaves_nothing() {
    let a = dev("a");
    a.private.write("docs/a.txt", b"one").unwrap();
    let u = a.shares.share_path("docs", &p(&a)).unwrap();
    let before = blob_names(&a, &u.id);
    let r = a
        .shares
        .upload_from(&u.id, "cut.bin", &mut Breaks { left: 200 * 1024 }, &p(&a));
    assert!(r.is_err());
    assert_eq!(blob_names(&a, &u.id), before);
    let l = a.shares.files(&u.id, &p(&a)).unwrap();
    assert!(l.iter().all(|e| e.path != "cut.bin"));
}

#[test]
fn putting_into_an_unknown_unit_is_not_found() {
    let a = dev("a");
    let r = a.shares.put("0123456789abcdef", &mut &b"x"[..], None);
    assert!(matches!(r, Err(ShareError::NotFound)));
}

/// Big enough that streaming it takes a while in a test build.
const SLOW: usize = 24 * 1024 * 1024 + 3;

/// Runs `op` on another thread while this one keeps listing units: the shares lock must stay
/// free for most of the run (a file is streamed outside it), so listings finish mid-run.
fn stays_responsive(d: &Dev, op: impl FnOnce() + Send) {
    let done = std::sync::atomic::AtomicBool::new(false);
    let (span, seen) = std::thread::scope(|s| {
        let worker = s.spawn(|| {
            let t0 = std::time::Instant::now();
            op();
            let t1 = std::time::Instant::now();
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            (t0, t1)
        });
        let mut seen = vec![];
        while !done.load(std::sync::atomic::Ordering::SeqCst) {
            d.shares.units(&p(d));
            seen.push(std::time::Instant::now());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        (worker.join().unwrap(), seen)
    });
    let (t0, t1) = span;
    let q = (t1 - t0) / 4;
    let mid = seen.iter().filter(|t| **t > t0 + q && **t < t1 - q).count();
    assert!(
        mid > 0,
        "the shares lock was held for the whole {:?}",
        t1 - t0
    );
}

#[test]
fn sharing_a_large_folder_streams_it_outside_the_shares_lock() {
    let a = dev("a");
    let data = sample(SLOW);
    a.private.write("big/f.bin", &data).unwrap();
    let mut unit = String::new();
    stays_responsive(&a, || unit = a.shares.share_path("big", &p(&a)).unwrap().id);
    assert!(a.private.size("big/f.bin").is_err(), "moved into the unit");
    let fid = a.shares.files(&unit, &p(&a)).unwrap()[0].file_id.clone();
    assert!(a.shares.content(&unit, &fid).unwrap() == data);
}

#[test]
fn save_as_copy_of_a_large_file_streams_outside_the_shares_lock() {
    let a = dev("a");
    let data = sample(SLOW);
    a.private.write("big.bin", &data).unwrap();
    let u = a.shares.share_path("big.bin", &p(&a)).unwrap();
    let fid = a.shares.files(&u.id, &p(&a)).unwrap()[0].file_id.clone();
    let ver = a.shares.details(&u.id, &fid, &p(&a)).unwrap().here.unwrap();
    let mut path = String::new();
    stays_responsive(&a, || {
        path = a.shares.save_copy(&u.id, &fid, &ver, None, &p(&a)).unwrap()
    });
    assert!(a.private.read(&path).unwrap() == data);
}

#[test]
fn leaving_with_a_large_file_keeps_it_streaming_outside_the_shares_lock() {
    let a = dev("a");
    let data = sample(SLOW);
    a.private.write("big/f.bin", &data).unwrap();
    let u = a.shares.share_path("big", &p(&a)).unwrap();
    stays_responsive(&a, || {
        a.shares.leave(&u.id, &p(&a)).unwrap();
    });
    assert!(
        a.private.read("big/f.bin").unwrap() == data,
        "kept as a Private file"
    );
    assert!(!blobs(&a, &u.id).exists(), "the unit's blobs are gone");
}
