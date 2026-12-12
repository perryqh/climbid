//! `climbid-engine references archive|restore`, run as the binary, and the
//! server's start after an archive.

use climbid_engine::serve::open_annotations;
use std::path::Path;
use std::process::Command;

fn run(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_climbid-engine"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn an_archived_server_starts_empty_and_doesnt_import_the_old_folder_again() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("annotations");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("p.json"), "{}").unwrap();
    let db = dir.path().join("climbid.db");
    let photos = dir.path().join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    std::fs::write(photos.join("p.jpg"), b"jpeg").unwrap();
    // The first start imported the old folder.
    drop(open_annotations(&db, Some(&old)).unwrap());

    let to = dir.path().join("archive/first");
    let said = run(&[
        "references",
        "archive",
        "--db",
        s(&db),
        "--photos",
        s(&photos),
        "--to",
        s(&to),
    ]);
    assert!(said.contains("sidecars: 1"), "{said}");
    assert!(said.contains("photos/ <- "), "{said}");

    // The next start, with the unit's --import-annotations still set, finds
    // no lines and doesn't bring the old folder back.
    let store = open_annotations(&db, Some(&old)).unwrap();
    let left = store.sidecars().unwrap();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(std::fs::read_dir(&photos).unwrap().count(), 0);
    drop(store);

    let said = run(&["references", "restore", "--db", s(&db), "--from", s(&to)]);
    assert!(said.contains("Put back 1 rows and 1 folders"), "{said}");
    let store = open_annotations(&db, None).unwrap();
    assert_eq!(store.sidecar_json("p").unwrap().as_deref(), Some("{}"));
    assert!(photos.join("p.jpg").is_file());
}
