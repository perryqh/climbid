//! Checks the browser (wasm) build of `XFeat` extraction against this native build
//! on the same photos (issue 144). Run by CI's `wasm` job, or by hand:
//!
//! ```text
//! cargo run --release -p climbid-engine-matcher --features testing --example wasm_parity -- write <dir>
//! node crates/extract-wasm/bench/node_extract.mjs <pkg> <dir>/*.jpg
//! cargo run --release -p climbid-engine-matcher --features testing --example wasm_parity -- compare <dir>/*.jpg
//! ```
//!
//! `pair <query.jpg> <reference.jpg>` matches the query, extracted both ways, against
//! the reference extracted here, and fails unless both reach the same same-rock
//! decision: the verdict check on real photos of one wall.
//!
//! `write` makes synthetic rock photos at each input size; real photos work too.
//! `compare` reads `<photo>.wasm.xfd` beside each photo, extracts the photo here,
//! and fails unless, for every photo:
//! - at least 99% of the native keypoints are found at the same pixel by wasm;
//! - those keypoints' descriptors have cosine similarity at least 0.999 and their
//!   scores differ by at most 0.1% of the larger;
//! - at least 99% of native features are matched to the wasm feature at the same
//!   pixel by the matcher's own mutual-nearest matching.
use anyhow::{Context, Result, bail};
use climbid_engine_extract::wire::{self, Features};
use climbid_engine_matcher::descriptors::DIM;
use climbid_engine_matcher::matcher::{Extracted, match_pair};
use climbid_engine_matcher::transfer::{PairGeometry, Params};
use std::collections::HashMap;
use std::path::Path;

const MIN_KEYPOINTS_FOUND: f64 = 0.99;
const MIN_COSINE: f64 = 0.999;
const MAX_SCORE_DIFF: f64 = 0.001;
const MIN_MATCHED: f64 = 0.99;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("write") if args.len() == 2 => write(Path::new(&args[1])),
        Some("compare") if args.len() > 1 => {
            let mut failed = 0;
            for p in &args[1..] {
                if !compare(Path::new(p))? {
                    failed += 1;
                }
            }
            if failed > 0 {
                bail!("{failed} of {} photos outside tolerance", args.len() - 1);
            }
            println!("all {} photos within tolerance", args.len() - 1);
            Ok(())
        }
        Some("pair") if args.len() == 3 => pair(Path::new(&args[1]), Path::new(&args[2])),
        _ => bail!(
            "usage: wasm_parity write <dir> | compare <photo.jpg>... | pair <query.jpg> <reference.jpg>"
        ),
    }
}

fn native(photo: &Path) -> Result<Features> {
    let bytes = std::fs::read(photo).with_context(|| format!("reading {}", photo.display()))?;
    wire::decode(&climbid_engine_extract::extract_photo(
        &bytes,
        climbid_engine_topo::photo::MAX_PIXELS,
    )?)
}

fn from_wasm(photo: &Path) -> Result<Features> {
    let xfd = format!("{}.wasm.xfd", photo.display());
    wire::decode(&std::fs::read(&xfd).with_context(|| format!("reading {xfd}"))?)
}

fn pair(query: &Path, reference: &Path) -> Result<()> {
    let p = Params::default();
    let r = Extracted::from_wire(native(reference)?);
    let geometry = |q: Features| {
        let q = Extracted::from_wire(q);
        let g = PairGeometry::new(&q, &r, &p);
        (
            match_pair(&q, &r).len(),
            g.global_inliers(),
            g.same_rock(&p),
        )
    };
    let (n, w) = (geometry(native(query)?), geometry(from_wasm(query)?));
    println!(
        "{} vs {}: native {} matches, {} inliers, same rock {}; wasm {} matches, {} inliers, same rock {}",
        query.display(),
        reference.display(),
        n.0,
        n.1,
        n.2,
        w.0,
        w.1,
        w.2
    );
    if n.2 != w.2 {
        bail!("the same-rock decision differs");
    }
    Ok(())
}

