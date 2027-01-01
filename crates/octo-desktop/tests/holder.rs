#![cfg(desktop)]
use octo_desktop::holder::keep_copy;

#[test]
fn the_holder_is_copied_out_of_the_app_and_old_copies_go() {
    let tmp = tempfile::tempdir().unwrap();
    let (app, dir) = (tmp.path().join("octo-holder"), tmp.path().join("data"));
    std::fs::write(&app, "one").unwrap();
    let one = keep_copy(&app, &dir).unwrap().program;
    assert_eq!(std::fs::read(&one).unwrap(), b"one");
    assert_eq!(keep_copy(&app, &dir).unwrap().program, one);

    // cut short: written again
    std::fs::write(&one, "o").unwrap();
    keep_copy(&app, &dir).unwrap();
    assert_eq!(std::fs::read(&one).unwrap(), b"one");

    // the next version of the app; a file of someone else stays
    std::fs::write(dir.join("notes"), "").unwrap();
    std::fs::write(&app, "two").unwrap();
    let two = keep_copy(&app, &dir).unwrap().program;
    assert_ne!(one, two);
    assert!(!one.exists());
    assert!(two.exists() && dir.join("notes").exists());

    assert!(keep_copy(&tmp.path().join("none"), &dir).is_err());
}
