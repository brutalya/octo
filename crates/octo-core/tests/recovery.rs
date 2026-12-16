use octo_core::recovery::{MasterKey, MasterSeed, Phrase, RecoveryError, Stored};

#[test]
fn a_new_phrase_has_twelve_words_and_gives_the_same_key_when_typed_back() {
    let p = Phrase::generate().unwrap();
    assert_eq!(p.words().len(), 12);
    let typed = Phrase::parse(&p.words().join(" ")).unwrap();
    assert_eq!(typed.master_key().id(), p.master_key().id());
    assert_ne!(
        Phrase::generate().unwrap().master_key().id(),
        p.master_key().id()
    );
}

#[test]
fn typing_is_forgiving_about_case_and_spaces() {
    let p = Phrase::generate().unwrap();
    let sloppy = format!("  {}\n", p.words().join("   ").to_uppercase());
    assert_eq!(
        Phrase::parse(&sloppy).unwrap().master_key().id(),
        p.master_key().id()
    );
}

#[test]
fn a_mistyped_phrase_is_refused() {
    // One wrong word breaks the checksum.
    assert!(matches!(
        Phrase::parse("legal winner thank year wave sausage worth useful legal winner thank year"),
        Err(RecoveryError::BadPhrase)
    ));
    assert!(
        Phrase::parse("legal winner thank year wave sausage worth useful legal winner thank octo")
            .is_err()
    );
    assert!(Phrase::parse("octo octo octo").is_err());
    assert!(Phrase::parse("").is_err());
    // 24 valid words are a valid BIP39 phrase, but not one Octo makes.
    let long = "abandon ".repeat(23) + "art";
    assert!(Phrase::parse(&long).is_err());
}

#[test]
fn the_key_from_a_phrase_never_changes() {
    // Pinned: a phrase written down today must open the same key in every later version.
    let p = Phrase::parse(
        "legal winner thank year wave sausage worth useful legal winner thank yellow",
    )
    .unwrap();
    assert_eq!(p.master_key().id(), PINNED_ID);
}

const PINNED_ID: &str = "6e5d29e091f802ae";

#[test]
fn secrets_never_show_in_debug_output() {
    let p = Phrase::generate().unwrap();
    let k = p.master_key();
    let shown = format!("{p:?} {k:?}");
    for w in p.words() {
        assert!(!shown.contains(w), "{shown}");
    }
    assert!(!shown.contains(&k.to_hex()));
}

#[test]
fn the_key_survives_hex_transport() {
    let k = Phrase::generate().unwrap().master_key();
    let back = MasterKey::from_hex(&k.to_hex()).unwrap();
    assert_eq!(back.id(), k.id());
    assert!(MasterKey::from_hex("zz").is_err());
}

#[test]
fn a_stored_key_is_kept_per_network_and_private_to_its_owner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys").join("master.key");
    assert!(Stored::load(&path, "net1").unwrap().is_none());
    let p = Phrase::generate().unwrap();
    let s = Stored::new(
        p.master_seed(),
        p.recovery().public(),
        [3; 64],
        "net1",
        5,
        "nodeA",
    );
    s.save(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let back = Stored::load(&path, "net1").unwrap().unwrap();
    assert_eq!(back.key.id(), s.key.id());
    assert_eq!((back.ts, back.by.as_str()), (5, "nodeA"));
    assert_eq!(back.recovery, p.recovery().public());
    assert_eq!(back.net_sig, [3; 64]);
    assert_eq!(back.key.id(), p.master_key().id());
    // Another network: the key is not for it and is gone.
    assert!(Stored::load(&path, "net2").unwrap().is_none());
    assert!(!path.exists());
}

#[test]
fn a_later_key_wins_and_forgetting_removes_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("master.key");
    let a = Stored::new(
        Phrase::generate().unwrap().master_seed(),
        [9; 32],
        [3; 64],
        "n",
        5,
        "a",
    );
    let b = Stored::new(
        Phrase::generate().unwrap().master_seed(),
        [9; 32],
        [3; 64],
        "n",
        7,
        "b",
    );
    assert!(b.newer_than(&a));
    assert!(!a.newer_than(&b));
    let tie = Stored::new(
        Phrase::generate().unwrap().master_seed(),
        [9; 32],
        [3; 64],
        "n",
        7,
        "c",
    );
    assert!(tie.newer_than(&b));
    a.save(&path).unwrap();
    b.save(&path).unwrap();
    assert_eq!(Stored::load(&path, "n").unwrap().unwrap().ts, 7);
    Stored::forget(&path).unwrap();
    assert!(!path.exists());
    Stored::forget(&path).unwrap();
}

