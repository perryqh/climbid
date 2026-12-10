//! A daily email to each crag admin (and super admin) about what is new in their
//! crags: lines climbers suggested and reports filed since their last digest.
//!
//! - One email per admin per day at most, sent at `--digest-hour` (UTC), and only
//!   when something is new: a day with nothing new sends nothing. Resend's free
//!   allowance is small.
//! - Anything new on a day nothing could be sent (the mail failed, or the server
//!   was down all day) goes in the next digest: "new" means since the last digest
//!   that was actually sent.
//! - Opt out from the link in each email (no sign-in needed: the link carries a
//!   token only that admin's emails hold), or with the box on the Reports page.
//!   `GET /web/digest` and `PUT /web/digest` `{"daily": false}` are the box.
//!
//! Choices are kept in `digest_prefs` in the accounts database.

use crate::auth::{Accounts, Who};
use crate::email_link::Email;
use crate::serve::{ApiError, Server};
use crate::web::{web, web_editor, web_user};
use anyhow::Result;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use climbid_engine_topo::db::UserId;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// When the digest goes out unless `--digest-hour` says otherwise: 14:00 UTC,
/// 8 AM in the US Central time zone in winter.
pub const DEFAULT_HOUR_UTC: u32 = 14;

/// How often the server checks whether a digest is due.
const CHECK_EVERY: Duration = Duration::from_secs(10 * 60);

/// The most items of each kind an email lists; the rest are counted.
const LISTED: usize = 10;

const DAY: i64 = 24 * 60 * 60;

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/web/digest", get(get_pref).put(put_pref))
        .route("/digest/off", get(off_page).post(off))
}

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

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

