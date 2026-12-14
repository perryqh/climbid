//! Small thumbnails for the desk's photo list, so photos of one wall can be
//! told apart at a glance. Made on first ask, one at a time (the server has one
//! CPU and identify comes first), and kept in memory: about 8 KB each.
//!
//! One at a time matters for memory too: decoding a 50 MP photo takes a few
//! hundred MB, so two or three at once can push the server past its `MemoryMax`.
//! The turn is held by the decode itself, not by the request, because a browser
//! cancels thumbnail requests freely (a re-rendered list, a search, leaving the
//! page) and a cancelled request mustn't hand its turn on while its decode runs.

use super::{ApiError, Scope, Shared, crags};
use anyhow::Result;
use axum::Extension;
use axum::extract::{Path as UrlPath, State as AxState};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Long side of a thumbnail in pixels: twice the 48 px it's shown at, for sharp screens.
pub const THUMB_SIZE: u32 = 96;
const QUALITY: u8 = 70;

/// Thumbnails by photo id, each with the file size and time it was made from,
/// so a photo replaced under the same id gets a new one.
pub struct Thumbs {
    made: Mutex<HashMap<String, Kept>>,
    one_at_a_time: Arc<Semaphore>,
}

type Stamp = (u64, Option<SystemTime>);
/// A thumbnail and the stamp of the file it was made from.
type Kept = (Stamp, Arc<Vec<u8>>);

impl Default for Thumbs {
    fn default() -> Self {
        Self::new()
    }
}

impl Thumbs {
    pub fn new() -> Self {
        Self {
            made: Mutex::default(),
            one_at_a_time: Arc::new(Semaphore::new(1)),
        }
    }

    fn kept(&self, id: &str, stamp: Stamp) -> Option<Arc<Vec<u8>>> {
        let made = self
            .made
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        made.get(id)
            .filter(|(s, _)| *s == stamp)
            .map(|(_, b)| b.clone())
    }

    /// The thumbnail of the photo at `path`, made now if not kept.
    pub async fn get(&self, id: &str, path: &Path) -> Result<Arc<Vec<u8>>> {
        let stamp = stamp(path)?;
        if let Some(b) = self.kept(id, stamp) {
            return Ok(b);
        }
        let turn = self.one_at_a_time.clone().acquire_owned().await?;
        // Another request may have made it while this one waited.
        if let Some(b) = self.kept(id, stamp) {
            return Ok(b);
        }
        let file = path.to_path_buf();
        let bytes = Arc::new(holding(turn, move || thumbnail(&file)).await??);
        self.made
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id.to_owned(), (stamp, bytes.clone()));
        Ok(bytes)
    }
}

/// Runs `job` on the blocking pool with `turn` held until the job ends, even if
/// the caller stops waiting for it.
async fn holding<T: Send + 'static>(
    turn: OwnedSemaphorePermit,
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
    Ok(tokio::task::spawn_blocking(move || {
        let _turn = turn;
        job()
    })
    .await?)
}

fn stamp(path: &Path) -> Result<Stamp> {
    let meta = std::fs::metadata(path)?;
    Ok((meta.len(), meta.modified().ok()))
}

/// The photo upright (EXIF orientation applied), its long side [`THUMB_SIZE`], as a JPEG.
pub fn thumbnail(path: &Path) -> Result<Vec<u8>> {
    let img =
        climbid_engine_matcher::features::load_upright(path)?.thumbnail(THUMB_SIZE, THUMB_SIZE);
    let mut out = Vec::new();
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, QUALITY);
    img.to_rgb8().write_with_encoder(enc)?;
    Ok(out)
}

/// `GET api/photos/{id}/thumb`: a small JPEG of the photo, in the editor's crags.
pub(super) async fn photo_thumb(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Response, ApiError> {
    let entry = st.entry_in(&id, &crags(scope))?;
    let bytes = st
        .thumbs
        .get(&id, &entry.path)
        .await
        .map_err(ApiError::internal)?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "max-age=3600"),
        ],
        bytes.as_ref().clone(),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(dir: &Path, w: u32, h: u32) -> std::path::PathBuf {
        let p = dir.join("p.jpg");
        image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
        })
        .save(&p)
        .unwrap();
        p
    }

    #[test]
    fn a_thumbnail_is_a_small_upright_jpeg_of_the_same_shape() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = thumbnail(&photo(dir.path(), 600, 800)).unwrap();
        let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg).unwrap();
        assert_eq!((img.width(), img.height()), (72, THUMB_SIZE));
        assert!(bytes.len() < 12_000, "{} bytes", bytes.len());
    }

    #[tokio::test]
    async fn a_thumbnail_is_kept_until_its_photo_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = photo(dir.path(), 400, 300);
        let thumbs = Thumbs::new();
        let a = thumbs.get("p", &path).await.unwrap();
        let again = thumbs.get("p", &path).await.unwrap();
        assert!(Arc::ptr_eq(&a, &again), "kept, not made again");
        // A different photo under the same id (another size on disk).
        photo(dir.path(), 300, 400);
        let b = thumbs.get("p", &path).await.unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        let img = image::load_from_memory(&b).unwrap();
        assert_eq!((img.width(), img.height()), (72, THUMB_SIZE));
    }

    #[tokio::test]
    async fn a_cancelled_request_keeps_its_turn_until_its_decode_ends() {
        let sem = Arc::new(Semaphore::new(1));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::channel::<()>();
        let turn = sem.clone().acquire_owned().await.unwrap();
        let request = tokio::spawn(holding(turn, move || {
            started_tx.send(()).unwrap();
            finish_rx.recv().unwrap();
        }));
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();
        // The browser gives up on the request; the decode is still running.
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert_eq!(sem.available_permits(), 0, "the turn went with the request");
        finish_tx.send(()).unwrap();
        let next = tokio::time::timeout(std::time::Duration::from_secs(5), sem.acquire())
            .await
            .expect("the turn comes back once the decode ends");
        drop(next);
    }

    #[test]
    fn a_file_that_isnt_a_photo_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.jpg");
        std::fs::write(&p, b"not a photo").unwrap();
        assert!(thumbnail(&p).is_err());
    }
}
