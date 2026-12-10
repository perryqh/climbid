//! Each crag admin's choice about the daily digest email, and where their
//! digests are up to. Writing and sending the email is the server's job.

use crate::accounts::Accounts;
use anyhow::Result;
use climbid_engine_topo::db::UserId;
use rusqlite::{Connection, OptionalExtension, params};

pub(crate) fn create_tables(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS digest_prefs (
            user_id INTEGER PRIMARY KEY REFERENCES users(id),
            daily INTEGER NOT NULL DEFAULT 1,
            token TEXT NOT NULL UNIQUE,
            last_slot_unix INTEGER,
            last_sent_unix INTEGER
        );",
    )
}

fn new_token() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// One admin's digest choice and where their digests are up to.
#[derive(Debug, Clone, PartialEq)]
pub struct Pref {
    pub daily: bool,
    /// Goes in the opt-out link of their emails.
    pub token: String,
    /// The newest digest time already handled (sent, or nothing to send).
    pub last_slot: Option<i64>,
    /// The time their last sent digest covered up to: items from then are "new".
    pub last_sent: Option<i64>,
}

/// `email`'s choice, made (daily, with a fresh token) on first use.
fn pref(conn: &Connection, user: UserId) -> Result<Pref> {
    let read = |conn: &Connection| {
        conn.query_row(
            "SELECT daily, token, last_slot_unix, last_sent_unix FROM digest_prefs \
             WHERE user_id = ?1",
            [user],
            |r| {
                Ok(Pref {
                    daily: r.get(0)?,
                    token: r.get(1)?,
                    last_slot: r.get(2)?,
                    last_sent: r.get(3)?,
                })
            },
        )
        .optional()
    };
    if let Some(p) = read(conn)? {
        return Ok(p);
    }
    conn.execute(
        "INSERT OR IGNORE INTO digest_prefs (user_id, daily, token) \
         VALUES (?1, 1, ?2)",
        params![user, new_token()?],
    )?;
    read(conn)?.ok_or_else(|| anyhow::anyhow!("digest choice for user {user} not kept"))
}

fn set_daily(conn: &Connection, user: UserId, daily: bool) -> Result<()> {
    pref(conn, user)?;
    conn.execute(
        "UPDATE digest_prefs SET daily = ?2 WHERE user_id = ?1",
        params![user, daily],
    )?;
    Ok(())
}

/// Turns digests off for whoever holds `token`. Their email, or None for a token
/// nobody holds.
fn opt_out(conn: &Connection, token: &str) -> Result<Option<String>> {
    if token.is_empty() || token.len() > 64 {
        return Ok(None);
    }
    let email: Option<String> = conn
        .query_row(
            "UPDATE digest_prefs SET daily = 0 WHERE token = ?1 \
             RETURNING (SELECT email FROM users WHERE id = user_id)",
            [token],
            |r| r.get(0),
        )
        .optional()?;
    Ok(email)
}

/// Records that the digest for `slot` was handled for `email`, and when one was
/// last actually sent.
fn mark(conn: &Connection, user: UserId, slot: i64, sent: Option<i64>) -> Result<()> {
    conn.execute(
        "UPDATE digest_prefs SET last_slot_unix = ?2,
                last_sent_unix = COALESCE(?3, last_sent_unix)
         WHERE user_id = ?1",
        params![user, slot, sent],
    )?;
    Ok(())
}

impl Accounts {
    /// `user`'s digest choice, made (daily, with a fresh token) on first use.
    pub fn digest_pref(&self, user: UserId) -> Result<Pref> {
        pref(&self.conn(), user)
    }

    /// Turns `user`'s daily digest on or off.
    pub fn set_digest_daily(&self, user: UserId, daily: bool) -> Result<()> {
        set_daily(&self.conn(), user, daily)
    }

