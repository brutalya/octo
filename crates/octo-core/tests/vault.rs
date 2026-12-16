use octo_core::files::FileKind;
use octo_core::recovery::Phrase;
use octo_core::vault::{VaultEntry, VaultError, VaultIndex, VaultKeys, VaultStore};
use std::collections::HashSet;
use std::io::{Read, Write};

const OWNER: &str = "abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrst";

fn keys() -> VaultKeys {
    VaultKeys::from_master(&Phrase::generate().unwrap().master_key())
}

fn hash_of(data: &[u8]) -> String {
    octo_core::files::private::content_hash(data)
}

fn seal(k: &VaultKeys, id: &str, plain: &[u8]) -> Vec<u8> {
    let mut enc = k.seal_blob(id, Vec::new()).unwrap();
    enc.write_all(plain).unwrap();
    enc.finish().unwrap()
}

fn open(k: &VaultKeys, id: &str, sealed: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    k.open_blob(id, sealed)?.read_to_end(&mut out)?;
    Ok(out)
}

fn index(entries: Vec<VaultEntry>) -> VaultIndex {
    VaultIndex {
        owner: OWNER.into(),
        ts: 7,
        entries,
    }
}

fn file(path: &str, data: &[u8], k: &VaultKeys) -> VaultEntry {
    let hash = hash_of(data);
    VaultEntry {
        path: path.into(),
        kind: FileKind::File,
        size: data.len() as u64,
        modified: 1,
        blob: k.blob_id(&hash),
        hash,
    }
}

#[test]
fn blob_ids_are_opaque_stable_and_bound_to_the_phrase() {
    let (k, other) = (keys(), keys());
    let h = hash_of(b"diary");
    println!("[Step 1/3] same content, same key: same id (a file is stored once)");
    assert_eq!(k.blob_id(&h), k.blob_id(&h));
    let id = k.blob_id(&h);
    assert_eq!(id.len(), 64);
    assert!(
        id.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    println!("[Step 2/3] the id does not reveal the content hash");
    assert_ne!(id, h);
    println!("[Step 3/3] another phrase gives another id");
    assert_ne!(other.blob_id(&h), id);
}

#[test]
fn a_sealed_blob_opens_only_with_the_same_phrase_and_id() {
    let (k, other) = (keys(), keys());
    let plain = vec![42u8; 200_000];
    let id = k.blob_id(&hash_of(&plain));
    let sealed = seal(&k, &id, &plain);
    println!("[Step 1/4] the keeper sees no plaintext");
    assert!(!sealed.windows(64).any(|w| w == &plain[..64]));
    println!("[Step 2/4] it opens with the key from the phrase");
    assert_eq!(open(&k, &id, &sealed).unwrap(), plain);
    println!("[Step 3/4] another phrase cannot open it");
    assert!(open(&other, &id, &sealed).is_err());
    println!("[Step 4/4] a blob served under another id does not open");
    let swapped = k.blob_id(&hash_of(b"other"));
    assert!(open(&k, &swapped, &sealed).is_err());
}

#[test]
fn the_index_hides_names_and_is_bound_to_its_owner() {
    let (k, other) = (keys(), keys());
    let idx = index(vec![
        VaultEntry {
            path: "secret-dir".into(),
            kind: FileKind::Dir,
            size: 0,
            modified: 1,
            hash: String::new(),
            blob: String::new(),
        },
        file("secret-dir/passport.pdf", b"scan", &k),
    ]);
    let sealed = k.seal_index(&idx).unwrap();
    println!("[Step 1/4] no names or hashes in the sealed index");
    assert!(!sealed.windows(6).any(|w| w == b"secret"));
    assert!(
        !sealed
            .windows(8)
            .any(|w| w == &hash_of(b"scan").as_bytes()[..8])
    );
    println!("[Step 2/4] it opens back to the same index");
    assert_eq!(k.open_index(OWNER, &sealed).unwrap(), idx);
    println!("[Step 3/4] another phrase cannot open it");
    assert!(matches!(
        other.open_index(OWNER, &sealed),
        Err(VaultError::Sealed)
    ));
    println!("[Step 4/4] an index served as another owner's does not open");
    let mallory = "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz";
    assert!(matches!(
        k.open_index(mallory, &sealed),
        Err(VaultError::Sealed)
    ));
}

#[test]
fn the_store_keeps_blobs_per_owner_and_reports_the_missing() {
    let dir = tempfile::tempdir().unwrap();
    let store = VaultStore::new(&dir.path().join("vault"));
    let k = keys();
    let (a, b) = (k.blob_id(&hash_of(b"a")), k.blob_id(&hash_of(b"b")));
    println!("[Step 1/4] nothing held: everything is missing");
    assert_eq!(
        store.missing(OWNER, &[a.clone(), b.clone()]).unwrap(),
        vec![a.clone(), b.clone()]
    );
    println!("[Step 2/4] a stored blob is no longer missing and reads back as sent");
    let sealed = seal(&k, &a, b"a");
    store
        .put_blob(OWNER, &a, &mut &sealed[..], sealed.len() as u64)
        .unwrap();
    assert_eq!(
        store.missing(OWNER, &[a.clone(), b.clone()]).unwrap(),
        vec![b.clone()]
    );
    let mut back = Vec::new();
    store
        .open_blob(OWNER, &a)
        .unwrap()
        .read_to_end(&mut back)
        .unwrap();
    assert_eq!(back, sealed);
    println!("[Step 3/4] another owner's vault is separate");
    let other = "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz";
    assert_eq!(
        store.missing(other, std::slice::from_ref(&a)).unwrap(),
        vec![a.clone()]
    );
    println!("[Step 4/4] the index is replaced whole");
    assert_eq!(store.index(OWNER).unwrap(), None);
    store.put_index(OWNER, &mut &b"one"[..], 3).unwrap();
    store.put_index(OWNER, &mut &b"two"[..], 3).unwrap();
    assert_eq!(store.index(OWNER).unwrap().as_deref(), Some(&b"two"[..]));
}

#[test]
fn the_store_refuses_bad_names_and_oversized_or_cut_uploads() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("vault");
    let store = VaultStore::new(&root);
    let id = keys().blob_id(&hash_of(b"x"));
    println!("[Step 1/4] owners and ids that could leave the vault are refused");
    for owner in ["", "..", "a/b", "ABC", "../../etc"] {
        assert!(
            matches!(
                store.missing(owner, std::slice::from_ref(&id)),
                Err(VaultError::BadId)
            ),
            "{owner}"
        );
    }
    for bad in ["", "..", "../x", &id[..63], &id.to_uppercase()] {
        assert!(
            matches!(
                store.put_blob(OWNER, bad, &mut &b"x"[..], 10),
                Err(VaultError::BadId)
            ),
            "{bad}"
        );
    }
    println!("[Step 2/4] an upload of another size than announced is refused and leaves nothing");
    let r = store.put_blob(OWNER, &id, &mut &[0u8; 11][..], 10);
    assert!(matches!(r, Err(VaultError::TooLarge)), "{r:?}");
    let r = store.put_blob(OWNER, &id, &mut &[0u8; 9][..], 10);
    assert!(matches!(r, Err(VaultError::Short)), "{r:?}");
    assert_eq!(
        store.missing(OWNER, std::slice::from_ref(&id)).unwrap(),
        vec![id.clone()]
    );
    println!("[Step 3/4] a cut upload leaves nothing");
    struct Cut;
    impl Read for Cut {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("cut"))
        }
    }
    assert!(store.put_blob(OWNER, &id, &mut Cut, 10).is_err());
    assert_eq!(
        store.missing(OWNER, std::slice::from_ref(&id)).unwrap(),
        vec![id.clone()]
    );
    println!("[Step 4/4] no temp files left behind");
    let leftovers: Vec<_> = walk(&root)
        .into_iter()
        .filter(|p| p.to_string_lossy().contains("tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn retain_drops_what_the_owner_no_longer_has_and_clear_drops_all() {
    let dir = tempfile::tempdir().unwrap();
    let store = VaultStore::new(&dir.path().join("vault"));
    let k = keys();
    let ids: Vec<String> = ["a", "b", "c"]
        .iter()
        .map(|s| k.blob_id(&hash_of(s.as_bytes())))
        .collect();
    for id in &ids {
        store.put_blob(OWNER, id, &mut &b"sealed"[..], 6).unwrap();
    }
    println!("[Step 1/2] retain keeps only the listed blobs");
    let keep: HashSet<String> = [ids[1].clone()].into();
    assert_eq!(store.retain(OWNER, &keep).unwrap(), 2);
    assert_eq!(
        store.missing(OWNER, &ids).unwrap(),
        vec![ids[0].clone(), ids[2].clone()]
    );
    println!("[Step 2/2] clear removes every owner's vault");
    store.put_index(OWNER, &mut &b"idx"[..], 3).unwrap();
    store.clear().unwrap();
    assert_eq!(store.index(OWNER).unwrap(), None);
    assert!(!dir.path().join("vault").exists());
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return vec![];
    };
    rd.flatten()
        .flat_map(|e| {
            let p = e.path();
            if p.is_dir() { walk(&p) } else { vec![p] }
        })
        .collect()
}

