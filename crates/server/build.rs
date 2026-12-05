//! Stamps the commit and build time the CI build passes in, so the running
//! server can say which version it is (`/v1/health`, the health page). Local
//! builds without them say `dev`. No git call: the release build runs in a
//! container with a read-only checkout, and the value must not depend on it.
fn main() {
    for var in ["CLIMBID_COMMIT", "CLIMBID_BUILD_UNIX"] {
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
}
