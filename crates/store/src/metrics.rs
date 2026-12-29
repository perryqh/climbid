//! Identify counters by hour, kept in SQLite for [`KEEP_DAYS`] days. No photos,
//! places or accounts: only outcomes and times.

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Hourly counts older than this are deleted.
pub const KEEP_DAYS: i64 = 90;

pub const HOUR: i64 = 3600;

pub const DAY: i64 = 86_400;

/// Upper bounds, in milliseconds, of the identify time buckets. An identify
/// slower than the last bound counts in the last bucket.
pub const MS_BOUNDS: [u32; 16] = [
    250, 500, 750, 1000, 1500, 2000, 3000, 4000, 5000, 6000, 8000, 10_000, 15_000, 20_000, 30_000,
    120_000,
];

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

    /// Adds `o`'s counts to these.
    pub fn merge(&mut self, o: &Counts) {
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
    /// When this server started counting.
    pub started: Instant,
    pub started_unix: i64,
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
            started_unix: crate::clock::now_unix(),
        })
    }

    /// Counters kept in memory only, until the server stops.
    pub fn memory() -> Self {
        Self::open(Path::new(":memory:")).expect("an in-memory database opens")
    }

    /// Counts one identify that ended now. `took`: how long matching took, for
    /// answered identifies.
    pub fn record(&self, outcome: Outcome, took: Option<Duration>) {
        self.record_at(crate::clock::now_unix(), outcome, took);
    }

    pub fn record_at(&self, unix: i64, outcome: Outcome, took: Option<Duration>) {
        let hour = unix - unix.rem_euclid(HOUR);
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(hour)
            .or_default()
            .add_outcome(outcome, took);
    }

    /// Writes counts in memory to the database, and drops hours older than
    /// [`KEEP_DAYS`]. On failure the counts stay in memory for the next try.
    pub fn flush(&self, now: i64) -> Result<()> {
        let pending = std::mem::take(
            &mut *self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let r = self.write(&pending, now);
        if r.is_err() {
            let mut p = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (h, c) in pending {
                p.entry(h).or_default().merge(&c);
            }
        }
        r
    }

    fn write(&self, pending: &BTreeMap<i64, Counts>, now: i64) -> Result<()> {
        let mut conn = self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
            let conn = self
                .db
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (h, c) in pending.range(from..) {
            out.entry(*h).or_insert_with(Counts::default).merge(c);
        }
        Ok(out)
    }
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
        let rate = |n: u64, of: u64| (of > 0).then_some(n as f64 / of as f64);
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
}
