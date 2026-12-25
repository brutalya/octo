use super::*;
use crate::crypto::Key;
use std::io::{Read, Write};

fn key() -> Key {
    Key::from_bytes([7u8; 32])
}

fn seal(data: &[u8], aad: &[u8]) -> Vec<u8> {
    let mut e = Encryptor::new(&key(), aad, Vec::new()).unwrap();
    // uneven writes cross segment boundaries
    for c in data.chunks(10_007) {
        e.write_all(c).unwrap();
    }
    e.finish().unwrap()
}

fn open(ct: &[u8], aad: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut d = Decryptor::new(&key(), aad, ct)?;
    let mut out = Vec::new();
    d.read_to_end(&mut out)?;
    Ok(out)
}

fn data(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 % 251) as u8).collect()
}

#[test]
fn round_trips_at_segment_boundaries() {
    for n in [
        0,
        1,
        SEGMENT - 1,
        SEGMENT,
        SEGMENT + 1,
        2 * SEGMENT,
        3 * SEGMENT + 17,
        5 * 1024 * 1024 + 3,
    ] {
        let plain = data(n);
        let ct = seal(&plain, b"blob-1");
        assert_eq!(ct.len() as u64, encrypted_len(n as u64), "size {n}");
        assert!(is_stream(&ct), "size {n}");
        assert_eq!(open(&ct, b"blob-1").unwrap(), plain, "size {n}");
    }
}

#[test]
fn a_one_shot_blob_is_not_a_stream() {
    let v1 = crate::crypto::encrypt(&key(), b"hello", b"x").unwrap();
    assert!(!is_stream(&v1));
}

#[test]
fn truncation_at_a_segment_boundary_fails() {
    let ct = seal(&data(3 * SEGMENT), b"a");
    // drop the last (full) segment: the one before was sealed as not last
    let cut = &ct[..ct.len() - (SEGMENT + TAG)];
    assert!(open(cut, b"a").is_err());
}

#[test]
fn truncation_inside_a_segment_fails() {
    let ct = seal(&data(SEGMENT + 100), b"a");
    assert!(open(&ct[..ct.len() - 1], b"a").is_err());
    assert!(open(&ct[..HEADER_LEN], b"a").is_err());
    assert!(open(&ct[..HEADER_LEN - 1], b"a").is_err());
}

#[test]
fn an_empty_file_still_needs_its_final_segment() {
    let ct = seal(&[], b"a");
    assert_eq!(ct.len(), HEADER_LEN + TAG);
    assert!(open(&ct[..HEADER_LEN], b"a").is_err());
}

#[test]
fn appended_data_fails() {
    let mut ct = seal(&data(SEGMENT), b"a");
    ct.extend_from_slice(&[0u8; TAG + 1]);
    assert!(open(&ct, b"a").is_err());
}

#[test]
fn reordered_segments_fail() {
    let ct = seal(&data(3 * SEGMENT), b"a");
    let s = SEGMENT + TAG;
    let mut swapped = ct[..HEADER_LEN].to_vec();
    swapped.extend_from_slice(&ct[HEADER_LEN + s..HEADER_LEN + 2 * s]);
    swapped.extend_from_slice(&ct[HEADER_LEN..HEADER_LEN + s]);
    swapped.extend_from_slice(&ct[HEADER_LEN + 2 * s..]);
    assert_eq!(swapped.len(), ct.len());
    assert!(open(&swapped, b"a").is_err());
}

#[test]
fn a_segment_from_another_file_fails() {
    let a = seal(&data(2 * SEGMENT), b"a");
    let b = seal(&data(2 * SEGMENT), b"a");
    let mut mixed = a[..HEADER_LEN + SEGMENT + TAG].to_vec();
    mixed.extend_from_slice(&b[HEADER_LEN + SEGMENT + TAG..]);
    assert!(open(&mixed, b"a").is_err());
}

#[test]
fn tampering_fails() {
    let ct = seal(&data(SEGMENT + 5), b"a");
    for at in [
        0,
        9,
        HEADER_LEN - 1,
        HEADER_LEN,
        HEADER_LEN + SEGMENT + 3,
        ct.len() - 1,
    ] {
        let mut t = ct.clone();
        t[at] ^= 1;
        assert!(open(&t, b"a").is_err(), "flip at {at}");
    }
}

#[test]
fn wrong_aad_or_key_fails() {
    let ct = seal(b"secret", b"blob-1");
    assert!(open(&ct, b"blob-2").is_err());
    let mut d = Decryptor::new(&Key::from_bytes([8u8; 32]), b"blob-1", &ct[..]).unwrap();
    assert!(d.read_to_end(&mut Vec::new()).is_err());
}

#[test]
fn a_reader_with_tiny_reads_works() {
    /// Hands out one byte per read.
    struct Trickle<'a>(&'a [u8]);
    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.0[0];
            self.0 = &self.0[1..];
            Ok(1)
        }
    }
    let plain = data(SEGMENT * 2 + 9);
    let ct = seal(&plain, b"a");
    let mut d = Decryptor::new(&key(), b"a", Trickle(&ct)).unwrap();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, plain);
}

#[test]
fn reading_goes_on_from_any_byte_and_still_checks_what_it_reads() {
    let key = Key([7; 32]);
    for len in [1, SEGMENT, SEGMENT + 1, 3 * SEGMENT, 3 * SEGMENT + 5] {
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let mut w = Encryptor::new(&key, b"aad", Vec::new()).unwrap();
        w.write_all(&data).unwrap();
        let ct = w.finish().unwrap();
        for at in [0, 1, SEGMENT - 1, SEGMENT, SEGMENT + 1, len - 1, len] {
            if at > len {
                continue;
            }
            let mut r = Decryptor::new(&key, b"aad", io::Cursor::new(&ct)).unwrap();
            r.skip_to(at as u64).unwrap();
            let mut rest = Vec::new();
            r.read_to_end(&mut rest).unwrap();
            assert!(rest == data[at..], "{at} of {len}");
        }
        let mut r = Decryptor::new(&key, b"aad", io::Cursor::new(&ct)).unwrap();
        assert!(r.skip_to(len as u64 + 1).is_err());
    }
    // A segment put in another's place, and a cut end, fail as they do from the start.
    let mut w = Encryptor::new(&key, b"aad", Vec::new()).unwrap();
    w.write_all(&vec![1; 3 * SEGMENT]).unwrap();
    let ct = w.finish().unwrap();
    let mut swapped = ct.clone();
    swapped.copy_within(HEADER_LEN..HEADER_LEN + CT_SEGMENT, HEADER_LEN + CT_SEGMENT);
    for bad in [&swapped[..], &ct[..HEADER_LEN + 2 * CT_SEGMENT]] {
        let mut r = Decryptor::new(&key, b"aad", io::Cursor::new(bad)).unwrap();
        let read = r.skip_to(SEGMENT as u64 + 1);
        assert!(read.and_then(|()| r.read_to_end(&mut Vec::new())).is_err());
    }
}
