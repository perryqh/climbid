//! Waiting in tests: for a condition, or for the server's background jobs to finish.
//! Never a fixed sleep: a sleep long enough on a laptop is too short on a loaded CI
//! runner, and needlessly slow everywhere else.

use crate::serve::Server;
use std::time::{Duration, Instant};

/// How long a test waits before failing. Generous, because a debug build on a busy
/// machine can be very slow; a passing test returns as soon as its condition holds.
pub const DEADLINE: Duration = Duration::from_secs(300);

/// Polls `ok` until it holds, panicking with `what` after [`DEADLINE`].
pub async fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits until every background job the server started has finished (see
/// [`crate::serve::Background`]). For checking that something did *not* happen.
pub async fn settled(server: &Server) {
    wait_until("background jobs to finish", || {
        server.background.running() == 0
    })
    .await;
}

/// Takes every identify slot, waiting for background work to give them back.
/// Background work queues behind the permit until it is dropped.
pub async fn hold_slots(server: &Server) -> tokio::sync::OwnedSemaphorePermit {
    let n = server.slots.sem.available_permits().max(1) as u32;
    server
        .slots
        .sem
        .clone()
        .acquire_many_owned(n)
        .await
        .unwrap()
}

/// Identify slots free right now.
pub fn free_slots(server: &Server) -> usize {
    server.slots.sem.available_permits()
}

/// Photos deleted since their last save, which identify skips.
pub fn deleted(server: &Server) -> Vec<String> {
    server.changes.deleted()
}
