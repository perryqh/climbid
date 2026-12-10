//! Sign-in links sent by email: one-use tokens that expire after
//! [`LINK_TTL_S`], with limits on how many go out. Only a token's SHA-256 is
//! kept. Sending the email is the server's job.

use crate::accounts::{Accounts, GoogleClaims, REMOVED, normalize_email, sha_hex};
use crate::clock::now_unix;
use crate::invites::{JoinError, Joining};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

/// How long an emailed link works.
pub const LINK_TTL_S: i64 = 15 * 60;
/// Links one address may be sent per window, so the form can't flood an inbox.
pub const LINKS_PER_WINDOW: i64 = 3;
pub const WINDOW_S: i64 = 15 * 60;
/// Links a day to addresses that aren't invited (they lead to the waiting list),
/// so strangers can't use up the sender's daily allowance.
pub const STRANGER_LINKS_PER_DAY: i64 = 40;
/// Of those, links a day asked for from one client network (an IPv4 address or
/// an IPv6 /64), after a burst of [`STRANGER_LINKS_BURST`].
pub const STRANGER_LINKS_PER_NETWORK_PER_DAY: u32 = 5;
pub const STRANGER_LINKS_BURST: u32 = 3;
const DAY_S: i64 = 24 * 3600;

/// What an emailed link will do, which decides what the email says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// An invited person signs in.
    SignIn,
    /// A new address joins through an invite link.
    Join,
    /// An address that isn't invited confirms itself for the waiting list.
    Waitlist,
}

pub(crate) fn create_tables(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS email_links (
            token_sha256 TEXT PRIMARY KEY,
            email TEXT NOT NULL,
            invite_sha256 TEXT,
            created_unix INTEGER NOT NULL,
            expires_unix INTEGER NOT NULL,
            used_unix INTEGER
        );
        CREATE INDEX IF NOT EXISTS email_links_email ON email_links(email, created_unix);",
    )
}

/// Why an emailed link didn't sign anyone in.
#[derive(Debug, PartialEq, Eq)]
pub enum RedeemError {
    /// No such link, or it was already used.
    Unknown,
    Expired,
    /// The person was removed, or the invite stopped working, after the link went out.
    NotAllowed(String),
    /// Not invited: now on the waiting list, with a waiting-list token.
    Waitlisted {
        email: String,
        token: String,
    },
    Internal(String),
}

impl From<rusqlite::Error> for RedeemError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Internal(e.to_string())
    }
}

impl Accounts {
    /// A new sign-in token for `email` and what it's for, or None when it
    /// mustn't get one: removed, or sent too many lately. An address that isn't
    /// invited (and has no working invite code) gets one for the waiting list,
    /// when `allow_stranger` says yes too. It is asked only when such a link
    /// would otherwise go out, so it can spend a per-address allowance.
    pub fn email_link(
        &self,
        email: &str,
        invite: Option<&str>,
        allow_stranger: impl FnOnce() -> bool,
    ) -> Result<Option<(String, LinkKind)>> {
        self.email_link_checked(email, invite, now_unix(), allow_stranger)
    }

    #[cfg(test)]
    pub(crate) fn email_link_at(
        &self,
        email: &str,
        invite: Option<&str>,
        now: i64,
    ) -> Result<Option<(String, LinkKind)>> {
        self.email_link_checked(email, invite, now, || true)
    }

