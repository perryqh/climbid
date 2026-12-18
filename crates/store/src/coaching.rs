//! Paid photo coaching (issue 230): after Identify finds no wall, a climber may
//! ask a vision model what to change in their photo. Each answer is one row
//! here, with what it cost, so the server can hold each account to a daily
//! allowance and everyone together to a monthly spend cap. No photo, advice,
//! place or name: only who asked (a hashed account key), when, and the cost.

use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use std::path::Path;
use std::sync::Mutex;

/// Rows older than this are deleted: a year and a month, so the health page
/// can show this month against the same month last year.
pub const KEEP_DAYS: i64 = 400;

/// Answers given, by account and time, with their cost.
pub struct Ledger {
    db: Mutex<Connection>,
}

impl Ledger {
    /// Opens (or creates) the ledger in the one database file.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        // It shares the one database file with everything else.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Self::with(conn)
    }

    /// A ledger in memory, for tests and servers without a database file.
    pub fn memory() -> Result<Self> {
        Self::with(Connection::open_in_memory()?)
    }

    fn with(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS coach_answers (
               owner_sha256    TEXT NOT NULL,
               at_unix         INTEGER NOT NULL,
               cost_micro_usd  INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS coach_answers_at ON coach_answers(at_unix);
             CREATE INDEX IF NOT EXISTS coach_answers_owner ON coach_answers(owner_sha256, at_unix);",
        )?;
        Ok(Self {
            db: Mutex::new(conn),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Notes an answer `owner` was given at `at_unix`, which cost
    /// `cost_micro_usd` millionths of a dollar. Drops rows past [`KEEP_DAYS`].
    pub fn record(&self, owner: &[u8; 32], at_unix: i64, cost_micro_usd: u64) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO coach_answers (owner_sha256, at_unix, cost_micro_usd) VALUES (?1, ?2, ?3)",
            params![
                hex(owner),
                at_unix,
                i64::try_from(cost_micro_usd).unwrap_or(i64::MAX)
            ],
        )?;
        conn.execute(
            "DELETE FROM coach_answers WHERE at_unix < ?1",
            params![at_unix - KEEP_DAYS * crate::metrics::DAY],
        )?;
        Ok(())
    }

    /// Answers `owner` was given at or after `since_unix`.
    pub fn answers_since(&self, owner: &[u8; 32], since_unix: i64) -> Result<u32> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM coach_answers WHERE owner_sha256 = ?1 AND at_unix >= ?2",
            params![hex(owner), since_unix],
            |r| r.get(0),
        )?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }

    /// When `owner`'s first answer at or after `since_unix` was, if any: the
    /// one whose day runs out first.
    pub fn oldest_since(&self, owner: &[u8; 32], since_unix: i64) -> Result<Option<i64>> {
        Ok(self.conn().query_row(
            "SELECT MIN(at_unix) FROM coach_answers WHERE owner_sha256 = ?1 AND at_unix >= ?2",
            params![hex(owner), since_unix],
            |r| r.get(0),
        )?)
    }

    /// What every answer at or after `since_unix` cost, in millionths of a dollar.
    pub fn spent_since(&self, since_unix: i64) -> Result<u64> {
        let n: i64 = self.conn().query_row(
            "SELECT COALESCE(SUM(cost_micro_usd), 0) FROM coach_answers WHERE at_unix >= ?1",
            params![since_unix],
            |r| r.get(0),
        )?;
        Ok(u64::try_from(n).unwrap_or(0))
    }
}

fn hex(b: &[u8; 32]) -> String {
    use std::fmt::Write;
    b.iter().fold(String::with_capacity(64), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

/// The start of the calendar month (UTC) that `unix` falls in, and of the next.
pub fn month_bounds(unix: i64) -> (i64, i64) {
    let day = unix.div_euclid(crate::metrics::DAY);
    let (y, m, _) = civil_from_days(day);
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    (
        days_from_civil(y, m, 1) * crate::metrics::DAY,
        days_from_civil(ny, nm, 1) * crate::metrics::DAY,
    )
}

/// Year, month (1 to 12) and day of the days since 1970-01-01 (Howard
/// Hinnant's `civil_from_days`).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Days since 1970-01-01 of a date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::DAY;

    // 2026-12-18 18:57:20 UTC.
    const NOW: i64 = 1_797_620_240;

    #[test]
    fn months_start_on_the_first_at_midnight_utc() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(NOW / DAY), (2026, 12, 18));
        let (start, next) = month_bounds(NOW);
        assert_eq!(civil_from_days(start / DAY), (2026, 12, 1));
        assert_eq!(start % DAY, 0);
        // December rolls over into January of the next year.
        assert_eq!(civil_from_days(next / DAY), (2027, 1, 1));
        // A leap February.
        let feb = days_from_civil(2028, 2, 29) * DAY + 5;
        let (s, n) = month_bounds(feb);
        assert_eq!(
            (civil_from_days(s / DAY), civil_from_days(n / DAY)),
            ((2028, 2, 1), (2028, 3, 1))
        );
        // The last second of a month is still in it.
        assert_eq!(month_bounds(next - 1).0, start);
        assert_eq!(month_bounds(next).0, next);
    }

    #[test]
    fn the_ledger_counts_answers_per_account_and_sums_spend() {
        let l = Ledger::memory().unwrap();
        let (a, b) = ([1u8; 32], [2u8; 32]);
        l.record(&a, NOW - 3 * 3600, 300).unwrap();
        l.record(&a, NOW - 30 * 3600, 400).unwrap();
        l.record(&b, NOW - 60, 500).unwrap();
        assert_eq!(l.answers_since(&a, NOW - DAY).unwrap(), 1);
        assert_eq!(l.answers_since(&a, NOW - 2 * DAY).unwrap(), 2);
        assert_eq!(l.answers_since(&b, NOW - DAY).unwrap(), 1);
        assert_eq!(l.answers_since(&[3u8; 32], 0).unwrap(), 0);
        assert_eq!(l.oldest_since(&a, NOW - DAY).unwrap(), Some(NOW - 3 * 3600));
        assert_eq!(l.oldest_since(&a, 0).unwrap(), Some(NOW - 30 * 3600));
        assert_eq!(l.oldest_since(&[3u8; 32], 0).unwrap(), None);
        assert_eq!(l.spent_since(NOW - DAY).unwrap(), 800);
        assert_eq!(l.spent_since(0).unwrap(), 1200);
        assert_eq!(Ledger::memory().unwrap().spent_since(0).unwrap(), 0);
    }

    #[test]
    fn old_rows_are_dropped_on_the_next_answer() {
        let l = Ledger::memory().unwrap();
        let a = [1u8; 32];
        l.record(&a, NOW - (KEEP_DAYS + 1) * DAY, 900).unwrap();
        assert_eq!(l.spent_since(0).unwrap(), 900);
        l.record(&a, NOW, 100).unwrap();
        assert_eq!(l.spent_since(0).unwrap(), 100);
    }

    #[test]
    fn the_ledger_keeps_only_a_hash_count_and_cost() {
        let l = Ledger::memory().unwrap();
        l.record(&[0xab; 32], NOW, 7).unwrap();
        let cols: Vec<String> = l
            .conn()
            .prepare("SELECT name FROM pragma_table_info('coach_answers')")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(cols, ["owner_sha256", "at_unix", "cost_micro_usd"]);
        let owner: String = l
            .conn()
            .query_row("SELECT owner_sha256 FROM coach_answers", [], |r| r.get(0))
            .unwrap();
        assert_eq!(owner, "ab".repeat(32));
    }
}
