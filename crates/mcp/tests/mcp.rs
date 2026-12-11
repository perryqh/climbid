//! The MCP server end to end: a real MCP client talks to it over an in-memory
//! pipe, on a data folder laid out as `serve` keeps it. Photos are synthetic
//! textures and climbs come from the test pack: no real photos or data.

use base64::Engine as _;
use climbid_engine_matcher::testing::texture;
use climbid_engine_mcp::tools::Operator;
use climbid_engine_mcp::{Config, Opened};
use climbid_engine_store::accounts::{Accounts, Role};
use climbid_engine_store::capture::NewCapture;
use climbid_engine_store::metrics::{Metrics, Outcome};
use climbid_engine_store::reports::{NewReport, Reports};
use climbid_engine_store::suggestions::{Suggestion, Suggestions};
use climbid_engine_topo::db::Person;
use climbid_engine_topo::pack::testing::*;
use climbid_engine_topo::store::Store;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ReadResourceRequestParams};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

const PERRY: &str = "perry@example.com";
const CRAG: &str = "crag@example.com";
const FRIEND: &str = "friend@example.com";
/// Where the test photos were taken (East Bluff, as in the test pack).
const AT: [f64; 2] = [43.4136, -89.7124];

fn jpeg(seed: u64) -> Vec<u8> {
    let mut out = Vec::new();
    texture(480, 640, seed)
        .write_to(
            &mut std::io::Cursor::new(&mut out),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    out
}

fn sidecar(id: &str, area: &str, climbs: &[(&str, &str)]) -> String {
    let lines: Vec<Value> = climbs
        .iter()
        .enumerate()
        .map(|(i, (uuid, name))| {
            let x = 0.3 + 0.3 * i as f64;
            json!({"climb_uuid": uuid, "climb_name": name,
                   "points": [[x, 0.9], [x + 0.05, 0.5], [x + 0.1, 0.1]]})
        })
        .collect();
    json!({
        "schema": "climbid-engine/topo@1",
        "photo": {"id": id, "width": 480, "height": 640, "gps": AT, "area_uuid": area},
        "lines": lines,
        "updated_at": "2026-12-03T00:00:00Z"
    })
    .to_string()
}

struct Fixture {
    dir: tempfile::TempDir,
    config: Config,
    /// Pending suggestions: on the Flatiron, and on Pedestal Buttress.
    flatiron: String,
    pedestal: String,
}

impl Fixture {
    /// A JPEG outside the data folder, as an operator would point at one.
    fn photo(&self, name: &str, seed: u64) -> String {
        let p = self.dir.path().join(name);
        std::fs::write(&p, jpeg(seed)).unwrap();
        p.to_string_lossy().into()
    }

    fn with(&self, f: impl FnOnce(&mut Config)) -> Config {
        let mut c = self.config.clone();
        f(&mut c);
        c
    }
}

/// Two reference photos (the Flatiron, with both its climbs drawn, and
/// Pedestal Buttress), the test pack, a report, an hour of identify counters,
/// two pending suggestions and last week's eval report.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let photos = data.join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    std::fs::write(photos.join("wall.jpg"), jpeg(7)).unwrap();
    std::fs::write(photos.join("pedestal.jpg"), jpeg(99)).unwrap();
    write(&data.join("pack.db"));
    let db = data.join("climbid.db");

    let accounts = Accounts::open(
        &db,
        &[PERRY.into(), CRAG.into(), FRIEND.into()],
        &[PERRY.into()],
    )
    .unwrap();
    accounts
        .set_role(accounts.by(PERRY), CRAG, Role::CragAdmin)
        .unwrap();
    accounts
        .set_areas(accounts.by(PERRY), CRAG, &[FLATIRON.to_string()])
        .unwrap();
    assert_eq!(
        accounts.who_by_email(PERRY).unwrap().unwrap().role,
        Role::SuperAdmin
    );

    let store = Store::open(&db).unwrap();
    store
        .put_sidecar(
            "wall",
            &sidecar(
                "wall",
                FLATIRON,
                &[
                    (THE_FLATIRON, "The Flatiron"),
                    (BIG_FLAT_IRON, "Big Flat Iron"),
                ],
            ),
            false,
        )
        .unwrap();
    store
        .put_sidecar(
            "pedestal",
            &sidecar("pedestal", PEDESTAL, &[(PEDESTAL_CLIMB, "Pedestal Route")]),
            false,
        )
        .unwrap();

    let reports = Reports::open(&db, None).unwrap();
    reports
        .add(
            &NewReport {
                reporter: Some(accounts.uid(FRIEND)),
                request_id: "3f9c2a7e61b04d0c".into(),
                what: "wrong_lines".into(),
                note: "the left line is off".into(),
                status: "match".into(),
                area_uuid: Some(FLATIRON.into()),
                climbs: vec![THE_FLATIRON.into()],
                lat: Some(AT[0]),
                lng: Some(AT[1]),
                accuracy_m: Some(12.0),
            },
            None,
        )
        .unwrap();

    let metrics = Metrics::open(&db).unwrap();
    let now = climbid_engine_store::clock::now_unix();
    metrics.record_at(
        now,
        Outcome::Match,
        Some(std::time::Duration::from_millis(900)),
    );
    metrics.record_at(
        now,
        Outcome::NoMatch,
        Some(std::time::Duration::from_millis(1200)),
    );
    metrics.record_at(now, Outcome::Busy, None);
    metrics.flush(now).unwrap();

    std::fs::create_dir_all(data.join("captures")).unwrap();
    let kept = data.join("kept");
    let suggestions = Suggestions::open(&db, Some(kept.join("suggestions"))).unwrap();
    let friend = Person {
        id: accounts.uid(FRIEND),
        email: Some(FRIEND.into()),
    };
    let add = |client_id: &str, area: &str, climb: (&str, &str), seed: u64| {
        let capture = NewCapture {
            client_id: client_id.into(),
            captured_at_millis: 1_796_000_000_000,
            lat: Some(AT[0]),
            lng: Some(AT[1]),
            ..Default::default()
        };
        let id = capture.id();
        let line: climbid_engine_topo::format::Line = serde_json::from_value(json!({
            "climb_uuid": climb.0, "climb_name": climb.1,
            "points": [[0.4, 0.9], [0.45, 0.5], [0.5, 0.1]]
        }))
        .unwrap();
        let s = Suggestion {
            id: id.clone(),
            created_unix: climbid_engine_store::clock::now_unix(),
            suggester: friend.clone(),
            request_id: "5d1e0b3a9c7f2468".into(),
            answer: "no_match".into(),
            area_uuid: Some(area.into()),
            area_name: None,
            width: 480,
            height: 640,
            lines: vec![line],
            edited: Some(vec![climb.0.into()]),
            methods: BTreeMap::new(),
            reason: None,
            state: "pending".into(),
            decided_unix: None,
            decided_by: None,
            gps: Some(AT),
        };
        suggestions.add(&s, &capture, &jpeg(seed)).unwrap();
        id
    };
    let flatiron = add("flatiron1", FLATIRON, (THE_FLATIRON, "The Flatiron"), 7);
    let pedestal = add(
        "pedestal1",
        PEDESTAL,
        (PEDESTAL_CLIMB, "Pedestal Route"),
        99,
    );

    let eval = dir.path().join("eval");
    std::fs::create_dir_all(&eval).unwrap();
    std::fs::write(
        eval.join("report-2026-12-03.md"),
        include_str!("../../../eval/report-2026-12-03.md"),
    )
    .unwrap();

    let mut config = Config::from_data(&data);
    config.eval_dir = eval;
    Fixture {
        dir,
        config,
        flatiron,
        pedestal,
    }
}

