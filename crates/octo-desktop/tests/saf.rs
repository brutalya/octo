use octo_desktop::saf_tree_path;
use std::path::PathBuf;

const TREE: &str = "content://com.android.externalstorage.documents/tree/";

fn ok(uri: &str) -> PathBuf {
    saf_tree_path(uri).unwrap_or_else(|e| panic!("{uri}: {e}"))
}

#[test]
fn primary_storage_maps_to_the_emulated_card() {
    assert_eq!(
        ok(&format!("{TREE}primary%3AFoo")),
        PathBuf::from("/storage/emulated/0/Foo")
    );
    assert_eq!(
        ok(&format!("{TREE}primary%3ADocuments%2FMy%20Notes")),
        PathBuf::from("/storage/emulated/0/Documents/My Notes")
    );
    assert_eq!(
        ok(&format!("{TREE}primary%3A")),
        PathBuf::from("/storage/emulated/0")
    );
}

#[test]
fn secondary_volumes_map_to_their_storage_folder() {
    assert_eq!(
        ok(&format!("{TREE}1A2B-3C4D%3APhotos")),
        PathBuf::from("/storage/1A2B-3C4D/Photos")
    );
    assert_eq!(
        ok(&format!("{TREE}1A2B-3C4D%3A")),
        PathBuf::from("/storage/1A2B-3C4D")
    );
}

#[test]
fn the_documents_root_and_a_document_suffix() {
    assert_eq!(
        ok(&format!("{TREE}home%3AWork")),
        PathBuf::from("/storage/emulated/0/Documents/Work")
    );
    assert_eq!(
        ok(&format!(
            "{TREE}primary%3AFoo/document/primary%3AFoo%2Fbar.txt"
        )),
        PathBuf::from("/storage/emulated/0/Foo")
    );
}

#[test]
fn non_ascii_names_are_decoded() {
    assert_eq!(
        ok(&format!("{TREE}primary%3A%D0%9F%D0%B0%D0%BF%D0%BA%D0%B0")),
        PathBuf::from("/storage/emulated/0/\u{41f}\u{430}\u{43f}\u{43a}\u{430}")
    );
}

#[test]
fn other_providers_and_bad_uris_are_refused() {
    for uri in [
        "content://com.android.providers.downloads.documents/tree/downloads",
        "content://com.google.android.apps.docs.storage/tree/abc",
        "file:///storage/emulated/0/Foo",
        "content://com.android.externalstorage.documents/document/primary%3AFoo",
        &format!("{TREE}primary%3A..%2Fetc"),
        &format!("{TREE}primary%3AFoo%2F.%2Fbar"),
        &format!("{TREE}..%3AFoo"),
        &format!("{TREE}primary%3AFoo%ZZ"),
        &format!("{TREE}noColon"),
    ] {
        assert!(saf_tree_path(uri).is_err(), "{uri}");
    }
    let e = saf_tree_path("content://com.google.android.apps.docs.storage/tree/abc").unwrap_err();
    assert!(e.contains("device storage"), "{e}");
}
