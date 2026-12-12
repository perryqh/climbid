//! The data folder the MCP tests share, laid out as `serve` keeps it. Photos
//! are synthetic textures and climbs come from the test pack: no real photos
//! or data.
#![allow(dead_code)] // Each test file uses its own share of it.

use climbid_engine_matcher::testing::texture;
use climbid_engine_mcp::Config;
use climbid_engine_store::accounts::{Accounts, Role};
use climbid_engine_store::capture::NewCapture;
use climbid_engine_store::metrics::{Metrics, Outcome};
use climbid_engine_store::reports::{NewReport, Reports};
use climbid_engine_store::suggestions::{Suggestion, Suggestions};
use climbid_engine_topo::db::Person;
use climbid_engine_topo::pack::testing::*;
use climbid_engine_topo::store::Store;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const PERRY: &str = "perry@example.com";
pub const CRAG: &str = "crag@example.com";
pub const FRIEND: &str = "friend@example.com";
/// Where the test photos were taken (East Bluff, as in the test pack).
pub const AT: [f64; 2] = [43.4136, -89.7124];

pub fn jpeg(seed: u64) -> Vec<u8> {
    let mut out = Vec::new();
    texture(480, 640, seed)
        .write_to(
            &mut std::io::Cursor::new(&mut out),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    out
}

pub fn sidecar(id: &str, area: &str, climbs: &[(&str, &str)]) -> String {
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

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub config: Config,
    /// Pending suggestions: on the Flatiron, and on Pedestal Buttress.
    pub flatiron: String,
    pub pedestal: String,
}

impl Fixture {
    /// A JPEG outside the data folder, as an operator would point at one.
    pub fn photo(&self, name: &str, seed: u64) -> String {
        let p = self.dir.path().join(name);
        std::fs::write(&p, jpeg(seed)).unwrap();
        p.to_string_lossy().into()
    }

    pub fn with(&self, f: impl FnOnce(&mut Config)) -> Config {
        let mut c = self.config.clone();
        f(&mut c);
        c
    }
}

/// Two reference photos (the Flatiron, with both its climbs drawn, and
/// Pedestal Buttress), the test pack, a report, an hour of identify counters,
/// two pending suggestions and last week's eval report.
pub fn fixture() -> Fixture {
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
        add_suggestion(&suggestions, &friend, client_id, area, climb, seed)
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
        include_str!("../../../../../eval/report-2026-12-03.md"),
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

/// Adds a pending suggestion from `suggester` of `climb` on `area`, with a
/// texture photo, and returns its id.
pub fn add_suggestion(
    suggestions: &Suggestions,
    suggester: &Person,
    client_id: &str,
    area: &str,
    climb: (&str, &str),
    seed: u64,
) -> String {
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
        suggester: suggester.clone(),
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
}
