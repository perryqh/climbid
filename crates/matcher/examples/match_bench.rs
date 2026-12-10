//! Times feature extraction and matching on a folder of images, and records each
//! pair's tentative matches and photo-wide inliers to a JSON file, so two builds can
//! be compared: `cargo run --release --example match_bench -- <dir> <out.json>`.
use climbid_engine_matcher::matcher::{Extracted, match_pair};
use climbid_engine_matcher::transfer::{PairGeometry, Params};
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let dir = std::path::Path::new(&args[1]);
    let mut paths: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "png" || x == "jpg"))
        .collect();
    paths.sort();
    let t = Instant::now();
    let feats: Vec<Extracted> = paths
        .iter()
        .map(|p| Extracted::from_path(p))
        .collect::<Result<_, _>>()?;
    eprintln!(
        "extract: {:.0} ms/image ({} images)",
        t.elapsed().as_secs_f64() * 1000.0 / paths.len() as f64,
        paths.len()
    );
    let p = Params::default();
    let mut rows = Vec::new();
    let (mut tm, mut n) = (0.0, 0);
    for (i, a) in feats.iter().enumerate() {
        for (j, b) in feats.iter().enumerate() {
            if i == j {
                continue;
            }
            let t = Instant::now();
            let m = match_pair(a, b);
            tm += t.elapsed().as_secs_f64();
            n += 1;
            let g = PairGeometry::new(a, b, &p);
            let name = |k: usize| paths[k].file_stem().unwrap().to_string_lossy().to_string();
            rows.push(serde_json::json!({
                "a": name(i), "b": name(j), "na": a.len(), "nb": b.len(),
                "matches": m.len(), "inliers": g.global_inliers(),
            }));
        }
    }
    eprintln!(
        "match: {:.1} ms/pair ({n} pairs)",
        tm * 1000.0 / f64::from(n)
    );
    std::fs::write(&args[2], serde_json::to_string_pretty(&rows)?)?;
    Ok(())
}
