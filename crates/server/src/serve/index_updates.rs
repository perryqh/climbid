//! Keeping the live index in step with desk saves and deletes.

use super::slots::{Background, Slots};
use climbid_engine_matcher::identify::Index;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

/// Each photo's newest change to the live index, a save or a delete, numbered in
/// order. A rebuild lands only if its save is still the photo's newest change when
/// it finishes, so a slow rebuild of older lines never overwrites newer ones, and a
/// deleted photo never comes back. Deleted photos are also left out of identify
/// straight away, before the index itself drops them.
#[derive(Default)]
pub(crate) struct Changes {
    next: AtomicU64,
    /// Photo id -> (number of its newest change, whether that change is a delete).
    latest: std::sync::Mutex<std::collections::HashMap<String, (u64, bool)>>,
}

impl Changes {
    pub(super) fn record(&self, id: &str, deleted: bool) -> u64 {
        let n = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        self.lock().insert(id.to_string(), (n, deleted));
        n
    }

    fn is_latest(&self, id: &str, n: u64) -> bool {
        self.lock().get(id).is_some_and(|&(m, _)| m == n)
    }

    /// Photos deleted since their last save: identify skips them.
    pub(crate) fn deleted(&self) -> Vec<String> {
        self.lock()
            .iter()
            .filter(|(_, (_, d))| *d)
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(super) fn lock(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, (u64, bool)>> {
        self.latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The desk's hooks into `index`. The save hook rebuilds one reference in the
/// background and swaps it in, if no newer save or delete of that photo came
/// since (see [`Changes`]). It takes an identify slot first, so a feature
/// extraction never runs alongside an identification on the small server, and
/// gives way to identifications waiting. The remove hook hides the photo from
/// identify at once and drops it from the index in the background.
///
/// Neither hook waits for the index lock on the caller's thread: an identify can
/// hold its read lock for seconds, and the caller may be one of the server's few
/// request threads.
pub(crate) fn index_updater(
    index: Arc<RwLock<Index>>,
    slots: Slots,
    changes: Arc<Changes>,
    background: Background,
    cache: PathBuf,
) -> (crate::desk::SaveHook, crate::desk::RemoveHook) {
    let on_remove: crate::desk::RemoveHook = {
        let (index, changes, background) = (index.clone(), changes.clone(), background.clone());
        Arc::new(move |id: String| {
            let n = changes.record(&id, true);
            let (index, changes) = (index.clone(), changes.clone());
            background.spawn_blocking(move || {
                let mut ix = index
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if changes.is_latest(&id, n) && ix.replace(&id, None) {
                    eprintln!("index: removed {id}, deleted ({})", index_summary(&ix));
                }
            });
        })
    };
    let on_save: crate::desk::SaveHook = Arc::new(move |id, photo, sidecar| {
        let n = changes.record(&id, false);
        let (index, slots, cache, changes) =
            (index.clone(), slots.clone(), cache.clone(), changes.clone());
        background.spawn(async move {
            let Some(permit) = slots.background().await else {
                return;
            };
            let done = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                if !changes.is_latest(&id, n) {
                    return; // A newer save or a delete came meanwhile.
                }
                let reference = match climbid_engine_matcher::identify::Reference::load(
                    &id, &photo, sidecar, &cache,
                ) {
                    Ok(r) => r,
                    Err(e) => return eprintln!("index: couldn't load {id}: {e:#}"),
                };
                let kept = reference.is_some();
                let mut ix = index
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !changes.is_latest(&id, n) {
                    return; // Changed again while this was loading.
                }
                if ix.replace(&id, reference) {
                    eprintln!(
                        "index: {} {id} ({})",
                        if kept { "updated" } else { "removed" },
                        index_summary(&ix)
                    );
                }
            })
            .await;
            if let Err(e) = done {
                eprintln!("index: rebuild failed: {e}");
            }
        });
    });
    (on_save, on_remove)
}

/// The index's size for the logs: references, and the memory their features
/// hold, which is what grows toward the unit's memory cap.
pub(crate) fn index_summary(ix: &Index) -> String {
    format!(
        "{} reference photos ({:.1} MB of features)",
        ix.references.len(),
        ix.feature_bytes() as f64 / 1e6
    )
}

/// Compiles the feature model for every input size in the background, as
/// background work (identifications go first), so the first photos after a
/// deploy don't each pay for a compile. Resolves to whether it worked.
pub(crate) fn warm_up(slots: Slots) -> tokio::task::JoinHandle<bool> {
    tokio::spawn(async move {
        let Some(permit) = slots.background().await else {
            return false;
        };
        let started = Instant::now();
        let done = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            climbid_engine_matcher::warm_up()
        })
        .await;
        match done {
            Ok(Ok(())) => {
                eprintln!("matcher: ready in {} ms", started.elapsed().as_millis());
                true
            }
            Ok(Err(e)) => {
                eprintln!("matcher: warm-up failed: {e:#}");
                false
            }
            Err(e) => {
                eprintln!("matcher: warm-up failed: {e}");
                false
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::photos::{AT, jpeg, reference};
    use climbid_engine_topo::format::Sidecar;
    use std::time::Duration;

    #[test]
    fn only_a_photos_newest_change_counts() {
        let c = Changes::default();
        let first = c.record("wall", false);
        let second = c.record("wall", false);
        assert!(!c.is_latest("wall", first), "an older save must not land");
        assert!(c.is_latest("wall", second));
        let other = c.record("other", false);
        assert!(c.is_latest("other", other), "photos are counted apart");
        let left = c.deleted();
        assert!(left.is_empty(), "{left:?}");
        let gone = c.record("wall", true);
        assert!(
            !c.is_latest("wall", second),
            "a delete beats the save before it"
        );
        assert!(c.is_latest("wall", gone));
        assert_eq!(c.deleted(), ["wall"]);
        c.record("wall", false);
        assert!(
            c.deleted().is_empty(),
            "saving it again (a restore) brings it back"
        );
    }

    /// The index updater over one photo on disk, with `slots` identify slots.
    /// An index updater on an empty index, and what a test needs to drive it.
    struct Updater {
        dir: tempfile::TempDir,
        photo: PathBuf,
        index: Arc<RwLock<Index>>,
        slots: Slots,
        changes: Arc<Changes>,
        save: crate::desk::SaveHook,
        remove: crate::desk::RemoveHook,
        background: Background,
    }

    fn updater(slots: usize) -> Updater {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("wall.jpg");
        std::fs::write(&photo, jpeg(7)).unwrap();
        let index = Arc::new(RwLock::new(Index { references: vec![] }));
        let slots = Slots::new(slots);
        let changes = Arc::<Changes>::default();
        let background = Background::default();
        let (save, remove) = index_updater(
            index.clone(),
            slots.clone(),
            changes.clone(),
            background.clone(),
            dir.path().join("cache"),
        );
        Updater {
            dir,
            photo,
            index,
            slots,
            changes,
            save,
            remove,
            background,
        }
    }

    fn sidecar_named(name: &str) -> Sidecar {
        let mut s: Sidecar = serde_json::from_value(serde_json::json!({
            "schema": "climbid-engine/topo@1",
            "photo": {"id": "wall", "width": 480, "height": 640, "gps": AT},
            "lines": [{"climb_uuid": "local:left-crack", "climb_name": "x",
                       "points": [[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]]}],
            "updated_at": "2026-12-03T00:00:00Z"
        }))
        .unwrap();
        s.lines.truncate(1);
        s.lines[0].climb_name = name.into();
        s
    }

    fn names(index: &RwLock<Index>) -> Vec<String> {
        index
            .read()
            .unwrap()
            .references
            .iter()
            .flat_map(|r| r.sidecar.lines.iter().map(|l| l.climb_name.clone()))
            .collect()
    }

    /// Waits (feature extraction is slow in a debug build) until the index holds
    /// `want`, then until every slot is free again, so no rebuild is still running.
    async fn wait_names(index: &RwLock<Index>, background: &Background, want: &[&str]) {
        crate::testing::wait_until("every rebuild to finish", || background.running() == 0).await;
        assert_eq!(names(index), want);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rapid_saves_end_with_the_newest_lines_even_with_two_slots() {
        let Updater {
            dir: _dir,
            photo,
            index,
            slots,
            save,
            background,
            ..
        } = updater(2);
        let held = slots.sem.clone().try_acquire_many_owned(2).unwrap();
        for i in 0..6 {
            save(
                "wall".into(),
                photo.clone(),
                sidecar_named(&format!("Save {i}")),
            );
        }
        drop(held);
        wait_names(&index, &background, &["Save 5"]).await;
    }

    #[tokio::test]
    async fn a_delete_hides_the_photo_from_identify_before_the_index_drops_it() {
        let Updater {
            dir: _dir,
            photo,
            index,
            changes,
            save,
            remove,
            background,
            ..
        } = updater(1);
        save("wall".into(), photo.clone(), sidecar_named("Left Crack"));
        wait_names(&index, &background, &["Left Crack"]).await;
        // Hold the index as a long identify would: the delete must not wait for it.
        let reading = index.read().unwrap();
        let started = Instant::now();
        remove("wall".into());
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "the delete waited for the index"
        );
        assert_eq!(changes.deleted(), ["wall"], "identify skips it from now on");
        drop(reading);
        crate::testing::wait_until("the index to drop the deleted photo", || {
            names(&index).is_empty()
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_save_does_not_wait_for_a_long_identify() {
        let Updater {
            dir: _dir,
            photo,
            index,
            save,
            background,
            ..
        } = updater(1);
        let sidecar = sidecar_named("Left Crack");
        let reading = index.read().unwrap();
        let started = Instant::now();
        save("wall".into(), photo.clone(), sidecar);
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "the save waited for the index: {:?}",
            started.elapsed()
        );
        drop(reading);
        wait_names(&index, &background, &["Left Crack"]).await;
    }

    #[test]
    fn the_index_summary_names_references_and_feature_memory() {
        let empty = Index { references: vec![] };
        assert_eq!(
            index_summary(&empty),
            "0 reference photos (0.0 MB of features)"
        );
        let ix = Index {
            references: vec![reference("wall", 7, None), reference("other", 99, None)],
        };
        let mb = ix.feature_bytes() as f64 / 1e6;
        assert!(ix.feature_bytes() > 0);
        assert_eq!(
            index_summary(&ix),
            format!("2 reference photos ({mb:.1} MB of features)")
        );
    }

    #[tokio::test]
    async fn warm_up_runs_as_background_work_and_gives_the_slot_back() {
        let slots = Slots::new(1);
        let held = slots.sem.clone().try_acquire_owned().unwrap();
        let job = warm_up(slots.clone());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!job.is_finished(), "warm-up ran without a slot");
        drop(held);
        assert!(job.await.unwrap(), "warm-up failed");
        assert_eq!(slots.sem.available_permits(), 1, "the slot is given back");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interleaved_saves_of_several_photos_all_land() {
        let Updater {
            dir,
            index,
            slots,
            save,
            ..
        } = updater(1);
        let held = slots.sem.clone().try_acquire_owned().unwrap();
        let ids = ["wall", "other", "lonely"];
        for (i, id) in ids.iter().enumerate() {
            std::fs::write(dir.path().join(format!("{id}.jpg")), jpeg(7 + i as u64)).unwrap();
        }
        // Each photo saved twice, interleaved, while the slot is busy.
        for round in 0..2 {
            for id in ids {
                let mut sc = sidecar_named(&format!("{id} {round}"));
                sc.photo.id = id.into();
                save(id.into(), dir.path().join(format!("{id}.jpg")), sc);
            }
        }
        drop(held);
        let want = |ix: &RwLock<Index>| {
            let mut n = names(ix);
            n.sort();
            n == ["lonely 1", "other 1", "wall 1"]
        };
        crate::testing::wait_until("all three photos in the index", || want(&index)).await;
    }
}
