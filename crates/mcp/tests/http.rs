//! The MCP tools over streamable HTTP at `/mcp`, end to end: JSON-RPC posts
//! to the whole app, as `serve --mcp` builds it, on the shared data folder
//! (synthetic textures and the test pack). Covers who gets in, what each role
//! sees and may do, the limits, and what HTTP can't take (paths, big photos).

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use climbid_engine_matcher::identify::Index;
use climbid_engine_mcp::http::{HttpConfig, MAX_BODY_BYTES, routes};
use climbid_engine_mcp::tools::PHOTO_MAX_BASE64;
use climbid_engine_server::auth::testing::{CLIENT_ID, verifier};
use climbid_engine_server::desk;
use climbid_engine_server::operator_http::GateConfig;
use climbid_engine_server::serve::{self, Server};
use climbid_engine_server::web::WebConfig;
use climbid_engine_store::accounts::Accounts;
use climbid_engine_store::suggestions::Suggestions;
use climbid_engine_topo::db::Person;
use climbid_engine_topo::folder::Folder;
use climbid_engine_topo::pack::testing::*;
use climbid_engine_topo::store::Store;
use common::*;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use tower::ServiceExt;

const ORIGIN: &str = "https://climbid.example";

/// The live server over the fixture's data folder, every part on, as `serve`
/// turns them on. `rate_per_hour`: the identify limit (a burst of 10).
fn live(f: &Fixture, rate_per_hour: Option<u32>) -> Arc<Server> {
    let c = &f.config;
    let store = Arc::new(Store::open(&c.db).unwrap());
    let captures =
        climbid_engine_store::capture::Store::open(c.captures.as_deref().unwrap()).unwrap();
    let extra = [captures.dir()];
    let index = Index::build_from(
        &Folder::open_all(&c.photos, &extra).unwrap(),
        &store,
        &c.cache,
    )
    .unwrap();
    let desk = desk::State::from_folder(
        Folder::open_all(&c.photos, &extra).unwrap(),
        store,
        c.pack.as_deref(),
    )
    .unwrap();
    let accounts = Accounts::open(&c.db, &[], &[]).unwrap();
    let kept = c.keep_dir.clone().unwrap();
    let s = Server::new(
        index,
        &["app-key".into()],
        None,
        c.radius_m,
        1,
        rate_per_hour,
        Some((verifier(), accounts)),
    )
    .unwrap()
    .with_slot_wait(std::time::Duration::ZERO)
    .with_web(WebConfig::new(vec![ORIGIN.into()], CLIENT_ID.into()))
    .unwrap()
    .with_desk(desk, c.cache.clone())
    .unwrap()
    .with_reports(
        climbid_engine_store::reports::Reports::open(&c.db, Some(kept.join("reports"))).unwrap(),
    )
    .unwrap()
    .with_captures(captures)
    .unwrap()
    .with_suggestions(Suggestions::open(&c.db, Some(kept.join("suggestions"))).unwrap())
    .unwrap()
    .with_metrics(climbid_engine_store::metrics::Metrics::open(&c.db).unwrap());
    Arc::new(s)
}

/// The whole app with `/mcp` on.
fn app(st: &Arc<Server>, gate: GateConfig) -> Router {
    serve::app_with(st.clone(), routes(st, HttpConfig { gate }).unwrap())
}

/// A session token for `email`, as `climbid-engine sessions new` prints one.
fn token(st: &Server, email: &str) -> String {
    st.accounts().unwrap().open_session_for(email).unwrap()
}

/// What a POST to `/mcp` came back with.
struct Answer {
    status: StatusCode,
    retry_after: Option<String>,
    body: Value,
}

async fn post_raw(app: &Router, auth: Option<&str>, body: Vec<u8>, origin: Option<&str>) -> Answer {
    let mut req = Request::post("/mcp")
        .header(header::HOST, "api.climbid.example")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .header(header::CONTENT_LENGTH, body.len());
    if let Some(a) = auth {
        req = req.header(header::AUTHORIZATION, format!("Bearer {a}"));
    }
    if let Some(o) = origin {
        req = req.header(header::ORIGIN, o);
    }
    let r = app
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = r.status();
    let retry_after = r
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes);
    // Plain JSON, or one server-sent event if the transport chose a stream.
    let json = text
        .lines()
        .find_map(|l| l.strip_prefix("data:"))
        .unwrap_or(&text)
        .trim()
        .to_string();
    Answer {
        status,
        retry_after,
        body: serde_json::from_str(&json).unwrap_or(Value::String(text.into_owned())),
    }
}