    fn email_link_checked(
        &self,
        email: &str,
        invite: Option<&str>,
        now: i64,
        allow_stranger: impl FnOnce() -> bool,
    ) -> Result<Option<(String, LinkKind)>> {
        let Some(email) = normalize_email(email) else {
            return Ok(None);
        };
        let role: Option<String> = self
            .conn()
            .query_row(
                "SELECT role FROM users WHERE email = ?1",
                params![email],
                |r| r.get(0),
            )
            .optional()?;
        // An invited person signs in as themselves; only a new address needs the invite.
        let (invite_sha, kind) = match role.as_deref() {
            Some(REMOVED) => return Ok(None),
            Some(_) => (None, LinkKind::SignIn),
            None => match invite
                .map(|c| self.active_invite_hash(c, now))
                .transpose()?
                .flatten()
            {
                Some(h) => (Some(h), LinkKind::Join),
                None => (None, LinkKind::Waitlist),
            },
        };
        let token = crate::accounts::random_hex::<32>()?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM email_links WHERE created_unix < ?1",
            params![now - DAY_S],
        )?;
        let recent: i64 = tx.query_row(
            "SELECT COUNT(*) FROM email_links WHERE email = ?1 AND created_unix > ?2",
            params![email, now - WINDOW_S],
            |r| r.get(0),
        )?;
        if recent >= LINKS_PER_WINDOW {
            return Ok(None);
        }
        if kind == LinkKind::Waitlist {
            let strangers: i64 = tx.query_row(
                "SELECT COUNT(*) FROM email_links l WHERE l.invite_sha256 IS NULL AND l.created_unix > ?1 \
                 AND NOT EXISTS (SELECT 1 FROM users u WHERE u.email = l.email)",
                params![now - DAY_S],
                |r| r.get(0),
            )?;
            if strangers >= STRANGER_LINKS_PER_DAY {
                eprintln!("email sign-in: daily limit for addresses not invited reached");
                return Ok(None);
            }
            if !allow_stranger() {
                eprintln!(
                    "email sign-in: too many links to addresses not invited from one network"
                );
                return Ok(None);
            }
        }
        tx.execute(
            "INSERT INTO email_links (token_sha256, email, invite_sha256, created_unix, expires_unix) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![sha_hex(&token), email, invite_sha, now, now + LINK_TTL_S],
        )?;
        tx.commit()?;
        Ok(Some((token, kind)))
    }

    /// Spends an emailed link: joins through its invite if it came with one, then
    /// opens a session. Returns the session token and email, as Google sign-in does.
    pub fn redeem_email_link(&self, token: &str) -> Result<(String, String), RedeemError> {
        self.redeem_email_link_at(token, now_unix())
    }

    pub(crate) fn redeem_email_link_at(
        &self,
        token: &str,
        now: i64,
    ) -> Result<(String, String), RedeemError> {
        let token = token.trim().to_ascii_lowercase();
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(RedeemError::Unknown);
        }
        let (email, invite_sha, expires) = {
            let mut conn = self.conn();
            // Immediate: the same link opened twice at once signs in only once.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(String, Option<String>, i64)> = tx
                .query_row(
                    "SELECT email, invite_sha256, expires_unix FROM email_links \
                     WHERE token_sha256 = ?1 AND used_unix IS NULL",
                    params![sha_hex(&token)],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let row = row.ok_or(RedeemError::Unknown)?;
            tx.execute(
                "UPDATE email_links SET used_unix = ?2 WHERE token_sha256 = ?1",
                params![sha_hex(&token), now],
            )?;
            tx.commit()?;
            row
        };
        if now >= expires {
            return Err(RedeemError::Expired);
        }
        if let Some(h) = invite_sha {
            match self.join_hashed_at(&email, &h, now) {
                Ok(Joining::Added(role)) => {
                    eprintln!("email sign-in: joined through an invite link as {role}");
                }
                Ok(Joining::AlreadyIn) => {}
                Err(JoinError::Removed) => {
                    return Err(RedeemError::NotAllowed(
                        "this account was removed from ClimbID; ask a super admin to invite it again".into(),
                    ));
                }
                Err(JoinError::Internal(m)) => return Err(RedeemError::Internal(m)),
                Err(_) => {
                    return Err(RedeemError::NotAllowed(
                        "the invite link this came from doesn't work any more; ask for a new one"
                            .into(),
                    ));
                }
            }
        }
        let waiting_email = email.clone();
        let claims = GoogleClaims {
            // Sessions name where a sign-in came from; this isn't a Google account.
            sub: format!("email:{email}"),
            email: Some(email),
            email_verified: Some(true),
            name: None,
        };
        match self.sign_in(&claims) {
            Ok(r) => Ok(r),
            Err(crate::accounts::SignInError::Internal(m)) => Err(RedeemError::Internal(m)),
            Err(_) => {
                match self.add_to_waitlist_at(
                    &waiting_email,
                    None,
                    crate::waitlist::Via::Email,
                    now,
                ) {
                    Ok(Some(token)) => Err(RedeemError::Waitlisted {
                        email: waiting_email,
                        token,
                    }),
                    Ok(None) => Err(RedeemError::NotAllowed(
                        "this email isn't invited to ClimbID any more".into(),
                    )),
                    Err(e) => Err(RedeemError::Internal(e.to_string())),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::Role;
    use crate::invites::NewInvite;
    use crate::testing::{FRIEND, PERRY};
    use std::path::Path;

    const NEW: &str = "new@example.com";

    const T0: i64 = 1_800_000_000;

    fn accounts() -> Accounts {
        Accounts::open(
            Path::new(":memory:"),
            &[PERRY.into(), FRIEND.into()],
            &[PERRY.into()],
        )
        .unwrap()
    }

    fn invite(a: &Accounts) -> String {
        let new = NewInvite {
            role: Role::Regular,
            note: None,
            expires_in_days: None,
            max_uses: Some(1),
        };
        a.create_invite(&a.person(PERRY), &new).unwrap().1
    }

    fn role(a: &Accounts, email: &str) -> Option<String> {
        a.conn()
            .query_row(
                "SELECT role FROM users WHERE email = ?1",
                params![email],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
    }

    // ---- Accounts ----

    #[test]
    fn an_invited_address_gets_a_link_that_signs_in_once() {
        let a = accounts();
        let t = a
            .email_link_at(" Friend@Example.com ", None, T0)
            .unwrap()
            .expect("invited");
        assert_eq!(t.1, LinkKind::SignIn);
        let t = t.0;
        assert_eq!(t.len(), 64);
        let stored: String = a
            .conn()
            .query_row("SELECT token_sha256 FROM email_links", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, sha_hex(&t), "only the hash is kept");
        let (session, email) = a.redeem_email_link_at(&t, T0 + 60).unwrap();
        assert_eq!(email, FRIEND);
        let who = a.who(&session).unwrap();
        assert_eq!((who.email.as_str(), who.role), (FRIEND, Role::Regular));
        assert_eq!(who.sub, format!("email:{FRIEND}"));
        assert_eq!(
            a.redeem_email_link_at(&t, T0 + 61),
            Err(RedeemError::Unknown),
            "works once"
        );
    }

    #[test]
    fn links_expire_after_fifteen_minutes() {
        let a = accounts();
        let t = a.email_link_at(FRIEND, None, T0).unwrap().unwrap().0;
        assert_eq!(
            a.redeem_email_link_at(&t, T0 + LINK_TTL_S),
            Err(RedeemError::Expired)
        );
        assert_eq!(
            a.redeem_email_link_at(&t, T0 + 1),
            Err(RedeemError::Unknown),
            "spent by the try"
        );
    }

    #[test]
    fn removed_people_get_no_link_and_strangers_get_a_waitlist_link() {
        let a = accounts();
        let (t, kind) = a.email_link_at(NEW, None, T0).unwrap().expect("stranger");
        assert_eq!(kind, LinkKind::Waitlist);
        assert_eq!(
            a.email_link_at(NEW, Some("not-a-code"), T0 + 1)
                .unwrap()
                .unwrap()
                .1,
            LinkKind::Waitlist
        );
        assert_eq!(a.email_link_at("nope", None, T0).unwrap(), None);
        // Opening it confirms the address and puts it on the waiting list.
        match a.redeem_email_link_at(&t, T0 + 2) {
            Err(RedeemError::Waitlisted { email, token }) => {
                assert_eq!(email, NEW);
                assert_eq!(
                    a.waitlist_token_email(&token, T0 + 3).unwrap().as_deref(),
                    Some(NEW)
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(a.waitlist().unwrap()[0].via, "email");
        assert_eq!(role(&a, NEW), None, "still not in");
        a.remove_user(a.by(PERRY), FRIEND).unwrap();
        assert_eq!(a.email_link_at(FRIEND, None, T0).unwrap(), None);
        // Even with a working invite: removed people can't come back through one.
        let code = invite(&a);
        assert_eq!(a.email_link_at(FRIEND, Some(&code), T0).unwrap(), None);
    }

    #[test]
    fn strangers_get_at_most_forty_links_a_day_between_them() {
        let a = accounts();
        for i in 0..STRANGER_LINKS_PER_DAY {
            assert!(
                a.email_link_at(&format!("s{i}@example.com"), None, T0)
                    .unwrap()
                    .is_some()
            );
        }
        assert_eq!(a.email_link_at("late@example.com", None, T0).unwrap(), None);
        assert!(
            a.email_link_at(FRIEND, None, T0).unwrap().is_some(),
            "invited people aren't held up"
        );
        assert!(
            a.email_link_at("late@example.com", None, T0 + DAY_S + 1)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_new_address_joins_through_an_invite_only_when_the_link_is_used() {
        let a = accounts();
        let code = invite(&a);
        let (t, kind) = a
            .email_link_at(NEW, Some(&code.to_uppercase()), T0)
            .unwrap()
            .expect("invite works");
        assert_eq!(kind, LinkKind::Join);
        assert_eq!(
            role(&a, NEW),
            None,
            "not in until the emailed link is opened"
        );
        let uses: i64 = a
            .conn()
            .query_row("SELECT uses FROM invites", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uses, 0, "asking for a link doesn't use up the invite");
        let (session, _) = a.redeem_email_link_at(&t, T0 + 30).unwrap();
        assert_eq!(a.who(&session).unwrap().role, Role::Regular);
        assert_eq!(role(&a, NEW).as_deref(), Some("regular"));
        let uses: i64 = a
            .conn()
            .query_row("SELECT uses FROM invites", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uses, 1);
    }

    #[test]
    fn an_invite_used_up_meanwhile_stops_the_link() {
        let a = accounts();
        let code = invite(&a); // one use
        let t1 = a.email_link_at(NEW, Some(&code), T0).unwrap().unwrap().0;
        let t2 = a
            .email_link_at("other@example.com", Some(&code), T0)
            .unwrap()
            .unwrap();
        a.redeem_email_link_at(&t2.0, T0 + 5).unwrap();
        assert!(matches!(
            a.redeem_email_link_at(&t1, T0 + 6),
            Err(RedeemError::NotAllowed(_))
        ));
        assert_eq!(role(&a, NEW), None);
    }

    #[test]
    fn someone_removed_after_the_link_went_out_stays_out() {
        let a = accounts();
        let t = a.email_link_at(FRIEND, None, T0).unwrap().unwrap().0;
        a.remove_user(a.by(PERRY), FRIEND).unwrap();
        assert!(matches!(
            a.redeem_email_link_at(&t, T0 + 5),
            Err(RedeemError::NotAllowed(_))
        ));
    }

    #[test]
    fn an_address_gets_three_links_per_fifteen_minutes() {
        let a = accounts();
        for i in 0..LINKS_PER_WINDOW {
            assert!(a.email_link_at(FRIEND, None, T0 + i).unwrap().is_some());
        }
        assert_eq!(a.email_link_at(FRIEND, None, T0 + 10).unwrap(), None);
        assert!(
            a.email_link_at(PERRY, None, T0 + 10).unwrap().is_some(),
            "per address"
        );
        assert!(
            a.email_link_at(FRIEND, None, T0 + WINDOW_S + 3)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn malformed_tokens_are_refused_before_the_database() {
        let a = accounts();
        for t in ["", "abc", &"g".repeat(64), &"a".repeat(65)] {
            assert_eq!(a.redeem_email_link_at(t, T0), Err(RedeemError::Unknown));
        }
    }

    #[test]
    fn forgetting_an_account_voids_its_unused_links_and_ends_its_sessions() {
        let a = accounts();
        let (link, _) = a.email_link_at(FRIEND, None, T0).unwrap().unwrap();
        let (session, _) = a
            .redeem_email_link_at(
                &a.email_link_at(FRIEND, None, T0).unwrap().unwrap().0,
                T0 + 1,
            )
            .unwrap();
        let (perry_link, _) = a.email_link_at(PERRY, None, T0).unwrap().unwrap();
        assert!(a.who_at_for_tests(&session, T0 + 2));
        assert_eq!(a.forget(a.uid(FRIEND)).unwrap(), 1);
        assert!(!a.who_at_for_tests(&session, T0 + 3));
        assert_eq!(
            a.redeem_email_link_at(&link, T0 + 4),
            Err(RedeemError::Unknown)
        );
        // Someone else's link still works.
        assert!(a.redeem_email_link_at(&perry_link, T0 + 5).is_ok());
    }

    #[test]
    fn the_per_network_check_is_asked_only_for_a_stranger_link_that_would_go_out() {
        let a = accounts();
        let asked = std::cell::Cell::new(0);
        let no = || {
            asked.set(asked.get() + 1);
            false
        };
        // Invited: never asked, always a link.
        assert!(a.email_link(FRIEND, None, no).unwrap().is_some());
        assert_eq!(asked.get(), 0);
        // A stranger: asked, and refused.
        assert_eq!(a.email_link(NEW, None, no).unwrap(), None);
        assert_eq!(asked.get(), 1);
        // Too many to this address already: refused before asking, so no
        // per-network allowance is spent on it.
        for _ in 0..LINKS_PER_WINDOW {
            assert!(a.email_link(NEW, None, || true).unwrap().is_some());
        }
        assert_eq!(a.email_link(NEW, None, no).unwrap(), None);
        assert_eq!(asked.get(), 1);
    }
}