fn new_token() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// The most recent digest time at or before `now`: today's `hour` (UTC), or
/// yesterday's if today's hasn't come yet.
pub fn slot_at(now: i64, hour: u32) -> i64 {
    let today = now.div_euclid(DAY) * DAY + i64::from(hour.min(23)) * 3600;
    if now < today { today - DAY } else { today }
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

/// What is new in one admin's crags.
#[derive(Debug, Default, PartialEq)]
pub struct Digest {
    /// New pending suggestions: (wall name, number of lines), newest first.
    pub suggestions: Vec<(Option<String>, usize)>,
    /// New open reports: (wall name, what is wrong), newest first.
    pub reports: Vec<(Option<String>, String)>,
    /// All suggestions waiting, new or not.
    pub waiting: usize,
    /// All open reports, new or not.
    pub open: usize,
}

impl Digest {
    pub fn is_empty(&self) -> bool {
        self.suggestions.is_empty() && self.reports.is_empty()
    }
}

/// What is new for `who`: filed at or after `since` and before `until` (unix
/// seconds). Each digest covers up to the second it runs, and the next starts
/// there, so nothing is listed twice or missed.
pub(crate) fn gather(st: &Server, who: &Who, since: i64, until: i64) -> Result<Digest> {
    let new = |t: i64| t >= since && t < until;
    let mut d = Digest::default();
    if let Some(s) = st.suggestions.as_deref() {
        let pending = crate::suggest::for_crags(st, s, who, false)?;
        d.waiting = pending.len();
        d.suggestions = pending
            .into_iter()
            .filter(|x| new(x.created_unix))
            .map(|x| (x.area_name, x.lines.len()))
            .collect();
    }
    if let Some(r) = st.reports.as_deref() {
        let open = crate::reports::for_crags(st, r, who, false)?;
        d.open = open.len();
        d.reports = open
            .into_iter()
            .filter(|x| new(x.created_unix))
            .map(|x| (x.area_name, x.what))
            .collect();
    }
    Ok(d)
}

fn what_text(what: &str) -> &'static str {
    match what {
        "wrong_wall" => "wrong wall",
        "wrong_lines" => "wrong lines",
        "missing_climbs" => "missing climbs",
        crate::reports::LINE_SET_ASIDE => "a line was set aside",
        crate::reports::LINE_KEPT => "a line couldn't be redrawn",
        _ => "other",
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The email: what's new, how much is waiting, a button to Reports, and the
/// opt-out link. `base`: the site, e.g. `https://climbid.app`.
pub fn email(to: &str, d: &Digest, base: &str, token: &str) -> Email {
    let mut parts = vec![];
    if !d.suggestions.is_empty() {
        parts.push(plural(
            d.suggestions.len(),
            "new suggested line set",
            "new suggested line sets",
        ));
    }
    if !d.reports.is_empty() {
        parts.push(plural(d.reports.len(), "new report", "new reports"));
    }
    let subject = format!("ClimbID: {} in your crags", parts.join(" and "));
    let reports_link = format!("{base}/reports");
    let off_link = format!("{base}/digest/off?t={token}");
    let wall = |w: &Option<String>| w.clone().unwrap_or_else(|| "a wall".into());

    let mut items: Vec<String> = vec![];
    for (w, n) in d.suggestions.iter().take(LISTED) {
        items.push(format!(
            "{} near {} to review",
            plural(*n, "line", "lines"),
            wall(w)
        ));
    }
    if d.suggestions.len() > LISTED {
        items.push(format!(
            "and {} more suggested",
            d.suggestions.len() - LISTED
        ));
    }
    for (w, what) in d.reports.iter().take(LISTED) {
        items.push(format!("Report at {}: {}", wall(w), what_text(what)));
    }
    if d.reports.len() > LISTED {
        items.push(format!("and {} more reports", d.reports.len() - LISTED));
    }
    let waiting = format!(
        "Waiting in all: {} and {}.",
        plural(d.waiting, "suggestion", "suggestions"),
        plural(d.open, "open report", "open reports")
    );
    let text = format!(
        "New in your crags since your last ClimbID summary:\n\n{}\n\n{waiting}\n\nReview them: {reports_link}\n\n\
         You get this because you're a crag admin on ClimbID. Stop these emails: {off_link}\n",
        items
            .iter()
            .map(|i| format!("- {i}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let list: String = items
        .iter()
        .map(|i| format!("<li style=\"margin:0 0 6px\">{}</li>", escape(i)))
        .collect();
    let html = format!(
        r#"<!doctype html><html><body style="margin:0;background:#f3ece2;font-family:system-ui,-apple-system,'Segoe UI',sans-serif;color:#1c1915">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0"><tr><td align="center" style="padding:28px 16px">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="max-width:440px;background:#fffdf9;border:1px solid #ddd4c8;border-radius:16px;overflow:hidden">
<tr><td style="background:#24382e;color:#f3ece2;padding:20px 22px;font-size:20px;font-weight:700">ClimbID</td></tr>
<tr><td style="padding:22px">
<p style="margin:0 0 12px;font-size:16px">New in your crags since your last summary:</p>
<ul style="margin:0 0 14px;padding-left:20px;font-size:15px">{list}</ul>
<p style="margin:0 0 18px;color:#5c564e;font-size:14px">{waiting}</p>
<p style="margin:0 0 18px"><a href="{reports}" style="display:inline-block;background:#c24e2f;color:#ffffff;text-decoration:none;font-weight:600;padding:12px 20px;border-radius:10px">Review on ClimbID</a></p>
<p style="margin:0;color:#5c564e;font-size:13px">You get this because you're a crag admin on ClimbID. <a href="{off}" style="color:#5c564e">Stop these emails</a></p>
</td></tr></table></td></tr></table></body></html>"#,
        waiting = escape(&waiting),
        reports = escape(&reports_link),
        off = escape(&off_link),
    );
    Email {
        to: to.to_string(),
        subject,
        text,
        html,
    }
}

/// Whether this server sends digests: it needs a mailer, the web pages (for the
/// links), accounts, and something to report on.
fn enabled(st: &Server) -> Option<(u32, &crate::web::WebConfig, &Accounts)> {
    let hour = st.digest_hour?;
    st.mailer.as_ref()?;
    let w = web(st)?;
    let (_, accounts) = st.sign_in.as_ref()?;
    if st.suggestions.is_none() && st.reports.is_none() {
        return None;
    }
    Some((hour, w, accounts))
}

/// Sends the digests due at `now`. Each admin's digest time is marked handled
/// before sending, so a crash or a slow mail service never sends one twice; a
/// failed send leaves its items for the next day's digest. Returns how many
/// were sent.
pub async fn run_once(st: &Arc<Server>, now: i64) -> usize {
    let st2 = st.clone();
    let due = tokio::task::spawn_blocking(move || due(&st2, now)).await;
    let due = match due {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => {
            eprintln!("digest: {e:#}");
            return 0;
        }
        Err(e) => {
            eprintln!("digest: {e}");
            return 0;
        }
    };
    let Some(mailer) = st.mailer.clone() else {
        return 0;
    };
    let mut sent = 0;
    for m in due {
        match mailer.send(&m).await {
            Ok(()) => {
                sent += 1;
                let (st3, to) = (st.clone(), m.to.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    if let Some((_, _, accounts)) = enabled(&st3)
                        && let Err(e) = mark_sent(accounts, &to, now)
                    {
                        eprintln!("digest: recording a sent digest: {e:#}");
                    }
                })
                .await;
            }
            Err(e) => eprintln!("digest: not sent: {e:#}"),
        }
    }
    if sent > 0 {
        eprintln!("digest: sent {sent}");
    }
    sent
}

fn mark_sent(accounts: &Accounts, email: &str, now: i64) -> Result<()> {
    accounts.conn().execute(
        "UPDATE digest_prefs SET last_sent_unix = ?2 \
         WHERE user_id = (SELECT id FROM users WHERE email = ?1)",
        params![email, now],
    )?;
    Ok(())
}

/// The emails due at `now`, with each admin's digest time marked handled.
fn due(st: &Server, now: i64) -> Result<Vec<Email>> {
    let Some((hour, w, accounts)) = enabled(st) else {
        return Ok(vec![]);
    };
    let slot = slot_at(now, hour);
    let mut out = vec![];
    for u in accounts.users()? {
        if !u.role.can_edit() {
            continue;
        }
        let p = pref(&accounts.conn(), u.id)?;
        if !p.daily || p.last_slot.is_some_and(|s| s >= slot) {
            continue;
        }
        let since = p.last_sent.unwrap_or(slot - DAY);
        let who = Who {
            id: u.id,
            sub: String::new(),
            email: u.email.clone(),
            role: u.role,
            areas: u.areas.clone(),
        };
        let d = gather(st, &who, since, now)?;
        mark(&accounts.conn(), u.id, slot, None)?;
        if !d.is_empty() {
            out.push(email(&u.email, &d, &w.origins[0], &p.token));
        }
    }
    Ok(out)
}

/// Checks every few minutes for digests due, for as long as the server runs.
pub fn start(st: &Arc<Server>) {
    let Some((hour, _, _)) = enabled(st) else {
        return;
    };
    println!("daily digest for crag admins at {hour:02}:00 UTC");
    let weak = Arc::downgrade(st);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(CHECK_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let Some(st) = weak.upgrade() else { return };
            run_once(&st, now_unix()).await;
        }
    });
}

// ---- The choice, on the Reports page ----

#[derive(Serialize)]
struct PrefOut {
    /// Gets the daily email.
    daily: bool,
    /// This server sends digests at all.
    available: bool,
}

async fn get_pref(State(st): State<Arc<Server>>, headers: HeaderMap) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(crate::web::not_found());
    }
    let who = web_user(&st, &headers, false)?;
    if !who.can_edit() {
        return Err(ApiError::not_allowed());
    }
    let available = enabled(&st).is_some();
    let st2 = st.clone();
    let daily = tokio::task::spawn_blocking(move || match st2.sign_in.as_ref() {
        Some((_, accounts)) => pref(&accounts.conn(), who.id).map(|p| p.daily),
        None => Ok(false),
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|e| ApiError::internal(format!("{e:#}")))?;
    let mut r = Json(PrefOut { daily, available }).into_response();
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(r)
}

#[derive(Deserialize)]
struct PrefIn {
    daily: bool,
}

async fn put_pref(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    body: Result<Json<PrefIn>, JsonRejection>,
) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(crate::web::not_found());
    }
    let who = web_editor(&st, &headers)?;
    let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        let (_, accounts) = st2
            .sign_in
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no accounts"))?;
        set_daily(&accounts.conn(), who.id, body.daily)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|e| ApiError::internal(format!("{e:#}")))?;
    Ok(Json(PrefOut {
        daily: body.daily,
        available: enabled(&st).is_some(),
    })
    .into_response())
}

