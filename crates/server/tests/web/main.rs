//! The web app end to end, through the router: pages, sign-in, identify, the
//! desk, capture, suggestions, reports, invites and the digest.

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use climbid_engine_matcher::identify::Index;
use climbid_engine_server::auth::testing::{CLIENT_ID, id_token, verifier};
use climbid_engine_server::serve::Server;
use climbid_engine_server::testing::assets::*;
use climbid_engine_server::testing::http::*;
use climbid_engine_server::testing::photos::{AT, assert_fits, fields, form, jpeg, near};
use climbid_engine_server::testing::wait_until;
use climbid_engine_server::web::*;
use http_body_util::BodyExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower::ServiceExt;

mod capture;
mod crag_admins;
mod delete_my_data;
mod desk;
mod desk_photos;
mod digest;
mod faces;
mod identify;
mod landing;
mod licence;
mod new_views;
mod offline_shell;
mod pages;
mod people;
mod reports;
mod session;
mod sign_in;
mod suggestions;

/// What `/web/me` and sign-in answer for `email`. The module part goes to
/// everyone, whatever their role (issue 161).
fn me_out(email: &str, role: &str, editor: bool) -> serde_json::Value {
    serde_json::json!({
        "email": email,
        "role": role,
        "editor": editor,
        "phone_features": true,
        "extract_js": TEST_MODULE.js_path(),
        "extract_wasm": TEST_MODULE.wasm_path(),
    })
}

struct Desk {
    dir: tempfile::TempDir,
    server: Arc<Server>,
    app: Router,
    photos: PathBuf,
    annotations: PathBuf,
    captures: PathBuf,
    cache: PathBuf,
}

/// A server with the web app and the desk over one reference photo
/// (`wall.jpg`, no lines yet), and an empty index.
fn desk_server(with_desk: bool) -> Desk {
    desk_server_with(with_desk, false)
}

/// As [`desk_server`], with the capture page's store too when `with_captures`.
fn desk_server_with(with_desk: bool, with_captures: bool) -> Desk {
    desk_server_photos(with_desk, with_captures, &[("wall", 7)])
}

/// As [`desk_server_with`], over these photos: (id, texture seed).
fn desk_server_photos(with_desk: bool, with_captures: bool, files: &[(&str, u64)]) -> Desk {
    desk_server_full(with_desk, with_captures, files, false)
}

/// As [`desk_server_photos`]; `pack`: the desk has the test pack (East Bluff
/// with its walls, and West Bluff).
fn desk_server_full(
    with_desk: bool,
    with_captures: bool,
    files: &[(&str, u64)],
    pack: bool,
) -> Desk {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    // The one database: accounts, annotations, suggestions and reports.
    let annotations = dir.path().join("climbid.db");
    std::fs::create_dir_all(&photos).unwrap();
    for (id, seed) in files {
        std::fs::write(photos.join(format!("{id}.jpg")), jpeg(*seed)).unwrap();
    }
    let accounts = test_accounts_at(&annotations);
    let s = Server::new(
        Index { references: vec![] },
        &["app-key".into()],
        None,
        150.0,
        1,
        None,
        Some((verifier(), accounts)),
    )
    .unwrap()
    .with_web(WebConfig::new(vec![ORIGIN.into()], CLIENT_ID.into()))
    .unwrap();
    let captures = dir.path().join("captures");
    let cache = dir.path().join("cache");
    let pack = pack.then(|| {
        let p = dir.path().join("pack.db");
        climbid_engine_topo::pack::testing::write(&p);
        p
    });
    let s = if with_desk {
        let desk = climbid_engine_server::desk::State::load(&photos, &annotations, pack.as_deref())
            .unwrap();
        s.with_desk(desk, cache.clone()).unwrap()
    } else {
        s
    };
    let s = if with_captures {
        s.with_captures(climbid_engine_store::capture::Store::open(&captures).unwrap())
            .unwrap()
    } else {
        s
    };
    let server = Arc::new(s);
    Desk {
        app: climbid_engine_server::serve::app(server.clone()),
        server,
        photos,
        annotations,
        captures,
        cache,
        dir,
    }
}

fn desk_put(cookie: Option<&str>, origin: Option<&str>, body: String) -> Request<Body> {
    let mut b = Request::put("/desk/api/photos/wall/annotation")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    b.body(Body::from(body)).unwrap()
}

