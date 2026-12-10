//! Compares Rust `XFeat` output with the Python reference (`scripts/xfeat_reference.py`)
//! on the same prepared gray tensor.
//! `cargo run --release -p climbid-engine-matcher --example xfeat_parity -- <prefix>`
//! reads `<prefix>.gray.f32` and `<prefix>.ref.json`.
fn main() -> anyhow::Result<()> {
    let prefix = std::env::args().nth(1).expect("prefix");
    let r: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(format!("{prefix}.ref.json"))?)?;
    let (h, w) = (
        r["h"].as_u64().unwrap() as usize,
        r["w"].as_u64().unwrap() as usize,
    );
    let bytes = std::fs::read(format!("{prefix}.gray.f32"))?;
    let data: Vec<f32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    let t = std::time::Instant::now();
    let f = climbid_engine_matcher::xfeat::detect_on_gray(h, w, data)?;
    println!(
        "rust: {} keypoints in {:?}; python: {}",
        f.len(),
        t.elapsed(),
        r["n"]
    );
    let kp = r["kpts"].as_array().unwrap();
    let mut same = 0;
    for (i, k) in kp.iter().enumerate().take(200) {
        let (x, y) = (k[0].as_f64().unwrap(), k[1].as_f64().unwrap());
        if f.get(i).is_some_and(|g| {
            (g.pt[0] * w as f64 - x).abs() < 0.5 && (g.pt[1] * h as f64 - y).abs() < 0.5
        }) {
            same += 1;
        }
    }
    println!("top-200 keypoints in the same order: {same}/200");
    let found = kp
        .iter()
        .filter(|k| {
            let (x, y) = (k[0].as_f64().unwrap(), k[1].as_f64().unwrap());
            f.iter().any(|g| {
                (g.pt[0] * w as f64 - x).abs() < 0.5 && (g.pt[1] * h as f64 - y).abs() < 0.5
            })
        })
        .count();
    println!("python's top-200 keypoints found in rust's output: {found}/200");
    let sc: Vec<f64> = r["scores"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    let max_sc = (0..20)
        .map(|i| (f64::from(f[i].score) - sc[i]).abs())
        .fold(0.0, f64::max);
    println!("max score diff (top 20): {max_sc:.2e}");
    let d = r["desc"].as_array().unwrap();
    let min_cos = (0..20)
        .map(|i| {
            d[i].as_array()
                .unwrap()
                .iter()
                .zip(&f[i].desc)
                .map(|(a, b)| a.as_f64().unwrap() * f64::from(*b))
                .sum::<f64>()
        })
        .fold(1.0, f64::min);
    println!("min descriptor cosine vs python (top 20): {min_cos:.5}");
    Ok(())
}
