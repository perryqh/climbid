//! The matcher: which reference photo a new photo shows, and its route lines carried
//! onto it.
//!
//! The server uses the modules below plus the few names re-exported here, and
//! nothing else. Keep it that way: the public repo builds the server against a
//! stand-in crate that provides exactly this surface.

pub mod canonical;
pub mod descriptors;
pub mod eval;
pub mod eval_identify;
pub mod features;
pub mod homography;
pub mod identify;
pub mod matcher;
pub mod trace;
pub mod transfer;
pub mod xfeat;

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
