//! Test fixtures, shared by the unit tests here and the integration tests in
//! `tests/`. Built only for tests (`cfg(test)` or the `testing` feature).

pub mod assets;
pub mod coach;
pub mod db;
pub mod health;
pub mod http;
pub mod photos;
pub mod wait;

pub use wait::{settled, wait_until};
