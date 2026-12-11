//! Identify and background work slots, and the background jobs that use them.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The identify slots, shared with background work (index rebuilds, canonical
/// lines). Background work gives way: it takes a slot only while no identify is
/// waiting for one, so a climber at the wall is answered first.
#[derive(Clone)]
pub(crate) struct Slots {
    pub(crate) sem: Arc<Semaphore>,
    /// Identify requests waiting for a slot right now.
    waiting: Arc<AtomicUsize>,
}

/// How often background work looks again while an identify is waiting.
const YIELD_EVERY: Duration = Duration::from_millis(20);

impl Slots {
    pub(crate) fn new(n: usize) -> Self {
        Self {
            sem: Arc::new(Semaphore::new(n.max(1))),
            waiting: Arc::default(),
        }
    }

    /// A slot for background work, once no identify is waiting. None only if
    /// the semaphore was closed.
    pub(crate) async fn background(&self) -> Option<OwnedSemaphorePermit> {
        loop {
            let permit = self.sem.clone().acquire_owned().await.ok()?;
            if self.waiting.load(Ordering::SeqCst) == 0 {
                return Some(permit);
            }
            // The semaphore is fair: the waiting identify gets this slot.
            drop(permit);
            tokio::time::sleep(YIELD_EVERY).await;
        }
    }

    /// A slot for an identification, waiting up to `wait` for one. None: still
    /// busy after that.
    pub(crate) async fn identify(&self, wait: Duration) -> Option<OwnedSemaphorePermit> {
        struct Waiting<'a>(&'a AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        if let Ok(p) = self.sem.clone().try_acquire_owned() {
            return Some(p);
        }
        if wait.is_zero() {
            return None;
        }
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let _waiting = Waiting(&self.waiting);
        tokio::time::timeout(wait, self.sem.clone().acquire_owned())
            .await
            .ok()?
            .ok()
    }

    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        self.waiting.load(Ordering::SeqCst)
    }
}

/// Jobs a request starts and doesn't wait for: index rebuilds after a desk save,
/// canonical lines spreading to other photos, guessed lines on a new capture.
/// Counted while they run, so tests wait until every one has finished instead
/// of sleeping and hoping it was long enough.
#[derive(Clone, Default)]
pub(crate) struct Background(Arc<AtomicUsize>);

/// Counts a job as finished when dropped, so a job that panics still counts.
struct Finished(Arc<AtomicUsize>);

impl Drop for Finished {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Background {
    fn start(&self) -> Finished {
        self.0.fetch_add(1, Ordering::SeqCst);
        Finished(self.0.clone())
    }

    /// Runs `job` on the runtime, counted until it ends. Its result is dropped.
    pub(crate) fn spawn<F>(&self, job: F)
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let finished = self.start();
        tokio::spawn(async move {
            let _finished = finished;
            job.await;
        });
    }

    /// Runs `job` on the blocking pool, counted until it ends.
    pub(crate) fn spawn_blocking(&self, job: impl FnOnce() + Send + 'static) {
        let finished = self.start();
        tokio::task::spawn_blocking(move || {
            let _finished = finished;
            job();
        });
    }

    /// Jobs still running.
    pub(crate) fn running(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Paused time: each sleep below returns only once every other task is idle,
    // so the order the tasks queue in is fixed, however loaded the machine.
    #[tokio::test(start_paused = true)]
    async fn background_work_gives_way_to_a_waiting_identify() {
        let slots = Slots::new(1);
        let held = slots.sem.clone().try_acquire_owned().unwrap();
        let order: Arc<std::sync::Mutex<Vec<&str>>> = Arc::default();
        // Background work queues for the slot first...
        let bg = {
            let (slots, order) = (slots.clone(), order.clone());
            tokio::spawn(async move {
                let _p = slots.background().await.unwrap();
                order.lock().unwrap().push("background");
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        // ...then an identify arrives and waits too.
        let id = {
            let (slots, order) = (slots.clone(), order.clone());
            tokio::spawn(async move {
                let p = slots.identify(Duration::from_secs(5)).await;
                assert!(p.is_some(), "identify got no slot");
                order.lock().unwrap().push("identify");
                tokio::time::sleep(Duration::from_millis(50)).await;
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(held);
        id.await.unwrap();
        bg.await.unwrap();
        assert_eq!(*order.lock().unwrap(), ["identify", "background"]);
    }

    #[tokio::test]
    async fn background_work_takes_a_free_slot_straight_away() {
        let slots = Slots::new(1);
        let p = tokio::time::timeout(Duration::from_secs(1), slots.background()).await;
        assert!(matches!(p, Ok(Some(_))));
    }
}
