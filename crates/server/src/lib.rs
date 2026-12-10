//! The identify API and the web app at climbid.app, served by `climbid-engine serve`.
//!
//! - [`serve`]: the server, the identify API (`POST /v1/identify`) and the router.
//! - [`web`]: the web app pages and their routes (`web/app/`).
//! - [`auth`]: Google sign-in, sessions, accounts and roles.
//! - [`invites`]: invite links.
//! - [`kept`]: keeping a photo Identify couldn't place, when the climber says yes afterwards.
//! - [`email_link`]: sign-in by emailed link.
//! - [`admin`]: the people page for super admins.
//! - [`desk`]: drawing route lines on reference photos (`web/desk.*`).
//! - [`capture`]: reference photos uploaded from the web capture page.
//! - [`clock`]: the wall clock, in one place.
//! - [`suggest`]: lines suggested by everyone, and canonical lines.
//! - [`prefill`]: guessed lines on new reference photos, from matching ones.
//! - [`reports`]: problem reports from climbers.
//! - [`waitlist`]: the waiting list and crag admin requests.
//! - [`digest`]: the daily email to crag admins.
//! - [`limit`]: rate limits.
//! - [`merge`]: merges the older separate database files into the one database.
//! - [`health`]: identify counters and the health page for super admins.
//! - [`coverage`]: which walls have reference photos and lines.
//! - [`storage`]: the free-space floor for uploads, and photo retention.
//! - [`trace`]: desk lines that follow cracks and edges between two taps.
//! - [`pieces`]: rock pieces from the nightly model run, for the desk's rock mask.

pub mod admin;
pub mod auth;
pub mod capture;
pub mod clock;
pub mod coverage;
pub mod desk;
pub mod digest;
pub mod email_link;
pub mod health;
pub mod invites;
pub mod kept;
pub mod limit;
pub mod merge;
pub mod pieces;
pub mod prefill;
pub mod reports;
pub mod serve;
pub mod storage;
pub mod suggest;
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod testing;
pub mod trace;
pub mod waitlist;
pub mod web;

/// The commit this binary was built from (the CI build stamps it; `dev` otherwise).
pub const BUILD_COMMIT: &str = env!("CLIMBID_COMMIT_STAMP");

/// When this binary was built, in Unix seconds (0 for local builds).
pub const BUILD_UNIX: i64 = match i64::from_str_radix(env!("CLIMBID_BUILD_UNIX_STAMP"), 10) {
    Ok(v) => v,
    Err(_) => 0,
};

/// The first 12 characters of [`BUILD_COMMIT`], as `/v1/health` shows it.
pub fn short_commit() -> &'static str {
    &BUILD_COMMIT[..BUILD_COMMIT.len().min(12)]
}