/// The desk's template for wall.jpg with one line drawn.
async fn sidecar_with_line(d: &Desk, cookie: &str, name: &str) -> String {
    let (s, _, body) = send(
        &d.app,
        get("/desk/api/photos/wall/annotation", Some(cookie)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let mut sc = json(&body)["sidecar"].clone();
    sc["lines"] = serde_json::json!([{
        "climb_uuid": "local:left-crack", "climb_name": name,
        "points": [[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]]
    }]);
    sc.to_string()
}

fn index_lines(server: &Server) -> Vec<String> {
    let ix = server.index.read().unwrap();
    ix.references
        .iter()
        .flat_map(|r| r.sidecar.lines.iter().map(|l| l.climb_name.clone()))
        .collect()
}

/// Waits for background work (index rebuilds, canonical lines) to leave the
/// index holding exactly `want`. Feature extraction and matching run
/// unoptimized in test builds, and CI runs the whole suite at once on two
/// cores: one test there took over 60 s just waiting its turn for the slot.
async fn wait_for_index(server: &Server, want: &[&str]) {
    let what = format!("the index to hold {want:?}");
    wait_until(&what, || index_lines(server) == want).await;
}

/// The ids in the live index, for a failure message.
fn index_ids(server: &Server) -> Vec<String> {
    let ix = server.index.read().unwrap();
    ix.references.iter().map(|r| r.id.clone()).collect()
}

const CLIENT: &str = "k3x9q2m7";

fn capture_fields(millis: i64) -> Vec<(&'static str, String)> {
    vec![
        ("client_id", CLIENT.to_string()),
        ("captured_at_millis", millis.to_string()),
        ("lat", AT[0].to_string()),
        ("lng", AT[1].to_string()),
        ("accuracy_m", "9".to_string()),
        ("fix_age_ms", "1200".to_string()),
        ("heading_deg", "250".to_string()),
        ("pitch_deg", "118.5".to_string()),
        ("roll_deg", "-4".to_string()),
        ("shot_type", "base".to_string()),
        (
            "targets",
            serde_json::json!([
                {"uuid": AREA, "type": "area", "name": "East Rampart"},
                {"uuid": "local:pedestal-crack", "type": "climb", "name": "Pedestal Crack"}
            ])
            .to_string(),
        ),
    ]
}

fn capture_req(
    cookie: Option<&str>,
    origin: Option<&str>,
    photo: Option<&[u8]>,
    fs: &[(&'static str, String)],
) -> Request<Body> {
    let (ct, body) = form(photo, &fields(fs));
    let mut b = Request::post("/web/captures").header(header::CONTENT_TYPE, ct);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    b.body(Body::from(body)).unwrap()
}

fn now_ms() -> i64 {
    climbid_engine_store::clock::now_millis()
}

fn captured(d: &Desk) -> Vec<String> {
    climbid_engine_topo::folder::Folder::open(&d.captures)
        .unwrap()
        .photos
        .into_keys()
        .collect()
}

async fn desk_photo_ids(d: &Desk, cookie: &str) -> Vec<String> {
    let (s, _, body) = send(&d.app, get("/desk/api/photos", Some(cookie))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    json(&body)
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect()
}

/// Who the desk says uploaded each photo, by id, as `cookie` sees the list.
async fn desk_uploaders(d: &Desk, cookie: &str) -> Vec<(String, Option<String>)> {
    let (s, _, body) = send(&d.app, get("/desk/api/photos", Some(cookie))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    json(&body)
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["id"].as_str().unwrap().to_string(),
                p["uploaded_by"].as_str().map(str::to_string),
            )
        })
        .collect()
}

fn roles(body: &str) -> Vec<(String, String)> {
    json(body)["users"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| {
            (
                u["email"].as_str().unwrap().to_string(),
                u["role"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn report_req(
    cookie: Option<&str>,
    origin: Option<&str>,
    photo: Option<&[u8]>,
    fs: &[(&str, &str)],
) -> Request<Body> {
    let (ct, body) = form(photo, fs);
    let mut b = Request::post("/web/reports").header(header::CONTENT_TYPE, ct);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    b.body(Body::from(body)).unwrap()
}

const REPORT: &[(&str, &str)] = &[
    ("request_id", "3f9c2a7e61b04d0c"),
    ("status", "match"),
    ("what", "wrong_wall"),
    ("note", "It's the Pedestal"),
    ("area_uuid", AREA),
    (
        "climbs",
        "6c2d1e4a-9b3f-5a7e-8c1d-2e4f6a8b0c12,local:new-one",
    ),
    ("lat", "43.41"),
    ("lng", "-89.71"),
    ("accuracy_m", "12"),
];

/// Storage that always reports 1 GB free against a 2 GB floor.
fn low_disk() -> climbid_engine_store::storage::Storage {
    climbid_engine_store::storage::Storage::new(2 << 30).with_probe(|_| Ok(1 << 30))
}

/// A desk server with captures and suggestions; pending photos go to
/// `<dir>/kept/suggestions` when `keep`.
fn suggest_server(keep: bool) -> (Desk, PathBuf) {
    suggest_server_over(keep, &[("wall", 7)])
}

fn suggest_server_over(keep: bool, files: &[(&str, u64)]) -> (Desk, PathBuf) {
    suggest_server_full(keep, files, false)
}

fn suggest_server_full(keep: bool, files: &[(&str, u64)], pack: bool) -> (Desk, PathBuf) {
    let Desk {
        dir,
        server,
        app,
        photos,
        annotations,
        captures,
        cache,
    } = desk_server_full(true, true, files, pack);
    let kept = dir.path().join("kept").join("suggestions");
    let s = climbid_engine_store::suggestions::Suggestions::open(
        &annotations,
        keep.then(|| kept.clone()),
    )
    .unwrap();
    // Rebuild the server around the same folders, now with suggestions.
    drop(app);
    let server = Arc::try_unwrap(server).ok().expect("one owner");
    let reports = climbid_engine_store::reports::Reports::open(&annotations, None).unwrap();
    let server = Arc::new(
        server
            .with_suggestions(s)
            .unwrap()
            .with_reports(reports)
            .unwrap(),
    );
    let d = Desk {
        app: climbid_engine_server::serve::app(server.clone()),
        server,
        photos,
        annotations,
        captures,
        cache,
        dir,
    };
    (d, kept)
}

const LINE: &str = r#"[{"climb_uuid": "local:left-crack", "climb_name": "Left Crack",
    "points": [[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]], "hidden": [[1, 2]]}]"#;

fn suggest_req(
    cookie: &str,
    origin: &str,
    client: &str,
    consent: bool,
    lines: &str,
    seed: u64,
) -> Request<Body> {
    suggest_req_with(cookie, origin, client, consent, lines, seed, &[])
}

/// As [`suggest_req`], with more form fields.
fn suggest_req_with(
    cookie: &str,
    origin: &str,
    client: &str,
    consent: bool,
    lines: &str,
    seed: u64,
    more: &[(&str, &str)],
) -> Request<Body> {
    // Each client id stands for one photo, taken at one time: the same id
    // gives the same time, as a retry from the page does.
    let at = (1_764_806_400_000 + i64::from(client.as_bytes()[client.len() - 1])).to_string();
    let mut fs = vec![
        ("client_id", client),
        ("captured_at_millis", at.as_str()),
        ("request_id", "3f9c2a7e61b04d0c"),
        ("answer", "no_match"),
        ("lines", lines),
        ("lat", "43.41"),
        ("lng", "-89.71"),
    ];
    if consent {
        fs.push(("consent", "true"));
        // The page sends the licence with the consent; a test that wants
        // it missing passes its own "licence" field.
        if !more.iter().any(|(k, _)| *k == "licence") {
            fs.push((
                "licence",
                climbid_engine_store::suggestions::LICENCE_VERSION,
            ));
        }
    }
    fs.extend_from_slice(more);
    let photo = jpeg(seed);
    let (ct, body) = form(Some(&photo), &fs);
    Request::post("/web/suggestions")
        .header(header::CONTENT_TYPE, ct)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, origin)
        .body(Body::from(body))
        .unwrap()
}

fn files_in(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, std::iter::Iterator::count)
}

/// The same server, rebuilt as a staging copy (`--staging`).
fn staged(d: Desk) -> Desk {
    let Desk {
        dir,
        server,
        app,
        photos,
        annotations,
        captures,
        cache,
    } = d;
    drop(app);
    let server = Arc::try_unwrap(server).ok().expect("one owner");
    let server = Arc::new(server.with_staging(true));
    Desk {
        app: climbid_engine_server::serve::app(server.clone()),
        server,
        photos,
        annotations,
        captures,
        cache,
        dir,
    }
}

/// Rebuilds `d` around the same folders with `storage`'s free-space floor.
fn with_storage(d: Desk, storage: climbid_engine_store::storage::Storage) -> Desk {
    let Desk {
        dir,
        server,
        app,
        photos,
        annotations,
        captures,
        cache,
    } = d;
    drop(app);
    let server = Arc::try_unwrap(server).ok().expect("one owner");
    let server =
        Arc::new(server.with_storage(storage, climbid_engine_store::storage::Retention::default()));
    Desk {
        app: climbid_engine_server::serve::app(server.clone()),
        server,
        photos,
        annotations,
        captures,
        cache,
        dir,
    }
}

/// What the identify page sends when a climber offers a new view: a match,
/// Identify's lines untouched.
const NEW_VIEW: &[(&str, &str)] = &[("reason", "new_view"), ("answer", "match"), ("edited", "")];

/// Draws `lines` (name, x) on desk photo `id` and saves it.
async fn draw(d: &Desk, cookie: &str, id: &str, lines: &[(&str, f64)]) {
    let (s, _, body) = send(
        &d.app,
        get(&format!("/desk/api/photos/{id}/annotation"), Some(cookie)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let mut sc = json(&body)["sidecar"].clone();
    sc["lines"] = lines
        .iter()
        .map(|(name, x)| {
            serde_json::json!({
                "climb_uuid": format!("local:{}", name.to_lowercase().replace(' ', "-")),
                "climb_name": name,
                "points": [[x, 0.9], [x + 0.05, 0.5], [x + 0.1, 0.1]]
            })
        })
        .collect();
    let mut req = desk_put(Some(cookie), Some(ORIGIN), sc.to_string());
    *req.uri_mut() = format!("/desk/api/photos/{id}/annotation").parse().unwrap();
    let (s, _, body) = send(&d.app, req).await;
    assert_eq!(s, StatusCode::OK, "{body}");
}

fn saved_lines(d: &Desk, id: &str) -> Vec<(String, Vec<[f64; 2]>)> {
    let text = climbid_engine_server::testing::db::text(&d.annotations, id);
    climbid_engine_topo::format::Sidecar::from_json(&text)
        .unwrap()
        .lines
        .into_iter()
        .map(|l| (l.climb_name, l.points))
        .collect()
}

const EAST: &str = "east@example.com"; // crag admin of East Bluff only

/// Invites `email` as a crag admin with these crags.
fn crag_admin_of(server: &Server, email: &str, areas: &[&str]) {
    let a = server.accounts().unwrap();
    a.set_role(
        a.by(PERRY),
        email,
        climbid_engine_store::accounts::Role::CragAdmin,
    )
    .unwrap();
    let areas: Vec<String> = areas.iter().map(std::string::ToString::to_string).collect();
    a.set_areas(a.by(PERRY), email, &areas).unwrap();
}

/// A climber's (or admin's) lines for photo `client`, on `area`.
fn suggest_on(cookie: &str, client: &str, area: &str, seed: u64) -> Request<Body> {
    let at = (1_764_806_400_000 + i64::from(client.as_bytes()[client.len() - 1])).to_string();
    let fs = [
        ("client_id", client),
        ("captured_at_millis", at.as_str()),
        ("request_id", "3f9c2a7e61b04d0c"),
        ("answer", "match"),
        ("lines", LINE),
        ("area_uuid", area),
        ("consent", "true"),
        (
            "licence",
            climbid_engine_store::suggestions::LICENCE_VERSION,
        ),
    ];
    let photo = jpeg(seed);
    let (ct, body) = form(Some(&photo), &fs);
    Request::post("/web/suggestions")
        .header(header::CONTENT_TYPE, ct)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(body))
        .unwrap()
}

/// Photo `id`'s saved lines (name, points), or None with no sidecar yet.
fn lines_if_any(d: &Desk, id: &str) -> Option<Vec<(String, Vec<[f64; 2]>)>> {
    climbid_engine_server::testing::db::has(&d.annotations, id).then(|| saved_lines(d, id))
}

/// Where each line on photo `id` came from, as the desk shows it: climb name
/// -> (status, kind, `from_photo`).
async fn origins_of(
    d: &Desk,
    cookie: &str,
    id: &str,
) -> std::collections::BTreeMap<String, (String, String, String)> {
    let (s, _, body) = send(
        &d.app,
        get(&format!("/desk/api/photos/{id}/origins"), Some(cookie)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    json(&body)
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            let t = |k: &str| o[k].as_str().unwrap_or_default().to_string();
            (t("climb_uuid"), (t("status"), t("kind"), t("from_photo")))
        })
        .collect()
}

fn confirm_req(cookie: Option<&str>, origin: Option<&str>, id: &str, body: &str) -> Request<Body> {
    let mut b = Request::post(format!("/desk/api/photos/{id}/confirm"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

/// Waits until the clock reaches `t`, so what is filed next is after a
/// digest that ran at `t`.
async fn until(t: i64) {
    while unix_now() - 1 < t {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A moment just after now: a digest covers what was filed before it runs.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 1
}

async fn faces_listed(d: &Desk, cookie: &str) -> serde_json::Value {
    let (s, _, body) = send(&d.app, get("/desk/api/faces", Some(cookie))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    json(&body)["faces"].clone()
}

/// The angle's row in the face listing.
async fn angle_row(d: &Desk, cookie: &str, face: &str, photo: &str) -> serde_json::Value {
    let faces = faces_listed(d, cookie).await;
    let f = faces
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == face)
        .unwrap_or_else(|| panic!("no face {face} in {faces}"))
        .clone();
    f["angles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["photo"] == photo)
        .unwrap_or_else(|| panic!("no angle {photo} in {f}"))
        .clone()
}

fn names(v: &serde_json::Value) -> Vec<String> {
    let mut n: Vec<String> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect();
    n.sort();
    n
}
