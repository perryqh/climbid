//! Desk lines that follow the rock: `POST /desk/api/photos/{id}/trace` routes
//! one segment between two taps along the strongest crack or edge nearby
//! (`climbid_engine_matcher::trace`).
//!
//! Building a photo's edge map decodes the full photo (about a second and 40 MB
//! on the Droplet), so maps are kept for the few photos being drawn on, and only
//! one is built at a time. Each segment after that takes a few milliseconds.
//!
//! The desk traces in the browser first (`web/app/trace-worker.js` running the
//! same code from `lines.wasm`, issue 165), so this route is the fallback for a
//! browser that can't: no workers or WebAssembly, or too slow to build the map.

use crate::desk::{ApiError, Scope, State, crags};
use axum::extract::{Extension, Json, Path as UrlPath, State as AxState};
use climbid_engine_matcher::trace::{self as rock, EdgeMap};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// Edge maps kept, newest used first. About 2 MB each.
pub const CACHED_MAPS: usize = 4;

#[derive(Deserialize)]
pub struct TraceIn {
    /// The segment's start and end, as 0-1 fractions of the upright photo.
    from: [f64; 2],
    to: [f64; 2],
}

#[derive(Serialize, Debug)]
pub struct TraceOut {
    /// From `from` to `to` inclusive, ends exactly as sent.
    points: Vec<[f64; 2]>,
    /// False when nothing worth following lay between the taps, and the segment
    /// stays straight (`points` is then just the two ends).
    followed: bool,
}

/// A photo file as it is now: a replaced file gets a new map.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Key {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

