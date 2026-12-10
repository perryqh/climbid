//! `climbid-engine serve`: the identify API the apps call.
//!
//! `POST /v1/identify` takes a JPEG and a GPS fix and answers with the climbs on the
//! photo and a line for each. The contract is `contracts/identify-v1.yaml`, owned
//! here; tests check responses against it.
//!
//! Privacy: the uploaded photo lives only in this request's memory and is dropped
//! when the response is sent. It is written to disk only when the request carries
//! `keep_photo=true` (the climber opted in) and the server was started with
//! `--keep-dir`. Request logs carry no GPS and no image data.

use crate::auth::{Accounts, GoogleVerifier};
use crate::limit::Limiter;
use anyhow::{Context, Result};
use axum::extract::multipart::{Multipart, MultipartError, MultipartRejection};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use climbid_engine_matcher::identify::{Candidate, Identification, Index, identify};
use climbid_engine_matcher::matcher::Extracted;
use climbid_engine_matcher::transfer::{Params, Tier};
use climbid_engine_topo::pack::Pack;
use climbid_engine_topo::photo::{PhotoFacts, check_pixels};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Largest photo accepted, per the contract.
pub const MAX_PHOTO_BYTES: usize = 15 * 1024 * 1024;
/// Largest request body: the photo plus room for the form fields.
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Seconds a busy client is told to wait.
const RETRY_AFTER_S: u32 = 5;
/// What a client is told when every identify slot is taken.
const BUSY_MESSAGE: &str = "busy; retry shortly";
/// How long an identify waits for a slot before answering busy. An
/// identification takes about 5 s on the Droplet, so this rides out one ahead of
/// it, or a background rebuild giving way.
pub const SLOT_WAIT: Duration = Duration::from_secs(8);

pub struct Server {
    /// The reference set. The web desk and capture swap references in while serving.
    pub index: Arc<RwLock<Index>>,
    /// SHA-256 of each accepted API key. The keys themselves aren't kept.
    key_hashes: Vec<[u8; 32]>,
    /// SHA-256 of each key for batch jobs (the nightly rock pieces).
    /// Separate from the identify keys: these read reference photos.
    batch_key_hashes: Vec<[u8; 32]>,
    /// Where opted-in photos and their consent records go. None: never keep photos.
    pub keep_dir: Option<PathBuf>,
    pub radius_m: f64,
    pub params: Params,
    /// One permit per identification allowed to run at once. Identify waits up
    /// to `slot_wait` for one, then answers 503.
    pub(crate) slots: Slots,
    /// How long an identify waits for a slot before answering busy.
    slot_wait: Duration,
    /// Newest index change per photo (see [`Changes`]).
    pub(crate) changes: Arc<Changes>,
    /// Jobs started for a request but not awaited by it (see [`Background`]).
    pub(crate) background: Background,
    /// Identify requests per key (a token bucket each); None: no limit.
    key_limit: Option<Limiter<[u8; 32]>>,
    /// Sign-in attempts per client address, app and web together. Each attempt
    /// can make the server fetch Google's keys, so this is limited even with no
    /// key limit.
    pub(crate) sign_in_limit: Limiter<IpAddr>,
    /// Emailed links to addresses that aren't invited, per client network, so
    /// one person can't use up the day's shared allowance (see `email_link.rs`).
    stranger_link_limit: Limiter<IpAddr>,
    /// Sign in with Google, when configured.
    pub(crate) sign_in: Option<(GoogleVerifier, Accounts)>,
    /// The web pages, when configured: needs sign-in.
    pub(crate) web: Option<crate::web::WebConfig>,
    /// The desk at `/desk/`, for editors, when configured: needs the web pages.
    pub(crate) desk: Option<Arc<crate::desk::State>>,
    /// Where the capture page's photos go, when configured: needs the desk.
    pub(crate) captures: Option<Arc<crate::capture::Store>>,
    /// "This is wrong" reports, when configured: needs the web pages.
    pub(crate) reports: Option<Arc<crate::reports::Reports>>,
    /// Where reference features are cached, when the desk is on.
    pub(crate) cache: Option<PathBuf>,
    /// Lines suggested from the identify page, when configured: needs captures.
    pub(crate) suggestions: Option<Arc<crate::suggest::Suggestions>>,
    /// Sends "Email me a sign-in link" emails, when configured: needs the web pages.
    pub(crate) mailer: Option<Arc<dyn crate::email_link::Mailer>>,
    /// The hour (UTC) crag admins get their daily digest; None: no digest.
    pub(crate) digest_hour: Option<u32>,
    /// One permit per photo upload being read or held in memory, on every route
    /// that takes one, so a crowd of uploads can't fill the unit's memory cap
    /// (each can be 16 MB). Waits up to `slot_wait` for one, then answers busy.
    pub(crate) uploads: Arc<Semaphore>,
    /// Writes from callers who aren't signed in, per client network (see
    /// [`guard_writes`]).
    anon_write_limit: Limiter<IpAddr>,
    /// The free-space floor uploads check before writing. Off unless set.
    pub(crate) storage: crate::storage::Storage,
    /// How long kept identify photos and report photos stay (see [`Server::sweep`]).
    pub(crate) retention: crate::storage::Retention,
    /// Identify counters for the health page: counts only, never photos.
    pub(crate) metrics: Arc<crate::health::Metrics>,
    /// Web answers that found no wall, which the climber may still ask to keep
    /// the photo of (see `kept.rs`). Fingerprints only, never photos.
    pub(crate) misses: crate::kept::Misses,
}

/// Burst a key may spend at once before the hourly rate applies.
const BURST: u32 = 10;
/// Sign-in attempts per client address: a burst of 10, then 30 an hour. A climber
/// signs in once per device; this leaves room for retries and a shared network.
const SIGN_IN_BURST: u32 = 10;
const SIGN_IN_PER_HOUR: u32 = 30;
/// Photo uploads read or held at once, across every route. Four 16 MB bodies
/// are 64 MB, well inside the unit's 700 MB cap next to the index and model.
pub const MAX_UPLOADS: usize = 4;
/// Writes (anything but GET, HEAD and OPTIONS) per client network from callers
/// who aren't signed in: a burst of 20, then 120 an hour. Those are only
/// sign-in, emailed links, the waiting list and unsubscribe, a handful each.
const ANON_WRITE_BURST: u32 = 20;
const ANON_WRITES_PER_HOUR: u32 = 120;
/// Largest body a caller who isn't signed in may send. Their requests are small
/// JSON (a Google token is about 1 KB); everything that takes a photo needs
/// sign-in, so a bigger body is answered as unauthorised before it's read.
pub const ANON_MAX_BODY_BYTES: u64 = 64 * 1024;

impl Server {
    pub fn new(
        index: Index,
        api_keys: &[String],
        keep_dir: Option<PathBuf>,
        radius_m: f64,
        max_inflight: usize,
        rate_per_hour: Option<u32>,
        sign_in: Option<(GoogleVerifier, Accounts)>,
    ) -> Result<Self> {
        let key_hashes = hash_keys(api_keys);
        anyhow::ensure!(
            !key_hashes.is_empty() || sign_in.is_some(),
            "no way in: set CLIMBID_ENGINE_API_KEYS, pass --api-keys-file, or set up Google sign-in"
        );
        Ok(Self {
            index: Arc::new(RwLock::new(index)),
            key_hashes,
            batch_key_hashes: Vec::new(),
            keep_dir,
            radius_m,
            params: Params::default(),
            slots: Slots::new(max_inflight),
            slot_wait: SLOT_WAIT,
            changes: Arc::default(),
            background: Background::default(),
            key_limit: rate_per_hour
                .filter(|&r| r > 0)
                .map(|r| Limiter::new(r, BURST)),
            sign_in_limit: Limiter::new(SIGN_IN_PER_HOUR, SIGN_IN_BURST),
            stranger_link_limit: Limiter::per_day(
                crate::email_link::STRANGER_LINKS_PER_NETWORK_PER_DAY,
                crate::email_link::STRANGER_LINKS_BURST,
            ),
            sign_in,
            web: None,
            desk: None,
            captures: None,
            reports: None,
            suggestions: None,
            cache: None,
            mailer: None,
            digest_hour: None,
            uploads: Arc::new(Semaphore::new(MAX_UPLOADS)),
            anon_write_limit: Limiter::new(ANON_WRITES_PER_HOUR, ANON_WRITE_BURST),
            storage: crate::storage::Storage::default(),
            retention: crate::storage::Retention::default(),
            metrics: Arc::new(crate::health::Metrics::memory()),
            misses: crate::kept::Misses::default(),
        })
    }

    /// Keys that open the batch routes (`/v1/batch/...`): blank ones are skipped.
    pub fn with_batch_keys(mut self, keys: &[String]) -> Self {
        self.batch_key_hashes = hash_keys(keys);
        self
    }

    /// Turns on the web pages (sign-in page, web identify) at `web.origins`.
    pub fn with_web(mut self, web: crate::web::WebConfig) -> Result<Self> {
        anyhow::ensure!(self.sign_in.is_some(), "the web pages need Google sign-in");
        anyhow::ensure!(!web.origins.is_empty(), "the web pages need --web-origin");
        self.web = Some(web);
        Ok(self)
    }

