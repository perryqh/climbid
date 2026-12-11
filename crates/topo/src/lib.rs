//! Route-line annotations on climbid-engine reference photos.
//!
//! - [`format`]: the `climbid-engine/topo@1` sidecar types.
//! - [`geo`]: distance between two GPS fixes.
//! - [`photo`]: upright size, hash and GPS read from a photo file.
//! - [`pack`]: climb lookup in a climbid-data `pack.db`.
//! - [`validate`]: checks a sidecar alone, against its photo, and against a pack.
//! - [`check`]: validates every sidecar in a folder.
//! - [`folder`]: a folder of field photos.
//! - [`db`]: the one database file and its users table.
//! - [`store`]: the annotations database (sidecars, history, desk names, areas, trash).
//!
//! Only [`format`] and [`geo`] build without the default `native` feature, for the
//! browser.

#[cfg(feature = "native")]
pub mod check;
#[cfg(feature = "native")]
pub mod db;
#[cfg(feature = "native")]
pub mod folder;
pub mod format;
pub mod geo;
#[cfg(feature = "native")]
pub mod pack;
#[cfg(feature = "native")]
pub mod photo;
#[cfg(feature = "native")]
pub mod store;
#[cfg(feature = "native")]
pub mod validate;
