//! Checks offline identify in the browser (wasm) build against this native build
//! (issue 167): the same bundles and the same features must give the same answer.
//! Run by CI's `wasm` job, or by hand:
//!
//! ```text
//! cargo run --release -p climbid-engine-matcher --features testing --example offline_parity -- write <dir>
//! node crates/extract-wasm/bench/node_offline.mjs <pkg> <dir>
//! cargo run --release -p climbid-engine-matcher --features testing --example offline_parity -- compare <dir>
//! ```
//!
//! `write` makes two crags' bundles from synthetic rock (`crag-*.bin`), query
//! photos (`q-*.jpg`) and their features (`q-*.xfd`: photos of the references, one of them warped as if
//! taken from elsewhere, and rock nobody has photographed), the locations to ask
//! from (`queries.json`), and the native answers (`*.native.json`).
//! `compare` fails unless every `*.wasm.json` the Node script wrote agrees: the
//! same status, wall, climbs, tiers, "not sure" walls and hints, and line points
//! within `MAX_POINT_DIFF` (the matrix kernels add in a different order).
use anyhow::{Context, Result, bail};
use climbid_engine_matcher::identify::Reference;
use climbid_engine_matcher::matcher::Extracted;
use climbid_engine_matcher::offline::{ClimbFacts, FORMAT, Header, Offline, decode, encode};
use climbid_engine_matcher::testing::texture;
use climbid_engine_matcher::transfer::Params;
use image::DynamicImage;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

const MAX_POINT_DIFF: f64 = 0.002;
const AT: [f64; 2] = [43.4136, -89.7124];

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match (args.first().map(String::as_str), args.get(1)) {
        (Some("write"), Some(dir)) => write(Path::new(dir)),
        (Some("compare"), Some(dir)) => compare(Path::new(dir)),
        _ => bail!("usage: offline_parity write <dir> | compare <dir>"),
    }
}

fn reference(n: usize, seed: u64) -> Reference {
    let sidecar = serde_json::from_value(json!({
        "schema": "climbid-engine/topo@1",
        "photo": {"id": format!("r{n}"), "width": 1200, "height": 900,
                  "gps": [AT[0] + n as f64 * 0.0002, AT[1]], "area_uuid": format!("wall-{n}")},
        "lines": [
            {"climb_uuid": format!("climb-{n}-a"), "climb_name": "A", "points": [[0.25, 0.9], [0.3, 0.5], [0.33, 0.1]]},
            {"climb_uuid": format!("climb-{n}-b"), "climb_name": "B", "points": [[0.65, 0.92], [0.6, 0.4], [0.7, 0.08]], "hidden": [[1, 2]]}
        ],
        "updated_at": "2026-12-11T00:00:00Z"
    }))
    .expect("sidecar");
    Reference {
        id: format!("r{n}"),
        sidecar,
        features: Extracted::from_image(texture(1200, 900, seed)).expect("features"),
        scaled: vec![],
    }
}

fn header(crag: &str, refs: &[(String, &Reference)]) -> Header {
    let mut areas = BTreeMap::new();
    let mut climbs = BTreeMap::new();
    for (_, r) in refs {
        let a = r.sidecar.photo.area_uuid.clone().unwrap_or_default();
        areas.insert(a.clone(), format!("Wall {a}"));
        for l in &r.sidecar.lines {
            climbs.insert(
                l.climb_uuid.clone(),
                ClimbFacts {
                    grade: Some("5.7".into()),
                    mountain_project_url: None,
                },
            );
        }
    }
    Header {
        format: FORMAT.into(),
        crag_uuid: crag.into(),
        crag_name: format!("Crag {crag}"),
        version: format!("{crag}-v1"),
        built_at: "2026-12-11T00:00:00Z".into(),
        radius_m: 150.0,
        params: Params::default(),
        references: vec![],
        areas,
        climbs,
    }
}

/// The same rock seen from a step to the side: a gentle perspective warp.
fn warped(img: &DynamicImage) -> DynamicImage {
    let m = [
        0.92f32, 0.05, 30.0, -0.03, 0.95, 20.0, 0.00004, 0.00002, 1.0,
    ];
    let proj = imageproc::geometric_transformations::Projection::from_matrix(m).expect("matrix");
    DynamicImage::ImageRgb8(imageproc::geometric_transformations::warp(
        &img.to_rgb8(),
        proj,
        imageproc::geometric_transformations::Interpolation::Bilinear,
        imageproc::geometric_transformations::Border::Constant(image::Rgb([90, 80, 70])),
    ))
}

