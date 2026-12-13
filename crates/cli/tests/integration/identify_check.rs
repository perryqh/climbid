//! `climbid-engine identify-check` against the real `serve` binary on
//! synthetic photos: a reference of each wall matches its own wall, a gold test
//! photo is tried and reported, and a server that can't answer, or refuses
//! the key, fails it.

use climbid_engine_server::testing::photos::jpeg;
use climbid_engine_topo::store::Store;
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_climbid-engine");

fn sidecar(id: &str, role: &str, area: &str, climb: &str) -> String {
    serde_json::json!({
        "schema": "climbid-engine/topo@1",
        "photo": {"id": id, "width": 480, "height": 640, "area_uuid": area, "role": role},
        "lines": [{"climb_uuid": climb, "climb_name": climb, "points": [[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]]}],
        "updated_at": "2026-12-12T00:00:00Z"
    })
    .to_string()
}

/// Two walls of synthetic rock, each with a reference photo, and a gold test
/// photo of the first wall from the same spot.
fn data(dir: &Path) {
    let photos = dir.join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    std::fs::write(photos.join("east.jpg"), jpeg(7)).unwrap();
    std::fs::write(photos.join("west.jpg"), jpeg(99)).unwrap();
    std::fs::write(photos.join("gold.jpg"), jpeg(7)).unwrap();
    std::fs::write(dir.join("api-keys"), "check-key\n").unwrap();
    let store = Store::open(&dir.join("climbid.db")).unwrap();
    store
        .put_sidecar(
            "east",
            &sidecar("east", "reference", "wall-east", "local:crack"),
            false,
        )
        .unwrap();
    store
        .put_sidecar(
            "west",
            &sidecar("west", "reference", "wall-west", "local:face"),
            false,
        )
        .unwrap();
    store
        .put_sidecar(
            "gold",
            &sidecar("gold", "test", "wall-east", "local:crack"),
            false,
        )
        .unwrap();
}

struct Server {
    child: Child,
    url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `serve` as the staging gate runs it: an API key, no web app.
fn serve(dir: &Path, captures: Option<&Path>) -> Server {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let child = Command::new(BIN)
        .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
        .arg("--photos")
        .arg(dir.join("photos"))
        .arg("--db")
        .arg(dir.join("climbid.db"))
        .arg("--cache")
        .arg(dir.join("cache"))
        .arg("--api-keys-file")
        .arg(dir.join("api-keys"))
        .args(
            captures
                .map(|c| ["--captures".as_ref(), c.as_os_str()])
                .into_iter()
                .flatten(),
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "serve never listened"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    Server {
        child,
        url: format!("http://127.0.0.1:{port}"),
    }
}

fn check(url: &str, dir: &Path, captures: Option<&Path>) -> Output {
    Command::new(BIN)
        .args(["identify-check", "--url", url])
        .arg("--db")
        .arg(dir.join("climbid.db"))
        .arg("--photos")
        .arg(dir.join("photos"))
        .arg("--api-key-file")
        .arg(dir.join("api-keys"))
        .args(
            captures
                .map(|c| ["--captures".as_ref(), c.as_os_str()])
                .into_iter()
                .flatten(),
        )
        .output()
        .unwrap()
}

#[test]
fn each_wall_matches_its_own_reference_and_the_gold_photo_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    data(dir.path());
    let server = serve(dir.path(), None);
    let out = check(&server.url, dir.path(), None);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(said.contains("ok   reference east"), "{said}");
    assert!(said.contains("ok   reference west"), "{said}");
    assert!(said.contains("ok   gold gold"), "{said}");
    assert!(
        said.contains("2 of 2 reference photos matched their own wall; gold set: 1 of 1 matched"),
        "{said}"
    );
    // The live database is only read through a snapshot.
    assert!(!dir.path().join("climbid.db-journal").exists());

    // A key the server doesn't know is refused, and that fails the check.
    std::fs::write(dir.path().join("api-keys"), "not-the-key\n").unwrap();
    let out = check(&server.url, dir.path(), None);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("MISS reference east: HTTP 401"), "{said}");
}

#[test]
fn references_captured_in_field_mode_are_matched_with_the_web_app_off() {
    let dir = tempfile::tempdir().unwrap();
    data(dir.path());
    // The west wall's reference came in through Field Mode: it lives in the
    // captures folder, which the gate's trial server (no web app) must read.
    let captures = dir.path().join("captures");
    std::fs::create_dir_all(captures.join("photos")).unwrap();
    std::fs::rename(
        dir.path().join("photos/west.jpg"),
        captures.join("photos/west.jpg"),
    )
    .unwrap();
    let server = serve(dir.path(), Some(&captures));
    let out = check(&server.url, dir.path(), Some(&captures));
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(said.contains("ok   reference west"), "{said}");
    assert!(
        said.contains("2 of 2 reference photos matched their own wall"),
        "{said}"
    );
}

#[test]
fn a_server_that_cant_answer_fails_the_check() {
    let dir = tempfile::tempdir().unwrap();
    data(dir.path());
    // Nothing listens here.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let out = check(&format!("http://127.0.0.1:{port}"), dir.path(), None);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("MISS reference east"), "{said}");
    assert!(said.contains("0 of 2 reference photos matched"), "{said}");
}

#[test]
fn with_no_lines_yet_there_is_nothing_to_check() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("photos")).unwrap();
    std::fs::write(dir.path().join("photos/new.jpg"), jpeg(7)).unwrap();
    std::fs::write(dir.path().join("api-keys"), "k\n").unwrap();
    drop(Store::open(&dir.path().join("climbid.db")).unwrap());
    let out = check("http://127.0.0.1:9", dir.path(), None);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("nothing to check"));
}

#[test]
fn the_nightly_gold_run_reports_misses_without_failing() {
    let dir = tempfile::tempdir().unwrap();
    data(dir.path());
    // A second gold photo of rock no reference shows: it can't match.
    std::fs::write(dir.path().join("photos/stranger.jpg"), jpeg(31)).unwrap();
    Store::open(&dir.path().join("climbid.db"))
        .unwrap()
        .put_sidecar(
            "stranger",
            &sidecar("stranger", "test", "wall-east", "local:crack"),
            false,
        )
        .unwrap();
    let server = serve(dir.path(), None);
    let out = Command::new(BIN)
        .args(["identify-check", "--url", &server.url])
        .args(["--references", "0", "--gold", "100"])
        .arg("--db")
        .arg(dir.path().join("climbid.db"))
        .arg("--photos")
        .arg(dir.path().join("photos"))
        .arg("--api-key-file")
        .arg(dir.path().join("api-keys"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said}");
    assert!(!said.contains("reference east"), "{said}");
    assert!(said.contains("ok   gold gold"), "{said}");
    assert!(said.contains("MISS gold stranger"), "{said}");
    assert!(said.contains("gold set: 1 of 2 matched"), "{said}");
}