// ---- The opt-out link in each email ----

#[derive(Deserialize)]
struct TokenIn {
    #[serde(default)]
    t: String,
}

/// A small page of our own, with the same headers as the app's pages.
fn small_page(status: StatusCode, title: &str, body: &str) -> Response {
    let html = format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="referrer" content="no-referrer">
<title>{title} · ClimbID</title><link rel="stylesheet" href="/web/app.css"></head>
<body><header class="bar"><a class="brand" href="/app">ClimbID</a></header>
<main><h1>{title}</h1>{body}</main></body></html>"#,
        title = escape(title)
    );
    let mut r = crate::web::html_response(html);
    *r.status_mut() = status;
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// The link only shows a button: mail scanners that open links must not opt
/// anyone out.
async fn off_page(State(st): State<Arc<Server>>, Query(q): Query<TokenIn>) -> Response {
    if web(&st).is_none() {
        return crate::web::not_found();
    }
    small_page(
        StatusCode::OK,
        "Stop daily summaries?",
        &format!(
            r#"<p>You'll stop getting the daily email about new suggested lines and reports in your crags. You can turn it back on from the Reports page.</p>
<form method="post" action="/digest/off"><input type="hidden" name="t" value="{}"><button class="button primary" type="submit">Stop these emails</button></form>"#,
            escape(&q.t)
        ),
    )
}

