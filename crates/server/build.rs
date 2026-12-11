//! Stamps the commit and build time the CI build passes in, so the running
//! server can say which version it is (`/v1/health`, the health page). Local
//! builds without them say `dev`. No git call: the release build runs in a
//! container with a read-only checkout, and the value must not depend on it.
//!
//! Also builds in the browser's extraction module when `CLIMBID_EXTRACT_WASM`
//! names the folder `scripts/build_extract_wasm.sh` wrote it to (its `pkg/`,
//! relative to the workspace root or absolute),
//! so the binary serves it (`extract_module.rs`). Without it the server has no
//! module, and the identify page uploads photos as before.
use std::path::Path;

fn main() {
    for var in [
        "CLIMBID_COMMIT",
        "CLIMBID_BUILD_UNIX",
        "CLIMBID_EXTRACT_WASM",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    let commit = std::env::var("CLIMBID_COMMIT")
        .ok()
        .filter(|c| !c.is_empty() && c.chars().all(|ch| ch.is_ascii_hexdigit()))
        .unwrap_or_else(|| "dev".into());
    let built = std::env::var("CLIMBID_BUILD_UNIX")
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    println!("cargo:rustc-env=CLIMBID_COMMIT_STAMP={commit}");
    println!("cargo:rustc-env=CLIMBID_BUILD_UNIX_STAMP={built}");

    let out =
        Path::new(&std::env::var("OUT_DIR").expect("cargo sets OUT_DIR")).join("extract_module.rs");
    let code = match std::env::var("CLIMBID_EXTRACT_WASM")
        .ok()
        .filter(|d| !d.is_empty())
    {
        Some(dir) => module(Path::new(&dir)),
        None => "None".to_string(),
    };
    std::fs::write(&out, format!("{code}\n")).expect("writing extract_module.rs");
}

/// The `Option<ExtractModule>` expression for the module in `dir`. Panics (a
/// failed build) when the folder is named but incomplete, so CI can't ship a
/// server that silently lacks it.
fn module(dir: &Path) -> String {
    // A relative folder is from the workspace root, where the build is started.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = root
        .join(dir)
        .canonicalize()
        .unwrap_or_else(|e| panic!("CLIMBID_EXTRACT_WASM {}: {e}", dir.display()));
    let file = |name: &str| {
        let p = dir.join(name);
        assert!(
            p.is_file(),
            "CLIMBID_EXTRACT_WASM has no {name}: run scripts/build_extract_wasm.sh"
        );
        println!("cargo:rerun-if-changed={}", p.display());
        p
    };
    let version = std::fs::read_to_string(file("version")).expect("reading version");
    let version = version.trim();
    assert!(
        version.len() == 16 && version.chars().all(|c| c.is_ascii_hexdigit()),
        "CLIMBID_EXTRACT_WASM/version is not 16 hex digits: {version:?}"
    );
    // As Rust string literals, quoted and escaped.
    let js = file("climbid_engine_extract_wasm.js")
        .to_string_lossy()
        .into_owned();
    let wasm = file("climbid_engine_extract_wasm_bg.wasm.gz")
        .to_string_lossy()
        .into_owned();
    format!(
        "Some(ExtractModule {{ version: {version:?}, js: include_bytes!({js:?}), wasm_gz: include_bytes!({wasm:?}) }})"
    )
}
