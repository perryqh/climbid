//! Fixtures shared by the unit tests of this module's files.

use super::Server;
use crate::testing::photos::{form, reference};
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::http::{HeaderMap, StatusCode, header};
use climbid_engine_matcher::identify::Index;
use http_body_util::BodyExt;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

pub(super) const KEY: &str = "test-key";

pub(super) async fn post(
    app: &Router,
    key: Option<&str>,
    photo: Option<&[u8]>,
    fields: &[(&str, &str)],
) -> (StatusCode, HeaderMap, serde_json::Value) {
    let (ct, body) = form(photo, fields);
    let mut req = Request::post("/v1/identify").header(header::CONTENT_TYPE, ct);
    if let Some(k) = key {
        req = req.header(header::AUTHORIZATION, format!("Bearer {k}"));
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&bytes)));
    (status, headers, json)
}

pub(super) fn server_waiting(wait: Duration) -> Arc<Server> {
    let index = Index {
        references: vec![reference(
            "wall",
            7,
            Some("0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10"),
        )],
    };
    Arc::new(
        Server::new(index, &[KEY.into()], None, 150.0, 1, None, None)
            .unwrap()
            .with_slot_wait(wait),
    )
}
