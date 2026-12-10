//! Waiting in tests: for a condition, or for the server's background jobs to finish.
//! Never a fixed sleep: a sleep long enough on a laptop is too short on a loaded CI
//! runner, and needlessly slow everywhere else.

use crate::serve::Server;
use std::time::{Duration, Instant};

/// How long a test waits before failing. Generous, because a debug build on a busy
/// machine can be very slow; a passing test returns as soon as its condition holds.
pub(crate) const DEADLINE: Duration = Duration::from_secs(300);

/// Polls `ok` until it holds, panicking with `what` after [`DEADLINE`].
pub(crate) async fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits until every background job the server started has finished (see
/// [`crate::serve::Background`]). For checking that something did *not* happen.
pub(crate) async fn settled(server: &Server) {
    wait_until("background jobs to finish", || {
        server.background.running() == 0
    })
    .await;
}