async fn rpc(app: &Router, auth: Option<&str>, method: &str, params: Value) -> Answer {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    post_raw(app, auth, serde_json::to_vec(&body).unwrap(), None).await
}

/// A tool's result over HTTP (an MCP result, which may be a tool error).
async fn call(app: &Router, auth: &str, tool: &str, args: Value) -> Value {
    let a = rpc(
        app,
        Some(auth),
        "tools/call",
        json!({"name": tool, "arguments": args}),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{tool}: {}", a.body);
    a.body["result"].clone()
}

fn ok(r: &Value) -> Value {
    assert_ne!(r["isError"], json!(true), "tool failed: {r}");
    r["structuredContent"].clone()
}

fn err(r: &Value) -> String {
    assert_eq!(r["isError"], json!(true), "expected a failure: {r}");
    r["content"][0]["text"].as_str().unwrap().to_string()
}

fn b64(seed: u64) -> String {
    base64::engine::general_purpose::STANDARD.encode(jpeg(seed))
}

fn ids(v: &Value, key: &str) -> Vec<String> {
    let mut ids: Vec<String> = v[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn mcp_is_absent_unless_turned_on() {
    let f = fixture();
    let st = live(&f, None);
    let off = serve::app(st.clone());
    let t = token(&st, PERRY);
    let a = rpc(&off, Some(&t), "tools/list", json!({})).await;
    assert_eq!(a.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_super_admin_connects_lists_the_tools_and_the_resources() {
    let f = fixture();
    let st = live(&f, None);
    let app = app(&st, GateConfig::default());
    let t = token(&st, PERRY);
    let init = rpc(
        &app,
        Some(&t),
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {},
               "clientInfo": {"name": "test", "version": "1"}}),
    )
    .await;
    assert_eq!(init.status, StatusCode::OK, "{}", init.body);
    assert_eq!(init.body["result"]["serverInfo"]["name"], "climbid");
    let how = init.body["result"]["instructions"].as_str().unwrap();
    assert!(
        how.contains("photo_base64") && how.contains("at once"),
        "{how}"
    );
    // No session to keep: the server hands out no session id.
    let tools = rpc(&app, Some(&t), "tools/list", json!({})).await;
    assert_eq!(tools.status, StatusCode::OK, "{}", tools.body);
    let names: Vec<&str> = tools.body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 11, "{names:?}");
    assert!(names.contains(&"approve_suggestion"));
    // The eval reports live on the operator's machine: not listed, not served.
    let res = rpc(&app, Some(&t), "resources/list", json!({})).await;
    let uris: Vec<&str> = res.body["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap())
        .collect();
    assert_eq!(
        uris,
        [
            "climbid://contracts/identify-v1",
            "climbid://docs/how-it-works"
        ]
    );
    let eval = rpc(
        &app,
        Some(&t),
        "resources/read",
        json!({"uri": "climbid://eval/latest"}),
    )
    .await;
    assert!(eval.body["error"].is_object(), "{}", eval.body);
    let crag = rpc(
        &app,
        Some(&t),
        "resources/read",
        json!({"uri": format!("climbid://crag/{FLATIRON}/coverage")}),
    )
    .await;
    let text = crag.body["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(text.contains(FLATIRON), "{text}");
}

#[tokio::test]
async fn no_credential_an_api_key_a_bad_token_or_a_regular_user_is_refused() {
    let f = fixture();
    let st = live(&f, None);
    let app = app(&st, GateConfig::default());
    let list = |auth: Option<String>| {
        let app = app.clone();
        async move { rpc(&app, auth.as_deref(), "tools/list", json!({})).await }
    };
    let a = list(None).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    assert!(
        a.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("sessions new"),
        "{}",
        a.body
    );
    // The identify API's key belongs to no one, so it can't carry a role.
    assert_eq!(
        list(Some("app-key".into())).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        list(Some("0".repeat(64))).await.status,
        StatusCode::UNAUTHORIZED
    );
    // A revoked session stops working at once.
    let t = token(&st, CRAG);
    assert_eq!(list(Some(t.clone())).await.status, StatusCode::OK);
    st.accounts().unwrap().revoke_email(CRAG).unwrap();
    assert_eq!(list(Some(t)).await.status, StatusCode::UNAUTHORIZED);
    // Signed in, but a regular climber: identify must never open up this way.
    let friend = token(&st, FRIEND);
    let a = list(Some(friend.clone())).await;
    assert_eq!(a.status, StatusCode::FORBIDDEN);
    let a = rpc(
        &app,
        Some(&friend),
        "tools/call",
        json!({"name": "identify_photo", "arguments": {"photo_base64": b64(7)}}),
    )
    .await;
    assert_eq!(a.status, StatusCode::FORBIDDEN);
    // The web app's cookie isn't read: a page can't call /mcp as its visitor.
    let perry = token(&st, PERRY);
    let r = app
        .clone()
        .oneshot(
            Request::post("/mcp")
                .header(header::HOST, "api.climbid.example")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json, text/event-stream")
                .header(header::COOKIE, format!("climbid_session={perry}"))
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_browser_origin_is_refused_even_with_a_token() {
    let f = fixture();
    let st = live(&f, None);
    let app = app(&st, GateConfig::default());
    let t = token(&st, PERRY);
    let body = br#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#.to_vec();
    let a = post_raw(&app, Some(&t), body.clone(), Some(ORIGIN)).await;
    assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.body);
    let a = post_raw(&app, Some(&t), body, None).await;
    assert_eq!(a.status, StatusCode::OK);
}

#[tokio::test]
async fn identify_over_http_takes_base64_and_never_echoes_the_location() {
    let f = fixture();
    let st = live(&f, None);
    let app = app(&st, GateConfig::default());
    let t = token(&st, CRAG);
    let r = call(
        &app,
        &t,
        "identify_photo",
        json!({"photo_base64": b64(7), "lat": AT[0], "lng": AT[1] - 0.0001}),
    )
    .await;
    let v = ok(&r);
    assert_eq!(v["verdict"], "match");
    assert_eq!(v["answer"]["area_uuid"], FLATIRON);
    assert_eq!(v["answer"]["photo_kept"], false);
    let text = serde_json::to_string(&v).unwrap();
    assert!(
        !text.contains("43.41") && !text.contains("-89.71"),
        "{text}"
    );
    let img = r["content"].as_array().unwrap().last().unwrap();
    assert_eq!(img["type"], "image");
    // Explaining a photo of other rock.
    let v = ok(&call(
        &app,
        &t,
        "explain_abstain",
        json!({"photo_base64": b64(4242)}),
    )
    .await);
    assert_eq!(v["verdict"], "no_match");
    // Nothing was written: no capture, no kept photo.
    let kept = f.config.keep_dir.as_ref().unwrap();
    let files = |d: &Path| {
        walk(d)
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "jpg"))
            .count()
    };
    assert_eq!(files(kept), 2, "only the two suggestions' photos");
}

fn walk(d: &Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[tokio::test]
async fn paths_on_the_callers_machine_are_refused_over_http() {
    let f = fixture();
    let st = live(&f, None);
    let app = app(&st, GateConfig::default());
    let t = token(&st, PERRY);
    let photo = f.photo("query.jpg", 7);
    for tool in ["identify_photo", "explain_abstain"] {
        let e = err(&call(&app, &t, tool, json!({"path": photo})).await);
        assert!(e.contains("photo_base64"), "{tool}: {e}");
    }
    let side = f.dir.path().join("wall.json");
    std::fs::write(
        &side,
        sidecar("wall", FLATIRON, &[(THE_FLATIRON, "The Flatiron")]),
    )
    .unwrap();
    let e = err(&call(&app, &t, "check_sidecar", json!({"path": side})).await);
    assert!(e.contains("sidecar_json"), "{e}");
    let e = err(&call(
        &app,
        &t,
        "check_sidecar",
        json!({"sidecar_json": "{}", "photo": photo}),
    )
    .await);
    assert!(e.contains("photo_base64"), "{e}");
    // The same checks with the files' contents sent along.
    let v = ok(&call(
        &app,
        &t,
        "check_sidecar",
        json!({"sidecar_json": sidecar("wall", FLATIRON, &[(THE_FLATIRON, "The Flatiron")]),
               "photo_base64": b64(7)}),
    )
    .await);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(
        (v["checked_photo"].as_bool(), v["checked_pack"].as_bool()),
        (Some(true), Some(true))
    );
    // The evals read the operator's eval folder and take minutes of CPU.
    let e = err(&call(&app, &t, "run_eval_identify", json!({})).await);
    assert!(e.contains("isn't served over HTTP"), "{e}");
    // The pack is the live server's.
    let v = ok(&call(&app, &t, "lookup_climb", json!({"name": "flatiron"})).await);
    assert!(!v["climbs"].as_array().unwrap().is_empty(), "{v}");
}

#[tokio::test]
async fn oversized_photos_are_refused() {
    let f = fixture();
    let st = live(&f, None);
    let app = app(&st, GateConfig::default());
    let t = token(&st, PERRY);
    // Over the photo cap, under the body cap: the tool says why.
    let big = "A".repeat(PHOTO_MAX_BASE64 + 4);
    let e = err(&call(&app, &t, "identify_photo", json!({"photo_base64": big})).await);
    assert!(e.contains("too large"), "{e}");
    // Over the body cap: refused before any tool runs.
    let huge = "A".repeat(MAX_BODY_BYTES + 1);
    let body = serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "identify_photo", "arguments": {"photo_base64": huge}}}))
    .unwrap();
    let a = post_raw(&app, Some(&t), body, None).await;
    assert_eq!(a.status, StatusCode::PAYLOAD_TOO_LARGE);
    // Without a session, a big body is refused unread.
    let a = post_raw(&app, None, vec![b' '; 100 * 1024], None).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_crag_admin_reads_only_their_crags_and_not_server_health() {
    let f = fixture();
    let st = live(&f, None);
    let app = app(&st, GateConfig::default());
    let crag = token(&st, CRAG);
    let perry = token(&st, PERRY);
    // CRAG is crag admin of the Flatiron only.
    let v = ok(&call(&app, &crag, "pending_suggestions", json!({})).await);
    assert_eq!(ids(&v, "suggestions"), std::slice::from_ref(&f.flatiron));
    let v = ok(&call(&app, &perry, "pending_suggestions", json!({})).await);
    let mut both = vec![f.flatiron.clone(), f.pedestal.clone()];
    both.sort();
    assert_eq!(ids(&v, "suggestions"), both);
    // The report is on the Flatiron, and comes without where the climber stood.
    let v = ok(&call(&app, &crag, "pending_reports", json!({})).await);
    let text = v.to_string();
    assert_eq!(v["reports"].as_array().unwrap().len(), 1, "{v}");
    assert!(
        !text.contains("\"lat\"") && !text.contains("43.41"),
        "{text}"
    );
    let v = ok(&call(&app, &crag, "pending_reports", json!({"crag": PEDESTAL})).await);
    assert_eq!(v["reports"], json!([]));
    // Coverage is everyone's, but the help-draw queue is theirs.
    let v = ok(&call(&app, &crag, "coverage", json!({})).await);
    for h in v["help_draw"].as_array().into_iter().flatten() {
        assert_eq!(h["wall_uuid"], FLATIRON, "{h}");
    }
    // Server-wide counters are super admins'.
    let e = err(&call(&app, &crag, "health", json!({})).await);
    assert!(e.contains("only super admins"), "{e}");
    let v = ok(&call(&app, &perry, "health", json!({"window": "day"})).await);
    assert_eq!(v["window"], "day");
}

#[tokio::test]
async fn a_crag_admin_decides_only_in_their_crag() {
    let f = fixture();
    let st = live(&f, None);
    let app = app(&st, GateConfig::default());
    let crag = token(&st, CRAG);
    let e = err(&call(&app, &crag, "approve_suggestion", json!({"id": f.pedestal})).await);
    assert!(e.contains("outside your crags"), "{e}");
    let e2 = err(&call(&app, &crag, "reject_suggestion", json!({"id": f.pedestal})).await);
    assert!(e2.contains("outside your crags"), "{e2}");
    // Still pending for the super admin.
    let perry = token(&st, PERRY);
    let v = ok(&call(
        &app,
        &perry,
        "pending_suggestions",
        json!({"crag": PEDESTAL}),
    )
    .await);
    assert_eq!(ids(&v, "suggestions"), std::slice::from_ref(&f.pedestal));
    // Theirs: decided, with no --allow-writes or --as needed.
    let v = ok(&call(&app, &crag, "reject_suggestion", json!({"id": f.flatiron})).await);
    assert_eq!(v["state"], "rejected");
    let v = ok(&call(
        &app,
        &perry,
        "approve_suggestion",
        json!({"id": f.pedestal}),
    )
    .await);
    assert_eq!(v["state"], "approved");
}

#[tokio::test]
async fn an_approval_reaches_identify_at_once() {
    let f = fixture();
    // New rock: a suggestion on the Flatiron with a photo no reference shows.
    let suggestions = Suggestions::open(
        &f.config.db,
        Some(f.config.keep_dir.as_ref().unwrap().join("suggestions")),
    )
    .unwrap();
    let friend = Person {
        id: Accounts::open(&f.config.db, &[], &[]).unwrap().uid(FRIEND),
        email: Some(FRIEND.into()),
    };
    let new_rock = add_suggestion(
        &suggestions,
        &friend,
        "newrock1",
        FLATIRON,
        (BIG_FLAT_IRON, "Big Flat Iron"),
        4242,
    );
    let st = live(&f, None);
    let app = app(&st, GateConfig::default());
    let crag = token(&st, CRAG);
    let ask = json!({"photo_base64": b64(4242), "lat": AT[0], "lng": AT[1], "image": false});
    let v = ok(&call(&app, &crag, "identify_photo", ask.clone()).await);
    assert_eq!(v["verdict"], "no_match");
    let v = ok(&call(&app, &crag, "approve_suggestion", json!({"id": new_rock})).await);
    assert_eq!(v["state"], "approved");
    // Same server, no restart: identify knows the new rock now.
    let v = ok(&call(&app, &crag, "identify_photo", ask).await);
    assert_eq!(v["verdict"], "match", "{v}");
    assert_eq!(v["answer"]["area_uuid"], FLATIRON);
}

#[tokio::test]
async fn each_account_has_its_own_allowance() {
    let f = fixture();
    let st = live(&f, None);
    let app = app(
        &st,
        GateConfig {
            burst: 2,
            per_hour: 1,
            ..GateConfig::default()
        },
    );
    let crag = token(&st, CRAG);
    let perry = token(&st, PERRY);
    for _ in 0..2 {
        assert_eq!(
            rpc(&app, Some(&crag), "tools/list", json!({})).await.status,
            StatusCode::OK
        );
    }
    let a = rpc(&app, Some(&crag), "tools/list", json!({})).await;
    assert_eq!(a.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(a.body["error"]["code"], "busy");
    assert!(a.retry_after.unwrap().parse::<u32>().unwrap() > 0);
    // A second session of the same person shares it; someone else doesn't.
    let crag2 = token(&st, CRAG);
    assert_eq!(
        rpc(&app, Some(&crag2), "tools/list", json!({}))
            .await
            .status,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        rpc(&app, Some(&perry), "tools/list", json!({}))
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn identify_tools_count_against_the_identify_limit() {
    let f = fixture();
    // One identify an hour after a burst of 10.
    let st = live(&f, Some(1));
    let app = app(&st, GateConfig::default());
    let crag = token(&st, CRAG);
    let who = st.accounts().unwrap().who(&crag).unwrap();
    // Nine identifies elsewhere (the web page shares the account's bucket)...
    for _ in 0..9 {
        drop(st.operator_identify(&who).await.unwrap());
    }
    // ...the tenth over MCP...
    let v = ok(&call(
        &app,
        &crag,
        "explain_abstain",
        json!({"photo_base64": b64(4242)}),
    )
    .await);
    assert_eq!(v["verdict"], "no_match");
    // ...and the eleventh is over the limit, for either identify tool.
    for tool in ["identify_photo", "explain_abstain"] {
        let e = err(&call(&app, &crag, tool, json!({"photo_base64": b64(7)})).await);
        assert!(e.contains("too many requests"), "{tool}: {e}");
    }
    // Tools that don't identify still answer.
    ok(&call(&app, &crag, "coverage", json!({})).await);
}

#[tokio::test]
async fn identify_waits_for_a_slot_like_the_api() {
    let f = fixture();
    let st = live(&f, None);
    let app = app(&st, GateConfig::default());
    let crag = token(&st, CRAG);
    let who = st.accounts().unwrap().who(&crag).unwrap();
    // The server's one identify slot is taken (a climber's identify).
    let held = st.operator_identify(&who).await.unwrap();
    let e = err(&call(
        &app,
        &crag,
        "identify_photo",
        json!({"photo_base64": b64(7)}),
    )
    .await);
    assert!(e.contains("busy"), "{e}");
    drop(held);
    ok(&call(
        &app,
        &crag,
        "identify_photo",
        json!({"photo_base64": b64(7), "image": false}),
    )
    .await);
}