    /// Serves the desk at `/desk/` for editors. Each save swaps that photo's
    /// reference into the live index (features from `cache`), so identify uses
    /// the new lines within seconds, and keeps the sidecar's previous version.
    pub fn with_desk(mut self, desk: crate::desk::State, cache: PathBuf) -> Result<Self> {
        anyhow::ensure!(
            self.web.is_some(),
            "the desk needs the web pages (--web-origin)"
        );
        self.cache = Some(cache.clone());
        let (on_save, on_remove) = index_updater(
            self.index.clone(),
            self.slots.clone(),
            self.changes.clone(),
            self.background.clone(),
            cache,
        );
        self.desk = Some(Arc::new(
            desk.with_history()
                .with_on_save(on_save)
                .with_on_remove(on_remove),
        ));
        Ok(self)
    }

    /// Turns on "This is wrong" reports from the identify page, and the review
    /// page at `/reports` for crag admins and super admins.
    pub fn with_reports(mut self, reports: crate::reports::Reports) -> Result<Self> {
        anyhow::ensure!(self.web.is_some(), "reports need the web pages");
        self.reports = Some(Arc::new(reports));
        Ok(self)
    }

    /// Turns on the capture page's uploads (`POST /web/captures`). New photos show
    /// up on the desk straight away.
    pub fn with_captures(mut self, store: crate::capture::Store) -> Result<Self> {
        anyhow::ensure!(self.desk.is_some(), "capture needs the desk");
        self.captures = Some(Arc::new(store));
        Ok(self)
    }

    /// Turns on lines from everyone (`/suggest/`, `/web/suggestions`). Suggested
    /// photos become captures, so this needs the capture store.
    pub fn with_suggestions(mut self, s: crate::suggest::Suggestions) -> Result<Self> {
        anyhow::ensure!(self.captures.is_some(), "suggestions need captures");
        self.suggestions = Some(Arc::new(s));
        Ok(self)
    }

    /// Keeps the health page's identify counters in `metrics` (a database file)
    /// instead of in memory only.
    pub fn with_metrics(mut self, metrics: crate::health::Metrics) -> Self {
        self.metrics = Arc::new(metrics);
        self
    }

    /// Turns on sign-in by emailed link (`/web/email-link`, `/signin`).
    pub fn with_mailer(mut self, mailer: Arc<dyn crate::email_link::Mailer>) -> Result<Self> {
        anyhow::ensure!(self.web.is_some(), "email sign-in needs the web pages");
        self.mailer = Some(mailer);
        Ok(self)
    }

    /// Refuses uploads when the disk they go to has less free space than
    /// `storage` asks for, and sets how long kept photos stay.
    pub fn with_storage(
        mut self,
        storage: crate::storage::Storage,
        retention: crate::storage::Retention,
    ) -> Self {
        self.storage = storage;
        self.retention = retention;
        self
    }

    /// Deletes kept identify photos and report photos past their retention.
    /// Blocking: file and SQLite work. A failure is logged and the rest goes on.
    pub fn sweep(&self) -> crate::storage::Swept {
        let mut swept = crate::storage::Swept::default();
        if let Some(dir) = &self.keep_dir {
            match self.retention.sweep_kept(dir, SystemTime::now()) {
                Ok(n) => swept.kept_photos = n,
                Err(e) => eprintln!("retention: sweeping {}: {e}", dir.display()),
            }
        }
        if let Some(reports) = &self.reports {
            let now = crate::clock::now_unix();
            match reports.expire_photos(&self.retention, now) {
                Ok(n) => swept.report_photos = n,
                Err(e) => eprintln!("retention: report photos: {e:#}"),
            }
        }
        if swept != crate::storage::Swept::default() {
            eprintln!(
                "retention: deleted {} kept photo(s), {} report photo(s)",
                swept.kept_photos, swept.report_photos
            );
        }
        swept
    }

    /// Sends crag admins a daily digest at `hour` (UTC), when there is a mailer.
    pub fn with_digest(mut self, hour: u32) -> Result<Self> {
        anyhow::ensure!(hour < 24, "--digest-hour must be 0 to 23");
        self.digest_hour = Some(hour);
        Ok(self)
    }

    /// Waits up to `wait` for an identify slot instead of [`SLOT_WAIT`]. Zero
    /// answers busy at once when every slot is taken.
    pub fn with_slot_wait(mut self, wait: Duration) -> Self {
        self.slot_wait = wait;
        self
    }

    /// Allows `n` photo uploads at once instead of [`MAX_UPLOADS`].
    pub fn with_max_uploads(mut self, n: usize) -> Self {
        self.uploads = Arc::new(Semaphore::new(n.max(1)));
        self
    }

    /// A permit to read a photo upload into memory, held until the request is
    /// done with the photo. Waits up to the slot wait, then answers busy (the
    /// client keeps the photo and tries again).
    pub(crate) async fn upload_permit(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        // `timeout` polls once before checking the clock, so a zero wait still
        // takes a free permit.
        tokio::time::timeout(self.slot_wait, self.uploads.clone().acquire_owned())
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(ApiError::busy)
    }

    /// Whether the request carries a working API key, batch key or web session.
    fn signed_in(&self, headers: &HeaderMap) -> bool {
        key_in(&self.key_hashes, headers).is_some()
            || key_in(&self.batch_key_hashes, headers).is_some()
            || self.sign_in.as_ref().is_some_and(|(_, accounts)| {
                crate::web::cookie_token(headers).is_some_and(|t| accounts.who(t).is_some())
            })
    }

    /// Takes one request from `key`'s bucket, or says how many seconds until one is free.
    pub(crate) fn take(&self, key: [u8; 32], now: Instant) -> Result<(), u32> {
        match &self.key_limit {
            Some(l) => l.take(key, now),
            None => Ok(()),
        }
    }

    /// Takes one sign-in attempt for the client at `ip`, or answers 503 with the
    /// wait. An unknown address (no proxy header) isn't limited. IPv6 addresses
    /// share their /64's bucket (see [`crate::limit::rate_key`]).
    pub(crate) fn take_sign_in(&self, ip: Option<IpAddr>, now: Instant) -> Result<(), ApiError> {
        let Some(ip) = ip else { return Ok(()) };
        self.sign_in_limit
            .take(crate::limit::rate_key(ip), now)
            .map_err(|wait_s| {
                eprintln!("session: too many sign-in attempts from one address");
                ApiError::sign_in_limited(wait_s)
            })
    }

    /// Takes one emailed link to an address that isn't invited for the client at
    /// `ip`. False when that network has had its share today. An unknown address
    /// isn't limited here; the daily total still holds.
    pub(crate) fn take_stranger_link(&self, ip: Option<IpAddr>, now: Instant) -> bool {
        ip.is_none_or(|ip| {
            self.stranger_link_limit
                .take(crate::limit::rate_key(ip), now)
                .is_ok()
        })
    }

    /// Who the request is from, as a rate-limit bucket: the SHA-256 of a static API
    /// key. None: not let in. Sessions are the web app's, kept in its cookie, and
    /// don't open the API.
    fn authorised(&self, headers: &HeaderMap) -> Option<[u8; 32]> {
        key_in(&self.key_hashes, headers)
    }

