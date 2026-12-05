//! The identify API and the web app at climbid.app, served by `climbid-engine serve`.
//!
//! - [`serve`]: the server, the identify API (`POST /v1/identify`) and the router.
//! - [`web`]: the web app pages and their routes (`web/app/`).
//! - [`auth`]: Google sign-in, sessions, accounts and roles.
//! - [`invites`]: invite links.
//! - [`email_link`]: sign-in by emailed link.
//! - [`admin`]: the people page for super admins.
//! - [`desk`]: drawing route lines on reference photos (`web/desk.*`).
//! - [`capture`]: reference photos uploaded from the web capture page.
//! - [`suggest`]: lines suggested by everyone, and canonical lines.
//! - [`reports`]: problem reports from climbers.
//! - [`waitlist`]: the waiting list and crag admin requests.
//! - [`digest`]: the daily email to crag admins.
//! - [`limit`]: rate limits.
//! - [`health`]: identify counters and the health page for super admins.
//! - [`coverage`]: which walls have reference photos and lines.
//! - [`storage`]: the free-space floor for uploads, and photo retention.

pub mod admin;
pub mod auth;
pub mod capture;
pub mod coverage;
pub mod desk;
pub mod digest;
pub mod email_link;
pub mod health;
pub mod invites;
pub mod limit;
pub mod reports;
pub mod serve;
pub mod storage;
pub mod suggest;
pub mod waitlist;
pub mod web;
