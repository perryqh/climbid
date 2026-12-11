//! The route-line geometry of `climbid-engine-lines` for the browser (issue 166).
//!
//! Built with `scripts/build_lines_wasm.sh` into `crates/server/web/app/` (the
//! module and its glue are checked in; CI rebuilds them and fails if they
//! differ). The web app loads it through `web/app/lines.js`. It is a separate,
//! small (about 480 KB) module so pages that only handle lines don't load the
//! extraction model. It also outlines the desk's rock pieces (issue 183) and
//! holds the climb catalogue Field Mode and Coverage list from (issue 181)
//! and the desk's save checks (issue 182).
//!
//! The desk's Follow tool builds an [`EdgeMap`] from the photo's pixels in a
//! worker (`web/app/trace-worker.js`, issue 165) and traces each new segment
//! there, so it needn't ask the server.
//!
//! Numbers cross as flat arrays, which wasm-bindgen passes without extra
//! dependencies: points as `[x0, y0, x1, y1, ...]`.

mod carry_picks;
mod catalog;
mod checker;
mod edge_map;
mod editable;
mod exif;
mod rock_pieces;
mod share_scene;

pub use carry_picks::{CarryPicks, carry_max_picks, carry_min_picks};
pub use catalog::{Catalog, metres};
pub use checker::Checker;
pub use edge_map::EdgeMap;
pub use editable::editable;
pub use exif::exif;
pub use rock_pieces::RockPieces;
pub use share_scene::ShareScene;

/// JSON for the answers that cross as strings; `null` if it can't be written.
fn json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}
