//! Sign in with Google: verify a Google ID token.
//!
//! The web app gets an ID token from Google (audience: our web OAuth client ID)
//! and trades it at `POST /web/session` for a session cookie. [`GoogleVerifier`]
//! checks the token's signature against Google's published keys (cached, and
//! refetched at most once a minute for an unknown key id); the claims it vouches
//! for go to [`Accounts::sign_in`](climbid_engine_store::accounts::Accounts::sign_in),
//! which decides whether that person is invited and opens the session.

use anyhow::Result;
use climbid_engine_store::accounts::{GoogleClaims, SignInError};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

pub const GOOGLE_JWKS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
const ISSUERS: [&str; 2] = ["accounts.google.com", "https://accounts.google.com"];
/// Google rotates its signing keys every few days; refetch at least this often.
const JWKS_MAX_AGE: Duration = Duration::from_secs(3600);
/// A token with a key id we don't have makes us refetch, but at most this often:
/// otherwise anyone could make the server call Google on every request.
const JWKS_MIN_REFETCH: Duration = Duration::from_secs(60);

enum Keys {
    /// Fetched from Google and cached.
    Remote {
        client: reqwest::Client,
        url: String,
        cache: RwLock<Option<(Instant, JwkSet)>>,
        min_refetch: Duration,
    },
    /// Fixed keys, for tests.
    #[cfg_attr(not(test), allow(dead_code))]
    Fixed(JwkSet),
}

pub struct GoogleVerifier {
    client_ids: Vec<String>,
    keys: Keys,
}

impl GoogleVerifier {
    pub fn new(client_ids: Vec<String>) -> Result<Self> {
        Self::remote(client_ids, GOOGLE_JWKS_URL, JWKS_MIN_REFETCH)
    }

    fn remote(client_ids: Vec<String>, url: &str, min_refetch: Duration) -> Result<Self> {
        anyhow::ensure!(!client_ids.is_empty(), "no Google client ID");
        Ok(Self {
            client_ids,
            keys: Keys::Remote {
                client: reqwest::Client::builder()
                    .timeout(Duration::from_secs(10))
                    .build()?,
                url: url.into(),
                cache: RwLock::new(None),
                min_refetch,
            },
        })
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn fixed(client_ids: Vec<String>, jwks: JwkSet) -> Self {
        Self {
            client_ids,
            keys: Keys::Fixed(jwks),
        }
    }

    /// The JWK set, fetched again when older than an hour, or when it lacks `kid`
    /// and the last fetch is over a minute old. Concurrent requests share one fetch.
    async fn key_set(&self, kid: &str) -> Result<JwkSet, SignInError> {
        let (client, url, cache, min_refetch) = match &self.keys {
            Keys::Fixed(s) => return Ok(s.clone()),
            Keys::Remote {
                client,
                url,
                cache,
                min_refetch,
            } => (client, url, cache, *min_refetch),
        };
        let usable = |c: &Option<(Instant, JwkSet)>| match c {
            Some((at, set)) => {
                let age = at.elapsed();
                age < JWKS_MAX_AGE && (set.find(kid).is_some() || age < min_refetch)
            }
            None => false,
        };
        {
            let c = cache.read().await;
            if usable(&c) {
                return Ok(c.as_ref().expect("usable means cached").1.clone());
            }
        }
        let mut c = cache.write().await;
        // Another request may have fetched while this one waited for the lock.
        if usable(&c) {
            return Ok(c.as_ref().expect("usable means cached").1.clone());
        }
        let set: JwkSet = async {
            client
                .get(url)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await
        }
        .await
        .map_err(|e| SignInError::Internal(format!("fetching Google's keys: {e}")))?;
        *c = Some((Instant::now(), set.clone()));
        Ok(set)
    }

    pub async fn verify(&self, id_token: &str) -> Result<GoogleClaims, SignInError> {
        let bad = |m: String| SignInError::InvalidToken(m);
        let header = decode_header(id_token).map_err(|e| bad(e.to_string()))?;
        let kid = header
            .kid
            .ok_or_else(|| bad("token has no key id".into()))?;
        let set = self.key_set(&kid).await?;
        let jwk = set
            .find(&kid)
            .ok_or_else(|| bad("token signed with an unknown key".into()))?;
        let key = DecodingKey::from_jwk(jwk).map_err(|e| bad(e.to_string()))?;
        let mut v = Validation::new(Algorithm::RS256);
        v.set_audience(&self.client_ids);
        v.set_issuer(&ISSUERS);
        v.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        decode::<GoogleClaims>(id_token, &key, &v)
            .map(|d| d.claims)
            .map_err(|e| bad(e.to_string()))
    }
}

/// Reads an allowlist file: one email per line, `#` starts a comment.
pub fn read_emails_file(path: &Path) -> Result<Vec<String>> {
    crate::serve::read_keys_file(path)
}

#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use super::{Algorithm, GoogleVerifier, JwkSet};
    use jsonwebtoken::{EncodingKey, Header, encode};

    pub const CLIENT_ID: &str = "test-web-client.apps.googleusercontent.com";

    pub fn verifier() -> GoogleVerifier {
        let jwks: JwkSet =
            serde_json::from_str(include_str!("testdata/google-test-jwks.json")).unwrap();
        GoogleVerifier::fixed(vec![CLIENT_ID.into()], jwks)
    }

