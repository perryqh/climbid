//! The API's error answers.

use super::{BUSY_MESSAGE, MAX_PHOTO_BYTES, RETRY_AFTER_S};
use axum::Json;
use axum::extract::multipart::MultipartError;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use climbid_engine_extract::wire;

// ---- Errors ----

/// Why a request was refused or failed. Routes answer it as JSON; in-process
/// callers (the operator's MCP server) read [`ApiError::code`] and
/// [`ApiError::message`].
#[derive(Debug)]
pub struct ApiError {
    pub(crate) status: StatusCode,
    code: &'static str,
    message: String,
    /// Sent as `Retry-After`.
    retry_after: Option<u32>,
}

impl ApiError {
    /// A short machine-readable reason, such as `forbidden` or `not_found`.
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// What went wrong, in words.
    pub fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn bad_request(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "bad_request",
            message: m.into(),
            retry_after: None,
        }
    }
    /// A server we fetch from (GitHub) failed or sent something unusable.
    pub(crate) fn upstream(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            code: "upstream",
            message: m.into(),
            retry_after: None,
        }
    }
    pub(crate) fn conflict(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "conflict",
            message: m.into(),
            retry_after: None,
        }
    }
    pub(crate) fn not_allowed() -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "not_allowed",
            message: "this account isn't invited yet".into(),
            retry_after: None,
        }
    }
    /// Signed in, but the account's role doesn't allow this.
    pub(crate) fn forbidden(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "not_allowed",
            message: m.into(),
            retry_after: None,
        }
    }
    /// What was asked for existed once but doesn't now (an answer too old to act on).
    pub(crate) fn gone(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::GONE,
            code: "gone",
            message: m.into(),
            retry_after: None,
        }
    }
    pub(crate) fn not_found(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "not_found",
            message: m.into(),
            retry_after: None,
        }
    }
    /// Not signed in, with what to send instead.
    pub(crate) fn unauthorized_because(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: "unauthorized",
            message: m.into(),
            retry_after: None,
        }
    }
    pub(crate) fn unauthorized() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: "unauthorized",
            message: "missing or unknown API key".into(),
            retry_after: None,
        }
    }
    /// The disk is nearly full, so nothing new is written. Not in the identify
    /// contract: only the web pages' uploads answer this.
    pub(crate) fn storage_full() -> Self {
        Self {
            status: StatusCode::INSUFFICIENT_STORAGE,
            code: "storage_full",
            message: "the server is low on space, so it can't take photos right now; \
                      try again later"
                .into(),
            retry_after: None,
        }
    }
    /// An account has as many suggestions waiting for review as it may.
    pub(crate) fn too_many_pending(max: i64) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: "too_many_pending",
            message: format!(
                "you have {max} suggestions waiting for a crag admin; \
                 you can send more once they've been reviewed"
            ),
            retry_after: None,
        }
    }
    pub(crate) fn too_large() -> Self {
        Self {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: "too_large",
            message: format!("the photo must be at most {} MB", MAX_PHOTO_BYTES >> 20),
            retry_after: None,
        }
    }
    pub(crate) fn features_too_large() -> Self {
        Self {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: "too_large",
            message: format!(
                "features must be at most {} bytes ({} features)",
                wire::MAX_LEN,
                climbid_engine_extract::xfeat::TOP_K
            ),
            retry_after: None,
        }
    }
    pub(crate) fn busy() -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "busy",
            message: BUSY_MESSAGE.into(),
            retry_after: Some(RETRY_AFTER_S),
        }
    }
    /// How an identify that failed with this error is counted on the health page.
    pub(crate) fn outcome(&self) -> climbid_engine_store::metrics::Outcome {
        use climbid_engine_store::metrics::Outcome;
        if self.code == "busy" && self.message == BUSY_MESSAGE {
            Outcome::Busy
        } else if self.code == "busy" {
            Outcome::Limited
        } else if self.status.is_server_error() {
            Outcome::Failed
        } else {
            Outcome::Refused
        }
    }
    /// Over the key's hourly allowance. The contract has no 429 yet, so this is a 503
    /// `busy` too, with the wait until the next request is allowed.
    pub(crate) fn rate_limited(wait_s: u32) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "busy",
            message: "too many requests with this key; retry later".into(),
            retry_after: Some(wait_s),
        }
    }
    /// The caller used up an allowance of its own (photo coaching's daily
    /// answers): 429 `limit`, with the wait until one frees up.
    pub(crate) fn limit(m: impl Into<String>, wait_s: u32) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: "limit",
            message: m.into(),
            retry_after: Some(wait_s),
        }
    }
    /// A paid service has spent its budget (photo coaching's monthly cap): 503
    /// `resting`, with the wait until the budget renews.
    pub(crate) fn resting(m: impl Into<String>, wait_s: u32) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "resting",
            message: m.into(),
            retry_after: Some(wait_s),
        }
    }
    /// Too many writes from one address that isn't signed in: 503 `busy`.
    pub(super) fn anon_limited(wait_s: u32) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "busy",
            message: "too many requests from this address; retry later".into(),
            retry_after: Some(wait_s),
        }
    }
    /// Too many sign-in attempts from one address: 503 `busy` with the wait.
    pub(crate) fn sign_in_limited(wait_s: u32) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "busy",
            message: "too many sign-in attempts; retry later".into(),
            retry_after: Some(wait_s),
        }
    }
    pub(crate) fn internal(e: impl std::fmt::Display) -> Self {
        eprintln!("identify: internal error: {e:#}");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal",
            message: "internal error".into(),
            retry_after: None,
        }
    }
    // By value so it slots into `.map_err(ApiError::multipart)`.
    #[allow(clippy::needless_pass_by_value)]
    pub(crate) fn multipart(e: MultipartError) -> Self {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Self::too_large()
        } else {
            Self::bad_request(format!("reading the form: {}", e.body_text()))
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = Json(serde_json::json!({
            "error": { "code": self.code, "message": self.message }
        }));
        let mut r = (self.status, body).into_response();
        if let Some(s) = self.retry_after {
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(s));
        }
        r
    }
}
