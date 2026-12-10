//! Servers for the health and coverage route tests.

use crate::auth::testing::{CLIENT_ID, verifier};
use crate::serve::Server;
use crate::testing::http::{CRAG, FRIEND, ORIGIN, PERRY};
use crate::web::WebConfig;
use climbid_engine_matcher::identify::Index;
use climbid_engine_store::accounts::Accounts;
use std::path::Path;
use std::sync::Arc;

/// PERRY super admin, CRAG crag admin of `crag_areas`, FRIEND regular.
pub fn accounts(crag_areas: &[&str]) -> Accounts {
    let a = Accounts::temp(&[PERRY.into(), CRAG.into(), FRIEND.into()], &[PERRY.into()]);
    a.set_role(
        a.by(PERRY),
        CRAG,
        climbid_engine_store::accounts::Role::CragAdmin,
    )
    .unwrap();
    let areas: Vec<String> = crag_areas
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    a.set_areas(a.by(PERRY), CRAG, &areas).unwrap();
    a
}

/// A server with the web app over `index`, and the desk when given.
pub fn web_server(
    index: Index,
    crag_areas: &[&str],
    desk: Option<(crate::desk::State, &Path)>,
    reports: bool,
) -> Arc<Server> {
    let accounts = accounts(crag_areas);
    let db = accounts.path().to_path_buf();
    let s = Server::new(
        index,
        &["app-key".into()],
        None,
        150.0,
        1,
        None,
        Some((verifier(), accounts)),
    )
    .unwrap()
    // A taken slot answers busy at once, so tests needn't wait.
    .with_slot_wait(std::time::Duration::ZERO)
    .with_web(WebConfig::new(vec![ORIGIN.into()], CLIENT_ID.into()))
    .unwrap();
    let s = if reports {
        s.with_reports(climbid_engine_store::reports::Reports::open(&db, None).unwrap())
            .unwrap()
    } else {
        s
    };
    let s = match desk {
        Some((d, cache)) => s.with_desk(d, cache.to_path_buf()).unwrap(),
        None => s,
    };
    Arc::new(s)
}