type Client = RunningService<RoleClient, ()>;

/// A client connected to an MCP server over `config`.
async fn connect(config: Config) -> Client {
    let (server_io, client_io) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let running = Operator::new(config).serve(server_io).await.unwrap();
        let _ = running.waiting().await;
    });
    ().serve(client_io).await.unwrap()
}

async fn call(client: &Client, tool: &str, args: Value) -> CallToolResult {
    let Value::Object(args) = args else {
        panic!("arguments must be an object")
    };
    client
        .call_tool(CallToolRequestParams::new(tool.to_string()).with_arguments(args))
        .await
        .unwrap()
}

/// The JSON answer of a tool that worked.
fn ok(r: &CallToolResult) -> Value {
    assert_ne!(r.is_error, Some(true), "tool failed: {:?}", r.content);
    r.structured_content.clone().expect("structured content")
}

/// The words of a tool that failed.
fn err(r: &CallToolResult) -> String {
    assert_eq!(
        r.is_error,
        Some(true),
        "expected a failure: {:?}",
        r.structured_content
    );
    match &r.content[0] {
        ContentBlock::Text(t) => t.text.clone(),
        other => panic!("not text: {other:?}"),
    }
}

#[tokio::test]
async fn lists_every_tool_with_input_schemas_from_the_rust_types() {
    let f = fixture();
    let client = connect(f.config.clone()).await;
    let tools = client.list_all_tools().await.unwrap();
    let mut names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "approve_suggestion",
            "check_sidecar",
            "coverage",
            "explain_abstain",
            "health",
            "identify_photo",
            "lookup_climb",
            "pending_reports",
            "pending_suggestions",
            "reject_suggestion",
            "run_eval_identify",
        ]
    );
    let identify = tools.iter().find(|t| t.name == "identify_photo").unwrap();
    let schema = serde_json::to_value(&*identify.input_schema).unwrap();
    let props: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    assert_eq!(props, ["accuracy_m", "image", "lat", "lng", "path"]);
    assert_eq!(schema["required"], json!(["path"]));
    assert_eq!(
        schema["properties"]["lat"]["type"],
        json!(["number", "null"])
    );
    // Write tools say so first.
    for t in tools.iter().filter(|t| t.name.ends_with("_suggestion")) {
        assert!(
            t.description.as_deref().unwrap().starts_with("WRITE."),
            "{}",
            t.name
        );
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn identify_photo_matches_draws_and_never_echoes_the_location() {
    let f = fixture();
    let client = connect(f.config.clone()).await;
    let photo = f.photo("query.jpg", 7);
    let r = call(
        &client,
        "identify_photo",
        json!({"path": photo, "lat": AT[0], "lng": AT[1] - 0.0001, "accuracy_m": 8.0}),
    )
    .await;
    let v = ok(&r);
    assert_eq!(v["verdict"], "match");
    let a = &v["answer"];
    assert_eq!(a["status"], "match");
    assert_eq!(a["area_uuid"], FLATIRON);
    assert_eq!(a["area_name"], "4. Flatiron");
    assert_eq!(
        (a["image"]["width"].as_u64(), a["image"]["height"].as_u64()),
        (Some(480), Some(640))
    );
    let climbs: BTreeMap<&str, &Value> = a["climbs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["name"].as_str().unwrap(), c))
        .collect();
    assert_eq!(climbs.len(), 2);
    assert_eq!(climbs["The Flatiron"]["grade"], "5.6");
    assert_eq!(climbs["Big Flat Iron"]["tier"], "solid");
    assert!(a.get("retake").is_none(), "no retake hint for a match");

    let t = &v["trace"];
    assert_eq!(t["references_compared"], 2);
    assert_eq!(t["had_location"], true);
    assert_eq!(t["fell_back"], false);
    assert_eq!(t["candidates"][0]["reference"], "wall");
    assert_eq!(t["candidates"][0]["verified"], true);
    assert_eq!(t["candidates"][0]["wall"], FLATIRON);
    assert!(t["candidates"][0]["inliers"].as_u64().unwrap() >= 40);
    assert_eq!(t["candidates"][1]["verified"], false);
    assert_eq!(t["runner_up_walls"], json!([PEDESTAL]));
    assert_eq!(v["why"]["verdict"], "match");

    // The location given never comes back (distances are relative).
    let text = serde_json::to_string(&v).unwrap();
    assert!(
        !text.contains("43.41") && !text.contains("-89.71"),
        "{text}"
    );
    assert!(!text.contains("\"gps\""), "{text}");

    // The photo with inliers and lines, small enough to send.
    let ContentBlock::Image(img) = r.content.last().unwrap() else {
        panic!("no image: {:?}", r.content)
    };
    assert_eq!(img.mime_type, "image/jpeg");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&img.data)
        .unwrap();
    let decoded = image::load_from_memory(&bytes).unwrap();
    assert!(decoded.width().max(decoded.height()) <= climbid_engine_mcp::tools::IMAGE_MAX_SIDE);
    assert!(
        decoded.width() > 0 && decoded.height() > decoded.width(),
        "portrait, as taken"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn other_rock_is_no_match_with_the_reasons_and_no_image_when_not_asked() {
    let f = fixture();
    let client = connect(f.config.clone()).await;
    let photo = f.photo("elsewhere.jpg", 4242);
    let r = call(
        &client,
        "identify_photo",
        json!({"path": photo, "image": false}),
    )
    .await;
    let v = ok(&r);
    assert_eq!(v["verdict"], "no_match");
    assert_eq!(v["answer"]["status"], "no_match");
    assert_eq!(v["answer"]["climbs"], json!([]));
    assert_eq!(v["trace"]["had_location"], false);
    assert_eq!(
        v["answer"]["retake"], "no_location",
        "no location, no match: say so"
    );
    assert!(
        r.content
            .iter()
            .all(|c| !matches!(c, ContentBlock::Image(_)))
    );
    assert_eq!(v["trace"]["runner_up_walls"].as_array().unwrap().len(), 2);

    let e = ok(&call(&client, "explain_abstain", json!({"path": photo})).await);
    assert_eq!(e["verdict"], "no_match");
    assert!(
        e["summary"].as_str().unwrap().starts_with("No match"),
        "{e}"
    );
    let closest = e["closest"].as_array().unwrap();
    assert_eq!(closest.len(), 2, "one per wall");
    for c in closest {
        assert_eq!(c["verified"], false);
        let failed: Vec<&Value> = c["match_checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|k| k["passed"] == false)
            .collect();
        assert_ne!(failed.len(), 0);
        assert_ne!(c["missed"], json!([]));
        let inl = c["match_checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|k| k["name"] == "inliers")
            .unwrap();
        assert_eq!(inl["passed"], false);
        assert_eq!(inl["needs"], ">= 40");
        assert!(inl["short_by"].as_f64().unwrap() > 0.0);
    }

    // The matching photo has nothing to explain.
    let same = f.photo("same.jpg", 7);
    let e = ok(&call(&client, "explain_abstain", json!({"path": same})).await);
    assert_eq!(e["verdict"], "match");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn identify_refuses_what_the_api_refuses() {
    let f = fixture();
    let client = connect(f.config.clone()).await;
    let missing = f.dir.path().join("nope.jpg");
    let e = err(&call(&client, "identify_photo", json!({"path": missing})).await);
    assert!(e.starts_with("reading "), "{e}");
    let png = f.dir.path().join("photo.png");
    std::fs::write(&png, b"\x89PNG\r\n\x1a\nnot a jpeg").unwrap();
    let e = err(&call(&client, "identify_photo", json!({"path": png})).await);
    assert!(e.contains("isn't a JPEG"), "{e}");
    let e = err(&call(&client, "explain_abstain", json!({"path": png})).await);
    assert!(e.contains("isn't a JPEG"), "{e}");
    // A missing argument is refused before the tool runs.
    let bad = client
        .call_tool(
            CallToolRequestParams::new("identify_photo")
                .with_arguments(json!({"lat": 1.0}).as_object().unwrap().clone()),
        )
        .await;
    assert!(
        bad.as_ref().map_or(true, |r| r.is_error == Some(true)),
        "path is required: {bad:?}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn coverage_shows_each_wall_and_filters_by_crag() {
    let f = fixture();
    let client = connect(f.config.clone()).await;
    let v = ok(&call(&client, "coverage", json!({})).await);
    assert_eq!(v["has_pack"], true);
    let status: BTreeMap<&str, &str> = v["walls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| (w["uuid"].as_str().unwrap(), w["status"].as_str().unwrap()))
        .collect();
    assert_eq!(status[FLATIRON], "lines");
    assert_eq!(status[PEDESTAL], "lines");
    assert_eq!(status[FAR_WALL], "none");
    assert_eq!(v["totals"]["lines"], 2);
    // Without --as the operator reads as a super admin: photos with no wall count.
    assert_eq!(v["unplaced"], 0);
    assert!(v["help_draw"].is_array());

    let v = ok(&call(&client, "coverage", json!({"crag": "pedestal"})).await);
    let walls = v["walls"].as_array().unwrap();
    assert_eq!(walls.len(), 1);
    assert_eq!(walls[0]["uuid"], PEDESTAL);
    assert_eq!(v["totals"], json!({"lines": 1, "photos": 0, "none": 0}));
    // By uuid, a crag (a parent) lists its walls.
    let v = ok(&call(&client, "coverage", json!({"crag": PARK})).await);
    // (Its Empty Wall has no climbs, so it isn't a wall.)
    assert_eq!(v["walls"].as_array().unwrap().len(), 3);

    let e = err(&call(&client, "coverage", json!({"crag": "Yosemite"})).await);
    assert!(e.contains("no area in the pack"), "{e}");
    client.cancel().await.unwrap();

    // A crag admin sees what's missing on their own crag only.
    let client = connect(f.with(|c| c.operator = Some(CRAG.into()))).await;
    let v = ok(&call(&client, "coverage", json!({})).await);
    let walls = v["walls"].as_array().unwrap();
    let flat = walls.iter().find(|w| w["uuid"] == FLATIRON).unwrap();
    let ped = walls.iter().find(|w| w["uuid"] == PEDESTAL).unwrap();
    assert_eq!(flat["editable"], true);
    assert_eq!(flat["missing"], json!([]), "both climbs are drawn");
    assert_eq!(ped["editable"], false);
    assert!(ped.get("missing").is_none());
    assert!(v.get("unplaced").is_none(), "super admins only");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn health_reads_the_counters_and_reports() {
    let f = fixture();
    let client = connect(f.config.clone()).await;
    let v = ok(&call(&client, "health", json!({})).await);
    assert_eq!(v["window"], "day");
    let w = &v["identify"];
    assert_eq!(
        (
            w["matched"].as_u64(),
            w["no_match"].as_u64(),
            w["busy"].as_u64()
        ),
        (Some(1), Some(1), Some(1))
    );
    assert_eq!(w["answered"], 2);
    assert_eq!(w["match_rate"], 0.5);
    assert!(w["p95_ms"].as_u64().unwrap() >= 1200);
    assert!(v.get("days").is_none());
    assert_eq!(v["references"], 2);
    assert_eq!(v["desk_photos"], 2);
    let walls = v["reports"]["walls"].as_array().unwrap();
    assert_eq!(walls.len(), 1);
    assert_eq!(walls[0]["name"], "4. Flatiron");
    assert_eq!(walls[0]["total"], 1);

    let v = ok(&call(&client, "health", json!({"window": "week"})).await);
    let days = v["days"].as_array().unwrap();
    assert_eq!(days.len(), 7);
    assert_eq!(days[6]["matched"], 1, "today last");
    assert_eq!(
        ok(&call(&client, "health", json!({"window": "hour"})).await)["identify"]["requests"],
        3
    );

    let e = err(&call(&client, "health", json!({"window": "month"})).await);
    assert!(e.contains("use hour, day or week"), "{e}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn review_queues_are_scoped_to_the_operators_crags_and_leave_out_locations() {
    let f = fixture();
    let client = connect(f.config.clone()).await;
    let v = ok(&call(&client, "pending_reports", json!({})).await);
    let reports = v["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["area_name"], "4. Flatiron");
    assert_eq!(reports[0]["climbs"][0]["name"], "The Flatiron");
    for k in ["lat", "lng", "accuracy_m"] {
        assert!(reports[0].get(k).is_none(), "{k} left out");
    }
    let v = ok(&call(&client, "pending_suggestions", json!({})).await);
    assert_eq!(v["suggestions"].as_array().unwrap().len(), 2);
    let v = ok(&call(&client, "pending_suggestions", json!({"crag": "Pedestal"})).await);
    let s = v["suggestions"].as_array().unwrap();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0]["id"], f.pedestal.as_str());
    assert!(!serde_json::to_string(&v).unwrap().contains("43.41"));
    let v = ok(&call(&client, "pending_reports", json!({"crag": "Pedestal"})).await);
    assert_eq!(v["reports"], json!([]));
    client.cancel().await.unwrap();

    // The Flatiron's crag admin sees only the Flatiron's.
    let client = connect(f.with(|c| c.operator = Some(CRAG.into()))).await;
    let v = ok(&call(&client, "pending_suggestions", json!({})).await);
    let s = v["suggestions"].as_array().unwrap();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0]["id"], f.flatiron.as_str());
    assert_eq!(
        ok(&call(&client, "pending_reports", json!({})).await)["reports"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    client.cancel().await.unwrap();

    // A regular climber has no review queue.
    let client = connect(f.with(|c| c.operator = Some(FRIEND.into()))).await;
    assert_eq!(
        ok(&call(&client, "pending_suggestions", json!({})).await)["suggestions"],
        json!([])
    );
    assert_eq!(
        ok(&call(&client, "pending_reports", json!({})).await)["reports"],
        json!([])
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn write_tools_refuse_without_the_flag_an_account_or_the_role() {
    let f = fixture();
    let id = json!({"id": f.flatiron});
    // Off by default, even with an account.
    for config in [
        f.config.clone(),
        f.with(|c| c.operator = Some(PERRY.into())),
    ] {
        let client = connect(config).await;
        for tool in ["approve_suggestion", "reject_suggestion"] {
            let e = err(&call(&client, tool, id.clone()).await);
            assert!(e.contains("writes are off"), "{e}");
        }
        client.cancel().await.unwrap();
    }
    // On, but nobody to act as.
    let client = connect(f.with(|c| c.allow_writes = true)).await;
    let e = err(&call(&client, "approve_suggestion", id.clone()).await);
    assert!(e.contains("--as"), "{e}");
    client.cancel().await.unwrap();
    // A regular climber can't decide.
    let client = connect(f.with(|c| {
        c.allow_writes = true;
        c.operator = Some(FRIEND.into());
    }))
    .await;
    for tool in ["approve_suggestion", "reject_suggestion"] {
        let e = err(&call(&client, tool, id.clone()).await);
        assert!(e.contains("only crag admins and super admins"), "{e}");
    }
    client.cancel().await.unwrap();
    // A crag admin can't decide outside their crags.
    let client = connect(f.with(|c| {
        c.allow_writes = true;
        c.operator = Some(CRAG.into());
    }))
    .await;
    for tool in ["approve_suggestion", "reject_suggestion"] {
        let e = err(&call(&client, tool, json!({"id": f.pedestal})).await);
        assert!(e.contains("outside your crags"), "{e}");
    }
    let e = err(&call(&client, "reject_suggestion", json!({"id": "no-such-id"})).await);
    assert!(e.contains("no pending suggestion"), "{e}");
    // Nothing was decided.
    assert_eq!(
        ok(&call(&client, "pending_suggestions", json!({})).await)["suggestions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    client.cancel().await.unwrap();
    let suggestions = Suggestions::open(&f.config.db, None).unwrap();
    assert!(suggestions.pending(&f.flatiron).unwrap().is_some());
    assert!(suggestions.pending(&f.pedestal).unwrap().is_some());
}

#[tokio::test]
async fn a_crag_admin_approves_in_their_crag_and_a_super_admin_rejects_anywhere() {
    let f = fixture();
    let config = f.with(|c| {
        c.allow_writes = true;
        c.operator = Some(CRAG.into());
    });
    let operator = Operator::new(config.clone());
    let opened: std::sync::Arc<Opened> = operator.opened().await.unwrap();
    assert_eq!(opened.server.index.read().unwrap().references.len(), 2);
    let (server_io, client_io) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let running = operator.serve(server_io).await.unwrap();
        let _ = running.waiting().await;
    });
    let client: Client = ().serve(client_io).await.unwrap();

    let v = ok(&call(&client, "approve_suggestion", json!({"id": f.flatiron})).await);
    assert_eq!(v, json!({"id": f.flatiron, "state": "approved"}));
    // Its photo is a reference photo now, in the live index, with the line.
    {
        let index = opened.server.index.read().unwrap();
        let r = index
            .references
            .iter()
            .find(|r| r.id == f.flatiron)
            .expect("in the index");
        assert_eq!(r.sidecar.lines[0].climb_uuid, THE_FLATIRON);
    }
    let store = Store::open(&config.db).unwrap();
    assert!(store.sidecar(&f.flatiron).unwrap().is_some());
    // Decided once only.
    let e = err(&call(&client, "approve_suggestion", json!({"id": f.flatiron})).await);
    assert!(e.contains("no pending suggestion"), "{e}");
    assert_eq!(
        ok(&call(&client, "pending_suggestions", json!({})).await)["suggestions"],
        json!([])
    );
    client.cancel().await.unwrap();

    let photo = config
        .keep_dir
        .as_ref()
        .unwrap()
        .join("suggestions")
        .join(format!("{}.jpg", f.pedestal));
    assert!(photo.is_file());
    let client = connect(f.with(|c| {
        c.allow_writes = true;
        c.operator = Some(PERRY.into());
    }))
    .await;
    let v = ok(&call(&client, "reject_suggestion", json!({"id": f.pedestal})).await);
    assert_eq!(v, json!({"id": f.pedestal, "state": "rejected"}));
    assert!(!photo.exists(), "a rejected suggestion's photo is deleted");
    let s = Suggestions::open(&config.db, None)
        .unwrap()
        .list(true)
        .unwrap();
    let states: BTreeMap<&str, &str> = s
        .iter()
        .map(|s| (s.id.as_str(), s.state.as_str()))
        .collect();
    assert_eq!(states[f.flatiron.as_str()], "approved");
    assert_eq!(states[f.pedestal.as_str()], "rejected");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn lookup_climb_finds_climbs_by_name_and_area() {
    let f = fixture();
    let client = connect(f.config.clone()).await;
    let v = ok(&call(&client, "lookup_climb", json!({"name": "FLAT"})).await);
    let climbs = v["climbs"].as_array().unwrap();
    let names: Vec<&str> = climbs.iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Big Flat Iron", "The Flatiron"]);
    assert_eq!(climbs[0]["uuid"], BIG_FLAT_IRON);
    assert_eq!(climbs[0]["grade"], "5.4");
    assert_eq!(climbs[0]["area"], "4. Flatiron");
    assert_eq!(climbs[0]["crag"], "East Bluff");
    let v = ok(&call(
        &client,
        "lookup_climb",
        json!({"name": "o", "area": "West Bluff"}),
    )
    .await);
    let names: Vec<&str> = v["climbs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Other Side"]);
    let v = ok(&call(
        &client,
        "lookup_climb",
        json!({"name": "flat", "area": PEDESTAL}),
    )
    .await);
    assert_eq!(v["climbs"], json!([]));
    let e = err(&call(
        &client,
        "lookup_climb",
        json!({"name": "flat", "area": "Yosemite"}),
    )
    .await);
    assert!(e.contains("no area in the pack"), "{e}");
    client.cancel().await.unwrap();

    let client = connect(f.with(|c| c.pack = None)).await;
    let e = err(&call(&client, "lookup_climb", json!({"name": "flat"})).await);
    assert!(e.contains("no pack.db"), "{e}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn check_sidecar_checks_the_format_the_photo_and_the_pack() {
    let f = fixture();
    let client = connect(f.config.clone()).await;
    let dir = f.dir.path().join("sidecars");
    std::fs::create_dir_all(&dir).unwrap();
    // Next to its photo, with climbs from the pack: fine.
    std::fs::write(dir.join("wall.jpg"), jpeg(7)).unwrap();
    let good = dir.join("wall.json");
    std::fs::write(
        &good,
        sidecar("wall", FLATIRON, &[(THE_FLATIRON, "The Flatiron")]),
    )
    .unwrap();
    let v = ok(&call(&client, "check_sidecar", json!({"path": good})).await);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["lines"], 1);
    assert_eq!(
        (v["checked_photo"].as_bool(), v["checked_pack"].as_bool()),
        (Some(true), Some(true))
    );

    // Named for another photo, the wrong size for its photo, and a climb the
    // pack doesn't have.
    let bad = dir.join("other.json");
    let mut s: Value = serde_json::from_str(&sidecar(
        "wall",
        FLATIRON,
        &[(THE_FLATIRON, "The Flatiron")],
    ))
    .unwrap();
    s["photo"]["width"] = json!(400);
    s["lines"][0]["climb_uuid"] = json!("00000000-0000-4000-8000-00000000dead");
    std::fs::write(&bad, s.to_string()).unwrap();
    let v = ok(&call(
        &client,
        "check_sidecar",
        json!({"path": bad, "photo": dir.join("wall.jpg")}),
    )
    .await);
    assert_eq!(v["ok"], false);
    let at: Vec<&str> = v["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["at"].as_str().unwrap())
        .collect();
    assert!(at.iter().any(|a| a.starts_with("photo")), "{at:?}");
    assert!(at.iter().any(|a| a.starts_with("lines[0]")), "{at:?}");

    let broken = dir.join("broken.json");
    std::fs::write(&broken, "{oops").unwrap();
    let v = ok(&call(&client, "check_sidecar", json!({"path": broken})).await);
    assert_eq!(v["ok"], false);
    assert_eq!(v["issues"][0]["at"], "(file)");
    let e = err(&call(
        &client,
        "check_sidecar",
        json!({"path": dir.join("none.json")}),
    )
    .await);
    assert!(e.starts_with("reading"), "{e}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn resources_serve_the_contract_docs_latest_eval_and_crag_coverage() {
    let f = fixture();
    let client = connect(f.config.clone()).await;
    let list = client.list_all_resources().await.unwrap();
    let uris: Vec<&str> = list.iter().map(|r| r.uri.as_str()).collect();
    assert_eq!(
        uris,
        [
            "climbid://contracts/identify-v1",
            "climbid://eval/latest",
            "climbid://docs/how-it-works"
        ]
    );
    let templates = client.list_all_resource_templates().await.unwrap();
    assert_eq!(templates[0].uri_template, "climbid://crag/{id}/coverage");

    let read = |uri: String| {
        let client = &client;
        async move {
            let r = client
                .read_resource(ReadResourceRequestParams::new(uri))
                .await?;
            Ok::<_, rmcp::ServiceError>(match &r.contents[0] {
                rmcp::model::ResourceContents::TextResourceContents { text, .. } => text.clone(),
                other => panic!("not text: {other:?}"),
            })
        }
    };
    let contract = read("climbid://contracts/identify-v1".into())
        .await
        .unwrap();
    assert_eq!(
        contract,
        include_str!("../../../contracts/identify-v1.yaml")
    );
    let how = read("climbid://docs/how-it-works".into()).await.unwrap();
    assert_eq!(how, include_str!("../../../docs/how-it-works.md"));
    let eval = read("climbid://eval/latest".into()).await.unwrap();
    assert!(eval.contains("# Identify: false matches"));
    let cov: Value = serde_json::from_str(
        &read(format!("climbid://crag/{PEDESTAL}/coverage"))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(cov["walls"][0]["uuid"], PEDESTAL);
    assert!(
        read("climbid://crag/nowhere/coverage".into())
            .await
            .is_err()
    );
    assert!(read("climbid://secrets".into()).await.is_err());
    client.cancel().await.unwrap();

    // No reports yet: the newest eval is missing, not empty.
    let client = connect(f.with(|c| c.eval_dir = PathBuf::from("/nonexistent"))).await;
    assert!(
        client
            .read_resource(ReadResourceRequestParams::new("climbid://eval/latest"))
            .await
            .is_err()
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn run_eval_identify_summarises_and_compares_with_the_latest_report() {
    let f = fixture();
    let client = connect(f.config.clone()).await;
    let v = ok(&call(&client, "run_eval_identify", json!({})).await);
    let s = &v["summary"];
    // Two references of different rock: each held out has nothing to match,
    // so both are negatives, and neither may be answered.
    assert_eq!(s["references"], 2);
    assert_eq!(s["queries"], 2);
    assert_eq!(s["negatives"], 2);
    assert_eq!(s["false_matches"], 0);
    assert_eq!(s["precision"], Value::Null, "no answers");
    let latest = &v["latest"];
    assert_eq!(latest["file"], "report-2026-12-03.md");
    assert_eq!(latest["summary"]["references"], 11);
    assert_eq!(latest["diff"]["references"], -9);
    assert_eq!(latest["diff"]["false_matches"], 0);

    // Negatives from a folder count too.
    let neg = f.dir.path().join("negatives");
    std::fs::create_dir_all(&neg).unwrap();
    std::fs::write(neg.join("tree.jpg"), jpeg(31337)).unwrap();
    let v = ok(&call(&client, "run_eval_identify", json!({"negatives": neg})).await);
    assert_eq!(v["summary"]["negatives"], 3);
    let e = err(&call(
        &client,
        "run_eval_identify",
        json!({"labels": f.dir.path().join("none.json")}),
    )
    .await);
    assert!(e.starts_with("reading"), "{e}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_wrong_data_folder_or_account_is_a_clear_tool_error() {
    let f = fixture();
    let client = connect(f.with(|c| c.db = f.dir.path().join("missing.db"))).await;
    let e = err(&call(&client, "health", json!({})).await);
    assert!(e.contains("missing.db doesn't exist"), "{e}");
    // Tools that don't need the database still work.
    ok(&call(&client, "lookup_climb", json!({"name": "flat"})).await);
    client.cancel().await.unwrap();
    assert!(!f.dir.path().join("missing.db").exists(), "nothing created");

    let client = connect(f.with(|c| c.operator = Some("stranger@example.com".into()))).await;
    let e = err(&call(&client, "coverage", json!({})).await);
    assert!(e.contains("stranger@example.com isn't invited"), "{e}");
    client.cancel().await.unwrap();
}
