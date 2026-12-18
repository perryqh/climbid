//! What the `ClimbID` server keeps, with no HTTP in it: the server's routes call
//! these stores, and so does the command line.
//!
//! - [`accounts`]: invited people, their roles and their sessions.
//! - [`invites`]: invite links.
//! - [`email_links`]: sign-in links sent by email.
//! - [`waitlist`]: the waiting list and crag admin requests.
//! - [`digest`]: each crag admin's daily digest choice.
//! - [`reports`]: problem reports from climbers.
//! - [`suggestions`]: lines suggested by climbers.
//! - [`metrics`]: identify counters by hour.
//! - [`capture`]: reference photos uploaded from the web capture page.
//! - [`coaching`]: what paid photo coaching answered and cost, for its caps.
//! - [`storage`]: the free-space floor for uploads, and photo retention.
//! - [`archive`]: moves every reference photo and its records aside, and back.
//! - [`merge`]: merges the older separate database files into the one database.
//! - [`clock`]: the wall clock, in one place.
//!
//! Everything in SQLite lives in one database file (`climbid.db`), whose
//! `users` table the others refer to.

pub mod accounts;
pub mod archive;
pub mod capture;
pub mod clock;
pub mod coaching;
pub mod digest;
pub mod email_links;
pub mod invites;
pub mod merge;
pub mod metrics;
pub mod reports;
pub mod storage;
pub mod suggestions;
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod testing;
pub mod waitlist;
