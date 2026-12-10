//! Installing a newer climbid-data pack from the Health page, end to end,
//! against a stand-in for GitHub's release list on a local port.

use axum::Router;
use axum::extract::{Path as UrlPath, State as AxState};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get as route;
use climbid_engine_matcher::identify::Index;
use climbid_engine_server::auth::testing::{CLIENT_ID, verifier};
use climbid_engine_server::desk::State;
use climbid_engine_server::pack_update::PackUpdates;
use climbid_engine_server::serve::Server;
use climbid_engine_server::testing::health::accounts;
use climbid_engine_server::testing::http::*;
use climbid_engine_server::web::WebConfig;
use climbid_engine_topo::pack::testing as pk;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PACK_ID: &str = "devils_lake";
const OLD: &str = "devils_lake-2026-12-07-00000001";
const NEW: &str = "devils_lake-2026-12-14-00000002";

// ---- Packs ----

/// The test pack with `pack_meta`, changed by `sql`, as file bytes.
fn pack_bytes(schema: u32, sql: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("pack.db");
    pk::write(&p);
    let c = rusqlite::Connection::open(&p).unwrap();
    c.execute_batch(&format!(
        "CREATE TABLE pack_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT INTO pack_meta VALUES ('schema_version', '{schema}');
         {sql}"
    ))
    .unwrap();
    drop(c);
    std::fs::read(&p).unwrap()
}

/// Next week's pack: one new climb, The Flatiron regraded.
fn newer_pack() -> Vec<u8> {
    pack_bytes(
        3,
        &format!(
            "INSERT INTO climb (uuid, area_uuid, name, yds_grade) VALUES
               ('00000000-0000-4000-8000-0000000000c9', '{}', 'Brand New Line', '5.9');
             UPDATE climb SET yds_grade = '5.7' WHERE uuid = '{}';",
            pk::FLATIRON,
            pk::THE_FLATIRON
        ),
    )
}

/// A pack that drops Big Flat Iron, which the desk photo is tagged with.
fn pack_dropping_a_tagged_climb() -> Vec<u8> {
    pack_bytes(
        3,
        &format!("DELETE FROM climb WHERE uuid = '{}';", pk::BIG_FLAT_IRON),
    )
}

fn sha(b: &[u8]) -> String {
    climbid_engine_topo::photo::hex(&Sha256::digest(b))
}

// ---- A stand-in for GitHub ----

struct Asset {
    tag: String,
    pack: Vec<u8>,
    manifest: Value,
}

#[derive(Clone, Default)]
struct Fake {
    base: Arc<Mutex<String>>,
    releases: Arc<Mutex<Vec<Asset>>>,
    /// Requests for each pack.db.
    downloads: Arc<AtomicUsize>,
    /// Requests without a User-Agent (GitHub refuses those).
    no_agent: Arc<AtomicUsize>,
    /// How long each pack.db download stalls before answering.
    stall: Arc<Mutex<Duration>>,
}

impl Fake {
    fn add(&self, tag: &str, pack: Vec<u8>) {
        let manifest = json!({
            "schema_version": 3,
            "pack_id": PACK_ID,
            "files": [{"path": "pack.db", "kind": "database", "sha256": sha(&pack), "bytes": pack.len()}],
            "stats": {"areas": 6, "climbs": 6},
        });
        self.add_with(tag, pack, manifest);
    }

    fn add_with(&self, tag: &str, pack: Vec<u8>, manifest: Value) {
        self.releases.lock().unwrap().push(Asset {
            tag: tag.into(),
            pack,
            manifest,
        });
    }

    fn url(&self) -> String {
        format!(
            "{}/repos/perryqh/climbid-data/releases",
            self.base.lock().unwrap()
        )
    }
}