#[test]
fn the_store_lists_the_owners_it_holds_an_index_for() {
    let dir = tempfile::tempdir().unwrap();
    let store = VaultStore::new(&dir.path().join("vault"));
    let k = keys();
    println!("[Step 1/3] nothing held: no owners, no index");
    assert!(store.owners().unwrap().is_empty());
    assert!(matches!(store.open_index(OWNER), Err(VaultError::NotFound)));
    println!("[Step 2/3] only owners with an index are listed, sorted");
    let other = "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz";
    let blobs_only = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    store.put_index(other, &mut &b"two"[..], 3).unwrap();
    store.put_index(OWNER, &mut &b"one"[..], 3).unwrap();
    let a = k.blob_id(&hash_of(b"a"));
    let sealed = seal(&k, &a, b"a");
    store
        .put_blob(blobs_only, &a, &mut &sealed[..], sealed.len() as u64)
        .unwrap();
    std::fs::create_dir_all(dir.path().join("vault/NOT-AN-OWNER")).unwrap();
    std::fs::write(dir.path().join("vault/NOT-AN-OWNER/index"), b"x").unwrap();
    assert_eq!(
        store.owners().unwrap(),
        vec![OWNER.to_string(), other.to_string()]
    );
    println!("[Step 3/3] an index opens as a file; a bad owner is refused");
    let (size, mut f) = store.open_index(OWNER).unwrap();
    let mut back = Vec::new();
    f.read_to_end(&mut back).unwrap();
    assert_eq!((size, back), (3, b"one".to_vec()));
    assert!(matches!(store.open_index("../x"), Err(VaultError::BadId)));
}