    /// Whether the request carries a batch key.
    pub(crate) fn batch_authorised(&self, headers: &HeaderMap) -> bool {
        key_in(&self.batch_key_hashes, headers).is_some()
    }
}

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
        if let Ok(p) = self.sem.clone().try_acquire_owned() {
            return Some(p);
        }
        if wait.is_zero() {
            return None;
        }
        struct Waiting<'a>(&'a AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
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
    #[cfg(test)]
    pub(crate) fn running(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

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
    fn record(&self, id: &str, deleted: bool) -> u64 {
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

    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, (u64, bool)>> {
        self.latest.lock().unwrap_or_else(|e| e.into_inner())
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
                let mut ix = index.write().unwrap_or_else(|e| e.into_inner());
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
                let mut ix = index.write().unwrap_or_else(|e| e.into_inner());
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

fn hash_keys(keys: &[String]) -> Vec<[u8; 32]> {
    keys.iter()
        .map(|k| k.trim())
        .filter(|k| !k.is_empty())
        .map(|k| Sha256::digest(k.as_bytes()).into())
        .collect()
}

/// The SHA-256 of the request's bearer key if it is one of `hashes`.
fn key_in(hashes: &[[u8; 32]], headers: &HeaderMap) -> Option<[u8; 32]> {
    let key = bearer(headers)?;
    let h: [u8; 32] = Sha256::digest(key.as_bytes()).into();
    // Compare every byte of every key so timing says nothing about near misses.
    let ok = hashes.iter().fold(false, |ok, k| {
        ok | (k.iter().zip(&h).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0)
    });
    ok.then_some(h)
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|k| !k.is_empty())
}

/// Reads API keys from a file: one per line, `#` starts a comment.
pub fn read_keys_file(path: &Path) -> Result<Vec<String>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(text
        .lines()
        .map(|l| l.split('#').next().unwrap_or("").trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

/// Request threads the server runs at least, however few CPUs the machine has.
/// The Droplet has one: with one thread, any request that waits (a SQLite lock,
/// a photo being hashed) would hold up every other request behind it.
pub const MIN_WORKERS: usize = 4;

/// The runtime `serve` runs on: one request thread per CPU, at least
/// [`MIN_WORKERS`]. Identifications and other heavy work run on the blocking
/// pool, limited by the identify slots.
pub fn runtime() -> Result<tokio::runtime::Runtime> {
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(cpus.max(MIN_WORKERS))
        .enable_all()
        .build()
        .context("starting the runtime")
}

pub async fn serve(server: Server, host: &str, port: u16) -> Result<()> {
    let listener = tokio::net::TcpListener::bind((host, port))
        .await
        .with_context(|| format!("listening on {host}:{port}"))?;
    println!(
        "climbid-engine serve: {}, {} API key(s), photos {}",
        index_summary(&server.index.read().unwrap_or_else(|e| e.into_inner())),
        server.key_hashes.len(),
        match &server.keep_dir {
            Some(d) => format!("kept on opt-in in {}", d.display()),
            None => "never kept (no --keep-dir)".into(),
        }
    );
    println!("listening on http://{host}:{port}/v1/identify");
    let server = Arc::new(server);
    crate::digest::start(&server);
    tokio::spawn(sweep_forever(Arc::downgrade(&server)));
    tokio::spawn(server.metrics.clone().flush_forever());
    warm_up(server.slots.clone());
    // The peer address keys the sign-in limit (see `limit::client_ip`).
    axum::serve(
        listener,
        app(server).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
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

/// Runs the retention sweep at startup and every [`crate::storage::SWEEP_EVERY`],
/// off the request threads, until the server is dropped.
async fn sweep_forever(server: std::sync::Weak<Server>) {
    let mut every = tokio::time::interval(crate::storage::SWEEP_EVERY);
    loop {
        every.tick().await;
        let Some(st) = server.upgrade() else { return };
        if let Err(e) = tokio::task::spawn_blocking(move || st.sweep()).await {
            eprintln!("retention: sweep failed: {e}");
        }
    }
}

pub fn app(server: Arc<Server>) -> Router {
    // Canonical lines from desk saves: a climb redrawn on the desk is redrawn on
    // the wall's other reference photos too. Weak, so the desk doesn't keep the
    // server alive.
    if let Some(desk) = &server.desk {
        let weak = Arc::downgrade(&server);
        desk.set_on_edit(Arc::new(move |id, climbs| {
            if let Some(st) = weak.upgrade() {
                let job = crate::suggest::spread(st.clone(), id, Some(climbs), false);
                st.background.spawn(job);
            }
        }));
    }
    Router::new()
        .route(
            "/v1/health",
            // The short commit lets a deploy confirm which build is live.
            get(|| async {
                Json(serde_json::json!({ "status": "ok", "commit": crate::short_commit() }))
            }),
        )
        .route("/v1/identify", post(identify_handler))
        .merge(crate::web::routes())
        .merge(crate::web::desk_routes(&server))
        .merge(crate::pieces::batch_routes())
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(axum::middleware::from_fn_with_state(
            server.clone(),
            guard_writes,
        ))
        .layer(axum::middleware::map_response(security_headers))
        .with_state(server)
}

/// Runs before any route reads a body. A write (anything but GET, HEAD and
/// OPTIONS) from a caller without a working key or session may send at most
/// [`ANON_MAX_BODY_BYTES`], with a length up front, and draws on its network's
/// allowance (a burst of [`ANON_WRITE_BURST`], then [`ANON_WRITES_PER_HOUR`]).
/// Signed-in callers pass straight through: their own limits are per account.
/// So a bot without an account can't make the server hold big bodies, and
/// can't hammer the routes that do work before sign-in (sign-in, emailed links).
pub(crate) async fn guard_writes(
    State(st): State<Arc<Server>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use axum::http::Method;
    let m = req.method();
    if m == Method::GET || m == Method::HEAD || m == Method::OPTIONS {
        return next.run(req).await;
    }
    let headers = req.headers();
    if st.signed_in(headers) {
        return next.run(req).await;
    }
    let len = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    // No length and no chunked body is an empty body.
    let chunked = headers.contains_key(header::TRANSFER_ENCODING);
    if chunked || len.is_some_and(|l| l > ANON_MAX_BODY_BYTES) {
        // Every route that takes this much needs sign-in, so that's the answer.
        return ApiError::unauthorized().into_response();
    }
    let peer = req
        .extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    if let Some(ip) = crate::limit::client_ip(headers, peer)
        && let Err(wait_s) = st
            .anon_write_limit
            .take(crate::limit::rate_key(ip), Instant::now())
    {
        eprintln!("guard: too many writes from one address that isn't signed in");
        return ApiError::anon_limited(wait_s).into_response();
    }
    next.run(req).await
}

/// Headers every response carries, API, pages, photos and errors alike, unless
/// the handler already set them. Page-specific ones (the content security
/// policies, framing) stay with the pages.
pub(crate) async fn security_headers(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    h.entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("same-origin"));
    r
}

// ---- Errors ----

#[derive(Debug)]
pub(crate) struct ApiError {
    pub(crate) status: StatusCode,
    code: &'static str,
    message: String,
    /// Sent as `Retry-After`.
    retry_after: Option<u32>,
}

impl ApiError {
    pub(crate) fn bad_request(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "bad_request",
            message: m.into(),
            retry_after: None,
        }
    }
    pub(crate) fn conflict(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "conflict",
            message: m.into(),
            retry_after: None,
        }
    }
    pub(crate) fn not_allowed() -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "not_allowed",
            message: "this account isn't invited yet".into(),
            retry_after: None,
        }
    }
    /// Signed in, but the account's role doesn't allow this.
    pub(crate) fn forbidden(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "not_allowed",
            message: m.into(),
            retry_after: None,
        }
    }
    /// What was asked for existed once but doesn't now (an answer too old to act on).
    pub(crate) fn gone(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::GONE,
            code: "gone",
            message: m.into(),
            retry_after: None,
        }
    }
    pub(crate) fn not_found(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "not_found",
            message: m.into(),
            retry_after: None,
        }
    }
    pub(crate) fn unauthorized() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: "unauthorized",
            message: "missing or unknown API key".into(),
            retry_after: None,
        }
    }
    /// The disk is nearly full, so nothing new is written. Not in the identify
    /// contract: only the web pages' uploads answer this.
    pub(crate) fn storage_full() -> Self {
        Self {
            status: StatusCode::INSUFFICIENT_STORAGE,
            code: "storage_full",
            message: "the server is low on space, so it can't take photos right now; \
                      try again later"
                .into(),
            retry_after: None,
        }
    }
    /// An account has as many suggestions waiting for review as it may.
    pub(crate) fn too_many_pending(max: i64) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: "too_many_pending",
            message: format!(
                "you have {max} suggestions waiting for a crag admin; \
                 you can send more once they've been reviewed"
            ),
            retry_after: None,
        }
    }
    pub(crate) fn too_large() -> Self {
        Self {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: "too_large",
            message: format!("the photo must be at most {} MB", MAX_PHOTO_BYTES >> 20),
            retry_after: None,
        }
    }
    pub(crate) fn busy() -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "busy",
            message: BUSY_MESSAGE.into(),
            retry_after: Some(RETRY_AFTER_S),
        }
    }
    /// How an identify that failed with this error is counted on the health page.
    pub(crate) fn outcome(&self) -> crate::health::Outcome {
        use crate::health::Outcome;
        if self.code == "busy" && self.message == BUSY_MESSAGE {
            Outcome::Busy
        } else if self.code == "busy" {
            Outcome::Limited
        } else if self.status.is_server_error() {
            Outcome::Failed
        } else {
            Outcome::Refused
        }
    }
    /// Over the key's hourly allowance. The contract has no 429 yet, so this is a 503
    /// `busy` too, with the wait until the next request is allowed.
    pub(crate) fn rate_limited(wait_s: u32) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "busy",
            message: "too many requests with this key; retry later".into(),
            retry_after: Some(wait_s),
        }
    }
    /// Too many writes from one address that isn't signed in: 503 `busy`.
    fn anon_limited(wait_s: u32) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "busy",
            message: "too many requests from this address; retry later".into(),
            retry_after: Some(wait_s),
        }
    }
    /// Too many sign-in attempts from one address: 503 `busy` with the wait.
    pub(crate) fn sign_in_limited(wait_s: u32) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "busy",
            message: "too many sign-in attempts; retry later".into(),
            retry_after: Some(wait_s),
        }
    }
    pub(crate) fn internal(e: impl std::fmt::Display) -> Self {
        eprintln!("identify: internal error: {e:#}");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal",
            message: "internal error".into(),
            retry_after: None,
        }
    }
    pub(crate) fn multipart(e: MultipartError) -> Self {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Self::too_large()
        } else {
            Self::bad_request(format!("reading the form: {}", e.body_text()))
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = Json(serde_json::json!({
            "error": { "code": self.code, "message": self.message }
        }));
        let mut r = (self.status, body).into_response();
        if let Some(s) = self.retry_after {
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(s));
        }
        r
    }
}

// ---- Request ----

#[derive(Debug, Default)]
pub(crate) struct Form {
    pub(crate) photo: Option<Vec<u8>>,
    pub(crate) lat: Option<f64>,
    pub(crate) lng: Option<f64>,
    pub(crate) accuracy_m: Option<f64>,
    pub(crate) heading_deg: Option<f64>,
    keep_photo: bool,
    /// The answer a photo sent again belongs to: only the web page's "keep this
    /// photo" request reads it (`kept.rs`); identify ignores it.
    pub(crate) request_id: Option<String>,
}

impl Form {
    pub(crate) fn gps(&self) -> Result<Option<[f64; 2]>, ApiError> {
        match (self.lat, self.lng) {
            (Some(lat), Some(lng)) => Ok(Some([lat, lng])),
            (None, None) => Ok(None),
            _ => Err(ApiError::bad_request("send lat and lng together")),
        }
    }
}

