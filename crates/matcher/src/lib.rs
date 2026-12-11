//! The matcher: which reference photo a new photo shows, and its route lines carried
//! onto it.
//!
//! How it fits together, step by step: `docs/how-it-works.md`.
//!
//! Without the default `native` feature (photo files, the annotations database,
//! evaluation, the command line) the rest builds for the browser, which runs
//! [`identify::identify`] on a downloaded crag (issue 167).

pub mod answer;
pub mod canonical;
pub mod descriptors;
#[cfg(feature = "native")]
pub mod eval;
#[cfg(feature = "native")]
pub mod eval_identify;
pub mod face_check;
pub mod features;
pub mod homography;
pub mod identify;
pub mod matcher;
pub mod offline;
#[cfg(feature = "native")]
pub mod trace;
pub mod transfer;

/// `XFeat` extraction lives in its own crate so it can also build for the browser.
pub use climbid_engine_extract::xfeat;

pub use features::WORK_SIZE;
pub use homography::Warp;

/// Loads the models so the first identification doesn't pay for it.
pub fn warm_up() -> anyhow::Result<()> {
    xfeat::warm_up()
}

/// Helpers for other crates' tests.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod testing {
    pub use crate::features::tests_support::texture;
}
