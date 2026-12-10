//! Server health for super admins at `/health`: how identify is doing (answer,
//! no-match, no-coverage and busy rates, p50 and p95 time), climbers' reports per
//! wall over the last weeks, and what the server holds right now.
//!
//! - `GET /web/health` (super admins): the numbers the page shows.
//!
//! Privacy: these are counters only. Each identify adds one to an hourly count
//! for its outcome and one to a time bucket. No photo, location, account,
//! request id or wall is recorded, so nothing here can be traced to a climber.
//!
//! Counts collect in memory and are written to `metrics.db` (next to the
//! accounts) once a minute and whenever the page asks, so a restart loses at
//! most a minute of counts. Hours older than [`KEEP_DAYS`] are dropped.

use crate::serve::{ApiError, Server};
use crate::web::{asset, not_found, page, web, web_user};
use anyhow::{Context, Result};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const HEALTH_HTML: &str = include_str!("../web/app/health.html");
const HEALTH_JS: &str = include_str!("../web/app/health.js");

/// Hourly counts older than this are deleted.
pub const KEEP_DAYS: i64 = 90;
/// Days in the page's day-by-day table.
const DAYS_SHOWN: i64 = 30;
/// Weeks of reports per wall on the page.
const REPORT_WEEKS: i64 = 8;
/// Walls in the reports table, most reported first.
const REPORT_WALLS: usize = 20;
/// How often counts in memory are written to the database.
const FLUSH_EVERY: Duration = Duration::from_secs(60);

const HOUR: i64 = 3600;
const DAY: i64 = 86_400;
const WEEK: i64 = 7 * DAY;

/// Upper bounds, in milliseconds, of the identify time buckets. An identify
/// slower than the last bound counts in the last bucket.
pub const MS_BOUNDS: [u32; 16] = [
    250, 500, 750, 1000, 1500, 2000, 3000, 4000, 5000, 6000, 8000, 10_000, 15_000, 20_000, 30_000,
    120_000,
];

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/health", get(|s| page(s, HEALTH_HTML)))
        .route(
            "/web/health.js",
            get(|s| asset(s, "text/javascript", HEALTH_JS)),
        )
        .route("/web/health", get(health))
}

/// How one identify request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Match,
    NoMatch,
    NoCoverage,
    /// Every identify slot was taken: 503 `busy`.
    Busy,
    /// Over the caller's hourly allowance: 503 `busy` with a longer wait.
    Limited,
    /// Refused before matching: a bad form, not a JPEG, too large.
    Refused,
    /// The server failed (500).
    Failed,
}

impl Outcome {
    /// The outcome of an answered identify, from its `status`.
    pub fn of_status(status: &str) -> Self {
        match status {
            "match" => Self::Match,
            "no_coverage" => Self::NoCoverage,
            _ => Self::NoMatch,
        }
    }
}

/// One hour's counts (or the sum of several).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Counts {
    #[serde(default)]
    pub matched: u64,
    #[serde(default)]
    pub no_match: u64,
    #[serde(default)]
    pub no_coverage: u64,
    #[serde(default)]
    pub busy: u64,
    #[serde(default)]
    pub limited: u64,
    #[serde(default)]
    pub refused: u64,
    #[serde(default)]
    pub failed: u64,
    /// Answered identifies per time bucket ([`MS_BOUNDS`]).
    #[serde(default)]
    pub ms: Vec<u64>,
}

impl Counts {
    fn add_outcome(&mut self, o: Outcome, took: Option<Duration>) {
        match o {
            Outcome::Match => self.matched += 1,
            Outcome::NoMatch => self.no_match += 1,
            Outcome::NoCoverage => self.no_coverage += 1,
            Outcome::Busy => self.busy += 1,
            Outcome::Limited => self.limited += 1,
            Outcome::Refused => self.refused += 1,
            Outcome::Failed => self.failed += 1,
        }
        if let Some(t) = took {
            let ms = u32::try_from(t.as_millis()).unwrap_or(u32::MAX);
            let i = MS_BOUNDS
                .iter()
                .position(|&b| ms <= b)
                .unwrap_or(MS_BOUNDS.len() - 1);
            self.ms.resize(MS_BOUNDS.len(), 0);
            self.ms[i] += 1;
        }
    }

    fn merge(&mut self, o: &Counts) {
        self.matched += o.matched;
        self.no_match += o.no_match;
        self.no_coverage += o.no_coverage;
        self.busy += o.busy;
        self.limited += o.limited;
        self.refused += o.refused;
        self.failed += o.failed;
        if self.ms.len() < o.ms.len() {
            self.ms.resize(o.ms.len(), 0);
        }
        for (a, b) in self.ms.iter_mut().zip(&o.ms) {
            *a += b;
        }
    }