pub(crate) fn number(name: &str, text: &str, min: f64, max: f64) -> Result<f64, ApiError> {
    let v: f64 = text
        .trim()
        .parse()
        .map_err(|_| ApiError::bad_request(format!("{name} is not a number")))?;
    if !v.is_finite() || v < min || v > max {
        return Err(ApiError::bad_request(format!(
            "{name} must be between {min} and {max}"
        )));
    }
    Ok(v)
}

pub(crate) async fn read_form(mut mp: Multipart) -> Result<Form, ApiError> {
    let mut f = Form::default();
    while let Some(field) = mp.next_field().await.map_err(ApiError::multipart)? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "photo" {
            let bytes = field.bytes().await.map_err(ApiError::multipart)?;
            if bytes.len() > MAX_PHOTO_BYTES {
                return Err(ApiError::too_large());
            }
            f.photo = Some(bytes.to_vec());
            continue;
        }
        if !matches!(
            name.as_str(),
            "lat" | "lng" | "accuracy_m" | "heading_deg" | "keep_photo" | "request_id"
        ) {
            continue; // Unknown fields are ignored, so the app can send more later.
        }
        let text = field.text().await.map_err(ApiError::multipart)?;
        match name.as_str() {
            "lat" => f.lat = Some(number("lat", &text, -90.0, 90.0)?),
            "lng" => f.lng = Some(number("lng", &text, -180.0, 180.0)?),
            "accuracy_m" => f.accuracy_m = Some(number("accuracy_m", &text, 0.0, f64::MAX)?),
            "heading_deg" => {
                let h = number("heading_deg", &text, 0.0, 360.0)?;
                if h >= 360.0 {
                    return Err(ApiError::bad_request("heading_deg must be below 360"));
                }
                f.heading_deg = Some(h);
            }
            // Only an explicit "true" opts in.
            "keep_photo" => f.keep_photo = text.trim() == "true",
            "request_id" => f.request_id = Some(text.trim().to_string()),
            _ => unreachable!(),
        }
    }
    Ok(f)
}

// ---- Response ----

#[derive(Debug, Serialize)]
pub struct IdentifyResponse {
    pub request_id: String,
    pub status: &'static str,
    pub image: ImageSize,
    pub area_uuid: Option<String>,
    /// The wall's name, from the pack (contract 1.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_name: Option<String>,
    pub climbs: Vec<ClimbOut>,
    pub suggestions: Vec<SuggestionOut>,
    /// When nothing matched, what to change in the next photo (contract 1.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retake: Option<&'static str>,
    /// A match that only just verified: the photo shows the wall from an angle or
    /// in a light the reference photos barely cover, so the page may offer to send
    /// it as a reference photo, if the climber agrees (contract 2.1). Left out
    /// when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub new_view: bool,
    pub photo_kept: bool,
    /// Web page only, never the API: no wall was found and the photo wasn't kept,
    /// so the page may offer to keep it, for this many days, if the climber says
    /// yes (`POST /web/identify/keep`). Left out when there's no offer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_later_days: Option<u64>,
}

/// A wall the photo might show, when identify isn't sure (contract 1.1).
#[derive(Debug, Serialize)]
pub struct SuggestionOut {
    pub area_uuid: String,
    /// The wall's name, from the pack (contract 1.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ImageSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Serialize)]
pub struct ClimbOut {
    pub climb_uuid: String,
    pub name: String,
    pub tier: &'static str,
    pub line: Option<LineOut>,
    /// YDS grade, from the pack (contract 1.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grade: Option<String>,
    /// The climb's Mountain Project page, when the pack has its id (contract 1.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mountain_project_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct LineOut {
    pub points: Vec<[f64; 2]>,
    pub dashed: Vec<bool>,
}

/// The parts of a response that come from the identification.
pub struct Shaped {
    pub status: &'static str,
    /// See [`IdentifyResponse::new_view`].
    pub new_view: bool,
    pub area_uuid: Option<String>,
    pub climbs: Vec<ClimbOut>,
    pub suggestions: Vec<SuggestionOut>,
}

/// `match`, `no_match` or `no_coverage`, the best match's area, the climbs, and for a
/// "not sure" verdict up to three walls it might be, as the contract shapes them.
///
/// `no_coverage` means no reference photo lies within `radius_m` of the fix. The
/// matcher still tries far references when nothing near matches (phone fixes under a
/// cliff can be kilometres off), so a bad fix can still come back as `match`.
pub fn shape(id: &Identification, radius_m: f64, p: &Params) -> Shaped {
    let near = |c: &&Candidate| c.distance_m.is_none_or(|d| d <= radius_m);
    let status = if id.matched() {
        "match"
    } else if !id.candidates.iter().any(|c| near(&c)) {
        "no_coverage"
    } else {
        "no_match"
    };
    let area = id.best().and_then(|c| c.area_uuid.clone());
    let round = |v: f64| (v * 10_000.0).round() / 10_000.0;
    let climbs = id
        .lines
        .iter()
        .map(|l| {
            let p = &l.line;
            let (tier, line) = match p.tier {
                Tier::Low => ("legend_only", None),
                t => (
                    if t == Tier::High { "solid" } else { "dashed" },
                    Some(LineOut {
                        points: p
                            .points
                            .iter()
                            .map(|q| [round(q[0]), round(q[1])])
                            .collect(),
                        dashed: p.dashed.clone(),
                    }),
                ),
            };
            ClimbOut {
                climb_uuid: p.climb_uuid.clone(),
                name: p.climb_name.clone(),
                tier,
                line,
                grade: None,
                mountain_project_url: None,
            }
        })
        .collect();
    // Untagged references name no wall the app could show, so they're left out.
    let mut suggestions: Vec<SuggestionOut> = Vec::new();
    for c in id.unsure_top() {
        if let Some(a) = &c.area_uuid
            && !suggestions.iter().any(|s| &s.area_uuid == a)
        {
            suggestions.push(SuggestionOut {
                area_uuid: a.clone(),
                name: None,
            });
        }
    }
    Shaped {
        status,
        new_view: id.new_view(p),
        area_uuid: area,
        climbs,
        suggestions,
    }
}

/// Fills in what the pack knows: the wall's name, each climb's grade and
/// Mountain Project page, and the names of "not sure" walls.
pub fn enrich(resp: &mut IdentifyResponse, pack: &Pack) {
    let area_name = |uuid: &str| pack.areas.get(uuid).map(|a| a.name.clone());
    resp.area_name = resp.area_uuid.as_deref().and_then(area_name);
    for c in &mut resp.climbs {
        c.grade = pack.climbs.get(&c.climb_uuid).and_then(|p| p.grade.clone());
        c.mountain_project_url = pack.climb_url(&c.climb_uuid);
    }
    for s in &mut resp.suggestions {
        s.name = area_name(&s.area_uuid);
    }
}

/// Below this many keypoints the photo holds little rock texture: mostly sky,
/// trees or blur.
const FEW_FEATURES: usize = 400;
/// A fix worse than this may put the phone at the wrong wall.
const POOR_ACCURACY_M: f64 = 75.0;

/// What to change in the next photo when nothing matched, as a code the page
/// turns into words. None for a match, and for `no_coverage` with a good fix
/// (a retake won't help: there's nothing to match yet).
pub fn retake_hint(
    status: &str,
    unsure: bool,
    features: usize,
    gps: Option<[f64; 2]>,
    accuracy_m: Option<f64>,
) -> Option<&'static str> {
    if status == "match" {
        return None;
    }
    if features < FEW_FEATURES {
        return Some("more_rock");
    }
    if unsure {
        return Some("step_back");
    }
    if gps.is_none() {
        return Some("no_location");
    }
    if status == "no_coverage" {
        return accuracy_m
            .is_some_and(|a| a > POOR_ACCURACY_M)
            .then_some("poor_location");
    }
    Some("different_angle")
}

fn request_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(N.fetch_add(1, Ordering::Relaxed));
    h.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    format!("{:016x}", h.finish())
}

// ---- Handler ----

async fn identify_handler(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    mp: Result<Multipart, MultipartRejection>,
) -> Result<Json<IdentifyResponse>, ApiError> {
    let key = st.authorised(&headers).ok_or_else(ApiError::unauthorized)?;
    identify_as(st, key, mp, false).await
}

/// Runs one identification for an already authorised caller (`key` is its
/// rate-limit bucket). Shared by the API and the web page. Counts the outcome
/// and, for an answer, the matching time, for the health page. `offer_keep`:
/// an answer that finds no wall offers to keep the photo afterwards (the web
/// page; the key is then the account's).
pub(crate) async fn identify_as(
    st: Arc<Server>,
    key: [u8; 32],
    mp: Result<Multipart, MultipartRejection>,
    offer_keep: bool,
) -> Result<Json<IdentifyResponse>, ApiError> {
    let metrics = st.metrics.clone();
    match identify_timed(st, key, mp, offer_keep).await {
        Ok((out, took)) => {
            metrics.record(crate::health::Outcome::of_status(out.status), Some(took));
            Ok(out)
        }
        Err(e) => {
            metrics.record(e.outcome(), None);
            Err(e)
        }
    }
}

