//! The server's integration tests, one test binary with a module per area, so
//! the crate and its dependencies link once rather than once per file. Each
//! module drives the real routes in process: the identify API, the desk, the
//! web app (`web`), invites, kept photos, offline bundles and the rest.
//!
//! Run one area with `cargo test -p climbid-engine-server --test integration desk::`.

mod coach;
mod coverage;
mod desk;
mod email_link;
mod extract_module;
mod health;
mod invites;
mod kept;
mod offline;
mod pack_update;
mod phone_features;
mod pieces;
mod serve;
mod trace;
mod waitlist;
mod web;