async fn off(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    form: Result<Form<TokenIn>, axum::extract::rejection::FormRejection>,
) -> Response {
    let Some(w) = web(&st) else {
        return crate::web::not_found();
    };
    if !w.origin_ok(&headers) {
        return small_page(
            StatusCode::FORBIDDEN,
            "That didn't work",
            "<p>Open the link from the email again and press the button there.</p>",
        );
    }
    let token = form.map(|Form(f)| f.t).unwrap_or_default();
    let st2 = st.clone();
    let done = tokio::task::spawn_blocking(move || match st2.sign_in.as_ref() {
        Some((_, accounts)) => opt_out(&accounts.conn(), &token),
        None => Ok(None),
    })
    .await;
    match done {
        Ok(Ok(Some(_))) => small_page(
            StatusCode::OK,
            "Daily summaries off",
            r#"<p>You won't get the daily email any more. Turn it back on from the <a href="/reports">Reports</a> page.</p>"#,
        ),
        Ok(Ok(None)) => small_page(
            StatusCode::NOT_FOUND,
            "That link doesn't work",
            r#"<p>It may be from an old email. Turn the daily email off from the <a href="/reports">Reports</a> page instead.</p>"#,
        ),
        Ok(Err(e)) => {
            eprintln!("digest: opting out: {e:#}");
            small_page(
                StatusCode::INTERNAL_SERVER_ERROR,
                "That didn't work",
                "<p>Something went wrong. Try again in a minute.</p>",
            )
        }
        Err(e) => {
            eprintln!("digest: opting out: {e}");
            small_page(
                StatusCode::INTERNAL_SERVER_ERROR,
                "That didn't work",
                "<p>Something went wrong. Try again in a minute.</p>",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_digest_time_is_the_latest_one_at_or_before_now() {
        let day = 20_000 * DAY; // a midnight, UTC
        assert_eq!(slot_at(day + 14 * 3600, 14), day + 14 * 3600, "on the hour");
        assert_eq!(slot_at(day + 15 * 3600, 14), day + 14 * 3600);
        assert_eq!(
            slot_at(day + 13 * 3600, 14),
            day - DAY + 14 * 3600,
            "yesterday's"
        );
        assert_eq!(slot_at(day, 0), day);
        assert_eq!(slot_at(day - 1, 0), day - DAY);
        assert_eq!(slot_at(day + 23 * 3600, 23), day + 23 * 3600);
        assert_eq!(
            slot_at(day + 3600, 99),
            day - DAY + 23 * 3600,
            "hours past 23 mean 23"
        );
    }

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

    fn digest(suggestions: usize, reports: usize) -> Digest {
        Digest {
            suggestions: (0..suggestions)
                .map(|i| (Some(format!("Wall {i}")), i % 3 + 1))
                .collect(),
            reports: (0..reports)
                .map(|i| {
                    (
                        if i == 0 {
                            None
                        } else {
                            Some("Pine <Wall>".into())
                        },
                        "line_kept".into(),
                    )
                })
                .collect(),
            waiting: suggestions + 4,
            open: reports + 1,
        }
    }

    #[test]
    fn the_email_says_what_is_new_and_how_to_stop_it() {
        let e = email(
            "a@example.com",
            &digest(1, 2),
            "https://climbid.app",
            "tok123",
        );
        assert_eq!(e.to, "a@example.com");
        assert_eq!(
            e.subject,
            "ClimbID: 1 new suggested line set and 2 new reports in your crags"
        );
        assert!(e.text.contains("- 1 line near Wall 0 to review"));
        assert!(
            e.text
                .contains("- Report at a wall: a line couldn't be redrawn")
        );
        assert!(
            e.text
                .contains("- Report at Pine <Wall>: a line couldn't be redrawn")
        );
        assert!(
            e.text
                .contains("Waiting in all: 5 suggestions and 3 open reports.")
        );
        assert!(e.text.contains("https://climbid.app/reports"));
        assert!(e.text.contains("https://climbid.app/digest/off?t=tok123"));
        // Names are escaped in the HTML.
        assert!(e.html.contains("Pine &lt;Wall&gt;") && !e.html.contains("<Wall>"));
        assert!(
            e.html
                .contains(r#"href="https://climbid.app/digest/off?t=tok123""#)
        );
        assert!(e.html.contains(r#"href="https://climbid.app/reports""#));

        let only = email("a@example.com", &digest(0, 1), "https://x.test", "t");
        assert_eq!(only.subject, "ClimbID: 1 new report in your crags");
        assert!(!only.text.contains("to review"));
        let only = email("a@example.com", &digest(2, 0), "https://x.test", "t");
        assert_eq!(
            only.subject,
            "ClimbID: 2 new suggested line sets in your crags"
        );
    }

    #[test]
    fn a_long_day_lists_ten_of_each_and_counts_the_rest() {
        let e = email("a@example.com", &digest(13, 11), "https://climbid.app", "t");
        let listed = e.text.lines().filter(|l| l.starts_with("- ")).count();
        assert_eq!(listed, 10 + 1 + 10 + 1);
        assert!(e.text.contains("- and 3 more suggested"));
        assert!(e.text.contains("- and 1 more reports"));
        assert!(
            e.subject
                .contains("13 new suggested line sets and 11 new reports")
        );
    }

    #[test]
    fn every_kind_of_report_reads_as_words() {
        for w in crate::reports::WHAT {
            assert!(!what_text(w).contains('_'), "{w}");
        }
        assert_eq!(
            what_text(crate::reports::LINE_SET_ASIDE),
            "a line was set aside"
        );
        assert_eq!(what_text("something_new"), "other");
        assert!(Digest::default().is_empty());
        assert!(!digest(0, 1).is_empty());
    }
}
