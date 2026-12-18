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

use crate::auth::GoogleVerifier;
use crate::limit::Limiter;
use anyhow::{Context, Result};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use climbid_engine_matcher::identify::Index;
use climbid_engine_matcher::transfer::Params;
use climbid_engine_store::accounts::Accounts;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::Semaphore;

mod access;
mod error;
mod form;
mod identify;
mod index_updates;
mod slots;
#[cfg(test)]
mod test_fixtures;

use access::hash_keys;
pub use access::read_keys_file;
pub use error::ApiError;
pub(crate) use form::{number, read_form};
pub(crate) use identify::identify_as;
use identify::identify_handler;
pub use identify::{IdentifyResponse, enrich};
pub(crate) use index_updates::{Changes, index_summary, index_updater, warm_up};
pub(crate) use slots::{Background, Slots};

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
    pub(crate) captures: Option<Arc<climbid_engine_store::capture::Store>>,
    /// "This is wrong" reports, when configured: needs the web pages.
    pub(crate) reports: Option<Arc<climbid_engine_store::reports::Reports>>,
    /// Where reference features are cached, when the desk is on.
    pub(crate) cache: Option<PathBuf>,
    /// Lines suggested from the identify page, when configured: needs captures.
    pub(crate) suggestions: Option<Arc<climbid_engine_store::suggestions::Suggestions>>,
    /// Sends "Email me a sign-in link" emails, when configured: needs the web pages.
    pub(crate) mailer: Option<Arc<dyn crate::email_link::Mailer>>,
    /// "Ask what went wrong" after a miss, when configured: needs the web pages.
    pub(crate) coach: Option<Arc<crate::coach::Coach>>,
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
    pub(crate) storage: climbid_engine_store::storage::Storage,
    /// How long kept identify photos and report photos stay (see [`Server::sweep`]).
    pub(crate) retention: climbid_engine_store::storage::Retention,
    /// Identify counters for the health page: counts only, never photos.
    pub(crate) metrics: Arc<climbid_engine_store::metrics::Metrics>,
    /// Web answers that found no wall, which the climber may still ask to keep
    /// the photo of (see `kept.rs`). Fingerprints only, never photos.
    pub(crate) misses: crate::kept::Misses,
    /// Fetching a newer climbid-data pack from the Health page, when configured:
    /// needs the desk (see `pack_update.rs`).
    pub(crate) pack_updates: Option<Arc<crate::pack_update::PackUpdates>>,
    /// A staging copy (`--staging`): the web app says so, and Field Mode may
    /// send photos taken at a pretend location, which the real server refuses.
    pub(crate) staging: bool,
    /// The browser's extraction module the web app serves, if this build has
    /// one (`extract_module.rs`). With it, the web page extracts features on
    /// every phone and sends those instead of the photo (issue 151); the API
    /// takes features from any key either way.
    pub(crate) extract: Option<crate::extract_module::ExtractModule>,
    /// Who may download crags to identify on the phone with no signal (issue
    /// 167, `offline.rs`). Needs the browser module too.
    pub(crate) offline_identify: Rollout,
    /// Crag downloads per account.
    pub(crate) offline_limit: Limiter<i64>,
}

/// Who gets a feature that is rolled out a step at a time (offline identify):
/// off, super admins first, then every climber.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Rollout {
    /// Nobody.
    #[default]
    Off,
    /// Super admins only, to try it out.
    SuperAdmins,
    /// Every climber.
    Everyone,
}

impl Rollout {
    /// Whether someone with `role` gets it.
    #[must_use]
    pub fn allows(self, role: climbid_engine_store::accounts::Role) -> bool {
        match self {
            Self::Off => false,
            Self::SuperAdmins => role == climbid_engine_store::accounts::Role::SuperAdmin,
            Self::Everyone => true,
        }
    }
}