    /// Turns digests off for whoever holds `token`: their email, or None for a
    /// token nobody holds.
    pub fn digest_opt_out(&self, token: &str) -> Result<Option<String>> {
        opt_out(&self.conn(), token)
    }

    /// Records that `user`'s digest for `slot` was handled.
    pub fn mark_digest(&self, user: UserId, slot: i64) -> Result<()> {
        mark(&self.conn(), user, slot, None)
    }

    /// Records that a digest went to `email` at `now`, so the next one lists
    /// what is new from then.
    pub fn mark_digest_sent(&self, email: &str, now: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE digest_prefs SET last_sent_unix = ?2 \
             WHERE user_id = (SELECT id FROM users WHERE email = ?1)",
            params![email, now],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(c: &Connection, email: &str) -> UserId {
        climbid_engine_topo::db::user_id(c, email).unwrap()
    }

    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        climbid_engine_topo::db::prepare(&c).unwrap();
        create_tables(&c).unwrap();
        create_tables(&c).unwrap(); // twice is fine
        for e in ["a@example.com", "b@example.com", "new@example.com"] {
            climbid_engine_topo::db::add_test_user(&c, e).unwrap();
        }
        c
    }

    #[test]
    fn a_choice_is_made_on_first_use_with_its_own_token_and_kept() {
        let c = db();
        let a = pref(&c, id(&c, "a@example.com")).unwrap();
        assert!(a.daily);
        assert_eq!(a.token.len(), 32);
        assert!(a.token.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_eq!((a.last_slot, a.last_sent), (None, None));
        assert_eq!(
            pref(&c, id(&c, "a@example.com")).unwrap(),
            a,
            "the same on later reads"
        );
        let b = pref(&c, id(&c, "b@example.com")).unwrap();
        assert_ne!(a.token, b.token);

        set_daily(&c, id(&c, "a@example.com"), false).unwrap();
        assert!(!pref(&c, id(&c, "a@example.com")).unwrap().daily);
        assert!(
            pref(&c, id(&c, "b@example.com")).unwrap().daily,
            "only theirs"
        );
        set_daily(&c, id(&c, "new@example.com"), false).unwrap();
        assert!(!pref(&c, id(&c, "new@example.com")).unwrap().daily);
        set_daily(&c, id(&c, "a@example.com"), true).unwrap();
        assert!(pref(&c, id(&c, "a@example.com")).unwrap().daily);
        // A choice belongs to a user: there is none for an address that is nobody's.
        assert!(pref(&c, UserId(999)).is_err());
    }

    #[test]
    fn the_token_turns_off_only_its_holder() {
        let c = db();
        let a = pref(&c, id(&c, "a@example.com")).unwrap();
        pref(&c, id(&c, "b@example.com")).unwrap();
        assert_eq!(opt_out(&c, "nope").unwrap(), None);
        assert_eq!(opt_out(&c, "").unwrap(), None);
        assert_eq!(opt_out(&c, &"f".repeat(65)).unwrap(), None);
        assert_eq!(
            opt_out(&c, &a.token).unwrap().as_deref(),
            Some("a@example.com")
        );
        assert!(!pref(&c, id(&c, "a@example.com")).unwrap().daily);
        assert!(pref(&c, id(&c, "b@example.com")).unwrap().daily);
        assert_eq!(
            opt_out(&c, &a.token).unwrap().as_deref(),
            Some("a@example.com"),
            "again is fine"
        );
    }

    #[test]
    fn marking_a_day_handled_keeps_the_last_sent_time_unless_one_was_sent() {
        let c = db();
        pref(&c, id(&c, "a@example.com")).unwrap();
        mark(&c, id(&c, "a@example.com"), 100, Some(150)).unwrap();
        mark(&c, id(&c, "a@example.com"), 200, None).unwrap();
        let p = pref(&c, id(&c, "a@example.com")).unwrap();
        assert_eq!((p.last_slot, p.last_sent), (Some(200), Some(150)));
    }
}