/// [`identify_as`], with how long the identification took once it had a slot
/// (the upload isn't counted: a slow phone connection isn't the server).
async fn identify_timed(
    st: Arc<Server>,
    key: [u8; 32],
    mp: Result<Multipart, MultipartRejection>,
    offer_keep: bool,
) -> Result<(Json<IdentifyResponse>, std::time::Duration), ApiError> {
    st.take(key, Instant::now())
        .map_err(ApiError::rate_limited)?;
    let mp = mp.map_err(|e| ApiError::bad_request(e.body_text()))?;
    // Held until the photo is dropped, after the answer.
    let _upload = st.upload_permit().await?;
    // Read the upload before taking a slot: a slow phone connection shouldn't hold one.
    let form = read_form(mp).await?;
    let permit = st
        .slots
        .identify(st.slot_wait)
        .await
        .ok_or_else(ApiError::busy)?;
    let started = Instant::now();
    let rid = request_id();
    let st2 = st.clone();
    let rid2 = rid.clone();
    let (mut out, miss) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        run(&st2, form, rid2, offer_keep)
    })
    .await
    .map_err(ApiError::internal)??;
    let took = started.elapsed();
    if let Some(miss) = miss {
        st.misses.note(&out.request_id, key, miss, Instant::now());
        out.keep_later_days = Some(st.retention.keep_days);
    }
    eprintln!(
        "identify {rid}: {} climbs={} kept={} {} ms",
        out.status,
        out.climbs.len(),
        out.photo_kept,
        took.as_millis()
    );
    Ok((Json(out), took))
}

/// Does the work for one request. `form` (and with it the photo) is dropped on
/// return. With `offer_keep`, an answer that found no wall, and didn't keep the
/// photo, also comes with the photo's fingerprint, for a "keep it" that follows.
fn run(
    st: &Server,
    form: Form,
    request_id: String,
    offer_keep: bool,
) -> Result<(IdentifyResponse, Option<crate::kept::Miss>), ApiError> {
    let gps = form.gps()?;
    let photo = form
        .photo
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("no photo part"))?;
    if !photo.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Err(ApiError::bad_request("the photo must be a JPEG"));
    }
    let facts = PhotoFacts::from_bytes(photo)
        .map_err(|_| ApiError::bad_request("the photo is not a readable JPEG"))?;
    check_pixels(facts.raw_width, facts.raw_height)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let query = Extracted::from_bytes(photo)
        .map_err(|_| ApiError::bad_request("the photo is not a readable JPEG"))?;
    let features = query.len();
    let deleted = st.changes.deleted();
    let skip: Vec<&str> = deleted.iter().map(String::as_str).collect();
    let index = st.index.read().unwrap_or_else(|e| e.into_inner());
    let id = identify(
        &index,
        &query,
        gps.or(facts.gps),
        &skip,
        st.radius_m,
        &st.params,
    );
    let Shaped {
        status,
        new_view,
        area_uuid,
        climbs,
        suggestions,
    } = shape(&id, st.radius_m, &st.params);
    let retake = retake_hint(
        status,
        !suggestions.is_empty(),
        features,
        gps.or(facts.gps),
        form.accuracy_m,
    );
    let mut resp = IdentifyResponse {
        request_id,
        status,
        image: ImageSize {
            width: facts.width,
            height: facts.height,
        },
        area_uuid,
        area_name: None,
        climbs,
        suggestions,
        retake,
        new_view,
        photo_kept: false,
        keep_later_days: None,
    };
    if let Some(pack) = st.desk.as_ref().and_then(|d| d.pack()) {
        enrich(&mut resp, pack);
    }
    if form.keep_photo
        && let Some(dir) = &st.keep_dir
        // Nearly out of disk: answer as usual, but don't keep the photo.
        && st.storage.room(dir)
    {
        match keep(dir, photo, &form, gps, &resp) {
            Ok(()) => resp.photo_kept = true,
            Err(e) => eprintln!("identify {}: could not keep photo: {e:#}", resp.request_id),
        }
    }
    let miss = (offer_keep && st.keep_dir.is_some() && !resp.photo_kept && resp.status != "match")
        .then(|| crate::kept::Miss::of(photo, &resp));
    Ok((resp, miss))
}

