//! `serve` opening the annotations database, and its one-time import of the
//! older folder layout.

use climbid_engine::serve::open_annotations;

#[test]
fn the_server_imports_the_old_folder_once_and_only_into_an_empty_database() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("annotations");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("p.json"), "{}").unwrap();
    let db = dir.path().join("annotations.db");

    let s = open_annotations(&db, Some(&old)).unwrap();
    assert_eq!(s.sidecar_json("p").unwrap().as_deref(), Some("{}"));
    s.put_sidecar("p", r#"{"new":1}"#, true).unwrap();
    drop(s);
    // A later start doesn't import again over newer edits, even if the
    // folder changed.
    std::fs::write(old.join("q.json"), "{}").unwrap();
    let s = open_annotations(&db, Some(&old)).unwrap();
    assert_eq!(
        s.sidecar_json("p").unwrap().as_deref(),
        Some(r#"{"new":1}"#)
    );
    assert_eq!(s.sidecar_json("q").unwrap(), None);
    assert!(old.join("p.json").is_file(), "folder left as it was");
}

#[test]
fn no_folder_to_import_is_fine() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("annotations.db");
    let s = open_annotations(&db, Some(&dir.path().join("missing"))).unwrap();
    assert!(s.is_empty().unwrap());
    let s = open_annotations(&db, None).unwrap();
    let left = s.sidecars().unwrap();
    assert!(left.is_empty(), "{left:?}");
}