    /// A Google-style ID token signed with the test key. `tweak` edits its claims.
    pub fn id_token(email: &str, tweak: impl FnOnce(&mut serde_json::Value)) -> String {
        sign(email, "test-kid", tweak)
    }

    /// A good token whose header names `kid` instead of the test key's id.
    pub fn id_token_with_kid(email: &str, kid: &str) -> String {
        sign(email, kid, |_| {})
    }

    fn sign(email: &str, kid: &str, tweak: impl FnOnce(&mut serde_json::Value)) -> String {
        let now = climbid_engine_store::clock::now_unix();
        let mut claims = serde_json::json!({
            "iss": "https://accounts.google.com",
            "aud": CLIENT_ID,
            "sub": format!("sub-{email}"),
            "email": email,
            "email_verified": true,
            "iat": now,
            "exp": now + 3600,
        });
        tweak(&mut claims);
        let mut h = Header::new(Algorithm::RS256);
        h.kid = Some(kid.into());
        let key =
            EncodingKey::from_rsa_pem(include_bytes!("testdata/google-test-key.pem")).unwrap();
        encode(&h, &claims, &key).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use climbid_engine_store::accounts::Accounts;

    fn accounts() -> Accounts {
        Accounts::open(
            Path::new(":memory:"),
            &["Perry@Example.com".into(), "friend@example.com".into()],
            &["perry@example.com".into(), "uninvited@example.com".into()],
        )
        .unwrap()
    }

    /// Serves the test JWKS on a local port and counts the fetches.
    async fn jwks_server() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let app = axum::Router::new().route(
            "/certs",
            axum::routing::get(move || {
                h.fetch_add(1, Ordering::SeqCst);
                async { include_str!("testdata/google-test-jwks.json") }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}/certs"), hits)
    }

    fn token_with_kid(kid: &str) -> String {
        id_token_with_kid("perry@example.com", kid)
    }

    #[tokio::test]
    async fn verifies_a_good_token_and_opens_a_session_for_invited_emails() {
        let v = verifier();
        let a = accounts();
        let c = v
            .verify(&id_token("perry@example.com", |_| {}))
            .await
            .unwrap();
        let (token, email) = a.sign_in(&c).unwrap();
        assert_eq!(email, "perry@example.com");
        assert_eq!(token.len(), 64);
        assert_eq!(a.session(&token).as_deref(), Some("sub-perry@example.com"));
        a.sign_out(&token);
        assert_eq!(a.session(&token), None);
    }

    #[tokio::test]
    async fn unknown_key_ids_refetch_google_keys_at_most_once_a_minute() {
        use std::sync::atomic::Ordering;
        let (url, hits) = jwks_server().await;
        let v = GoogleVerifier::remote(vec![CLIENT_ID.into()], &url, JWKS_MIN_REFETCH).unwrap();
        // The first sign-in fetches; a good token then verifies from the cache.
        v.verify(&id_token("perry@example.com", |_| {}))
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        for i in 0..20 {
            let r = v.verify(&token_with_kid(&format!("made-up-{i}"))).await;
            assert!(matches!(r, Err(SignInError::InvalidToken(_))), "{r:?}");
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "unknown kids didn't refetch"
        );
        v.verify(&id_token("perry@example.com", |_| {}))
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_unknown_key_id_refetches_once_the_minute_is_up() {
        use std::sync::atomic::Ordering;
        let (url, hits) = jwks_server().await;
        // A zero wait stands in for a minute passing.
        let v = GoogleVerifier::remote(vec![CLIENT_ID.into()], &url, Duration::ZERO).unwrap();
        v.verify(&id_token("perry@example.com", |_| {}))
            .await
            .unwrap();
        let _ = v.verify(&token_with_kid("rotated-in")).await;
        assert_eq!(
            hits.load(Ordering::SeqCst),
            2,
            "a new kid may be a real key rotation"
        );
    }

    #[tokio::test]
    async fn concurrent_sign_ins_share_one_fetch() {
        use std::sync::atomic::Ordering;
        let (url, hits) = jwks_server().await;
        let v = std::sync::Arc::new(
            GoogleVerifier::remote(vec![CLIENT_ID.into()], &url, JWKS_MIN_REFETCH).unwrap(),
        );
        let tasks: Vec<_> = (0..10)
            .map(|_| {
                let v = v.clone();
                tokio::spawn(async move { v.verify(&id_token("perry@example.com", |_| {})).await })
            })
            .collect();
        for t in tasks {
            t.await.unwrap().unwrap();
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refuses_bad_tokens() {
        let v = verifier();
        let cases: Vec<String> = vec![
            id_token("perry@example.com", |c| c["aud"] = "someone-else".into()),
            id_token("perry@example.com", |c| {
                c["iss"] = "https://evil.example".into();
            }),
            id_token("perry@example.com", |c| c["exp"] = 1_000_000.into()),
            "not.a.jwt".into(),
        ];
        for t in cases {
            assert!(
                matches!(v.verify(&t).await, Err(SignInError::InvalidToken(_))),
                "{t}"
            );
        }
        // A good token with one signature byte changed.
        let mut t = id_token("perry@example.com", |_| {});
        let last = t.pop().unwrap();
        t.push(if last == 'A' { 'B' } else { 'A' });
        assert!(matches!(
            v.verify(&t).await,
            Err(SignInError::InvalidToken(_))
        ));
    }
}