async fn list(AxState(f): AxState<Fake>, headers: axum::http::HeaderMap) -> Response {
    if !headers.contains_key(header::USER_AGENT) {
        f.no_agent.fetch_add(1, Ordering::SeqCst);
        return StatusCode::FORBIDDEN.into_response();
    }
    let base = f.base.lock().unwrap().clone();
    let mut out: Vec<Value> = f
        .releases
        .lock()
        .unwrap()
        .iter()
        .map(|a| {
            let date = &a.tag[PACK_ID.len() + 1..PACK_ID.len() + 11];
            json!({
                "tag_name": a.tag,
                "published_at": format!("{date}T23:56:15Z"),
                "draft": false,
                "prerelease": false,
                "assets": [
                    {"name": "manifest.json", "browser_download_url": format!("{base}/dl/{}/manifest.json", a.tag)},
                    {"name": "pack.db", "browser_download_url": format!("{base}/dl/{}/pack.db", a.tag)},
                ],
            })
        })
        .collect();
    // An unrelated release, as climbid-data has.
    out.push(json!({"tag_name": "tiles-devils-lake-2026-12-01", "published_at": "2026-12-30T00:00:00Z",
                    "assets": [{"name": "manifest.json", "browser_download_url": format!("{base}/nope")}]}));
    axum::Json(out).into_response()
}

async fn asset(
    AxState(f): AxState<Fake>,
    UrlPath((tag, name)): UrlPath<(String, String)>,
) -> Response {
    if name == "pack.db" {
        f.downloads.fetch_add(1, Ordering::SeqCst);
        let stall = *f.stall.lock().unwrap();
        tokio::time::sleep(stall).await;
    }
    let rels = f.releases.lock().unwrap();
    let Some(a) = rels.iter().find(|a| a.tag == tag) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match name.as_str() {
        "pack.db" => a.pack.clone().into_response(),
        "manifest.json" => axum::Json(a.manifest.clone()).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn fake_github() -> Fake {
    let f = Fake::default();
    let app = Router::new()
        .route("/repos/perryqh/climbid-data/releases", route(list))
        .route("/dl/{tag}/{name}", route(asset))
        .with_state(f.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *f.base.lock().unwrap() = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    f
}

// ---- The server ----

struct Fixture {
    _dir: tempfile::TempDir,
    st: Arc<Server>,
    app: Router,
    pack: PathBuf,
    gh: Fake,
}

/// A desk photo tagged with the Flatiron and two of its climbs, over a server
/// whose pack is release OLD (written to disk, but not yet recorded as
/// installed) or none at all.
struct Opts {
    old_pack: bool,
    max_bytes: Option<u64>,
    /// Tag the photo with its area, not only its climbs.
    tag_area: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            old_pack: true,
            max_bytes: None,
            tag_area: true,
        }
    }
}

impl Opts {
    async fn build(self) -> Fixture {
        fixture_with(self).await
    }
}

async fn fixture_with(o: Opts) -> Fixture {
    let Opts {
        old_pack,
        max_bytes,
        tag_area,
    } = o;
    let gh = fake_github().await;
    gh.add(OLD, pack_bytes(3, ""));
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("field");
    std::fs::create_dir_all(photos.join("files/photos")).unwrap();
    std::fs::write(
        photos.join("files/photos/flat_1.jpg"),
        climbid_engine_topo::photo::testing::jpeg(40, 30, None),
    )
    .unwrap();
    std::fs::write(
        photos.join("inventory.json"),
        format!(
            r#"{{"photos": [{{"localPath": "files/photos/flat_1.jpg", "capturedAt": "2026-12-02T16:19:23Z",
                 "targets": [{}
                             {{"uuid": "{}", "type": "climb", "name": "Big Flat Iron"}},
                             {{"uuid": "{}", "type": "climb", "name": "The Flatiron"}}]}}]}}"#,
            if tag_area {
                format!(r#"{{"uuid": "{}", "type": "area", "name": "4. Flatiron"}},"#, pk::FLATIRON)
            } else {
                String::new()
            },
            pk::BIG_FLAT_IRON,
            pk::THE_FLATIRON
        ),
    )
    .unwrap();
    let pack = dir.path().join("pack.db");
    if old_pack {
        std::fs::write(&pack, pack_bytes(3, "")).unwrap();
    }
    let desk = State::load(
        &photos,
        &dir.path().join("annotations.db"),
        Some(&pack)
            .filter(|p| p.exists())
            .map(std::path::PathBuf::as_path),
    )
    .unwrap();
    let mut up = PackUpdates::new(pack.clone(), gh.url(), PACK_ID.into()).unwrap();
    if let Some(n) = max_bytes {
        up = up.with_max_bytes(n);
    }
    let st = Server::new(
        Index { references: vec![] },
        &["app-key".into()],
        None,
        150.0,
        1,
        None,
        Some((verifier(), accounts(&["*"]))),
    )
    .unwrap()
    .with_web(WebConfig::new(vec![ORIGIN.into()], CLIENT_ID.into()))
    .unwrap()
    .with_desk(desk, dir.path().join("cache"))
    .unwrap()
    .with_pack_updates(up)
    .unwrap();
    let st = Arc::new(st);
    Fixture {
        app: climbid_engine_server::serve::app(st.clone()),
        st,
        pack,
        gh,
        _dir: dir,
    }
}

