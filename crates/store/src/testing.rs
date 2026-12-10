//! Test-only helpers, for this crate's tests and the server's
//! (`--features testing`). Never in a release build.

/// A super admin (the first editor) in the tests' accounts.
pub const PERRY: &str = "perry@example.com";
/// A crag admin: edits, can't manage people.
pub const CRAG: &str = "crag@example.com";
/// A regular user: identify only.
pub const FRIEND: &str = "friend@example.com";
