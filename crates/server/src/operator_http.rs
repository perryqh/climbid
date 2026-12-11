//! The gate in front of the operator's MCP server at `/mcp` (`serve --mcp`,
//! issue 159). The MCP tools themselves are in `climbid-engine-mcp`, which
//! builds on this crate; this module decides who gets through to them.
//!
//! - **Who:** a signed-in session, sent as `Authorization: Bearer <token>`
//!   (`climbid-engine sessions new <email>` makes one on the server). Static
//!   API keys belong to no one, so they can't carry a role and don't open
//!   `/mcp`. No credential, or a key: 401. A regular user: 403. Cookies aren't
//!   read, so a web page can't make a signed-in browser call `/mcp`.
//! - **How often:** each caller (their account, not their address) has its
//!   own allowance of MCP requests, and at most [`GateConfig::max_inflight`]
//!   MCP requests run at once across everyone, so the small server keeps
//!   room for climbers. Identify tools also draw on the identify limit and
//!   slots, through [`Server::operator_identify`].
//! - **What:** the caller's [`Who`] rides along in the request's extensions as
//!   [`Caller`]; each tool checks the role and crags it needs.
//!
//! Logs say a request was refused and why, never the token or the account.

use crate::limit::Limiter;
use crate::serve::{ApiError, Server};
use axum::Router;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use climbid_engine_store::accounts::Who;
use climbid_engine_topo::db::UserId;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Where the MCP endpoint is served.
pub const PATH: &str = "/mcp";
/// MCP requests per account: a burst of 60, then 600 an hour. An agent
/// working through a review queue makes a few calls a minute.
pub const BURST: u32 = 60;
pub const PER_HOUR: u32 = 600;
/// MCP requests running at once, across every caller. Each can hold a photo
/// in memory; identify itself is limited by the identify slots too.
pub const MAX_INFLIGHT: usize = 2;

/// The signed-in person an MCP request is from, put in the request's
/// extensions by the gate. A crag admin or super admin.
#[derive(Debug, Clone)]
pub struct Caller(pub Who);

/// The gate's limits.
#[derive(Debug, Clone, Copy)]
pub struct GateConfig {
    pub burst: u32,
    pub per_hour: u32,
    pub max_inflight: usize,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            burst: BURST,
            per_hour: PER_HOUR,
            max_inflight: MAX_INFLIGHT,
        }
    }
}

struct Gate {
    st: Arc<Server>,
    limit: Limiter<UserId>,
    inflight: Arc<Semaphore>,
}

/// `routes` (the MCP service at [`PATH`]) behind the gate. Merge the result
/// into the app (see [`crate::serve::serve_with`]).
pub fn gated(
    st: &Arc<Server>,
    routes: Router<Arc<Server>>,
    cfg: GateConfig,
) -> Result<Router<Arc<Server>>, anyhow::Error> {
    anyhow::ensure!(
        st.accounts().is_some(),
        "--mcp needs Google sign-in: callers sign in with a session token"
    );
    let gate = Arc::new(Gate {
        st: st.clone(),
        limit: Limiter::new(cfg.per_hour, cfg.burst),
        inflight: Arc::new(Semaphore::new(cfg.max_inflight.max(1))),
    });
    Ok(routes.layer(axum::middleware::from_fn_with_state(gate, guard)))
}

/// Lets a crag admin or super admin with a working session through, within
/// their allowance and the in-flight cap; refuses everyone else before the
/// body is read.
async fn guard(State(gate): State<Arc<Gate>>, mut req: Request, next: Next) -> Response {
    let who = match caller(&gate.st, req.headers()) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("mcp: refused, {}", e.code());
            return e.into_response();
        }
    };
    if let Err(wait_s) = gate.limit.take(who.id, Instant::now()) {
        eprintln!("mcp: refused, over the account's allowance");
        return ApiError::rate_limited(wait_s).into_response();
    }
    let Ok(_permit) = gate.inflight.clone().try_acquire_owned() else {
        eprintln!("mcp: refused, busy");
        return ApiError::busy().into_response();
    };
    req.extensions_mut().insert(Caller(who));
    next.run(req).await
}

/// Who the request is from, if they may use `/mcp` at all.
fn caller(st: &Server, headers: &axum::http::HeaderMap) -> Result<Who, ApiError> {
    let unauthorized = || {
        ApiError::unauthorized_because(
            "send a session token: Authorization: Bearer <token> (`climbid-engine sessions \
             new <email>` on the server makes one; API keys don't open /mcp)",
        )
    };
    let who = st.bearer_session(headers).ok_or_else(unauthorized)?;
    if !who.can_edit() {
        return Err(ApiError::forbidden(
            "the MCP tools are for crag admins and super admins",
        ));
    }
    Ok(who)
}

impl Server {
    /// Before an MCP identify (`identify_photo`, `explain_abstain`): takes one
    /// request from the caller's identify allowance (the same bucket as their
    /// web identify), then waits for an upload permit and an identify slot as
    /// `/v1/identify` does. Hold both until the identification is done.
    pub async fn operator_identify(
        &self,
        who: &Who,
    ) -> Result<(OwnedSemaphorePermit, OwnedSemaphorePermit), ApiError> {
        self.take(crate::web::account_key(who), Instant::now())
            .map_err(ApiError::rate_limited)?;
        let upload = self.upload_permit().await?;
        let slot = self
            .slots
            .identify(self.slot_wait())
            .await
            .ok_or_else(ApiError::busy)?;
        Ok((upload, slot))
    }
}
