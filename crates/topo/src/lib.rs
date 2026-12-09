//! Route-line annotations on climbid-engine reference photos.
//!
//! - [`format`]: the `climbid-engine/topo@1` sidecar types.
//! - [`photo`]: upright size, hash and GPS read from a photo file.
//! - [`pack`]: climb lookup in a climbid-data `pack.db`.
//! - [`validate`]: checks a sidecar alone, against its photo, and against a pack.
//! - [`check`]: validates every sidecar in a folder.
//! - [`folder`]: a folder of field photos.
//! - [`db`]: the one database file and its users table.
//! - [`store`]: the annotations database (sidecars, history, desk names, areas, trash).

pub mod check;
pub mod db;
pub mod folder;
pub mod format;
pub mod pack;
pub mod photo;
pub mod store;
pub mod validate;