/// Writes an opted-in photo and its consent record: `<id>.jpg` and `<id>.json`.
fn keep(
    dir: &Path,
    photo: &[u8],
    form: &Form,
    gps: Option<[f64; 2]>,
    resp: &IdentifyResponse,
) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let record = serde_json::json!({
        "request_id": resp.request_id,
        "consent": "keep_photo=true",
        "received_unix": SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
        "gps": gps,
        "accuracy_m": form.accuracy_m,
        "heading_deg": form.heading_deg,
        "status": resp.status,
        "area_uuid": resp.area_uuid,
        "climbs": resp.climbs.iter().map(|c| &c.climb_uuid).collect::<Vec<_>>(),
    });
    std::fs::write(dir.join(format!("{}.jpg", resp.request_id)), photo)?;
    std::fs::write(
        dir.join(format!("{}.json", resp.request_id)),
        serde_json::to_string_pretty(&record)?,
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use climbid_engine_matcher::identify::Reference;
    use climbid_engine_matcher::testing::texture;
    use climbid_engine_topo::format::{Line, Sidecar};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    const KEY: &str = "test-key";
    pub(crate) const AT: [f64; 2] = [43.4136, -89.7124];

    pub(crate) fn jpeg(seed: u64) -> Vec<u8> {
        let mut out = Vec::new();
        texture(480, 640, seed)
            .write_to(
                &mut std::io::Cursor::new(&mut out),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        out
    }

    pub(crate) fn reference(id: &str, seed: u64, area: Option<&str>) -> Reference {
        let mut sidecar: Sidecar = serde_json::from_value(serde_json::json!({
            "schema": "climbid-engine/topo@1",
            "photo": {"id": id, "width": 480, "height": 640, "gps": AT, "area_uuid": area},
            "lines": [],
            "updated_at": "2026-12-03T00:00:00Z"
        }))
        .unwrap();
        for (name, x, hidden) in [("Left Crack", 0.3, false), ("Right Face", 0.6, true)] {
            let mut l: Line = serde_json::from_value(serde_json::json!({
                "climb_uuid": format!("local:{}", name.to_lowercase().replace(' ', "-")),
                "climb_name": name,
                "points": [[x, 0.9], [x + 0.05, 0.5], [x + 0.1, 0.1]]
            }))
            .unwrap();
            if hidden {
                l.hidden = vec![[1, 2]];
            }
            sidecar.lines.push(l);
        }
        // Decode the JPEG, as a real reference would be, so the query matches it closely.
        let features = Extracted::from_bytes(&jpeg(seed)).unwrap();
        Reference {
            id: id.into(),
            sidecar,
            features,
        }
    }

    fn server(keep_dir: Option<PathBuf>) -> Arc<Server> {
        let index = Index {
            references: vec![
                reference("wall", 7, Some("0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10")),
                reference("other", 99, None),
            ],
        };
        Arc::new(Server::new(index, &[KEY.into()], keep_dir, 150.0, 2, None, None).unwrap())
    }

    /// A multipart body with the given text fields and, if any, the photo.
    pub(crate) fn form(photo: Option<&[u8]>, fields: &[(&str, &str)]) -> (String, Vec<u8>) {
        let b = "XBOUNDARYX";
        let mut body = Vec::new();
        for (k, v) in fields {
            body.extend(
                format!("--{b}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                    .as_bytes(),
            );
        }
        if let Some(p) = photo {
            body.extend(format!("--{b}\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"p.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n").as_bytes());
            body.extend(p);
            body.extend(b"\r\n");
        }
        body.extend(format!("--{b}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={b}"), body)
    }

    async fn post(
        app: &Router,
        key: Option<&str>,
        photo: Option<&[u8]>,
        fields: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, serde_json::Value) {
        let (ct, body) = form(photo, fields);
        let mut req = Request::post("/v1/identify").header(header::CONTENT_TYPE, ct);
        if let Some(k) = key {
            req = req.header(header::AUTHORIZATION, format!("Bearer {k}"));
        }
        let res = app
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let json = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&bytes)));
        (status, headers, json)
    }

    /// The pinned contract, with `$ref` pointing at one of its schemas.
    fn validator(schema: &str) -> jsonschema::Validator {
        let text = include_str!("../../../contracts/identify-v1.yaml");
        let mut doc: serde_json::Value = serde_norway::from_str(text).unwrap();
        doc["$ref"] = format!("#/components/schemas/{schema}").into();
        jsonschema::draft202012::new(&doc).unwrap()
    }

    pub(crate) fn assert_fits(schema: &str, v: &serde_json::Value) {
        let errs: Vec<String> = validator(schema)
            .iter_errors(v)
            .map(|e| format!("{} at {}", e, e.instance_path()))
            .collect();
        assert!(
            errs.is_empty(),
            "{schema} contract violations: {errs:?}\n{v:#}"
        );
    }

    pub(crate) fn near() -> Vec<(&'static str, String)> {
        vec![
            ("lat", AT[0].to_string()),
            ("lng", (AT[1] - 0.0001).to_string()),
        ]
    }

    pub(crate) fn fields<'a>(v: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
        v.iter().map(|(k, s)| (*k, s.as_str())).collect()
    }

    #[test]
    fn contract_examples_fit_the_contract() {
        let text = include_str!("../../../contracts/identify-v1.yaml");
        let doc: serde_json::Value = serde_norway::from_str(text).unwrap();
        let examples = &doc["paths"]["/v1/identify"]["post"]["responses"]["200"]["content"]["application/json"]
            ["examples"];
        for name in ["match", "no_match", "not_sure"] {
            assert_fits("IdentifyResponse", &examples[name]["value"]);
        }
    }

    #[tokio::test]
    async fn health_needs_no_key() {
        let app = app(server(None));
        let res = app
            .oneshot(Request::get("/v1/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "status": "ok", "commit": crate::short_commit() })
        );
        // Local and test builds aren't stamped.
        assert_eq!(v["commit"], "dev");
        let text = include_str!("../../../contracts/identify-v1.yaml");
        let mut doc: serde_json::Value = serde_norway::from_str(text).unwrap();
        doc["$ref"] =
            "#/paths/~1v1~1health/get/responses/200/content/application~1json/schema".into();
        let check = jsonschema::draft202012::new(&doc).unwrap();
        assert!(
            check.is_valid(&v),
            "/v1/health doesn't fit the contract: {v}"
        );
    }

    #[tokio::test]
    async fn identifies_the_wall_and_returns_its_lines() {
        let app = app(server(None));
        let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &fields(&near())).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_fits("IdentifyResponse", &v);
        assert_eq!(v["status"], "match");
        assert_eq!(v["area_uuid"], "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10");
        assert_eq!(v["image"], serde_json::json!({"width": 480, "height": 640}));
        assert_eq!(v["photo_kept"], false);
        let climbs = v["climbs"].as_array().unwrap();
        let names: Vec<&str> = climbs.iter().map(|c| c["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Left Crack", "Right Face"], "left to right");
        for c in climbs {
            assert_eq!(c["tier"], "solid", "{c}");
            let pts = c["line"]["points"].as_array().unwrap();
            assert_eq!(c["line"]["dashed"].as_array().unwrap().len(), pts.len() - 1);
        }
        // The same photo as the reference: the line comes back where it was drawn.
        let start = &climbs[0]["line"]["points"][0];
        assert!((start[0].as_f64().unwrap() - 0.3).abs() < 0.02, "{start}");
        assert!((start[1].as_f64().unwrap() - 0.9).abs() < 0.02, "{start}");
        // The hidden part of the right-hand line is dashed; its start isn't.
        let dashed = climbs[1]["line"]["dashed"].as_array().unwrap();
        assert_eq!(dashed[0], false);
        assert_eq!(dashed[dashed.len() - 1], true);
    }

    #[tokio::test]
    async fn other_rock_nearby_is_no_match_and_far_away_is_no_coverage() {
        let app = app(server(None));
        let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(1234)), &fields(&near())).await;
        assert_eq!(status, StatusCode::OK);
        assert_fits("IdentifyResponse", &v);
        assert_eq!(v["status"], "no_match");
        assert_eq!(v["area_uuid"], serde_json::Value::Null);
        assert_eq!(v["climbs"], serde_json::json!([]));
        assert_eq!(v["suggestions"], serde_json::json!([]));

        let far = [("lat", "43.5"), ("lng", "-89.7")];
        let (_, _, v) = post(&app, Some(KEY), Some(&jpeg(1234)), &far).await;
        assert_fits("IdentifyResponse", &v);
        assert_eq!(v["status"], "no_coverage");

        // A bad fix kilometres off still finds the wall: far references are tried
        // when nothing near matches.
        let (_, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &far).await;
        assert_eq!(v["status"], "match");
    }

    #[test]
    fn not_sure_names_walls_without_lines() {
        use climbid_engine_matcher::identify::{Candidate, Identification, Verdict};
        let cand = |r: &str, area: Option<&str>, inliers| Candidate {
            reference: r.into(),
            distance_m: Some(20.0),
            matches: 200,
            inliers,
            inlier_ratio: 0.1,
            spread: 0.08,
            warp: None,
            same_rock: false,
            area_uuid: area.map(str::to_string),
        };
        let id = Identification {
            gps: Some(AT),
            candidates: vec![
                cand("a1", Some("0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10"), 30),
                cand("untagged", None, 25),
                cand("b", Some("7e6d5c4b-3a2f-5e1d-8c9b-0a1f2e3d4c5b"), 20),
            ],
            out_of_range: 0,
            fell_back: false,
            verdict: Verdict::Unsure {
                top: vec!["a1".into(), "untagged".into(), "b".into()],
            },
            lines: vec![],
        };
        let s = shape(&id, 150.0, &Params::default());
        let v = serde_json::to_value(IdentifyResponse {
            request_id: "r".into(),
            status: s.status,
            image: ImageSize {
                width: 3,
                height: 4,
            },
            area_uuid: s.area_uuid,
            area_name: None,
            climbs: s.climbs,
            suggestions: s.suggestions,
            retake: None,
            new_view: false,
            photo_kept: false,
            keep_later_days: None,
        })
        .unwrap();
        assert_fits("IdentifyResponse", &v);
        assert_eq!(v["status"], "no_match");
        assert_eq!(v["area_uuid"], serde_json::Value::Null);
        assert_eq!(v["climbs"], serde_json::json!([]));
        // The untagged reference names no wall, so it's skipped.
        assert_eq!(
            v["suggestions"],
            serde_json::json!([
                {"area_uuid": "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10"},
                {"area_uuid": "7e6d5c4b-3a2f-5e1d-8c9b-0a1f2e3d4c5b"}
            ])
        );
    }

    #[test]
    fn a_match_on_a_narrow_spread_says_new_view_and_a_wide_one_says_nothing() {
        use climbid_engine_matcher::Warp;
        use climbid_engine_matcher::identify::{Candidate, Identification, Verdict};
        let matched = |spread: f64| {
            let id = Identification {
                gps: Some(AT),
                candidates: vec![Candidate {
                    reference: "a".into(),
                    distance_m: Some(20.0),
                    matches: 600,
                    inliers: 200,
                    inlier_ratio: 0.33,
                    spread,
                    warp: Some(Warp {
                        folds: false,
                        scale: 1.0,
                        scale_range: 1.5,
                        anisotropy: 1.2,
                    }),
                    same_rock: true,
                    area_uuid: Some("0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10".into()),
                }],
                out_of_range: 0,
                fell_back: false,
                verdict: Verdict::Match {
                    reference: "a".into(),
                },
                lines: vec![],
            };
            let s = shape(&id, 150.0, &Params::default());
            serde_json::to_value(IdentifyResponse {
                request_id: "r".into(),
                status: s.status,
                image: ImageSize {
                    width: 3,
                    height: 4,
                },
                area_uuid: s.area_uuid,
                area_name: None,
                climbs: s.climbs,
                suggestions: s.suggestions,
                retake: None,
                new_view: s.new_view,
                photo_kept: false,
                keep_later_days: None,
            })
            .unwrap()
        };
        let narrow = matched(0.2);
        assert_fits("IdentifyResponse", &narrow);
        assert_eq!(narrow["status"], "match");
        assert_eq!(narrow["new_view"], true);
        let wide = matched(0.5);
        assert_fits("IdentifyResponse", &wide);
        assert_eq!(wide["status"], "match");
        assert!(wide.get("new_view").is_none(), "{wide}");
    }

    #[test]
    fn the_pack_names_walls_and_links_climbs_to_mountain_project() {
        use climbid_engine_topo::pack::testing::*;
        let mut pack = Pack::from_connection(&connection()).unwrap();
        pack.mountain_project
            .insert(BIG_FLAT_IRON.into(), "105732012".into());
        let climb = |uuid: &str| ClimbOut {
            climb_uuid: uuid.into(),
            name: "From the sidecar".into(),
            tier: "legend_only",
            line: None,
            grade: None,
            mountain_project_url: None,
        };
        let mut resp = IdentifyResponse {
            request_id: "r".into(),
            status: "match",
            image: ImageSize {
                width: 3,
                height: 4,
            },
            area_uuid: Some(FLATIRON.into()),
            area_name: None,
            climbs: vec![
                climb(BIG_FLAT_IRON),
                climb(THE_FLATIRON),
                climb("local:new"),
            ],
            suggestions: vec![],
            retake: None,
            new_view: false,
            photo_kept: false,
            keep_later_days: None,
        };
        enrich(&mut resp, &pack);
        let v = serde_json::to_value(&resp).unwrap();
        assert_fits("IdentifyResponse", &v);
        assert_eq!(v["area_name"], "4. Flatiron");
        assert_eq!(
            v["climbs"][0]["mountain_project_url"],
            "https://www.mountainproject.com/route/105732012"
        );
        assert_eq!(v["climbs"][0]["grade"], "5.4");
        // No id in the pack, or a climb the pack doesn't list: no link, no grade.
        assert!(v["climbs"][1].get("mountain_project_url").is_none());
        assert_eq!(v["climbs"][1]["grade"], "5.6");
        assert!(v["climbs"][2].get("grade").is_none());

        resp.status = "no_match";
        resp.area_uuid = None;
        resp.climbs.clear();
        resp.suggestions = vec![
            SuggestionOut {
                area_uuid: PEDESTAL.into(),
                name: None,
            },
            SuggestionOut {
                area_uuid: "not-in-the-pack".into(),
                name: None,
            },
        ];
        enrich(&mut resp, &pack);
        let v = serde_json::to_value(&resp).unwrap();
        assert_fits("IdentifyResponse", &v);
        assert!(v.get("area_name").is_none());
        assert_eq!(
            v["suggestions"],
            serde_json::json!([
                {"area_uuid": PEDESTAL, "name": "05: Pedestal Buttress"},
                {"area_uuid": "not-in-the-pack"}
            ])
        );
    }

    #[test]
    fn retake_hints_say_what_to_change() {
        let fix = Some(AT);
        let many = 2000;
        assert_eq!(retake_hint("match", false, 10, None, None), None);
        assert_eq!(
            retake_hint("no_match", false, 120, fix, None),
            Some("more_rock")
        );
        assert_eq!(
            retake_hint("no_match", true, many, fix, None),
            Some("step_back")
        );
        assert_eq!(
            retake_hint("no_match", false, many, None, None),
            Some("no_location")
        );
        assert_eq!(
            retake_hint("no_coverage", false, many, fix, Some(300.0)),
            Some("poor_location")
        );
        // Nothing near a good fix: a retake won't help.
        assert_eq!(
            retake_hint("no_coverage", false, many, fix, Some(8.0)),
            None
        );
        assert_eq!(
            retake_hint("no_match", false, many, fix, Some(8.0)),
            Some("different_angle")
        );
        // Every code is one the contract lists.
        for code in [
            "more_rock",
            "step_back",
            "no_location",
            "poor_location",
            "different_angle",
        ] {
            let v = serde_json::json!({
                "request_id": "r", "status": "no_match", "image": {"width": 1, "height": 1},
                "area_uuid": null, "climbs": [], "suggestions": [], "retake": code, "photo_kept": false
            });
            assert_fits("IdentifyResponse", &v);
        }
    }

    #[tokio::test]
    async fn without_lat_lng_compares_with_every_reference() {
        let app = app(server(None));
        let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &[]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["status"], "match");
    }

    #[tokio::test]
    async fn refuses_missing_or_wrong_keys() {
        let app = app(server(None));
        for key in [None, Some("nope"), Some("")] {
            let (status, _, v) = post(&app, key, Some(&jpeg(7)), &fields(&near())).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_fits("Error", &v);
            assert_eq!(v["error"]["code"], "unauthorized");
        }
    }

    #[tokio::test]
    async fn refuses_malformed_requests() {
        let app = app(server(None));
        let jpg = jpeg(7);
        type Case<'a> = (Option<&'a [u8]>, Vec<(&'a str, &'a str)>);
        let cases: Vec<Case> = vec![
            (None, vec![("lat", "43.4"), ("lng", "-89.7")]),
            (Some(b"\x89PNG not a jpeg"), vec![]),
            (Some(b"\xFF\xD8\xFF truncated"), vec![]),
            (Some(&jpg), vec![("lat", "43.4")]),
            (Some(&jpg), vec![("lat", "91"), ("lng", "0")]),
            (Some(&jpg), vec![("lat", "north"), ("lng", "0")]),
            (Some(&jpg), vec![("heading_deg", "360")]),
        ];
        for (photo, f) in cases {
            let (status, _, v) = post(&app, Some(KEY), photo, &f).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{f:?}: {v}");
            assert_fits("Error", &v);
            assert_eq!(v["error"]["code"], "bad_request");
        }
        // Not multipart at all.
        let res = app
            .clone()
            .oneshot(
                Request::post("/v1/identify")
                    .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_photos_over_the_limit() {
        let app = app(server(None));
        let mut big = jpeg(7);
        big.resize(MAX_PHOTO_BYTES + 1024, 0);
        let (status, _, v) = post(&app, Some(KEY), Some(&big), &[]).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{v}");
        assert_fits("Error", &v);
        assert_eq!(v["error"]["code"], "too_large");
    }

    #[tokio::test]
    async fn refuses_photos_claiming_too_many_pixels() {
        let app = app(server(None));
        let big = climbid_engine_topo::photo::testing::claim_size(&jpeg(7), 20_000, 30_000);
        assert!(big.len() < MAX_PHOTO_BYTES);
        let (status, _, v) = post(&app, Some(KEY), Some(&big), &[]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_fits("Error", &v);
        assert_eq!(v["error"]["code"], "bad_request");
        let m = v["error"]["message"].as_str().unwrap();
        assert!(
            m.contains("20000 x 30000") && m.contains("megapixel"),
            "{m}"
        );
    }

    fn server_waiting(wait: Duration) -> Arc<Server> {
        let index = Index {
            references: vec![reference(
                "wall",
                7,
                Some("0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10"),
            )],
        };
        Arc::new(
            Server::new(index, &[KEY.into()], None, 150.0, 1, None, None)
                .unwrap()
                .with_slot_wait(wait),
        )
    }

    #[tokio::test]
    async fn uploads_past_the_cap_are_busy_and_a_freed_one_goes_through() {
        let st = server_waiting(Duration::ZERO);
        let held = st
            .uploads
            .clone()
            .try_acquire_many_owned(MAX_UPLOADS as u32)
            .unwrap();
        let app = app(st.clone());
        let (status, headers, v) = post(&app, Some(KEY), Some(&jpeg(7)), &[]).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{v}");
        assert_fits("Error", &v);
        assert_eq!(v["error"]["code"], "busy");
        assert!(headers.contains_key(header::RETRY_AFTER));
        drop(held);
        let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &fields(&near())).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(
            st.uploads.available_permits(),
            MAX_UPLOADS,
            "the permit is given back"
        );
    }

    #[tokio::test]
    async fn an_identify_holds_its_upload_permit_while_it_waits_for_a_slot() {
        let st = Arc::new(
            Arc::into_inner(server_waiting(SLOT_WAIT))
                .unwrap()
                .with_max_uploads(1),
        );
        let held = st.slots.sem.clone().try_acquire_owned().unwrap();
        let (slots, uploads) = (st.slots.clone(), st.uploads.clone());
        let app = app(st);
        let req =
            tokio::spawn(
                async move { post(&app, Some(KEY), Some(&jpeg(7)), &fields(&near())).await },
            );
        crate::testing::wait_until("identify to wait for the slot", || slots.waiting() == 1).await;
        // Its photo is in memory, so it still counts against the cap.
        assert_eq!(uploads.available_permits(), 0);
        drop(held);
        let (status, _, v) = req.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(uploads.available_permits(), 1);
    }

    /// A POST to identify without a key, from `ip` through the local proxy,
    /// optionally via a Cloudflare edge naming `visitor`.
    async fn anon_post(
        app: &Router,
        ip: &str,
        visitor: Option<&str>,
        len: Option<u64>,
    ) -> StatusCode {
        let mut req = Request::post("/v1/identify").header("x-forwarded-for", ip);
        if let Some(v) = visitor {
            req = req.header("cf-connecting-ip", v);
        }
        if let Some(l) = len {
            req = req.header(header::CONTENT_LENGTH, l);
        }
        let mut req = req.body(Body::empty()).unwrap();
        let proxy: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(proxy));
        app.clone().oneshot(req).await.unwrap().status()
    }

    #[tokio::test]
    async fn writes_without_sign_in_are_limited_per_address() {
        let app = app(server(None));
        for i in 0..ANON_WRITE_BURST {
            let s = anon_post(&app, "198.51.100.7", None, None).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "attempt {i}");
        }
        assert_eq!(
            anon_post(&app, "198.51.100.7", None, None).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        // Another address has its own allowance.
        assert_eq!(
            anon_post(&app, "203.0.113.20", None, None).await,
            StatusCode::UNAUTHORIZED
        );
        // Through Cloudflare each visitor has their own, not the edge's.
        for i in 0..ANON_WRITE_BURST {
            let s = anon_post(&app, "172.70.1.2", Some("192.0.2.1"), None).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "attempt {i}");
        }
        assert_eq!(
            anon_post(&app, "172.70.1.2", Some("192.0.2.1"), None).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            anon_post(&app, "172.70.1.2", Some("192.0.2.2"), None).await,
            StatusCode::UNAUTHORIZED
        );
        // A forged Cloudflare header straight to the server buys nothing.
        assert_eq!(
            anon_post(&app, "198.51.100.7", Some("192.0.2.3"), None).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn a_big_body_without_sign_in_is_refused_before_it_is_read() {
        let app = app(server(None));
        let s = anon_post(&app, "198.51.100.7", None, Some(ANON_MAX_BODY_BYTES + 1)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        // Chunked, with no length up front, too.
        let mut req = Request::post("/v1/identify")
            .header(header::TRANSFER_ENCODING, "chunked")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:40000".parse::<SocketAddr>().unwrap(),
        ));
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn signed_in_callers_and_reads_skip_the_address_limit() {
        let app = app(server(None));
        for i in 0..ANON_WRITE_BURST + 5 {
            let (ct, body) = form(Some(&jpeg(7)), &fields(&near()));
            let mut req = Request::post("/v1/identify")
                .header(header::CONTENT_TYPE, ct)
                .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
                .header("x-forwarded-for", "198.51.100.7")
                .body(Body::from(body))
                .unwrap();
            req.extensions_mut().insert(axum::extract::ConnectInfo(
                "127.0.0.1:40000".parse::<SocketAddr>().unwrap(),
            ));
            let s = app.clone().oneshot(req).await.unwrap().status();
            assert_ne!(s, StatusCode::SERVICE_UNAVAILABLE, "request {i}");
        }
        for _ in 0..ANON_WRITE_BURST + 5 {
            let mut req = Request::get("/v1/health")
                .header("x-forwarded-for", "198.51.100.7")
                .body(Body::empty())
                .unwrap();
            req.extensions_mut().insert(axum::extract::ConnectInfo(
                "127.0.0.1:40000".parse::<SocketAddr>().unwrap(),
            ));
            assert_eq!(
                app.clone().oneshot(req).await.unwrap().status(),
                StatusCode::OK
            );
        }
    }

    #[tokio::test]
    async fn busy_when_every_slot_stays_taken_past_the_wait() {
        let st = server_waiting(Duration::from_millis(150));
        let _held = st.slots.sem.clone().try_acquire_owned().unwrap();
        let app = app(st);
        let started = Instant::now();
        let (status, headers, v) = post(&app, Some(KEY), Some(&jpeg(7)), &[]).await;
        assert!(
            started.elapsed() >= Duration::from_millis(150),
            "answered before the wait"
        );
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_fits("Error", &v);
        assert_eq!(v["error"]["code"], "busy");
        assert_eq!(headers[header::RETRY_AFTER], "5");
    }

    #[tokio::test]
    async fn photos_are_kept_only_on_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(server(Some(dir.path().into())));
        let jpg = jpeg(7);

        for keep in [None, Some("false"), Some("yes"), Some("TRUE")] {
            let mut f = near();
            if let Some(k) = keep {
                f.push(("keep_photo", k.into()));
            }
            let (_, _, v) = post(&app, Some(KEY), Some(&jpg), &fields(&f)).await;
            assert_eq!(v["photo_kept"], false, "{keep:?}");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        let mut f = near();
        f.push(("keep_photo", "true".into()));
        let (_, _, v) = post(&app, Some(KEY), Some(&jpg), &fields(&f)).await;
        assert_eq!(v["photo_kept"], true);
        let rid = v["request_id"].as_str().unwrap();
        assert_eq!(
            std::fs::read(dir.path().join(format!("{rid}.jpg"))).unwrap(),
            jpg
        );
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join(format!("{rid}.json"))).unwrap())
                .unwrap();
        assert_eq!(record["consent"], "keep_photo=true");
        assert_eq!(record["status"], "match");
    }

    #[tokio::test]
    async fn opted_in_photos_are_not_kept_when_the_disk_is_nearly_full() {
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::try_unwrap(server(Some(dir.path().into())))
            .ok()
            .unwrap()
            .with_storage(
                crate::storage::Storage::new(2 << 30).with_probe(|_| Ok(1 << 30)),
                crate::storage::Retention::default(),
            );
        let app = app(Arc::new(st));
        let mut f = near();
        f.push(("keep_photo", "true".into()));
        let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &fields(&f)).await;
        // Identify still answers; only the photo isn't kept.
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["status"], "match");
        assert_eq!(v["photo_kept"], false);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_sweep_clears_old_kept_and_report_photos_and_nothing_else() {
        use std::fs::{File, FileTimes};
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let keep = dir.path().join("kept");
        std::fs::create_dir_all(&keep).unwrap();
        let old = SystemTime::now() - Duration::from_secs(100 * 24 * 3600);
        for name in ["old.jpg", "old.json", "new.jpg", "new.json"] {
            std::fs::write(keep.join(name), b"x").unwrap();
        }
        for name in ["old.jpg", "old.json"] {
            File::options()
                .write(true)
                .open(keep.join(name))
                .unwrap()
                .set_times(FileTimes::new().set_modified(old))
                .unwrap();
        }
        let accounts = crate::auth::Accounts::temp(&["friend@example.com".into()], &[]);
        let friend = accounts.uid("friend@example.com");
        let reports =
            crate::reports::Reports::open(accounts.path(), Some(keep.join("reports"))).unwrap();
        let r = crate::reports::NewReport {
            reporter: Some(friend),
            request_id: "3f9c2a7e61b04d0c".into(),
            what: "wrong_wall".into(),
            status: "match".into(),
            ..Default::default()
        };
        let (fresh, _) = reports.add(&r, Some(b"\xFF\xD8\xFFjpeg")).unwrap();
        let st = Server::new(
            Index { references: vec![] },
            &[KEY.into()],
            Some(keep.clone()),
            150.0,
            1,
            None,
            Some((crate::auth::testing::verifier(), accounts)),
        )
        .unwrap()
        .with_web(crate::web::WebConfig::new(
            vec!["https://climbid.app".into()],
            crate::auth::testing::CLIENT_ID.into(),
        ))
        .unwrap()
        .with_reports(reports)
        .unwrap()
        .with_storage(
            crate::storage::Storage::default(),
            crate::storage::Retention {
                keep_days: 90,
                report_photo_days: 0,
            },
        );
        // The old kept photo goes; the report is open and new, so its photo stays.
        assert_eq!(
            st.sweep(),
            crate::storage::Swept {
                kept_photos: 1,
                report_photos: 0
            }
        );
        assert!(!keep.join("old.jpg").exists() && !keep.join("old.json").exists());
        assert!(keep.join("new.jpg").exists() && keep.join("new.json").exists());
        st.reports
            .as_ref()
            .unwrap()
            .resolve(&fresh, friend, true)
            .unwrap();
        // Resolved now, with zero days to keep: gone once a second has passed.
        std::thread::sleep(Duration::from_millis(1100));
        assert_eq!(
            st.sweep(),
            crate::storage::Swept {
                kept_photos: 0,
                report_photos: 1
            }
        );
        assert!(
            keep.join("new.jpg").exists(),
            "kept photos under 90 days stay"
        );
        assert_eq!(st.reports.as_ref().unwrap().photo(&fresh).unwrap(), None);
    }

    #[tokio::test]
    async fn opt_in_without_a_keep_dir_keeps_nothing() {
        let app = app(server(None));
        let mut f = near();
        f.push(("keep_photo", "true".into()));
        let (_, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &fields(&f)).await;
        assert_eq!(v["photo_kept"], false);
    }

    #[test]
    fn each_key_gets_a_burst_then_its_hourly_rate() {
        let st = Server::new(
            Index { references: vec![] },
            &["a".into(), "b".into()],
            None,
            150.0,
            1,
            Some(60),
            None,
        )
        .unwrap();
        let (a, b) = ([1u8; 32], [2u8; 32]);
        let t0 = Instant::now();
        for _ in 0..10 {
            assert_eq!(st.take(a, t0), Ok(()));
        }
        // 60 an hour is one a minute: the 11th waits a minute.
        assert_eq!(st.take(a, t0), Err(60));
        // Another key has its own bucket.
        assert_eq!(st.take(b, t0), Ok(()));
        // A minute on, one more is allowed.
        let t1 = t0 + std::time::Duration::from_secs(60);
        assert_eq!(st.take(a, t1), Ok(()));
        assert!(st.take(a, t1).is_err());
    }

    #[tokio::test]
    async fn over_the_rate_is_busy_with_the_wait() {
        let index = Index { references: vec![] };
        let st =
            Arc::new(Server::new(index, &[KEY.into()], None, 150.0, 1, Some(1), None).unwrap());
        let app = app(st);
        let mut last = None;
        for _ in 0..11 {
            last = Some(post(&app, Some(KEY), Some(&jpeg(7)), &[]).await);
        }
        let (status, headers, v) = last.unwrap();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_fits("Error", &v);
        assert_eq!(v["error"]["code"], "busy");
        assert!(
            headers[header::RETRY_AFTER]
                .to_str()
                .unwrap()
                .parse::<u32>()
                .unwrap()
                > 3000
        );
    }

    #[test]
    fn keys_file_skips_blanks_and_comments() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("keys");
        std::fs::write(&p, "# app builds\nabc123  # pixel\n\n  def456\n").unwrap();
        assert_eq!(read_keys_file(&p).unwrap(), ["abc123", "def456"]);
        assert!(
            Server::new(
                Index { references: vec![] },
                &[" ".into()],
                None,
                150.0,
                1,
                None,
                None
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn with_no_wait_a_taken_slot_is_busy_at_once() {
        let st = server_waiting(Duration::ZERO);
        let _held = st.slots.sem.clone().try_acquire_owned().unwrap();
        let app = app(st);
        let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &[]).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(v["error"]["code"], "busy");
    }

    #[tokio::test]
    async fn identify_waits_for_a_slot_freed_within_the_wait() {
        let st = server_waiting(SLOT_WAIT);
        let held = st.slots.sem.clone().try_acquire_owned().unwrap();
        let slots = st.slots.clone();
        let app = app(st);
        let req =
            tokio::spawn(
                async move { post(&app, Some(KEY), Some(&jpeg(7)), &fields(&near())).await },
            );
        // The request reads its photo, then waits for the slot.
        crate::testing::wait_until("identify to wait for the slot", || slots.waiting() == 1).await;
        drop(held);
        let (status, _, v) = req.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["status"], "match");
        assert_eq!(slots.waiting(), 0, "the waiting count is given back");
    }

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

    #[test]
    fn only_a_photos_newest_change_counts() {
        let c = Changes::default();
        let first = c.record("wall", false);
        let second = c.record("wall", false);
        assert!(!c.is_latest("wall", first), "an older save must not land");
        assert!(c.is_latest("wall", second));
        let other = c.record("other", false);
        assert!(c.is_latest("other", other), "photos are counted apart");
        assert!(c.deleted().is_empty());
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

    #[tokio::test]
    async fn identify_leaves_out_a_photo_deleted_but_not_yet_dropped() {
        let st = server_waiting(SLOT_WAIT);
        st.changes.record("wall", true);
        let app = app(st.clone());
        let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &fields(&near())).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_ne!(v["status"], "match", "matched a deleted photo: {v}");
        assert_eq!(st.index.read().unwrap().references.len(), 1);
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
