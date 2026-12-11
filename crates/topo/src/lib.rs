//! Route-line annotations on climbid-engine reference photos.
//!
//! - [`format`]: the `climbid-engine/topo@1` sidecar types.
//! - [`geo`]: distance between two GPS fixes.
//! - [`exif`]: orientation, place and time from a photo's EXIF.
//! - [`photo`]: upright size, hash and GPS read from a photo file.
//! - [`pack`]: climb lookup in a climbid-data `pack.db`.
//! - [`validate`]: checks a sidecar alone, against its photo, and against a pack.
//! - [`check`]: validates every sidecar in a folder.
//! - [`folder`]: a folder of field photos.
//! - [`db`]: the one database file and its users table.
//! - [`store`]: the annotations database (sidecars, history, desk names, areas, trash).
//!
//! Without the default `native` feature (for the browser) [`check`], [`db`],
//! [`folder`] and [`store`] are left out, and [`pack`], [`photo`] and
//! [`validate`] lose their file and SQLite parts.

#[cfg(feature = "native")]
pub mod check;
#[cfg(feature = "native")]
pub mod db;
pub mod exif;
#[cfg(feature = "native")]
pub mod folder;
pub mod format;
pub mod geo;
pub mod pack;
pub mod photo;
#[cfg(feature = "native")]
pub mod store;
pub mod validate;