#[test]
fn a_key_dated_far_in_the_future_is_refused() {
    let phrase = Phrase::generate().unwrap();
    let now = 1_000_000_000_000;
    let ahead =
        |ts| Stored::new(phrase.master_seed(), [9; 32], [3; 64], "n", ts, "a").from_the_future(now);
    assert!(!ahead(now));
    assert!(!ahead(now + 60_000));
    assert!(ahead(now + 2 * 24 * 3600 * 1000));
    assert!(ahead(u64::MAX));
}

#[test]
fn the_recovery_key_comes_from_the_phrase_and_signs() {
    use octo_core::recovery::verify_recovery;
    let p = Phrase::generate().unwrap();
    let typed = Phrase::parse(&p.words().join(" ")).unwrap();
    let a = p.recovery();
    println!("[Step 1/3] the same phrase gives the same public key, another phrase another");
    assert_eq!(a.public(), typed.recovery().public());
    let other = Phrase::generate().unwrap().recovery();
    assert_ne!(a.public(), other.public());
    println!("[Step 2/3] a signature checks only for its message and key");
    let sig = a.sign(b"join");
    assert!(verify_recovery(&a.public(), b"join", &sig));
    assert!(!verify_recovery(&a.public(), b"joim", &sig));
    assert!(!verify_recovery(&other.public(), b"join", &sig));
    println!("[Step 3/3] the signer never shows its secret");
    let shown = format!("{a:?}");
    assert!(!shown.contains(&p.master_key().to_hex()[..16]));
}

#[test]
fn the_recovery_key_never_changes() {
    // Pinned like the master key: every member checks a recovering device against it.
    let p = Phrase::parse(
        "legal winner thank year wave sausage worth useful legal winner thank yellow",
    )
    .unwrap();
    let hex: String = p
        .recovery()
        .public()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        hex,
        "0ee9e4ebfff8a5dcd8ccb8d97a0f9580d314391289490359079091051719346a"
    );
}

#[test]
fn the_master_key_alone_cannot_sign_as_the_phrase() {
    // The master key is on every full device; a stolen or removed one must not be able to
    // admit itself again. Only the typed phrase gives the recovery signer. The master key gives
    // the member certificate signer, a different key.
    let p = Phrase::generate().unwrap();
    let cert = p.master_key().cert_signer();
    assert_ne!(cert.public(), p.recovery().public());
    assert_eq!(
        cert.public(),
        Phrase::parse(&p.words().join(" "))
            .unwrap()
            .master_key()
            .cert_signer()
            .public()
    );
    assert_ne!(
        cert.public(),
        Phrase::generate()
            .unwrap()
            .master_key()
            .cert_signer()
            .public()
    );
}

#[test]
fn the_certificate_key_never_changes() {
    let p = Phrase::parse(
        "legal winner thank year wave sausage worth useful legal winner thank yellow",
    )
    .unwrap();
    let hex: String = p
        .master_key()
        .cert_signer()
        .public()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        hex,
        "50ad475d7e24807a3b8a531a242b1cee30b34f4f5e9ced9cbd47cc4103a3654b"
    );
}

#[test]
fn the_master_key_is_bound_to_its_recovery_key() {
    // The master key travels as its seed and the public recovery key, and is derived from both
    // on arrival: a device that swaps in a recovery key of its own gets another master key
    // (another id), never the same key with a different recovery key.
    let p = Phrase::generate().unwrap();
    let k = MasterKey::bound(&p.master_seed(), &p.recovery().public());
    assert_eq!(k.id(), p.master_key().id());
    let other = Phrase::generate().unwrap().recovery().public();
    assert_ne!(
        MasterKey::bound(&p.master_seed(), &other).id(),
        p.master_key().id()
    );
    let back = MasterSeed::from_hex(&p.master_seed().to_hex()).unwrap();
    assert_eq!(
        MasterKey::bound(&back, &p.recovery().public()).id(),
        p.master_key().id()
    );
    assert!(MasterSeed::from_hex("zz").is_err());
    let shown = format!("{:?}", p.master_seed());
    assert!(!shown.contains(&p.master_seed().to_hex()[..16]));
}