fn write(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let refs: Vec<Reference> = [(0, 11), (1, 12), (2, 13)]
        .into_iter()
        .map(|(n, s)| reference(n, s))
        .collect();
    let mut off = Offline::default();
    for (crag, members) in [("east", &refs[..2]), ("west", &refs[2..])] {
        let named: Vec<(String, &Reference)> = members
            .iter()
            .enumerate()
            .map(|(i, r)| (format!("{crag}/{i:04}"), r))
            .collect();
        let bytes = encode(header(crag, &named), &named);
        std::fs::write(dir.join(format!("crag-{crag}.bin")), &bytes)?;
        off.add(decode(&bytes)?);
    }
    let queries = [
        ("same", texture(1200, 900, 11)),
        ("warped", warped(&texture(1200, 900, 12))),
        ("west", texture(1200, 900, 13)),
        ("unknown", texture(1200, 900, 77)),
    ];
    let places = json!({
        "near": {"lat": AT[0], "lng": AT[1] + 0.0001, "accuracy_m": 8.0},
        "far": {"lat": 44.5, "lng": -88.0, "accuracy_m": 120.0},
        "none": {}
    });
    let mut list = vec![];
    for (name, img) in &queries {
        let wire = climbid_engine_extract::extract_image(img)?;
        std::fs::write(dir.join(format!("q-{name}.xfd")), &wire)?;
        // The photo itself, for the browser test that takes it with the page
        // (crates/server/web/tests/offline_real.cjs).
        let mut jpeg = std::io::Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95).encode_image(img)?;
        std::fs::write(dir.join(format!("q-{name}.jpg")), jpeg.into_inner())?;
        let query = Extracted::from_wire(climbid_engine_extract::wire::decode(&wire)?);
        for (place, at) in places.as_object().expect("object") {
            let gps = at["lat"]
                .as_f64()
                .zip(at["lng"].as_f64())
                .map(|(a, b)| [a, b]);
            let answer = off.identify(&query, gps, at["accuracy_m"].as_f64());
            std::fs::write(
                dir.join(format!("q-{name}.{place}.native.json")),
                serde_json::to_string_pretty(&answer)?,
            )?;
            list.push(json!({"query": name, "place": place, "at": at}));
        }
    }
    std::fs::write(
        dir.join("queries.json"),
        serde_json::to_string_pretty(&list)?,
    )?;
    println!(
        "wrote 2 crags and {} questions to {}",
        list.len(),
        dir.display()
    );
    Ok(())
}

fn read(path: &Path) -> Result<Value> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(serde_json::from_str(&text)?)
}

/// What must agree exactly: everything but the line points.
fn exact(v: &Value) -> Value {
    let mut v = v.clone();
    for c in v["climbs"].as_array_mut().into_iter().flatten() {
        if let Some(line) = c.get_mut("line").and_then(Value::as_object_mut) {
            line.remove("points");
        }
    }
    v
}

fn points(v: &Value) -> Vec<Vec<[f64; 2]>> {
    v["climbs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            c["line"]["points"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|p| {
                    [
                        p[0].as_f64().unwrap_or(f64::NAN),
                        p[1].as_f64().unwrap_or(f64::NAN),
                    ]
                })
                .collect()
        })
        .collect()
}

fn compare(dir: &Path) -> Result<()> {
    let list = read(&dir.join("queries.json"))?;
    let (mut failed, mut matched) = (0, 0);
    let list = list.as_array().context("queries")?;
    for q in list {
        let stem = format!(
            "q-{}.{}",
            q["query"].as_str().unwrap_or("?"),
            q["place"].as_str().unwrap_or("?")
        );
        let native = read(&dir.join(format!("{stem}.native.json")))?;
        let wasm = read(&dir.join(format!("{stem}.wasm.json")))?;
        let mut why = vec![];
        if exact(&native) != exact(&wasm) {
            why.push(format!(
                "answers differ:\n native {}\n wasm   {}",
                exact(&native),
                exact(&wasm)
            ));
        }
        let (a, b) = (points(&native), points(&wasm));
        let worst = a
            .iter()
            .zip(&b)
            .flat_map(|(x, y)| {
                let n = if x.len() == y.len() {
                    0.0
                } else {
                    f64::INFINITY
                };
                x.iter()
                    .zip(y)
                    .map(move |(p, q)| (p[0] - q[0]).abs().max((p[1] - q[1]).abs()).max(n))
            })
            .fold(0.0f64, f64::max);
        if a.len() != b.len() || worst > MAX_POINT_DIFF {
            why.push(format!("line points differ by up to {worst}"));
        }
        if native["status"] == "match" {
            matched += 1;
        }
        if why.is_empty() {
            println!(
                "{stem}: same answer ({}, worst point {worst:.1e})",
                native["status"]
            );
        } else {
            failed += 1;
            println!("{stem}: {}", why.join("; "));
        }
    }
    if matched == 0 {
        bail!("no question matched: the check proves nothing");
    }
    if failed > 0 {
        bail!("{failed} of {} answers differ", list.len());
    }
    println!("all {} answers agree ({matched} matches)", list.len());
    Ok(())
}