    /// Identifies that got an answer: match, no match or no coverage.
    pub fn answered(&self) -> u64 {
        self.matched + self.no_match + self.no_coverage
    }

    /// The upper bound, in ms, of the bucket holding the `q` quantile of
    /// answered identify times (0.5 for p50). None with no timed identify.
    pub fn quantile_ms(&self, q: f64) -> Option<u32> {
        let total: u64 = self.ms.iter().sum();
        if total == 0 {
            return None;
        }
        // The smallest bucket whose running count reaches q of the total.
        let want = ((total as f64) * q).ceil().max(1.0) as u64;
        let mut seen = 0;
        for (i, n) in self.ms.iter().enumerate() {
            seen += n;
            if seen >= want {
                return MS_BOUNDS.get(i).copied();
            }
        }
        MS_BOUNDS.last().copied()
    }
}

/// Identify counters: hourly counts in memory, written to SQLite.
pub struct Metrics {
    db: Mutex<Connection>,
    /// Counts not yet written, by the hour they started (unix seconds).
    pending: Mutex<BTreeMap<i64, Counts>>,
    started: Instant,
    started_unix: i64,
}

impl Metrics {
    /// Opens (or creates) the counters database. `:memory:` keeps them in memory.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        // It shares the one database file with everything else.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS identify_hours (
               hour_unix INTEGER PRIMARY KEY,
               counts    TEXT NOT NULL
             );",
        )?;
        Ok(Self {
            db: Mutex::new(conn),
            pending: Mutex::default(),
            started: Instant::now(),
            started_unix: now_unix(),
        })
    }

    /// Counters kept in memory only, until the server stops.
    pub fn memory() -> Self {
        Self::open(Path::new(":memory:")).expect("an in-memory database opens")
    }

    /// Counts one identify that ended now. `took`: how long matching took, for
    /// answered identifies.
    pub fn record(&self, outcome: Outcome, took: Option<Duration>) {
        self.record_at(now_unix(), outcome, took);
    }

    pub fn record_at(&self, unix: i64, outcome: Outcome, took: Option<Duration>) {
        let hour = unix - unix.rem_euclid(HOUR);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(hour)
            .or_default()
            .add_outcome(outcome, took);
    }

    /// Writes counts in memory to the database, and drops hours older than
    /// [`KEEP_DAYS`]. On failure the counts stay in memory for the next try.
    pub fn flush(&self, now: i64) -> Result<()> {
        let pending = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        let r = self.write(&pending, now);
        if r.is_err() {
            let mut p = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            for (h, c) in pending {
                p.entry(h).or_default().merge(&c);
            }
        }
        r
    }

    fn write(&self, pending: &BTreeMap<i64, Counts>, now: i64) -> Result<()> {
        let mut conn = self.db.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        for (hour, c) in pending {
            let old: Option<String> = tx
                .query_row(
                    "SELECT counts FROM identify_hours WHERE hour_unix = ?1",
                    [hour],
                    |r| r.get(0),
                )
                .optional()?;
            let mut sum = old
                .and_then(|t| serde_json::from_str::<Counts>(&t).ok())
                .unwrap_or_default();
            sum.merge(c);
            tx.execute(
                "INSERT INTO identify_hours (hour_unix, counts) VALUES (?1, ?2)
                 ON CONFLICT(hour_unix) DO UPDATE SET counts = excluded.counts",
                params![hour, serde_json::to_string(&sum)?],
            )?;
        }
        tx.execute(
            "DELETE FROM identify_hours WHERE hour_unix < ?1",
            [now - KEEP_DAYS * DAY],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Every stored hour from `since` on, written ones and those still in memory.
    /// The hour holding `since` is included.
    pub fn hours_since(&self, since: i64) -> Result<BTreeMap<i64, Counts>> {
        let from = since - since.rem_euclid(HOUR);
        let mut out = BTreeMap::new();
        {
            let conn = self.db.lock().unwrap_or_else(|e| e.into_inner());
            let mut stmt =
                conn.prepare("SELECT hour_unix, counts FROM identify_hours WHERE hour_unix >= ?1")?;
            let rows = stmt.query_map([from], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (h, text) = row?;
                if let Ok(c) = serde_json::from_str::<Counts>(&text) {
                    out.insert(h, c);
                }
            }
        }
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        for (h, c) in pending.range(from..) {
            out.entry(*h).or_insert_with(Counts::default).merge(c);
        }
        Ok(out)
    }

    /// Writes counts to the database every minute, for as long as the server runs.
    pub async fn flush_forever(self: Arc<Self>) {
        let mut tick = tokio::time::interval(FLUSH_EVERY);
        tick.tick().await; // The first tick is now.
        let mut failing = false;
        loop {
            tick.tick().await;
            let m = self.clone();
            let r = tokio::task::spawn_blocking(move || m.flush(now_unix())).await;
            match r {
                Ok(Ok(())) => failing = false,
                Ok(Err(e)) if !failing => {
                    failing = true;
                    eprintln!("health: couldn't write counters (kept in memory): {e:#}");
                }
                Err(e) if !failing => {
                    failing = true;
                    eprintln!("health: writing counters failed: {e}");
                }
                _ => {}
            }
        }
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

// ---- The page's numbers ----

/// Identify over one stretch of time.
#[derive(Debug, Serialize, PartialEq)]
pub struct Window {
    /// Requests that reached identify, whatever the outcome.
    pub requests: u64,
    /// Answered: match, no match or no coverage.
    pub answered: u64,
    pub matched: u64,
    pub no_match: u64,
    pub no_coverage: u64,
    pub busy: u64,
    pub limited: u64,
    pub refused: u64,
    pub failed: u64,
    /// Share of answered identifies that matched; None with none answered.
    pub match_rate: Option<f64>,
    pub no_match_rate: Option<f64>,
    pub no_coverage_rate: Option<f64>,
    /// Share of requests turned away busy (slots full or over the allowance).
    pub busy_rate: Option<f64>,
    /// Upper bound of the bucket holding the median matching time, in ms.
    pub p50_ms: Option<u32>,
    pub p95_ms: Option<u32>,
}

impl Window {
    pub fn of(c: &Counts) -> Self {
        let answered = c.answered();
        let requests = answered + c.busy + c.limited + c.refused + c.failed;
        let rate = |n: u64, of: u64| (of > 0).then(|| n as f64 / of as f64);
        Self {
            requests,
            answered,
            matched: c.matched,
            no_match: c.no_match,
            no_coverage: c.no_coverage,
            busy: c.busy,
            limited: c.limited,
            refused: c.refused,
            failed: c.failed,
            match_rate: rate(c.matched, answered),
            no_match_rate: rate(c.no_match, answered),
            no_coverage_rate: rate(c.no_coverage, answered),
            busy_rate: rate(c.busy + c.limited, requests),
            p50_ms: c.quantile_ms(0.5),
            p95_ms: c.quantile_ms(0.95),
        }
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Day {
    /// Midnight UTC that starts the day, in unix seconds.
    pub day_unix: i64,
    #[serde(flatten)]
    pub window: Window,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct WallReports {
    pub area_uuid: String,
    pub name: Option<String>,
    /// Climbers' reports in each week of [`ReportsOut::weeks`], oldest first.
    pub weeks: Vec<u32>,
    pub total: u32,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct ReportsOut {
    /// Start of each week shown, unix seconds, oldest first.
    pub weeks: Vec<i64>,
    /// Most reported walls first.
    pub walls: Vec<WallReports>,
}

#[derive(Debug, Serialize)]
pub struct Live {
    pub started_unix: i64,
    pub uptime_s: u64,
    /// Reference photos identify matches against (photos with lines).
    pub references: usize,
    /// Photos on the desk, with or without lines.
    pub desk_photos: Option<usize>,
    /// Identify slots free right now.
    pub slots_free: usize,
    /// The server process's resident memory, where the system says (Linux).
    pub memory_mb: Option<u64>,
    /// The commit this binary was built from (`dev` for local builds).
    pub commit: &'static str,
    /// When it was built (0 for local builds).
    pub built_unix: i64,
}

#[derive(Debug, Serialize)]
pub struct HealthOut {
    pub now_unix: i64,
    pub last_hour: Window,
    pub last_day: Window,
    pub last_week: Window,
    /// The last [`DAYS_SHOWN`] days, oldest first, today last.
    pub days: Vec<Day>,
    /// Upper bounds of the time buckets, for the page's legend.
    pub ms_bounds: &'static [u32],
    /// Answered identifies per time bucket over the last week.
    pub week_ms: Vec<u64>,
    /// None when reports are off on this server.
    pub reports: Option<ReportsOut>,
    pub live: Live,
}

/// Sums `hours` into the windows and days the page shows.
pub fn summarise(
    hours: &BTreeMap<i64, Counts>,
    now: i64,
) -> (Window, Window, Window, Vec<Day>, Vec<u64>) {
    let sum = |from: i64| {
        let mut c = Counts::default();
        for (_, h) in hours.range(from..) {
            c.merge(h);
        }
        c
    };
    let this_hour = now - now.rem_euclid(HOUR);
    let week = sum(now - WEEK);
    let mut week_ms = week.ms.clone();
    week_ms.resize(MS_BOUNDS.len(), 0);
    let today = now - now.rem_euclid(DAY);
    let days = (0..DAYS_SHOWN)
        .rev()
        .map(|back| {
            let start = today - back * DAY;
            let mut c = Counts::default();
            for (_, h) in hours.range(start..start + DAY) {
                c.merge(h);
            }
            Day {
                day_unix: start,
                window: Window::of(&c),
            }
        })
        .collect();
    (
        Window::of(&sum(this_hour)),
        Window::of(&sum(now - DAY)),
        Window::of(&week),
        days,
        week_ms,
    )
}

/// Reports per wall for the last [`REPORT_WEEKS`] weeks, most reported first.
pub fn reports_per_wall(
    rows: &[(String, i64, u32)],
    since: i64,
    names: impl Fn(&str) -> Option<String>,
) -> ReportsOut {
    let weeks: Vec<i64> = (0..REPORT_WEEKS).map(|i| since + i * WEEK).collect();
    let mut by: HashMap<&str, Vec<u32>> = HashMap::new();
    for (area, week, n) in rows {
        let i = (week - since).div_euclid(WEEK);
        if (0..REPORT_WEEKS).contains(&i) {
            by.entry(area.as_str())
                .or_insert_with(|| vec![0; REPORT_WEEKS as usize])[i as usize] += n;
        }
    }
    let mut walls: Vec<WallReports> = by
        .into_iter()
        .map(|(area, weeks)| WallReports {
            name: names(area),
            area_uuid: area.to_string(),
            total: weeks.iter().sum(),
            weeks,
        })
        .collect();
    walls.sort_by(|a, b| {
        b.total
            .cmp(&a.total)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.area_uuid.cmp(&b.area_uuid))
    });
    walls.truncate(REPORT_WALLS);
    ReportsOut { weeks, walls }
}

/// The process's resident memory in MB, from `/proc/self/status` (Linux only).
fn memory_mb() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = text.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

async fn health(State(st): State<Arc<Server>>, headers: HeaderMap) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(not_found());
    }
    let who = web_user(&st, &headers, false)?;
    if !who.is_super_admin() {
        return Err(ApiError::forbidden(
            "only super admins can see server health",
        ));
    }
    let st2 = st.clone();
    let out = tokio::task::spawn_blocking(move || build(&st2, now_unix()))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
    let mut r = Json(out).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

/// Everything the page shows, as of `now`.
pub(crate) fn build(st: &Server, now: i64) -> Result<HealthOut> {
    let m = &st.metrics;
    // Write first, so the page and the database agree; a failure only means the
    // newest counts are read from memory.
    if let Err(e) = m.flush(now) {
        eprintln!("health: couldn't write counters (kept in memory): {e:#}");
    }
    let today = now - now.rem_euclid(DAY);
    let hours = m.hours_since((today - (DAYS_SHOWN - 1) * DAY).min(now - WEEK))?;
    let (last_hour, last_day, last_week, days, week_ms) = summarise(&hours, now);
    let pack = st.desk.as_ref().and_then(|d| d.pack());
    let reports = match &st.reports {
        Some(r) => {
            // Weeks end now: the last one holds the past 7 days, this second included.
            let since = now - REPORT_WEEKS * WEEK + 1;
            let rows = r.weekly_by_area(since)?;
            Some(reports_per_wall(&rows, since, |a| {
                pack.and_then(|p| p.areas.get(a)).map(|x| x.name.clone())
            }))
        }
        None => None,
    };
    let references = st
        .index
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .references
        .len();
    Ok(HealthOut {
        now_unix: now,
        last_hour,
        last_day,
        last_week,
        days,
        ms_bounds: &MS_BOUNDS,
        week_ms,
        reports,
        live: Live {
            started_unix: m.started_unix,
            uptime_s: m.started.elapsed().as_secs(),
            references,
            desk_photos: st.desk.as_ref().map(|d| d.photo_count()),
            slots_free: st.slots.sem.available_permits(),
            memory_mb: memory_mb(),
            commit: crate::BUILD_COMMIT,
            built_unix: crate::BUILD_UNIX,
        },
    })
}

/// Servers for this module's and `coverage`'s route tests.
#[cfg(test)]
pub(crate) mod testing {
    use crate::auth::Accounts;
    use crate::auth::testing::{CLIENT_ID, verifier};
    use crate::serve::Server;
    use crate::web::WebConfig;
    use crate::web::tests::{CRAG, FRIEND, ORIGIN, PERRY};
    use climbid_engine_matcher::identify::Index;
    use std::path::Path;
    use std::sync::Arc;

    /// PERRY super admin, CRAG crag admin of `crag_areas`, FRIEND regular.
    pub(crate) fn accounts(crag_areas: &[&str]) -> Accounts {
        let a = Accounts::temp(&[PERRY.into(), CRAG.into(), FRIEND.into()], &[PERRY.into()]);
        a.set_role(a.by(PERRY), CRAG, crate::auth::Role::CragAdmin)
            .unwrap();
        let areas: Vec<String> = crag_areas.iter().map(|x| x.to_string()).collect();
        a.set_areas(a.by(PERRY), CRAG, &areas).unwrap();
        a
    }

    /// A server with the web app over `index`, and the desk when given.
    pub(crate) fn web_server(
        index: Index,
        crag_areas: &[&str],
        desk: Option<(crate::desk::State, &Path)>,
        reports: bool,
    ) -> Arc<Server> {
        let accounts = accounts(crag_areas);
        let db = accounts.path().to_path_buf();
        let s = Server::new(
            index,
            &["app-key".into()],
            None,
            150.0,
            1,
            None,
            Some((verifier(), accounts)),
        )
        .unwrap()
        // A taken slot answers busy at once, so tests needn't wait.
        .with_slot_wait(std::time::Duration::ZERO)
        .with_web(WebConfig::new(vec![ORIGIN.into()], CLIENT_ID.into()))
        .unwrap();
        let s = if reports {
            s.with_reports(crate::reports::Reports::open(&db, None).unwrap())
                .unwrap()
        } else {
            s
        };
        let s = match desk {
            Some((d, cache)) => s.with_desk(d, cache.to_path_buf()).unwrap(),
            None => s,
        };
        Arc::new(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_796_000_000 - 1_796_000_000 % DAY; // a midnight UTC

    fn ms(n: u64) -> Option<Duration> {
        Some(Duration::from_millis(n))
    }

    #[test]
    fn outcomes_count_into_their_hour() {
        let m = Metrics::memory();
        m.record_at(T + 10, Outcome::Match, ms(900));
        m.record_at(T + 3599, Outcome::NoMatch, ms(2500));
        m.record_at(T + 3600, Outcome::NoCoverage, ms(100));
        m.record_at(T + 3601, Outcome::Busy, None);
        m.record_at(T + 3602, Outcome::Limited, None);
        m.record_at(T + 3603, Outcome::Refused, None);
        m.record_at(T + 3604, Outcome::Failed, None);
        let h = m.hours_since(T).unwrap();
        assert_eq!(h.keys().copied().collect::<Vec<_>>(), vec![T, T + HOUR]);
        let first = &h[&T];
        assert_eq!((first.matched, first.no_match), (1, 1));
        assert_eq!(first.ms.iter().sum::<u64>(), 2, "both were timed");
        let second = &h[&(T + HOUR)];
        assert_eq!(
            (
                second.no_coverage,
                second.busy,
                second.limited,
                second.refused,
                second.failed
            ),
            (1, 1, 1, 1, 1)
        );
        assert_eq!(
            second.ms.iter().sum::<u64>(),
            1,
            "only the answered one is timed"
        );
    }

    #[test]
    fn times_fall_into_buckets_and_slow_ones_into_the_last() {
        let mut c = Counts::default();
        c.add_outcome(Outcome::Match, ms(0));
        c.add_outcome(Outcome::Match, ms(250));
        c.add_outcome(Outcome::Match, ms(251));
        c.add_outcome(Outcome::Match, ms(10 * 60 * 1000));
        assert_eq!(c.ms.len(), MS_BOUNDS.len());
        assert_eq!(c.ms[0], 2, "250 ms is in the first bucket, bounds included");
        assert_eq!(c.ms[1], 1);
        assert_eq!(
            c.ms[MS_BOUNDS.len() - 1],
            1,
            "ten minutes lands in the last"
        );
    }

    #[test]
    fn quantiles_are_bucket_upper_bounds() {
        let mut c = Counts::default();
        assert_eq!(c.quantile_ms(0.5), None, "nothing timed yet");
        for _ in 0..90 {
            c.add_outcome(Outcome::Match, ms(900)); // ≤ 1000
        }
        for _ in 0..10 {
            c.add_outcome(Outcome::NoMatch, ms(4500)); // ≤ 5000
        }
        assert_eq!(c.quantile_ms(0.5), Some(1000));
        assert_eq!(c.quantile_ms(0.9), Some(1000));
        assert_eq!(c.quantile_ms(0.95), Some(5000));
        let mut one = Counts::default();
        one.add_outcome(Outcome::Match, ms(1));
        assert_eq!(one.quantile_ms(0.95), Some(250));
    }

    #[test]
    fn rates_are_shares_of_the_right_total() {
        let mut c = Counts::default();
        for o in [
            Outcome::Match,
            Outcome::Match,
            Outcome::NoMatch,
            Outcome::NoCoverage,
        ] {
            c.add_outcome(o, ms(500));
        }
        c.add_outcome(Outcome::Busy, None);
        c.add_outcome(Outcome::Limited, None);
        c.add_outcome(Outcome::Refused, None);
        c.add_outcome(Outcome::Failed, None);
        let w = Window::of(&c);
        assert_eq!((w.requests, w.answered), (8, 4));
        assert_eq!(w.match_rate, Some(0.5));
        assert_eq!(w.no_match_rate, Some(0.25));
        assert_eq!(w.no_coverage_rate, Some(0.25));
        assert_eq!(
            w.busy_rate,
            Some(0.25),
            "busy and over-allowance, of every request"
        );
        let empty = Window::of(&Counts::default());
        assert_eq!(
            (empty.match_rate, empty.busy_rate, empty.p50_ms),
            (None, None, None)
        );
    }

    #[test]
    fn flush_writes_adds_to_written_hours_and_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("metrics.db");
        {
            let m = Metrics::open(&db).unwrap();
            m.record_at(T + 5, Outcome::Match, ms(700));
            m.flush(T + 10).unwrap();
            m.record_at(T + 20, Outcome::Match, ms(700)); // same hour, after a flush
            m.record_at(T + 30, Outcome::Busy, None);
            m.flush(T + 40).unwrap();
            assert!(m.pending.lock().unwrap().is_empty());
        }
        let m = Metrics::open(&db).unwrap();
        let h = m.hours_since(T).unwrap();
        assert_eq!(h[&T].matched, 2, "the second flush added to the first");
        assert_eq!(h[&T].busy, 1);
        assert_eq!(h[&T].ms.iter().sum::<u64>(), 2);
    }

    #[test]
    fn unwritten_counts_are_read_too() {
        let m = Metrics::memory();
        m.record_at(T + 5, Outcome::Match, ms(700));
        m.flush(T + 6).unwrap();
        m.record_at(T + 7, Outcome::NoMatch, ms(700));
        let h = m.hours_since(T).unwrap();
        assert_eq!((h[&T].matched, h[&T].no_match), (1, 1));
    }

    #[test]
    fn old_hours_are_dropped_on_flush() {
        let m = Metrics::memory();
        let old = T - (KEEP_DAYS + 1) * DAY;
        m.record_at(old, Outcome::Match, ms(700));
        m.record_at(T, Outcome::Match, ms(700));
        m.flush(T).unwrap();
        let h = m.hours_since(0).unwrap();
        assert_eq!(h.keys().copied().collect::<Vec<_>>(), vec![T]);
    }

    #[test]
    fn a_failed_write_keeps_counts_in_memory() {
        let m = Metrics::memory();
        m.db.lock()
            .unwrap()
            .execute_batch("DROP TABLE identify_hours")
            .unwrap();
        m.record_at(T, Outcome::Match, ms(700));
        assert!(m.flush(T).is_err());
        assert_eq!(
            m.pending.lock().unwrap()[&T].matched,
            1,
            "kept for the next try"
        );
    }

    #[test]
    fn windows_and_days_sum_the_right_hours() {
        let m = Metrics::memory();
        let now = T + 10 * HOUR + 30 * 60; // 10:30 UTC
        m.record_at(now - 60, Outcome::Match, ms(700)); // this hour
        m.record_at(now - 3 * HOUR, Outcome::NoMatch, ms(700)); // today
        m.record_at(now - 2 * DAY, Outcome::NoCoverage, ms(700)); // this week
        m.record_at(now - 10 * DAY, Outcome::Busy, None); // this month only
        m.record_at(now - 40 * DAY, Outcome::Failed, None); // off the page
        let h = m.hours_since(0).unwrap();
        let (hour, day, week, days, week_ms) = summarise(&h, now);
        assert_eq!((hour.matched, hour.answered), (1, 1));
        assert_eq!(day.answered, 2);
        assert_eq!(week.answered, 3);
        assert_eq!(week.busy, 0);
        assert_eq!(days.len(), DAYS_SHOWN as usize);
        assert_eq!(days.last().unwrap().day_unix, T, "today is last");
        assert_eq!(days.last().unwrap().window.answered, 2);
        assert_eq!(days[days.len() - 3].window.no_coverage, 1);
        assert_eq!(days[days.len() - 11].window.busy, 1);
        assert_eq!(days.iter().map(|d| d.window.failed).sum::<u64>(), 0);
        assert_eq!(week_ms.len(), MS_BOUNDS.len());
        assert_eq!(week_ms.iter().sum::<u64>(), 3);
    }

    #[test]
    fn reports_per_wall_puts_counts_in_their_week_and_sorts() {
        let since = T;
        let rows = vec![
            ("a".to_string(), since, 1),
            ("a".to_string(), since + WEEK, 2),
            ("b".to_string(), since + 7 * WEEK, 4),
            ("c".to_string(), since + 8 * WEEK, 9), // past the last week shown
        ];
        let out = reports_per_wall(&rows, since, |a| (a == "a").then(|| "Flatiron".into()));
        assert_eq!(out.weeks.len(), REPORT_WEEKS as usize);
        assert_eq!(out.weeks[1], since + WEEK);
        let names: Vec<_> = out.walls.iter().map(|w| w.area_uuid.as_str()).collect();
        assert_eq!(names, vec!["b", "a"]);
        assert_eq!(out.walls[1].weeks[..2], [1, 2]);
        assert_eq!(out.walls[1].name.as_deref(), Some("Flatiron"));
        assert_eq!(out.walls[0].weeks[7], 4);
    }

    // ---- The route ----

    use crate::serve::tests::{fields, form, jpeg, near, reference};
    use crate::web::tests::{CRAG, FRIEND, ORIGIN, PERRY, get, json, send, signed_in};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use climbid_engine_matcher::identify::Index;

    #[tokio::test]
    async fn only_super_admins_see_health() {
        let st = testing::web_server(Index { references: vec![] }, &["*"], None, true);
        let app = crate::serve::app(st);
        let (s, _, _) = send(&app, get("/web/health", None)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "signed out");
        for who in [FRIEND, CRAG] {
            let c = signed_in(&app, who).await;
            let (s, _, body) = send(&app, get("/web/health", Some(&c))).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{who}: {body}");
            assert!(body.contains("only super admins"), "{body}");
        }
        let c = signed_in(&app, PERRY).await;
        let (s, h, body) = send(&app, get("/web/health", Some(&c))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(h[header::CACHE_CONTROL], "no-store");
        let v = json(&body);
        assert_eq!(v["last_day"]["requests"], 0);
        assert_eq!(v["days"].as_array().unwrap().len(), DAYS_SHOWN as usize);
        assert_eq!(v["reports"]["walls"], serde_json::json!([]));
        assert_eq!(v["live"]["references"], 0);
        assert_eq!(v["live"]["slots_free"], 1);
        // The page itself is static; it sends anyone else home.
        let (s, h, _) = send(&app, get("/health", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            h[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("default-src 'self'")
        );
    }

    #[tokio::test]
    async fn no_health_routes_without_the_web_app() {
        let st = Arc::new(
            Server::new(
                Index { references: vec![] },
                &["k".into()],
                None,
                150.0,
                1,
                None,
                None,
            )
            .unwrap(),
        );
        let app = crate::serve::app(st);
        for p in ["/health", "/web/health", "/web/health.js"] {
            let (s, _, _) = send(&app, get(p, None)).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{p}");
        }
    }

    fn web_identify(cookie: &str, photo: &[u8], fs: &[(&str, &str)]) -> Request<Body> {
        let (ct, body) = form(Some(photo), fs);
        Request::post("/web/identify")
            .header(header::CONTENT_TYPE, ct)
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, ORIGIN)
            .body(Body::from(body))
            .unwrap()
    }

    #[tokio::test]
    async fn identifies_are_counted_with_no_trace_of_who_or_where() {
        let wall = "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10";
        let st = testing::web_server(
            Index {
                references: vec![reference("wall", 7, Some(wall))],
            },
            &["*"],
            None,
            true,
        );
        let app = crate::serve::app(st.clone());
        let friend = signed_in(&app, FRIEND).await;
        let fix = near();

        // An answer: counted with its time.
        let (s, _, body) = send(&app, web_identify(&friend, &jpeg(7), &fields(&fix))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let rid = json(&body)["request_id"].as_str().unwrap().to_string();
        // Not a JPEG: refused.
        let (s, _, _) = send(&app, web_identify(&friend, b"GIF89a", &[])).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // Every slot taken: busy.
        {
            let _held = st.slots.sem.clone().try_acquire_owned().unwrap();
            let (s, _, _) = send(&app, web_identify(&friend, &jpeg(7), &[])).await;
            assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        }
        // Signed out never reaches identify, so isn't counted.
        let (ct, b) = form(Some(&jpeg(7)), &[]);
        let req = Request::post("/web/identify")
            .header(header::CONTENT_TYPE, ct)
            .header(header::ORIGIN, ORIGIN)
            .body(Body::from(b))
            .unwrap();
        assert_eq!(send(&app, req).await.0, StatusCode::UNAUTHORIZED);

        let perry = signed_in(&app, PERRY).await;
        let (s, _, body) = send(&app, get("/web/health", Some(&perry))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let v = json(&body);
        let w = &v["last_hour"];
        assert_eq!(w["requests"], 3, "{w}");
        assert_eq!(w["matched"], 1);
        assert_eq!(w["refused"], 1);
        assert_eq!(w["busy"], 1);
        assert_eq!(w["match_rate"], 1.0);
        assert!(w["p50_ms"].as_u64().is_some(), "the answer was timed: {w}");
        assert_eq!(
            v["week_ms"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_u64().unwrap())
                .sum::<u64>(),
            1
        );
        assert_eq!(v["live"]["references"], 1);
        // Counters only: nothing that leads back to the climber or the photo.
        for secret in [FRIEND, rid.as_str(), &fix[0].1, &fix[1].1, wall] {
            assert!(!body.contains(secret), "{secret} leaked: {body}");
        }
    }

    #[tokio::test]
    async fn api_identifies_count_too_and_over_the_allowance_is_limited() {
        let st = Arc::new(
            Server::new(
                Index { references: vec![] },
                &["k".into()],
                None,
                150.0,
                1,
                Some(1),
                None,
            )
            .unwrap(),
        );
        let app = crate::serve::app(st.clone());
        let post = |key: Option<&str>| {
            let (ct, body) = form(Some(b"not a jpeg"), &[]);
            let mut r = Request::post("/v1/identify").header(header::CONTENT_TYPE, ct);
            if let Some(k) = key {
                r = r.header(header::AUTHORIZATION, format!("Bearer {k}"));
            }
            r.body(Body::from(body)).unwrap()
        };
        assert_eq!(send(&app, post(None)).await.0, StatusCode::UNAUTHORIZED);
        // A burst of 10, then over the allowance.
        for _ in 0..10 {
            assert_eq!(send(&app, post(Some("k"))).await.0, StatusCode::BAD_REQUEST);
        }
        assert_eq!(
            send(&app, post(Some("k"))).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        let h = st.metrics.hours_since(now_unix() - HOUR).unwrap();
        let mut c = Counts::default();
        for x in h.values() {
            c.merge(x);
        }
        assert_eq!((c.refused, c.limited, c.busy), (10, 1, 0), "{c:?}");
    }

    #[tokio::test]
    async fn reports_per_wall_reach_the_page() {
        let st = testing::web_server(Index { references: vec![] }, &["*"], None, true);
        let r = st.reports.as_ref().unwrap();
        let area = "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10";
        for _ in 0..2 {
            r.add(
                &crate::reports::NewReport {
                    reporter: Some(r.uid(FRIEND)),
                    request_id: "3f9c2a7e61b04d0c".into(),
                    what: "wrong_wall".into(),
                    status: "match".into(),
                    area_uuid: Some(area.into()),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        }
        let app = crate::serve::app(st);
        let c = signed_in(&app, PERRY).await;
        let (_, _, body) = send(&app, get("/web/health", Some(&c))).await;
        let v = json(&body);
        let walls = v["reports"]["walls"].as_array().unwrap();
        assert_eq!(walls.len(), 1, "{body}");
        assert_eq!(walls[0]["area_uuid"], area);
        assert_eq!(walls[0]["total"], 2);
        assert_eq!(
            walls[0]["weeks"].as_array().unwrap().last().unwrap(),
            2,
            "this week is last"
        );
        assert!(
            !body.contains(FRIEND),
            "who reported stays on the reports page"
        );
    }
}
