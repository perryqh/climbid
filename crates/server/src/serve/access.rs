//! Who may call: API keys, sign-in sessions, upload permits and rate limits.

use super::Server;
use super::error::ApiError;
use anyhow::{Context, Result};
use axum::http::{HeaderMap, header};
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::sync::OwnedSemaphorePermit;

impl Server {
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

    /// Whether the request carries a working API key, batch key or session
    /// (the web app's cookie, or a bearer session token for `/mcp`).
    pub(super) fn signed_in(&self, headers: &HeaderMap) -> bool {
        key_in(&self.key_hashes, headers).is_some()
            || key_in(&self.batch_key_hashes, headers).is_some()
            || self.sign_in.as_ref().is_some_and(|(_, accounts)| {
                crate::web::cookie_token(headers).is_some_and(|t| accounts.who(t).is_some())
            })
            || self.bearer_session(headers).is_some()
    }

    /// The person whose session token the request sends as
    /// `Authorization: Bearer <token>`, while it's live (the operator's MCP
    /// endpoint signs in this way). None without sign-in, or for an API key.
    pub fn bearer_session(
        &self,
        headers: &HeaderMap,
    ) -> Option<climbid_engine_store::accounts::Who> {
        let (_, accounts) = self.sign_in.as_ref()?;
        accounts.who(bearer(headers)?)
    }

    /// How long an identify waits for a slot before answering busy.
    pub(crate) fn slot_wait(&self) -> Duration {
        self.slot_wait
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
    pub(super) fn authorised(&self, headers: &HeaderMap) -> Option<[u8; 32]> {
        key_in(&self.key_hashes, headers)
    }

    /// Whether the request carries a batch key.
    pub(crate) fn batch_authorised(&self, headers: &HeaderMap) -> bool {
        key_in(&self.batch_key_hashes, headers).is_some()
    }
}

pub(super) fn hash_keys(keys: &[String]) -> Vec<[u8; 32]> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve::test_fixtures::{KEY, post, server_waiting};
    use crate::serve::{MAX_UPLOADS, app};
    use crate::testing::photos::{assert_fits, fields, jpeg, near};
    use axum::http::StatusCode;
    use climbid_engine_matcher::identify::Index;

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
}