async fn fixture() -> Fixture {
    Opts::default().build().await
}

async fn call(
    app: &Router,
    cookie: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (s, _, text) = send(
        app,
        admin_req(method, path, Some(cookie), Some(ORIGIN), body),
    )
    .await;
    (
        s,
        if text.is_empty() {
            Value::Null
        } else {
            json(&text)
        },
    )
}

fn climbs_in_use(st: &Server) -> usize {
    st.desk().unwrap().pack().map_or(0, |p| p.climbs.len())
}

// ---- Tests ----

#[tokio::test]
async fn only_super_admins_reach_pack_updates() {
    let f = fixture().await;
    let (s, _, _) = send(&f.app, get("/web/admin/pack", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    for who in [FRIEND, CRAG] {
        let c = signed_in(&f.app, who).await;
        for (m, p) in [
            ("GET", "/web/admin/pack"),
            ("POST", "/web/admin/pack/check"),
            ("POST", "/web/admin/pack/install"),
        ] {
            let body = (m == "POST").then(|| json!({"tag": NEW}));
            let (s, _) = call(&f.app, &c, m, p, body).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{who} {p}");
        }
    }
    assert_eq!(f.gh.downloads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn changes_need_our_origin() {
    let f = fixture().await;
    f.gh.add(NEW, newer_pack());
    let c = signed_in(&f.app, PERRY).await;
    for origin in [None, Some(EVIL)] {
        for p in ["/web/admin/pack/check", "/web/admin/pack/install"] {
            let (s, _, body) = send(
                &f.app,
                admin_req("POST", p, Some(&c), origin, Some(json!({"tag": NEW}))),
            )
            .await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{origin:?} {p}: {body}");
        }
    }
    assert_eq!(f.gh.downloads.load(Ordering::SeqCst), 0);
    assert_eq!(climbs_in_use(&f.st), 5);
}

#[tokio::test]
async fn status_describes_the_pack_on_disk() {
    let f = fixture().await;
    let c = signed_in(&f.app, PERRY).await;
    let (s, v) = call(&f.app, &c, "GET", "/web/admin/pack", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["pack_id"], PACK_ID);
    assert_eq!(v["installed"], Value::Null, "copied in by hand: no record");
    assert_eq!(v["file"]["sha256"], sha(&std::fs::read(&f.pack).unwrap()));
    assert_eq!(v["climbs"], 5);
    assert_eq!(v["areas"], 6);
    assert_eq!(v["previous"], false);
}

#[tokio::test]
async fn check_finds_the_newest_release_and_whether_its_on_disk() {
    let f = fixture().await;
    let c = signed_in(&f.app, PERRY).await;
    // Only OLD exists, and it's the file on disk.
    let (s, v) = call(&f.app, &c, "POST", "/web/admin/pack/check", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["latest"]["tag"], OLD);
    assert_eq!(v["up_to_date"], true);
    // A newer one appears; the tiles release is never picked.
    f.gh.add(NEW, newer_pack());
    let (_, v) = call(&f.app, &c, "POST", "/web/admin/pack/check", None).await;
    assert_eq!(v["latest"]["tag"], NEW);
    assert_eq!(v["latest"]["schema_version"], 3);
    assert_eq!(v["latest"]["sha256"], sha(&newer_pack()));
    assert_eq!(v["latest"]["stats"]["climbs"], 6);
    assert_eq!(v["up_to_date"], false);
    // Checking reads the list and manifest only.
    assert_eq!(f.gh.downloads.load(Ordering::SeqCst), 0);
    assert_eq!(
        f.gh.no_agent.load(Ordering::SeqCst),
        0,
        "sends a User-Agent"
    );
}

#[tokio::test]
async fn a_dry_run_compares_without_installing() {
    let f = fixture().await;
    f.gh.add(NEW, newer_pack());
    let before = std::fs::read(&f.pack).unwrap();
    let c = signed_in(&f.app, PERRY).await;
    let (s, v) = call(
        &f.app,
        &c,
        "POST",
        "/web/admin/pack/install",
        Some(json!({"tag": NEW, "dry_run": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["installed"], false);
    assert_eq!(v["release"]["tag"], NEW);
    assert_eq!(v["diff"]["climbs"]["added"], 1);
    assert_eq!(v["diff"]["climbs"]["changed"], 1);
    assert_eq!(v["diff"]["climbs"]["removed"], 0);
    assert_eq!(v["diff"]["in_use_total"], 0);
    assert_eq!(std::fs::read(&f.pack).unwrap(), before, "file untouched");
    assert_eq!(climbs_in_use(&f.st), 5, "pack in use untouched");
    assert!(no_leftovers(&f.pack), "the download is cleaned up");
}

/// Nothing but pack.db (and what an install keeps) beside the pack.
fn no_leftovers(pack: &Path) -> bool {
    std::fs::read_dir(pack.parent().unwrap())
        .unwrap()
        .filter_map(std::result::Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .all(|n| {
            !n.contains("download")
                && !std::path::Path::new(&n)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"))
        })
}

#[tokio::test]
async fn installing_swaps_the_pack_in_live_and_keeps_the_old_one() {
    let f = fixture().await;
    f.gh.add(NEW, newer_pack());
    let old = std::fs::read(&f.pack).unwrap();
    let c = signed_in(&f.app, PERRY).await;
    let (s, v) = call(
        &f.app,
        &c,
        "POST",
        "/web/admin/pack/install",
        Some(json!({"tag": NEW})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["installed"], true);
    assert_eq!(v["release"]["installed_by"], PERRY);
    assert_eq!(v["release"]["sha256"], sha(&newer_pack()));

    // Live: the desk sees the new climb and grade straight away.
    let desk = f.st.desk().unwrap();
    assert_eq!(climbs_in_use(&f.st), 6);
    let found = serde_json::to_value(desk.search("Brand New")).unwrap();
    assert_eq!(found[0]["name"], "Brand New Line", "{found}");
    assert_eq!(
        desk.pack().unwrap().climbs[pk::THE_FLATIRON]
            .grade
            .as_deref(),
        Some("5.7")
    );
    // On disk: new file, old kept, release recorded.
    assert_eq!(std::fs::read(&f.pack).unwrap(), newer_pack());
    assert_eq!(
        std::fs::read(f.pack.with_file_name("pack.db.prev")).unwrap(),
        old
    );
    assert!(no_leftovers(&f.pack));
    let (_, v) = call(&f.app, &c, "GET", "/web/admin/pack", None).await;
    assert_eq!(v["installed"]["tag"], NEW);
    assert_eq!(v["previous"], true);
    let (_, v) = call(&f.app, &c, "POST", "/web/admin/pack/check", None).await;
    assert_eq!(v["up_to_date"], true);

    // A restart reads the installed file.
    let again = climbid_engine_topo::pack::Pack::open(&f.pack).unwrap();
    assert_eq!(again.climbs.len(), 6);
}

#[tokio::test]
async fn an_older_release_can_be_put_back() {
    let f = fixture().await;
    f.gh.add(NEW, newer_pack());
    let c = signed_in(&f.app, PERRY).await;
    let (s, _) = call(
        &f.app,
        &c,
        "POST",
        "/web/admin/pack/install",
        Some(json!({"tag": NEW})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, v) = call(
        &f.app,
        &c,
        "POST",
        "/web/admin/pack/install",
        Some(json!({"tag": OLD})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["diff"]["climbs"]["removed"], 1);
    assert_eq!(climbs_in_use(&f.st), 5);
    assert_eq!(
        std::fs::read(f.pack.with_file_name("pack.db.prev")).unwrap(),
        newer_pack()
    );
    let rec: Value = serde_json::from_slice(
        &std::fs::read(f.pack.with_file_name("pack.db.release.json.prev")).unwrap(),
    )
    .unwrap();
    assert_eq!(rec["tag"], NEW);
}

#[tokio::test]
async fn a_pack_dropping_a_climb_photos_use_needs_force() {
    let f = fixture().await;
    f.gh.add(NEW, pack_dropping_a_tagged_climb());
    let c = signed_in(&f.app, PERRY).await;
    let (s, v) = call(
        &f.app,
        &c,
        "POST",
        "/web/admin/pack/install",
        Some(json!({"tag": NEW})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "in_use");
    assert_eq!(v["diff"]["in_use_total"], 1);
    assert_eq!(v["diff"]["in_use"][0]["uuid"], pk::BIG_FLAT_IRON);
    assert_eq!(v["diff"]["in_use"][0]["name"], "Big Flat Iron");
    assert_eq!(v["diff"]["in_use"][0]["photos"], json!(["flat_1"]));
    assert_eq!(climbs_in_use(&f.st), 5, "refused: old pack still in use");
    assert!(no_leftovers(&f.pack));

    let (s, v) = call(
        &f.app,
        &c,
        "POST",
        "/web/admin/pack/install",
        Some(json!({"tag": NEW, "force": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(climbs_in_use(&f.st), 4);
}

#[tokio::test]
async fn a_download_that_doesnt_match_its_manifest_is_refused() {
    let f = fixture().await;
    let good = newer_pack();
    // Hash of something else.
    f.gh.add_with(
        NEW,
        good.clone(),
        json!({"schema_version": 3, "files": [{"path": "pack.db", "sha256": sha(b"other"), "bytes": good.len()}]}),
    );
    // Size that isn't the file's.
    let short = "devils_lake-2026-12-15-00000003";
    f.gh.add_with(
        short,
        good.clone(),
        json!({"schema_version": 3, "files": [{"path": "pack.db", "sha256": sha(&good), "bytes": good.len() + 10}]}),
    );
    // A manifest that says 3 over a database that says 99.
    let lying = "devils_lake-2026-12-16-00000004";
    let v99 = pack_bytes(99, "");
    f.gh.add_with(
        lying,
        v99.clone(),
        json!({"schema_version": 3, "files": [{"path": "pack.db", "sha256": sha(&v99), "bytes": v99.len()}]}),
    );
    // A schema this server doesn't read.
    let future = "devils_lake-2026-12-17-00000005";
    f.gh.add_with(
        future,
        good.clone(),
        json!({"schema_version": 99, "files": [{"path": "pack.db", "sha256": sha(&good), "bytes": good.len()}]}),
    );
    // Another pack's manifest under this pack's tag.
    let other = "devils_lake-2026-12-18-00000006";
    f.gh.add_with(
        other,
        good.clone(),
        json!({"schema_version": 3, "pack_id": "yosemite", "files": [{"path": "pack.db", "sha256": sha(&good), "bytes": good.len()}]}),
    );
    let c = signed_in(&f.app, PERRY).await;
    for (tag, says) in [
        (NEW, "SHA-256"),
        (short, "bytes"),
        (lying, "99"),
        (future, "schema version 99"),
        (other, "yosemite"),
    ] {
        let (s, v) = call(
            &f.app,
            &c,
            "POST",
            "/web/admin/pack/install",
            Some(json!({"tag": tag})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_GATEWAY, "{tag}: {v}");
        let msg = v["error"]["message"].as_str().unwrap();
        assert!(msg.contains(says), "{tag}: {msg}");
        assert_eq!(climbs_in_use(&f.st), 5, "{tag}");
        assert!(no_leftovers(&f.pack), "{tag}");
    }
    assert!(!f.pack.with_file_name("pack.db.prev").exists());
}

#[tokio::test]
async fn packs_over_the_size_cap_arent_downloaded() {
    let f = Opts {
        max_bytes: Some(1000),
        ..Opts::default()
    }
    .build()
    .await;
    f.gh.add(NEW, newer_pack());
    let c = signed_in(&f.app, PERRY).await;
    let (s, v) = call(
        &f.app,
        &c,
        "POST",
        "/web/admin/pack/install",
        Some(json!({"tag": NEW})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_GATEWAY, "{v}");
    assert!(
        v["error"]["message"].as_str().unwrap().contains("allowed"),
        "{v}"
    );
    assert_eq!(f.gh.downloads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn only_listed_releases_of_this_pack_install() {
    let f = fixture().await;
    let c = signed_in(&f.app, PERRY).await;
    for tag in [
        "devils_lake-2099-01-01-ffffffff",
        "tiles-devils-lake-2026-12-01",
        "../../etc",
    ] {
        let (s, v) = call(
            &f.app,
            &c,
            "POST",
            "/web/admin/pack/install",
            Some(json!({"tag": tag})),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{tag}: {v}");
    }
}

#[tokio::test]
async fn a_server_with_no_pack_yet_can_install_one() {
    let f = Opts {
        old_pack: false,
        ..Opts::default()
    }
    .build()
    .await;
    let c = signed_in(&f.app, PERRY).await;
    assert_eq!(climbs_in_use(&f.st), 0);
    let (_, v) = call(&f.app, &c, "GET", "/web/admin/pack", None).await;
    assert_eq!(v["file"], Value::Null);
    let (_, v) = call(&f.app, &c, "POST", "/web/admin/pack/check", None).await;
    assert_eq!(v["up_to_date"], false);
    let (s, v) = call(
        &f.app,
        &c,
        "POST",
        "/web/admin/pack/install",
        Some(json!({"tag": OLD})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["diff"]["climbs"]["before"], 0);
    assert_eq!(v["diff"]["climbs"]["added"], 5);
    assert_eq!(climbs_in_use(&f.st), 5);
    assert!(f.st.desk().unwrap().has_pack());
    assert!(!f.pack.with_file_name("pack.db.prev").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_install_at_a_time() {
    let f = fixture().await;
    f.gh.add(NEW, newer_pack());
    *f.gh.stall.lock().unwrap() = Duration::from_millis(500);
    let c = signed_in(&f.app, PERRY).await;
    let first = {
        let (app, c) = (f.app.clone(), c.clone());
        tokio::spawn(async move {
            call(
                &app,
                &c,
                "POST",
                "/web/admin/pack/install",
                Some(json!({"tag": NEW})),
            )
            .await
        })
    };
    // Wait until the first is downloading.
    climbid_engine_server::testing::wait::wait_until("first download", || {
        f.gh.downloads.load(Ordering::SeqCst) == 1
    })
    .await;
    let (s, v) = call(
        &f.app,
        &c,
        "POST",
        "/web/admin/pack/install",
        Some(json!({"tag": NEW})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    let (s, _) = call(&f.app, &c, "POST", "/web/admin/pack/check", None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, v) = first.await.unwrap();
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(f.gh.downloads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn github_being_down_is_a_bad_gateway() {
    let f = fixture().await;
    // The list still answers, but its files now point at a closed port.
    *f.gh.base.lock().unwrap() = "http://127.0.0.1:9".into();
    let c = signed_in(&f.app, PERRY).await;
    let (s, v) = call(
        &f.app,
        &c,
        "POST",
        "/web/admin/pack/install",
        Some(json!({"tag": OLD})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_GATEWAY, "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("127.0.0.1:9"),
        "{v}"
    );
    assert_eq!(climbs_in_use(&f.st), 5);
}

#[tokio::test]
async fn without_pack_updates_the_routes_are_not_found() {
    let st = climbid_engine_server::testing::health::web_server(
        Index { references: vec![] },
        &["*"],
        None,
        false,
    );
    let app = climbid_engine_server::serve::app(st);
    let c = signed_in(&app, PERRY).await;
    let (s, _) = call(&app, &c, "GET", "/web/admin/pack", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call(&app, &c, "POST", "/web/admin/pack/check", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[test]
fn pack_updates_need_the_desk() {
    let s = Server::new(
        Index { references: vec![] },
        &["k".into()],
        None,
        150.0,
        1,
        None,
        None,
    )
    .unwrap();
    let up = PackUpdates::new("/tmp/pack.db".into(), "http://x".into(), PACK_ID.into()).unwrap();
    assert!(s.with_pack_updates(up).is_err());
}

#[tokio::test]
async fn photos_with_no_area_find_one_in_the_new_pack() {
    // Tagged with a climb only, on a server with no pack: no area yet.
    let f = Opts {
        old_pack: false,
        tag_area: false,
        ..Opts::default()
    }
    .build()
    .await;
    let c = signed_in(&f.app, CRAG).await;
    let (s, _, before) = send(&f.app, get("/desk/api/photos", Some(&c))).await;
    assert_eq!(s, StatusCode::OK, "{before}");
    assert_eq!(json(&before)[0]["area"], Value::Null, "{before}");
    let p = signed_in(&f.app, PERRY).await;
    let (s, v) = call(
        &f.app,
        &p,
        "POST",
        "/web/admin/pack/install",
        Some(json!({"tag": OLD})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, _, after) = send(&f.app, get("/desk/api/photos", Some(&c))).await;
    let after = json(&after);
    assert_eq!(after[0]["area"]["uuid"], pk::FLATIRON, "{after}");
    assert_eq!(after[0]["area"]["name"], "4. Flatiron");
    assert_eq!(after[0]["area_from"], "climbs");
}