fn write(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    for (w, h, seed) in [
        (1600, 1200, 1),
        (1200, 1600, 2),
        (1600, 900, 3),
        (900, 1600, 4),
        (1200, 1200, 5),
        (640, 480, 6),
    ] {
        let img = climbid_engine_matcher::testing::texture(w, h, seed);
        let path = dir.join(format!("rock-{w}x{h}.jpg"));
        img.save(&path)
            .with_context(|| format!("writing {}", path.display()))?;
        println!("{}", path.display());
    }
    Ok(())
}

fn compare(photo: &Path) -> Result<bool> {
    let bytes = std::fs::read(photo).with_context(|| format!("reading {}", photo.display()))?;
    let t = std::time::Instant::now();
    let native = wire::decode(&climbid_engine_extract::extract_photo(
        &bytes,
        climbid_engine_topo::photo::MAX_PIXELS,
    )?)?;
    let native_ms = t.elapsed().as_millis();
    let xfd = format!("{}.wasm.xfd", photo.display());
    let wasm = wire::decode(&std::fs::read(&xfd).with_context(|| format!("reading {xfd}"))?)?;
    if (
        native.width,
        native.height,
        native.content_w,
        native.content_h,
    ) != (wasm.width, wasm.height, wasm.content_w, wasm.content_h)
    {
        println!("{}: sizes differ", photo.display());
        return Ok(false);
    }
    let by_pixel: HashMap<[u16; 2], usize> = wasm
        .pixels
        .iter()
        .enumerate()
        .map(|(i, p)| (*p, i))
        .collect();
    let pairs: Vec<(usize, usize)> = (0..native.len())
        .filter_map(|i| by_pixel.get(&native.pixels[i]).map(|&j| (i, j)))
        .collect();
    let found = pairs.len() as f64 / native.len().max(1) as f64;
    let same_order = (0..native.len().min(wasm.len()).min(200))
        .filter(|&i| native.pixels[i] == wasm.pixels[i])
        .count();
    let min_cos = pairs
        .iter()
        .map(|&(i, j)| cosine(&native, i, &wasm, j))
        .fold(1.0, f64::min);
    let max_score = pairs
        .iter()
        .map(|&(i, j)| {
            let (a, b) = (f64::from(native.scores[i]), f64::from(wasm.scores[j]));
            (a - b).abs() / a.max(b).max(1e-12)
        })
        .fold(0.0, f64::max);
    let (n, w) = (
        Extracted::from_wire(native.clone()),
        Extracted::from_wire(wasm.clone()),
    );
    let matched = match_pair(&n, &w)
        .iter()
        .filter(|m| (m.a[0] - m.b[0]).abs() < 1e-9 && (m.a[1] - m.b[1]).abs() < 1e-9)
        .count() as f64
        / native.len().max(1) as f64;
    let ok = found >= MIN_KEYPOINTS_FOUND
        && min_cos >= MIN_COSINE
        && max_score <= MAX_SCORE_DIFF
        && matched >= MIN_MATCHED;
    println!(
        "{}: {} native / {} wasm features; same pixel {:.2}%; top-200 same order {same_order}/200; \
         min cosine {min_cos:.6}; max score diff {:.4}%; matched to itself {:.2}%; native {native_ms} ms; {}",
        photo.display(),
        native.len(),
        wasm.len(),
        found * 100.0,
        max_score * 100.0,
        matched * 100.0,
        if ok { "ok" } else { "OUTSIDE TOLERANCE" }
    );
    Ok(ok)
}

/// Cosine similarity of the dequantized descriptors `i` of `a` and `j` of `b`.
fn cosine(a: &Features, i: usize, b: &Features, j: usize) -> f64 {
    let row = |f: &Features, k: usize| -> Vec<f64> {
        f.values[k * DIM..(k + 1) * DIM]
            .iter()
            .map(|&v| f64::from(v) * f64::from(f.scales[k]))
            .collect()
    };
    let (x, y) = (row(a, i), row(b, j));
    let dot: f64 = x.iter().zip(&y).map(|(p, q)| p * q).sum();
    let norm = |v: &[f64]| v.iter().map(|p| p * p).sum::<f64>().sqrt().max(1e-12);
    dot / (norm(&x) * norm(&y))
}
