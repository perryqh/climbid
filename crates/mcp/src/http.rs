//! The operator's MCP tools over streamable HTTP at `/mcp`, from inside
//! `climbid-engine serve --mcp` (issue 159). The tools are the stdio server's
//! ([`crate::tools`]); only the transport and who the caller is differ:
//!
//! - The tools act on the running server's own state, so an approval reaches
//!   identify at once, with no restart.
//! - Who may call, how often and how many at once is the server's gate
//!   ([`climbid_engine_server::operator_http`]): a crag admin or super admin
//!   with a session token, per-account limits, identify tools on the identify
//!   allowance and slots.
//! - Stateless: every POST is answered on its own, as plain JSON. No sessions
//!   are kept between requests, so there is nothing to cap or expire, and no
//!   long-lived stream for Cloudflare or Caddy to buffer or cut.
//! - Browsers are refused: a request with an `Origin` header is turned away,
//!   and the gate reads no cookies.

use anyhow::Result;
use axum::Router;
use climbid_engine_server::operator_http::{GateConfig, PATH, gated};
use climbid_engine_server::serve::Server;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use std::sync::Arc;

use crate::tools::{Operator, PHOTO_MAX_BASE64};

/// The largest MCP request body: a photo as base64 and the rest of the call.
pub const MAX_BODY_BYTES: usize = PHOTO_MAX_BASE64 + 64 * 1024;

/// How `/mcp` is served.
#[derive(Debug, Clone, Copy, Default)]
pub struct HttpConfig {
    pub gate: GateConfig,
}

/// The `/mcp` route, behind the gate, to merge into the app.
pub fn routes(st: &Arc<Server>, cfg: HttpConfig) -> Result<Router<Arc<Server>>> {
    let transport = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_sse_retry(None)
        // Cloudflare and Caddy pass the public hostname through, and every
        // request needs a session token, so the loopback-only Host check (a
        // guard for unauthenticated local servers) doesn't apply.
        .disable_allowed_hosts()
        // No browser calls this: any Origin header is refused.
        .enforce_origin_validation()
        .with_max_request_body_bytes(MAX_BODY_BYTES);
    let server = st.clone();
    let service = StreamableHttpService::new(
        move || Ok(Operator::live(server.clone())),
        Arc::new(NeverSessionManager::default()),
        transport,
    );
    gated(st, Router::new().route_service(PATH, service), cfg.gate)
}
