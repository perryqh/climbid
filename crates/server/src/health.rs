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
//! most a minute of counts. Hours older than [`KEEP_DAYS`](climbid_engine_store::metrics::KEEP_DAYS) are dropped.

use crate::serve::{ApiError, Server};
use crate::web::{asset, not_found, page, web, web_user};
use anyhow::Result;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use climbid_engine_store::metrics::{Counts, DAY, HOUR, MS_BOUNDS, Metrics, Window};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

const HEALTH_HTML: &str = include_str!("../web/app/health.html");
const HEALTH_JS: &str = include_str!("../web/app/health.js");

/// Days in the page's day-by-day table.
pub const DAYS_SHOWN: i64 = 30;
/// Weeks of reports per wall on the page.
const REPORT_WEEKS: i64 = 8;
/// Walls in the reports table, most reported first.
const REPORT_WALLS: usize = 20;
/// How often counts in memory are written to the database.
const FLUSH_EVERY: Duration = Duration::from_secs(60);

const WEEK: i64 = 7 * DAY;

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/health", get(|s| page(s, HEALTH_HTML)))
        .route(
            "/web/health.js",
            get(|s| asset(s, "text/javascript", HEALTH_JS)),
        )
        .route("/web/health", get(health))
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

/// Writes `metrics` to the database every minute, for as long as the server runs.
pub async fn flush_forever(metrics: Arc<Metrics>) {
    let mut tick = tokio::time::interval(FLUSH_EVERY);
    tick.tick().await; // The first tick is now.
    let mut failing = false;
    loop {
        tick.tick().await;
        let m = metrics.clone();
        let r =
            tokio::task::spawn_blocking(move || m.flush(climbid_engine_store::clock::now_unix()))
                .await;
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
    let out =
        tokio::task::spawn_blocking(move || build(&st2, climbid_engine_store::clock::now_unix()))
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
    let pack = pack.as_deref();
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
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::http::send;
    use crate::testing::photos::form;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use climbid_engine_matcher::identify::Index;
    use climbid_engine_store::metrics::Outcome;

    const T: i64 = 1_796_000_000 - 1_796_000_000 % DAY; // a midnight UTC

    fn ms(n: u64) -> Option<Duration> {
        Some(Duration::from_millis(n))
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
        let h = st
            .metrics
            .hours_since(climbid_engine_store::clock::now_unix() - HOUR)
            .unwrap();
        let mut c = Counts::default();
        for x in h.values() {
            c.merge(x);
        }
        assert_eq!((c.refused, c.limited, c.busy), (10, 1, 0), "{c:?}");
    }
}
