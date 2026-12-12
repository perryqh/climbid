//! Writes the data the end-to-end browser test starts the real server on
//! (`crates/server/web/tests/e2e/real_server.cjs`): two reference photos of
//! synthetic rock, a photo of the first one to identify, a different photo to
//! take in Field Mode, and the test climb pack. No real photos or data.
//!
//! ```text
//! cargo run -p climbid-engine-server --features testing --example e2e_fixture -- <dir>
//! ```

use anyhow::{Context, Result};
use climbid_engine_server::testing::photos::jpeg;
use std::fs;
use std::path::PathBuf;

fn main() -> Result<()> {
    let dir = PathBuf::from(
        std::env::args()
            .nth(1)
            .context("usage: e2e_fixture <empty folder>")?,
    );
    let photos = dir.join("photos");
    fs::create_dir_all(&photos).with_context(|| format!("creating {}", photos.display()))?;
    fs::write(photos.join("wall.jpg"), jpeg(7))?;
    fs::write(photos.join("other.jpg"), jpeg(99))?;
    // The same rock as wall.jpg, as a climber's photo of it.
    fs::write(dir.join("identify.jpg"), jpeg(7))?;
    // Rock no reference photo shows, for Field Mode to add.
    fs::write(dir.join("capture.jpg"), jpeg(31))?;
    climbid_engine_topo::pack::testing::write(&dir.join("pack.db"));
    println!("{}", dir.display());
    Ok(())
}
