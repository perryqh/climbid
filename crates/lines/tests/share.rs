//! Snapshot of the share image's layout for the answer the browser tests use
//! (`crates/server/web/tests/identify_extras.cjs`): a 1600 x 1200 photo with a
//! solid line, a dashed one and a legend-only climb.
//!
//! When the layout changes on purpose, rewrite the snapshot with
//! `UPDATE_SNAPSHOTS=1 cargo test -p climbid-engine-lines --test share`
//! and check the difference.

use climbid_engine_lines::share::{Climb, scene};

const SNAPSHOT: &str = "tests/share_scene.json";

fn climb(label: &str, color: &str, points: &[[f64; 2]], dashed: bool) -> Climb {
    Climb {
        label: label.into(),
        color: color.into(),
        points: points.to_vec(),
        dashed,
    }
}

#[test]
fn the_share_scene_matches_its_snapshot() {
    let climbs = [
        climb(
            "Easy Street  5.6",
            "#f97316",
            &[[0.2, 0.9], [0.3, 0.1]],
            false,
        ),
        climb(
            "Upper Diagonal  5.8",
            "#22d3ee",
            &[[0.7, 0.9], [0.6, 0.2]],
            true,
        ),
        climb("Somewhere Left  5.4", "#a3e635", &[], false),
    ];
    let got = scene(1600.0, 1200.0, Some("05: Balanced Rock"), &climbs).to_json();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(SNAPSHOT);
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        std::fs::write(&path, format!("{got}\n")).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        got,
        want.trim_end(),
        "run with UPDATE_SNAPSHOTS=1 to accept a deliberate change"
    );
}