impl Key {
    fn of(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        Ok(Self {
            path: path.to_owned(),
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

/// The most recently used edge maps, newest first.
#[derive(Default)]
pub struct EdgeCache {
    maps: Mutex<VecDeque<(Key, Arc<EdgeMap>)>>,
    /// Held while a map is built, so two taps on a new photo (or two photos at
    /// once) don't decode in parallel on a small server.
    building: Mutex<()>,
    built: std::sync::atomic::AtomicUsize,
}

impl EdgeCache {
    fn get(&self, key: &Key) -> Option<Arc<EdgeMap>> {
        let mut maps = self
            .maps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let at = maps.iter().position(|(k, _)| k == key)?;
        let hit = maps.remove(at).expect("position is in range");
        let map = hit.1.clone();
        maps.push_front(hit);
        Some(map)
    }

    /// The photo's edge map, from the cache or built now (blocking).
    pub fn map(&self, path: &Path) -> anyhow::Result<Arc<EdgeMap>> {
        let key = Key::of(path)?;
        if let Some(m) = self.get(&key) {
            return Ok(m);
        }
        let _one = self
            .building
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Another request may have built it while this one waited.
        if let Some(m) = self.get(&key) {
            return Ok(m);
        }
        let map = Arc::new(rock::load(path)?);
        self.built
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut maps = self
            .maps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        maps.push_front((key, map.clone()));
        maps.truncate(CACHED_MAPS);
        Ok(map)
    }

    /// How many maps were built (not served from the cache), for tests.
    pub fn built(&self) -> usize {
        self.built.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// The server's one cache: a desk is one per process.
pub fn cache() -> &'static EdgeCache {
    static CACHE: OnceLock<EdgeCache> = OnceLock::new();
    CACHE.get_or_init(EdgeCache::default)
}

fn check_point(name: &str, p: [f64; 2]) -> Result<(), ApiError> {
    if p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) {
        Ok(())
    } else {
        Err(ApiError::unprocessable(format!(
            "{name} must be two numbers from 0 to 1"
        )))
    }
}

pub async fn trace_segment(
    AxState(st): AxState<Arc<State>>,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<TraceIn>,
) -> Result<Json<TraceOut>, ApiError> {
    check_point("from", body.from)?;
    check_point("to", body.to)?;
    let entry = st.entry_in(&id, &crags(scope))?;
    let t = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        Ok(cache().map(&entry.path)?.trace(body.from, body.to))
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|e| ApiError::internal(format!("{e:#}")))?;
    Ok(Json(TraceOut {
        points: t.points,
        followed: t.followed,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GrayImage, Luma};

    /// Crack centre x (upright pixels) at upright height y.
    fn crack_x(y: f64) -> f64 {
        150.0 + 30.0 * (y / 45.0).sin()
    }

    /// An upright 300 x 400 photo of plain rock with a wavy vertical crack, stored
    /// sideways (orientation 6) the way the Pixel stores some photos.
    fn sideways_crack_photo() -> Vec<u8> {
        let upright = GrayImage::from_fn(300, 400, |x, y| {
            let n = ((x * 7 + y * 13) % 11) as u8;
            if (f64::from(x) + 0.5 - crack_x(f64::from(y) + 0.5)).abs() <= 2.0 {
                Luma([30 + n])
            } else {
                Luma([125 + n])
            }
        });
        // Orientation 6 means "rotate 90 degrees clockwise to view", so store the
        // upright picture turned 90 degrees anticlockwise.
        let stored = image::imageops::rotate270(&upright);
        let mut plain = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut plain, 92)
            .encode_image(&image::DynamicImage::ImageLuma8(stored).to_rgb8())
            .unwrap();
        climbid_engine_topo::photo::testing::with_orientation(&plain, 6)
    }

    #[allow(dead_code)] // the unit tests here use only some of it
    struct Fixture {
        _dir: tempfile::TempDir,
        state: Arc<State>,
        photo: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("field");
        std::fs::create_dir_all(photos.join("files/photos")).unwrap();
        let photo = photos.join("files/photos/crack_1.jpg");
        std::fs::write(&photo, sideways_crack_photo()).unwrap();
        std::fs::write(
            photos.join("files/photos/blank_1.jpg"),
            climbid_engine_topo::photo::testing::jpeg(60, 40, None),
        )
        .unwrap();
        std::fs::write(
            photos.join("inventory.json"),
            r#"{"photos": [
                {"localPath": "files/photos/crack_1.jpg", "capturedAt": "2026-12-02T16:19:23Z", "targets": []},
                {"localPath": "files/photos/blank_1.jpg", "capturedAt": "2026-12-02T16:20:23Z", "targets": []}]}"#,
        )
        .unwrap();
        let state =
            Arc::new(State::load(&photos, &dir.path().join("annotations.db"), None).unwrap());
        Fixture {
            _dir: dir,
            state,
            photo,
        }
    }

    #[test]
    fn maps_are_built_once_per_photo_and_rebuilt_when_the_file_changes() {
        let f = fixture();
        let cache = EdgeCache::default();
        let a = cache.map(&f.photo).unwrap();
        let b = cache.map(&f.photo).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(cache.built(), 1);
        // A replaced file (new size) gets a new map.
        std::fs::write(
            &f.photo,
            climbid_engine_topo::photo::testing::jpeg(50, 30, None),
        )
        .unwrap();
        let c = cache.map(&f.photo).unwrap();
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!(c.size(), (50, 30));
        assert_eq!(cache.built(), 2);
    }

    #[test]
    fn the_cache_keeps_only_the_most_recently_used_maps() {
        let dir = tempfile::tempdir().unwrap();
        let cache = EdgeCache::default();
        let paths: Vec<PathBuf> = (0..=CACHED_MAPS)
            .map(|i| {
                let p = dir.path().join(format!("p{i}.jpg"));
                std::fs::write(
                    &p,
                    climbid_engine_topo::photo::testing::jpeg(20 + i as u32, 20, None),
                )
                .unwrap();
                p
            })
            .collect();
        for p in &paths[..CACHED_MAPS] {
            cache.map(p).unwrap();
        }
        // Using the oldest again makes it the newest, so adding one more drops p1.
        cache.map(&paths[0]).unwrap();
        cache.map(&paths[CACHED_MAPS]).unwrap();
        assert_eq!(cache.built(), CACHED_MAPS + 1);
        cache.map(&paths[0]).unwrap();
        assert_eq!(cache.built(), CACHED_MAPS + 1, "p0 was kept");
        cache.map(&paths[1]).unwrap();
        assert_eq!(cache.built(), CACHED_MAPS + 2, "p1 was dropped and rebuilt");
        assert!(cache.maps.lock().unwrap().len() <= CACHED_MAPS);
    }

    #[test]
    fn a_missing_or_broken_photo_is_an_error_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let cache = EdgeCache::default();
        assert!(cache.map(&dir.path().join("gone.jpg")).is_err());
        let broken = dir.path().join("broken.jpg");
        std::fs::write(&broken, b"not a jpeg").unwrap();
        assert!(cache.map(&broken).is_err());
        assert_eq!(cache.built(), 0);
    }
}
