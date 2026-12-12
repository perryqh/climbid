//! Naming, deleting and restoring desk photos

use super::*;

fn desk_write(
    method: &str,
    path: &str,
    cookie: Option<&str>,
    origin: Option<&str>,
    body: Option<serde_json::Value>,
) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(path);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

async fn desk_rows(d: &Desk, cookie: &str, path: &str) -> serde_json::Value {
    let (s, _, body) = send(&d.app, get(path, Some(cookie))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    json(&body)
}

#[tokio::test]
async fn rename_delete_and_restore_need_a_crag_admin_and_our_origin() {
    let d = desk_server(true);
    let perry = signed_in(&d.app, PERRY).await;
    let friend = signed_in(&d.app, FRIEND).await;
    // Something in the trash, so a restore has a target.
    let (s, _, out) = send(
        &d.app,
        desk_write(
            "DELETE",
            "/desk/api/photos/wall",
            Some(&perry),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let (s, _, _) = send(
        &d.app,
        desk_write(
            "POST",
            "/desk/api/trash/wall/restore",
            Some(&perry),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    let refused = [
        (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
        (
            Some("climbid_session=made-up"),
            Some(ORIGIN),
            StatusCode::UNAUTHORIZED,
        ),
        (Some(friend.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
        (Some(perry.as_str()), None, StatusCode::FORBIDDEN),
        (Some(perry.as_str()), Some(EVIL), StatusCode::FORBIDDEN),
    ];
    for (cookie, origin, want) in refused {
        let calls = [
            (
                "PUT",
                "/desk/api/photos/wall/name",
                Some(serde_json::json!({ "name": "Hacked" })),
            ),
            ("DELETE", "/desk/api/photos/wall", None),
            ("POST", "/desk/api/trash/wall/restore", None),
        ];
        for (method, path, body) in calls {
            let (s, _, _) = send(&d.app, desk_write(method, path, cookie, origin, body)).await;
            assert_eq!(s, want, "{method} {path} as {cookie:?} from {origin:?}");
        }
    }
    // Nothing changed: still listed, no name, nothing in the trash.
    let rows = desk_rows(&d, &perry, "/desk/api/photos").await;
    assert_eq!(rows[0]["id"], "wall");
    assert_eq!(rows[0]["name"], serde_json::Value::Null);
    assert_eq!(
        desk_rows(&d, &perry, "/desk/api/trash").await,
        serde_json::json!([])
    );
}

#[tokio::test]
async fn a_crag_admin_names_a_photo_and_it_survives_a_restart() {
    let d = desk_server(true);
    let crag = signed_in(&d.app, CRAG).await;
    let (s, _, out) = send(
        &d.app,
        desk_write(
            "PUT",
            "/desk/api/photos/wall/name",
            Some(&crag),
            Some(ORIGIN),
            Some(serde_json::json!({ "name": "  East Rampart,   left " })),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(json(&out)["name"], "East Rampart, left");
    let rows = desk_rows(&d, &crag, "/desk/api/photos").await;
    assert_eq!(rows[0]["name"], "East Rampart, left");
    // The photo keeps its id, so its sidecar and the index are untouched.
    assert_eq!(rows[0]["id"], "wall");
    assert!(!climbid_engine_server::testing::db::has(
        &d.annotations,
        "wall"
    ));
    let again = climbid_engine_server::desk::State::load(&d.photos, &d.annotations, None).unwrap();
    let app: Router = climbid_engine_server::desk::app(Arc::new(again));
    let (_, _, body) = send(&app, get("/api/photos", None)).await;
    assert_eq!(json(&body)[0]["name"], "East Rampart, left");
}

#[tokio::test]
async fn deleting_a_photo_drops_it_from_identify_and_restoring_brings_it_back() {
    let d = desk_server(true);
    let crag = signed_in(&d.app, CRAG).await;
    let body = sidecar_with_line(&d, &crag, "Left Crack").await;
    let (s, _, _) = send(&d.app, desk_put(Some(&crag), Some(ORIGIN), body)).await;
    assert_eq!(s, StatusCode::OK);
    wait_for_index(&d.server, &["Left Crack"]).await;
    let saved = climbid_engine_server::testing::db::text(&d.annotations, "wall");

    let (s, _, out) = send(
        &d.app,
        desk_write(
            "DELETE",
            "/desk/api/photos/wall",
            Some(&crag),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    // Out of matching at once: identify skips it from the moment the delete
    // answers, and the index itself drops it in the background, without
    // waiting for an identify holding the index.
    assert_eq!(
        climbid_engine_server::testing::wait::deleted(&d.server),
        ["wall"]
    );
    wait_for_index(&d.server, &[]).await;
    let fix = near();
    let (s, _, body) = send(
        &d.app,
        identify_req(Some(&crag), Some(ORIGIN), Some(&jpeg(7)), &fields(&fix)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_ne!(json(&body)["status"], "match", "{body}");
    // Off the desk, in the trash with who and how many lines, and its file kept.
    assert_eq!(
        desk_rows(&d, &crag, "/desk/api/photos").await,
        serde_json::json!([])
    );
    let trash = desk_rows(&d, &crag, "/desk/api/trash").await;
    assert_eq!(trash[0]["id"], "wall");
    assert_eq!(trash[0]["deleted_by"], CRAG);
    assert_eq!(trash[0]["lines"], 1);
    assert!(!climbid_engine_server::testing::db::has(
        &d.annotations,
        "wall"
    ));
    assert!(
        d.photos.join("wall.jpg").exists(),
        "the photo file stays for a restore"
    );
    for path in [
        "/desk/api/photos/wall/annotation",
        "/desk/api/photos/wall/image",
        "/desk/api/photos/wall/climbs",
    ] {
        let (s, _, _) = send(&d.app, get(path, Some(&crag))).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
    }
    // A save from a page that still had it open can't bring it back.
    let stale = sidecar_from_trash(&d);
    let (s, _, _) = send(&d.app, desk_put(Some(&crag), Some(ORIGIN), stale)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(!climbid_engine_server::testing::db::has(
        &d.annotations,
        "wall"
    ));
    // Deleting it again finds nothing.
    let (s, _, _) = send(
        &d.app,
        desk_write(
            "DELETE",
            "/desk/api/photos/wall",
            Some(&crag),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // A restart keeps it deleted, and the start-up index leaves it out.
    let deleted = climbid_engine_server::desk::deleted_ids(
        &climbid_engine_server::testing::db::db(&d.annotations),
    )
    .unwrap();
    assert!(deleted.contains("wall"));
    let again = climbid_engine_server::desk::State::load(&d.photos, &d.annotations, None).unwrap();
    assert_eq!(again.photo_count(), 0);
    assert!(again.is_deleted("wall"));

    // Restore: the same sidecar, byte for byte, and matching again.
    let (s, _, out) = send(
        &d.app,
        desk_write(
            "POST",
            "/desk/api/trash/wall/restore",
            Some(&crag),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(
        climbid_engine_server::testing::db::text(&d.annotations, "wall"),
        saved
    );
    wait_for_index(&d.server, &["Left Crack"]).await;
    assert_eq!(
        desk_rows(&d, &crag, "/desk/api/photos").await[0]["id"],
        "wall"
    );
    assert_eq!(
        desk_rows(&d, &crag, "/desk/api/trash").await,
        serde_json::json!([])
    );
    assert!(
        climbid_engine_server::desk::deleted_ids(&climbid_engine_server::testing::db::db(
            &d.annotations
        ))
        .unwrap()
        .is_empty()
    );
    let (s, _, _) = send(
        &d.app,
        desk_write(
            "POST",
            "/desk/api/trash/wall/restore",
            Some(&crag),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "nothing left to restore");
}

/// The sidecar kept in the trash record for `wall`.
fn sidecar_from_trash(d: &Desk) -> String {
    let trash = climbid_engine_server::testing::db::db(&d.annotations)
        .trash()
        .unwrap();
    let record = trash.iter().find(|t| t.id == "wall").expect("in the trash");
    record.sidecar.clone().expect("with its sidecar")
}

#[tokio::test]
async fn a_delete_right_after_a_save_wins_over_the_index_rebuild() {
    let d = desk_server(true);
    let perry = signed_in(&d.app, PERRY).await;
    let body = sidecar_with_line(&d, &perry, "Left Crack").await;
    // Hold the identify slot, so the save's rebuild waits until after the delete.
    let busy = climbid_engine_server::testing::wait::hold_slots(&d.server).await;
    let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), body)).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = send(
        &d.app,
        desk_write(
            "DELETE",
            "/desk/api/photos/wall",
            Some(&perry),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    // Let the rebuild queue for the slot ahead of us, then free it.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        climbid_engine_server::testing::wait::free_slots(&d.server),
        0
    );
    drop(busy);
    // Let the rebuild run to the end, then check it didn't put the photo back.
    let _done = climbid_engine_server::testing::wait::hold_slots(&d.server).await;
    climbid_engine_server::testing::settled(&d.server).await;
    assert!(
        index_lines(&d.server).is_empty(),
        "{:?}",
        index_lines(&d.server)
    );
}

#[tokio::test]
async fn a_retried_capture_of_a_deleted_photo_stays_deleted() {
    let d = desk_server_with(true, true);
    let perry = signed_in(&d.app, PERRY).await;
    let millis = now_ms() - 5_000;
    let id = format!("web_{millis}_{CLIENT}");
    let photo = jpeg(21);
    let upload = || {
        capture_req(
            Some(&perry),
            Some(ORIGIN),
            Some(&photo),
            &capture_fields(millis),
        )
    };
    let (s, _, out) = send(&d.app, upload()).await;
    assert_eq!(s, StatusCode::CREATED, "{out}");
    let (s, _, _) = send(
        &d.app,
        desk_write(
            "DELETE",
            &format!("/desk/api/photos/{id}"),
            Some(&perry),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    // The phone retries the same upload: accepted, but not back on the desk.
    let (s, _, out) = send(&d.app, upload()).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(desk_photo_ids(&d, &perry).await, ["wall"]);
    assert_eq!(
        desk_rows(&d, &perry, "/desk/api/trash").await[0]["id"],
        id.as_str()
    );
}