/// What [`Server::operator`] turns on. Each part is off when `None`.
#[derive(Default)]
pub struct OperatorParts {
    /// The desk's photos and pack, with the feature cache new references use.
    pub desk: Option<(crate::desk::State, PathBuf)>,
    pub reports: Option<climbid_engine_store::reports::Reports>,
    /// Needs the desk.
    pub captures: Option<climbid_engine_store::capture::Store>,
    /// Needs captures.
    pub suggestions: Option<climbid_engine_store::suggestions::Suggestions>,
    pub metrics: Option<climbid_engine_store::metrics::Metrics>,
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
pub const ANON_WRITE_BURST: u32 = 20;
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
        let mut s = Self::bare(index, radius_m, max_inflight);
        s.key_hashes = key_hashes;
        s.key_limit = rate_per_hour
            .filter(|&r| r > 0)
            .map(|r| Limiter::new(r, BURST));
        s.keep_dir = keep_dir;
        s.sign_in = sign_in;
        Ok(s)
    }

    /// A server with nothing turned on and no way in: no keys, no sign-in, no web.
    fn bare(index: Index, radius_m: f64, max_inflight: usize) -> Self {
        Self {
            index: Arc::new(RwLock::new(index)),
            key_hashes: Vec::new(),
            batch_key_hashes: Vec::new(),
            keep_dir: None,
            radius_m,
            params: Params::default(),
            slots: Slots::new(max_inflight),
            slot_wait: SLOT_WAIT,
            changes: Arc::default(),
            background: Background::default(),
            key_limit: None,
            sign_in_limit: Limiter::new(SIGN_IN_PER_HOUR, SIGN_IN_BURST),
            stranger_link_limit: Limiter::per_day(
                climbid_engine_store::email_links::STRANGER_LINKS_PER_NETWORK_PER_DAY,
                climbid_engine_store::email_links::STRANGER_LINKS_BURST,
            ),
            sign_in: None,
            web: None,
            desk: None,
            captures: None,
            reports: None,
            suggestions: None,
            cache: None,
            mailer: None,
            coach: None,
            digest_hour: None,
            uploads: Arc::new(Semaphore::new(MAX_UPLOADS)),
            anon_write_limit: Limiter::new(ANON_WRITES_PER_HOUR, ANON_WRITE_BURST),
            storage: climbid_engine_store::storage::Storage::default(),
            retention: climbid_engine_store::storage::Retention::default(),
            metrics: Arc::new(climbid_engine_store::metrics::Metrics::memory()),
            pack_updates: None,
            staging: false,
            offline_identify: Rollout::Off,
            offline_limit: Limiter::per_day(crate::offline::PER_DAY, crate::offline::BURST),
            extract: crate::extract_module::ExtractModule::built_in(),
            misses: crate::kept::Misses::default(),
        }
    }

    /// The same data and logic as `serve`, for the operator's MCP server
    /// (`climbid-engine mcp`), which calls it in process and serves no HTTP: no
    /// keys, no sign-in, no web pages. Each part is on when given, as `serve`
    /// turns it on, but without the web pages it would otherwise need. One
    /// identify runs at a time.
    pub fn operator(index: Index, radius_m: f64, parts: OperatorParts) -> Self {
        let mut s = Self::bare(index, radius_m, 1);
        if let Some((desk, cache)) = parts.desk {
            s = s.attach_desk(desk, cache);
        }
        s.reports = parts.reports.map(Arc::new);
        // Captures and suggestions need the desk, as for `serve`.
        if s.desk.is_some() {
            s.captures = parts.captures.map(Arc::new);
        }
        if s.captures.is_some() {
            s.suggestions = parts.suggestions.map(Arc::new);
        }
        if let Some(m) = parts.metrics {
            s.metrics = Arc::new(m);
        }
        s
    }

    /// Waits until every job started in the background has finished: index
    /// rebuilds after a save, and lines carried to other photos after an
    /// approval. For callers that must report the result, such as the
    /// operator's MCP server.
    pub async fn settle(&self) {
        while self.background.running() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Keys that open the batch routes (`/v1/batch/...`): blank ones are skipped.
    #[must_use]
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
    pub fn with_desk(self, desk: crate::desk::State, cache: PathBuf) -> Result<Self> {
        anyhow::ensure!(
            self.web.is_some(),
            "the desk needs the web pages (--web-origin)"
        );
        Ok(self.attach_desk(desk, cache))
    }

    fn attach_desk(mut self, desk: crate::desk::State, cache: PathBuf) -> Self {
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
        self
    }

    /// Turns on "This is wrong" reports from the identify page, and the review
    /// page at `/reports` for crag admins and super admins.
    /// The desk's state, when the desk is on.
    pub fn desk(&self) -> Option<&Arc<crate::desk::State>> {
        self.desk.as_ref()
    }

    /// The reports store, when reports are on.
    pub fn reports(&self) -> Option<&Arc<climbid_engine_store::reports::Reports>> {
        self.reports.as_ref()
    }

    /// The suggested-lines store, when suggestions are on.
    pub fn suggestions(&self) -> Option<&Arc<climbid_engine_store::suggestions::Suggestions>> {
        self.suggestions.as_ref()
    }

    /// The identify counters (the health page's).
    pub fn metrics(&self) -> &Arc<climbid_engine_store::metrics::Metrics> {
        &self.metrics
    }

    /// The people, their roles and sessions, when sign-in is on.
    pub fn accounts(&self) -> Option<&Accounts> {
        self.sign_in.as_ref().map(|(_, a)| a)
    }

    pub fn with_reports(mut self, reports: climbid_engine_store::reports::Reports) -> Result<Self> {
        anyhow::ensure!(self.web.is_some(), "reports need the web pages");
        self.reports = Some(Arc::new(reports));
        Ok(self)
    }

    /// Turns on the capture page's uploads (`POST /web/captures`). New photos show
    /// up on the desk straight away.
    pub fn with_captures(mut self, store: climbid_engine_store::capture::Store) -> Result<Self> {
        anyhow::ensure!(self.desk.is_some(), "capture needs the desk");
        self.captures = Some(Arc::new(store));
        Ok(self)
    }

    /// Turns on lines from everyone (`/suggest/`, `/web/suggestions`). Suggested
    /// photos become captures, so this needs the capture store.
    pub fn with_suggestions(
        mut self,
        s: climbid_engine_store::suggestions::Suggestions,
    ) -> Result<Self> {
        anyhow::ensure!(self.captures.is_some(), "suggestions need captures");
        self.suggestions = Some(Arc::new(s));
        Ok(self)
    }

    /// Keeps the health page's identify counters in `metrics` (a database file)
    /// instead of in memory only.
    #[must_use]
    pub fn with_metrics(mut self, metrics: climbid_engine_store::metrics::Metrics) -> Self {
        self.metrics = Arc::new(metrics);
        self
    }

    /// Turns on sign-in by emailed link (`/web/email-link`, `/signin`).
    pub fn with_mailer(mut self, mailer: Arc<dyn crate::email_link::Mailer>) -> Result<Self> {
        anyhow::ensure!(self.web.is_some(), "email sign-in needs the web pages");
        self.mailer = Some(mailer);
        Ok(self)
    }

    /// Turns on photo coaching after a miss (`POST /web/identify/coach`).
    pub fn with_coach(mut self, coach: crate::coach::Coach) -> Result<Self> {
        anyhow::ensure!(self.web.is_some(), "photo coaching needs the web pages");
        self.coach = Some(Arc::new(coach));
        Ok(self)
    }

    /// Refuses uploads when the disk they go to has less free space than
    /// `storage` asks for, and sets how long kept photos stay.
    #[must_use]
    pub fn with_storage(
        mut self,
        storage: climbid_engine_store::storage::Storage,
        retention: climbid_engine_store::storage::Retention,
    ) -> Self {
        self.storage = storage;
        self.retention = retention;
        self
    }

    /// Deletes kept identify photos and report photos past their retention.
    /// Blocking: file and SQLite work. A failure is logged and the rest goes on.
    pub fn sweep(&self) -> climbid_engine_store::storage::Swept {
        let mut swept = climbid_engine_store::storage::Swept::default();
        if let Some(dir) = &self.keep_dir {
            match self.retention.sweep_kept(dir, SystemTime::now()) {
                Ok(n) => swept.kept_photos = n,
                Err(e) => eprintln!("retention: sweeping {}: {e}", dir.display()),
            }
        }
        if let Some(reports) = &self.reports {
            let now = climbid_engine_store::clock::now_unix();
            match reports.expire_photos(&self.retention, now) {
                Ok(n) => swept.report_photos = n,
                Err(e) => eprintln!("retention: report photos: {e:#}"),
            }
        }
        if swept != climbid_engine_store::storage::Swept::default() {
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

    /// Lets super admins fetch and install a newer climbid-data pack from the
    /// Health page while the server runs. Needs the desk, whose pack it swaps.
    pub fn with_pack_updates(mut self, updates: crate::pack_update::PackUpdates) -> Result<Self> {
        anyhow::ensure!(
            self.desk.is_some(),
            "pack updates need the desk (--web-origin)"
        );
        self.pack_updates = Some(Arc::new(updates));
        Ok(self)
    }

    /// Waits up to `wait` for an identify slot instead of [`SLOT_WAIT`]. Zero
    /// answers busy at once when every slot is taken.
    #[must_use]
    pub fn with_slot_wait(mut self, wait: Duration) -> Self {
        self.slot_wait = wait;
        self
    }

    /// Serves `module` instead of the one built in (tests), or none.
    #[must_use]
    pub fn with_extract_module(
        mut self,
        module: Option<crate::extract_module::ExtractModule>,
    ) -> Self {
        self.extract = module;
        self
    }

    /// The extraction module served, if any.
    #[must_use]
    pub fn extract_module(&self) -> Option<crate::extract_module::ExtractModule> {
        self.extract
    }

    /// Who may download crags for offline identify: off (the default), super
    /// admins or every signed-in account.
    #[must_use]
    pub fn with_offline_identify(mut self, who: Rollout) -> Self {
        self.offline_identify = who;
        self
    }

    /// Whether someone with `role` may download crags and identify on the phone.
    pub(crate) fn offline_identify_for(&self, role: climbid_engine_store::accounts::Role) -> bool {
        self.extract.is_some() && self.offline_identify.allows(role)
    }

    /// Whether the web page extracts on the phone: for everyone, whenever
    /// there is a module to extract with.
    pub(crate) fn phone_features(&self) -> bool {
        self.extract.is_some()
    }

    /// Marks this server as a staging copy (see [`Server::staging`]).
    #[must_use]
    pub fn with_staging(mut self, staging: bool) -> Self {
        self.staging = staging;
        self
    }

    /// Allows `n` photo uploads at once instead of [`MAX_UPLOADS`].
    #[must_use]
    pub fn with_max_uploads(mut self, n: usize) -> Self {
        self.uploads = Arc::new(Semaphore::new(n.max(1)));
        self
    }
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
    serve_with(server, host, port, |_| Ok(Router::new())).await
}

/// [`serve`], with more routes from `extra`, which is given the server once it
/// is shared: the operator's MCP endpoint (`serve --mcp`), which lives in a
/// crate that builds on this one. They sit behind the same layers as the rest.
pub async fn serve_with(
    server: Server,
    host: &str,
    port: u16,
    extra: impl FnOnce(&Arc<Server>) -> Result<Router<Arc<Server>>>,
) -> Result<()> {
    let listener = tokio::net::TcpListener::bind((host, port))
        .await
        .with_context(|| format!("listening on {host}:{port}"))?;
    println!(
        "climbid-engine serve: {}, {} API key(s), photos {}",
        index_summary(
            &server
                .index
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        ),
        server.key_hashes.len(),
        match &server.keep_dir {
            Some(d) => format!("kept on opt-in in {}", d.display()),
            None => "never kept (no --keep-dir)".into(),
        }
    );
    println!("listening on http://{host}:{port}/v1/identify");
    let server = Arc::new(server);
    let extra = extra(&server)?;
    crate::digest::start(&server);
    tokio::spawn(sweep_forever(Arc::downgrade(&server)));
    tokio::spawn(crate::health::flush_forever(server.metrics.clone()));
    warm_up(server.slots.clone());
    // The peer address keys the sign-in limit (see `limit::client_ip`).
    axum::serve(
        listener,
        app_with(server, extra).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

/// Runs the retention sweep at startup and every [`climbid_engine_store::storage::SWEEP_EVERY`],
/// off the request threads, until the server is dropped.
async fn sweep_forever(server: std::sync::Weak<Server>) {
    let mut every = tokio::time::interval(climbid_engine_store::storage::SWEEP_EVERY);
    loop {
        every.tick().await;
        let Some(st) = server.upgrade() else { return };
        if let Err(e) = tokio::task::spawn_blocking(move || st.sweep()).await {
            eprintln!("retention: sweep failed: {e}");
        }
    }
}

pub fn app(server: Arc<Server>) -> Router {
    app_with(server, Router::new())
}

/// [`app`] with `extra` routes merged in, behind the same layers.
pub fn app_with(server: Arc<Server>, extra: Router<Arc<Server>>) -> Router {
    // Canonical lines from desk saves: a climb redrawn on the desk is redrawn on
    // the wall's other reference photos too. Weak, so the desk doesn't keep the
    // server alive.
    if let Some(desk) = &server.desk {
        let weak = Arc::downgrade(&server);
        desk.set_on_edit(Arc::new(move |id, climbs| {
            if let Some(st) = weak.upgrade() {
                // A face's key saved: its angles follow (docs/faces.md).
                if let Some(desk) = &st.desk {
                    for face in crate::faces::faces_keyed_by(desk, &id) {
                        let job =
                            crate::faces::recarry(st.clone(), face, Some(climbs.clone()), false);
                        st.background.spawn(job);
                    }
                }
                let job = crate::suggest::spread(st.clone(), id, Some(climbs), false);
                st.background.spawn(job);
            }
        }));
        let weak = Arc::downgrade(&server);
        desk.set_on_face(Arc::new(move |face, only, replace_drawn| {
            if let Some(st) = weak.upgrade() {
                let job = crate::faces::recarry(st.clone(), face, only, replace_drawn);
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
        .merge(extra)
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

// Shaping an identification into an answer lives in the matcher, so the phone
// shapes its offline answers with the same code (issue 167).
pub use climbid_engine_matcher::answer::{
    ClimbOut, ImageSize, LineOut, Miss, PhotoStats, RETAKE_CODES, Shaped, SuggestionOut,
    retake_hint, shape,
};

#[cfg(test)]
mod tests {
    use super::test_fixtures::KEY;
    use super::*;

    #[test]
    fn the_sweep_clears_old_kept_and_report_photos_and_nothing_else() {
        use std::fs::{File, FileTimes};
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let keep = dir.path().join("kept");
        std::fs::create_dir_all(&keep).unwrap();
        let old = SystemTime::now() - Duration::from_hours(2400);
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
        let accounts =
            climbid_engine_store::accounts::Accounts::temp(&["friend@example.com".into()], &[]);
        let friend = accounts.uid("friend@example.com");
        let reports = climbid_engine_store::reports::Reports::open(
            accounts.path(),
            Some(keep.join("reports")),
        )
        .unwrap();
        let r = climbid_engine_store::reports::NewReport {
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
            climbid_engine_store::storage::Storage::default(),
            climbid_engine_store::storage::Retention {
                keep_days: 90,
                report_photo_days: 0,
            },
        );
        // The old kept photo goes; the report is open and new, so its photo stays.
        assert_eq!(
            st.sweep(),
            climbid_engine_store::storage::Swept {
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
            climbid_engine_store::storage::Swept {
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
}
