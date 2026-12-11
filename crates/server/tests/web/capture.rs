//! Capture

use super::*;

#[tokio::test]
async fn capture_saves_a_photo_for_the_desk_and_a_retry_changes_nothing() {
    let d = desk_server_with(true, true);
    let c = signed_in(&d.app, PERRY).await;
    let millis = now_ms() - 5_000;
    let id = format!("web_{millis}_{CLIENT}");
    let photo = jpeg(21);
    let (s, _, body) = send(
        &d.app,
        capture_req(
            Some(&c),
            Some(ORIGIN),
            Some(&photo),
            &capture_fields(millis),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body), serde_json::json!({"id": id, "created": true}));

    // On the desk straight away, with its image, at the top: newest first,
    // and the fixture photo has no time so it goes last.
    assert_eq!(
        desk_photo_ids(&d, &c).await,
        [id.clone(), "wall".to_string()]
    );
    let (s, _, img) = send(
        &d.app,
        get(&format!("/desk/api/photos/{id}/image"), Some(&c)),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(img.len(), String::from_utf8_lossy(&photo).len());
    assert_eq!(captured(&d), std::slice::from_ref(&id));
    // The phone's tilt is kept beside its heading, as it can't be added later.
    let cap = climbid_engine_topo::folder::Folder::open(&d.captures)
        .unwrap()
        .photos[&id]
        .capture
        .clone()
        .unwrap();
    assert_eq!(cap.heading_deg, Some(250.0));
    assert_eq!((cap.pitch_deg, cap.roll_deg), (Some(118.5), Some(-4.0)));

    // The page retries after a dropped connection: same answer, nothing new.
    let (s, _, body) = send(
        &d.app,
        capture_req(
            Some(&c),
            Some(ORIGIN),
            Some(&photo),
            &capture_fields(millis),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body), serde_json::json!({"id": id, "created": false}));
    assert_eq!(
        desk_photo_ids(&d, &c).await,
        [id.clone(), "wall".to_string()]
    );
    assert_eq!(captured(&d), std::slice::from_ref(&id));
}

/// Uploads a capture taken at `millis` with extra form fields; the status and body.
async fn capture_with(
    d: &Desk,
    cookie: &str,
    millis: i64,
    extra: &[(&'static str, String)],
) -> (StatusCode, String) {
    let mut fs = capture_fields(millis);
    for (k, v) in extra {
        fs.retain(|(n, _)| n != k);
        fs.push((k, v.clone()));
    }
    let (s, _, body) = send(
        &d.app,
        capture_req(Some(cookie), Some(ORIGIN), Some(&jpeg(21)), &fs),
    )
    .await;
    (s, body)
}

#[tokio::test]
async fn field_mode_captures_join_a_face_as_key_or_angle() {
    let d = desk_server_with(true, true);
    let c = signed_in(&d.app, PERRY).await;
    let m = now_ms() - 60_000;
    let key = format!("web_{m}_{CLIENT}");
    let face = format!("face-{key}");

    // A bad key id or an over-long name is refused before anything is saved.
    for (field, value) in [
        ("face_key", "../etc".to_string()),
        ("face_key", "x".repeat(121)),
        ("face_name", "n".repeat(81)),
    ] {
        let (s, body) = capture_with(&d, &c, m, &[(field, value.clone())]).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{field}={value}: {body}");
    }
    assert_eq!(captured(&d), Vec::<String>::new());

    // The key photo names itself: a face is made with it as the key.
    let named = [
        ("face_key", key.clone()),
        ("face_name", "Pedestal left face".to_string()),
    ];
    let (s, body) = capture_with(&d, &c, m, &named).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(
        json(&body),
        serde_json::json!({"id": key, "created": true, "face": face})
    );
    let faces = faces_listed(&d, &c).await;
    assert_eq!(faces.as_array().unwrap().len(), 1, "{faces}");
    assert_eq!(faces[0]["id"], face.as_str());
    assert_eq!(faces[0]["key_photo"], key.as_str());
    assert_eq!(faces[0]["name"], "Pedestal left face");
    assert_eq!(faces[0]["angles"], serde_json::json!([]));

    // Two angles name the key and join its face.
    let a1 = format!("web_{}_{CLIENT}", m + 1_000);
    let a2 = format!("web_{}_{CLIENT}", m + 2_000);
    for (at, id) in [(m + 1_000, &a1), (m + 2_000, &a2)] {
        let (s, body) = capture_with(&d, &c, at, &[("face_key", key.clone())]).await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(
            json(&body),
            serde_json::json!({"id": id, "created": true, "face": face})
        );
    }
    angle_row(&d, &c, &face, &a1).await;
    angle_row(&d, &c, &face, &a2).await;

    // A retry answers the same and adds nothing.
    let (s, body) = capture_with(&d, &c, m + 1_000, &[("face_key", key.clone())]).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        json(&body),
        serde_json::json!({"id": a1, "created": false, "face": face})
    );
    let faces = faces_listed(&d, &c).await;
    assert_eq!(faces.as_array().unwrap().len(), 1, "{faces}");
    assert_eq!(faces[0]["angles"].as_array().unwrap().len(), 2, "{faces}");

    // A held-out test photo never joins a face, even when the page names one.
    let t = m + 3_000;
    let (s, body) = capture_with(
        &d,
        &c,
        t,
        &[("face_key", key.clone()), ("shot_type", "test".to_string())],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body).get("face"), None, "{body}");
    let faces = faces_listed(&d, &c).await;
    assert_eq!(faces[0]["angles"].as_array().unwrap().len(), 2, "{faces}");

    // An angle that arrives before its key (the queue sent them out of order)
    // makes the face; the key joins it when it comes.
    let late_key = format!("web_{}_{CLIENT}", m + 5_000);
    let early = m + 4_000;
    let (s, body) = capture_with(&d, &c, early, &[("face_key", late_key.clone())]).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let late_face = format!("face-{late_key}");
    assert_eq!(json(&body)["face"], late_face.as_str());
    let (s, body) = capture_with(&d, &c, m + 5_000, &[("face_key", late_key.clone())]).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body)["face"], late_face.as_str());
    let faces = faces_listed(&d, &c).await;
    assert_eq!(faces.as_array().unwrap().len(), 2, "{faces}");
    angle_row(&d, &c, &late_face, &format!("web_{early}_{CLIENT}")).await;

    // Plain captures (no face_key) answer as before, with no face.
    let (s, body) = capture_with(&d, &c, m + 6_000, &[]).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body).get("face"), None, "{body}");
}

#[tokio::test]
async fn a_pretend_location_capture_is_refused_by_the_real_server_and_writes_nothing() {
    let d = desk_server_with(true, true);
    let c = signed_in(&d.app, PERRY).await;
    let millis = now_ms() - 5_000;
    let mut fs = capture_fields(millis);
    fs.push(("pretend", "1".to_string()));
    let (s, _, body) = send(
        &d.app,
        capture_req(Some(&c), Some(ORIGIN), Some(&jpeg(21)), &fs),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("staging"), "{body}");
    assert_eq!(captured(&d), Vec::<String>::new());
    assert_eq!(desk_photo_ids(&d, &c).await, ["wall".to_string()]);

    // "0" (or empty) means a real location, as a page that always sends it would.
    for off in ["0", ""] {
        let mut fs = capture_fields(millis);
        fs.push(("pretend", off.to_string()));
        let (s, _, body) = send(
            &d.app,
            capture_req(Some(&c), Some(ORIGIN), Some(&jpeg(21)), &fs),
        )
        .await;
        assert!(s.is_success(), "{off:?}: {body}");
    }
}

#[tokio::test]
async fn a_staging_copy_takes_a_pretend_location_capture() {
    let d = staged(desk_server_with(true, true));
    let c = signed_in(&d.app, PERRY).await;
    let millis = now_ms() - 5_000;
    let id = format!("web_{millis}_{CLIENT}");
    let mut fs = capture_fields(millis);
    fs.push(("pretend", "1".to_string()));
    let (s, _, body) = send(
        &d.app,
        capture_req(Some(&c), Some(ORIGIN), Some(&jpeg(21)), &fs),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(captured(&d), std::slice::from_ref(&id));
    assert_eq!(desk_photo_ids(&d, &c).await, [id, "wall".to_string()]);
}

#[tokio::test]
async fn the_desk_shows_who_uploaded_a_capture_to_desk_users_only() {
    let d = desk_server_with(true, true);
    let c = signed_in(&d.app, PERRY).await;
    let millis = now_ms() - 5_000;
    let id = format!("web_{millis}_{CLIENT}");
    let photo = jpeg(21);
    let (s, _, body) = send(
        &d.app,
        capture_req(
            Some(&c),
            Some(ORIGIN),
            Some(&photo),
            &capture_fields(millis),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    // The new photo names its uploader; the older fixture photo has none.
    assert_eq!(
        desk_uploaders(&d, &c).await,
        [(id.clone(), Some(PERRY.to_string())), ("wall".into(), None)]
    );
    let store = d.server.desk().unwrap().store();
    assert_eq!(store.uploaders().unwrap()[&id], PERRY);

    // A retry keeps the first uploader.
    let (s, _, _) = send(
        &d.app,
        capture_req(
            Some(&c),
            Some(ORIGIN),
            Some(&photo),
            &capture_fields(millis),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(store.uploaders().unwrap().len(), 1);

    // A regular climber can't read the desk list, so never sees who it was;
    // nor can anyone signed out.
    let friend = signed_in(&d.app, FRIEND).await;
    let (s, _, body) = send(&d.app, get("/desk/api/photos", Some(&friend))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(!body.contains(PERRY), "{body}");
    let (s, _, body) = send(&d.app, get("/desk/api/photos", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert!(!body.contains(PERRY), "{body}");
    // The uploader stays out of the photo's own record (the inventory that
    // field-export tools read and that backups copy as a folder).
    let inv = std::fs::read_to_string(d.captures.join("inventory.json")).unwrap();
    assert!(!inv.contains(PERRY), "{inv}");
}

#[tokio::test]
async fn a_refused_capture_records_no_uploader() {
    let d = desk_server_with(true, true);
    let friend = signed_in(&d.app, FRIEND).await;
    let millis = now_ms() - 5_000;
    let (s, _, _) = send(
        &d.app,
        capture_req(
            Some(&friend),
            Some(ORIGIN),
            Some(&jpeg(21)),
            &capture_fields(millis),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let store = d.server.desk().unwrap().store();
    assert!(store.uploaders().unwrap().is_empty());
}

#[tokio::test]
async fn a_photo_shot_as_a_test_is_held_out_and_lends_no_lines() {
    let d = desk_server_with(true, true);
    let c = signed_in(&d.app, PERRY).await;
    let millis = now_ms() - 5_000;
    let id = format!("web_{millis}_{CLIENT}");
    let mut fs = capture_fields(millis);
    fs.retain(|(n, _)| *n != "shot_type");
    fs.push(("shot_type", "test".to_string()));
    let (s, _, body) = send(
        &d.app,
        capture_req(Some(&c), Some(ORIGIN), Some(&jpeg(7)), &fs),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    // The desk's template already says test.
    let path = format!("/desk/api/photos/{id}/annotation");
    let (_, _, body) = send(&d.app, get(&path, Some(&c))).await;
    let mut sc = json(&body)["sidecar"].clone();
    assert_eq!(sc["photo"]["role"], "test");
    // Drawn by hand and saved: it stays out of the index (Identify never
    // matches it), so it can score lines honestly.
    sc["lines"] = serde_json::json!([{
        "climb_uuid": "local:pedestal-crack", "climb_name": "Pedestal Crack",
        "points": [[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]]
    }]);
    let req = Request::put(path.as_str())
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, &c)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(sc.to_string()))
        .unwrap();
    let (s, _, body) = send(&d.app, req).await;
    assert!(s.is_success(), "{s}: {body}");
    climbid_engine_server::testing::settled(&d.server).await;
    let ids: Vec<String> = d
        .server
        .index
        .read()
        .unwrap()
        .references
        .iter()
        .map(|r| r.id.clone())
        .collect();
    assert!(!ids.contains(&id), "{ids:?}");
    // The gold summary counts it.
    let (s, _, body) = send(&d.app, get("/desk/api/gold", Some(&c))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let areas = json(&body)["areas"].clone();
    let mine = areas
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["area_uuid"] == AREA)
        .unwrap();
    assert_eq!(mine["gold_photos"], 1);
    assert_eq!(mine["gold_lines"], 1);
    // And the gold summary is for editors only.
    let friend = signed_in(&d.app, FRIEND).await;
    let (s, _, _) = send(&d.app, get("/desk/api/gold", Some(&friend))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = send(&d.app, get("/desk/api/gold", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_captured_photo_drawn_on_the_desk_joins_the_index_now_and_after_a_restart() {
    let d = desk_server_with(true, true);
    let c = signed_in(&d.app, PERRY).await;
    let millis = now_ms() - 5_000;
    let id = format!("web_{millis}_{CLIENT}");
    let (s, _, body) = send(
        &d.app,
        capture_req(
            Some(&c),
            Some(ORIGIN),
            Some(&jpeg(7)),
            &capture_fields(millis),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");

    // The desk's template carries the phone's fix (the photo has no EXIF) and
    // the area tagged on the capture page.
    let path = format!("/desk/api/photos/{id}/annotation");
    let (s, _, body) = send(&d.app, get(&path, Some(&c))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let mut sc = json(&body)["sidecar"].clone();
    assert_eq!(sc["photo"]["gps"], serde_json::json!(AT));
    assert_eq!(sc["photo"]["area_uuid"], AREA);
    sc["lines"] = serde_json::json!([{
        "climb_uuid": "local:pedestal-crack", "climb_name": "Pedestal Crack",
        "points": [[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]]
    }]);
    let req = Request::put(path.as_str())
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, &c)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(sc.to_string()))
        .unwrap();
    let (s, _, body) = send(&d.app, req).await;
    assert!(s.is_success(), "{s}: {body}");
    wait_for_index(&d.server, &["Pedestal Crack"]).await;

    // A restart reads the captures folder next to the photos.
    let folder =
        climbid_engine_topo::folder::Folder::open_all(&d.photos, &[d.captures.as_path()]).unwrap();
    assert!(folder.photos.contains_key(&id) && folder.photos.contains_key("wall"));
    let store = Arc::new(climbid_engine_server::testing::db::db(&d.annotations));
    let ix = Index::build_from(&folder, &store, &d.cache).unwrap();
    let ids: Vec<&str> = ix.references.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, [id.as_str()]);
    let desk = climbid_engine_server::desk::State::from_folder(folder, store, None).unwrap();
    assert_eq!(desk.photo_count(), 2);
}

#[tokio::test]
async fn capture_is_for_editors_from_our_origin() {
    let d = desk_server_with(true, true);
    let perry = signed_in(&d.app, PERRY).await;
    let friend = signed_in(&d.app, FRIEND).await;
    let fs = capture_fields(now_ms());
    let cases = [
        (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
        (
            Some("climbid_session=made-up"),
            Some(ORIGIN),
            StatusCode::UNAUTHORIZED,
        ),
        (Some(friend.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
        (Some(perry.as_str()), Some(EVIL), StatusCode::FORBIDDEN),
        (Some(perry.as_str()), None, StatusCode::FORBIDDEN),
    ];
    for (cookie, origin, want) in cases {
        let (s, _, body) = send(&d.app, capture_req(cookie, origin, Some(&jpeg(21)), &fs)).await;
        assert_eq!(s, want, "{cookie:?} {origin:?}: {body}");
    }
    // The API key doesn't reach it either.
    let (ct, body) = form(Some(&jpeg(21)), &fields(&fs));
    let req = Request::post("/web/captures")
        .header(header::CONTENT_TYPE, ct)
        .header(header::ORIGIN, ORIGIN)
        .header(header::AUTHORIZATION, "Bearer app-key")
        .body(Body::from(body))
        .unwrap();
    assert_eq!(send(&d.app, req).await.0, StatusCode::UNAUTHORIZED);
    assert!(captured(&d).is_empty(), "nothing written");
    assert_eq!(desk_photo_ids(&d, &perry).await, ["wall"]);
    // A crag admin may add reference photos.
    let crag = signed_in(&d.app, CRAG).await;
    let (s, _, body) = send(
        &d.app,
        capture_req(Some(&crag), Some(ORIGIN), Some(&jpeg(21)), &fs),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn capture_refuses_bad_uploads_and_writes_nothing() {
    type Case = (&'static str, Option<Vec<u8>>, Vec<(&'static str, String)>);
    let d = desk_server_with(true, true);
    let c = signed_in(&d.app, PERRY).await;
    let now = now_ms();
    let with = |k: &'static str, v: &str| {
        let mut fs = capture_fields(now);
        fs.retain(|(n, _)| *n != k);
        fs.push((k, v.to_string()));
        fs
    };
    let without = |k: &'static str| {
        let mut fs = capture_fields(now);
        fs.retain(|(n, _)| *n != k);
        fs
    };
    let good = Some(jpeg(21));
    let cases: Vec<Case> = vec![
        ("no photo", None, capture_fields(now)),
        ("not a jpeg", Some(b"GIF89a".to_vec()), capture_fields(now)),
        (
            "jpeg header only",
            Some(vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0]),
            capture_fields(now),
        ),
        (
            "over the pixel limit",
            Some(climbid_engine_topo::photo::testing::claim_size(
                &jpeg(21),
                20_000,
                30_000,
            )),
            capture_fields(now),
        ),
        (
            "path in client id",
            good.clone(),
            with("client_id", "../../etc"),
        ),
        ("no client id", good.clone(), without("client_id")),
        ("no time", good.clone(), without("captured_at_millis")),
        (
            "time not a number",
            good.clone(),
            with("captured_at_millis", "soon"),
        ),
        (
            "time in 1970",
            good.clone(),
            with("captured_at_millis", "1000"),
        ),
        ("lat without lng", good.clone(), without("lng")),
        ("lat out of range", good.clone(), with("lat", "123")),
        (
            "heading out of range",
            good.clone(),
            with("heading_deg", "400"),
        ),
        ("pitch out of range", good.clone(), with("pitch_deg", "181")),
        ("pitch not a number", good.clone(), with("pitch_deg", "up")),
        ("pitch nan", good.clone(), with("pitch_deg", "NaN")),
        ("roll out of range", good.clone(), with("roll_deg", "-95")),
        ("roll not a number", good.clone(), with("roll_deg", "")),
        ("shot type", good.clone(), with("shot_type", "selfie")),
        ("targets not json", good.clone(), with("targets", "[{")),
        (
            "target type",
            good.clone(),
            with("targets", r#"[{"uuid":"x","type":"route","name":"y"}]"#),
        ),
    ];
    for (what, photo, fs) in cases {
        let (s, _, body) = send(
            &d.app,
            capture_req(Some(&c), Some(ORIGIN), photo.as_deref(), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{what}: {body}");
        assert_eq!(json(&body)["error"]["code"], "bad_request", "{what}");
    }
    let left = captured(&d);
    assert!(left.is_empty(), "{left:?}");
    let files = std::fs::read_dir(d.captures.join("photos"))
        .unwrap()
        .count();
    assert_eq!(files, 0, "no stray files");

    // An empty shot type or target list is fine: both are optional.
    let mut fs = with("shot_type", "");
    fs.retain(|(n, _)| *n != "targets");
    let (s, _, body) = send(
        &d.app,
        capture_req(Some(&c), Some(ORIGIN), good.as_deref(), &fs),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");

    // So is no tilt: a phone with no orientation sensor, or a page cached
    // from before tilt was sent.
    let mut fs = capture_fields(now - 1_000);
    fs.retain(|(n, _)| *n != "pitch_deg" && *n != "roll_deg");
    let (s, _, body) = send(
        &d.app,
        capture_req(Some(&c), Some(ORIGIN), good.as_deref(), &fs),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    let cap = climbid_engine_topo::folder::Folder::open(&d.captures)
        .unwrap()
        .photos[&id]
        .capture
        .clone()
        .unwrap();
    assert_eq!((cap.pitch_deg, cap.roll_deg), (None, None));
}

#[tokio::test]
async fn a_different_photo_under_a_taken_id_is_a_conflict() {
    let d = desk_server_with(true, true);
    let c = signed_in(&d.app, PERRY).await;
    let fs = capture_fields(now_ms());
    let (s, _, _) = send(
        &d.app,
        capture_req(Some(&c), Some(ORIGIN), Some(&jpeg(21)), &fs),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, _, body) = send(
        &d.app,
        capture_req(Some(&c), Some(ORIGIN), Some(&jpeg(22)), &fs),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert_eq!(json(&body)["error"]["code"], "conflict");
    assert_eq!(captured(&d).len(), 1);
}

#[tokio::test]
async fn no_capture_uploads_without_the_store() {
    let d = desk_server_with(true, false);
    let c = signed_in(&d.app, PERRY).await;
    let (s, _, _) = send(
        &d.app,
        capture_req(
            Some(&c),
            Some(ORIGIN),
            Some(&jpeg(21)),
            &capture_fields(now_ms()),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(!d.captures.exists());
}

#[test]
fn capture_needs_the_desk() {
    let Desk { server, app, .. } = desk_server(false);
    drop(app);
    let dir = tempfile::tempdir().unwrap();
    let server = Arc::try_unwrap(server).ok().unwrap();
    assert!(
        server
            .with_captures(climbid_engine_store::capture::Store::open(dir.path()).unwrap())
            .is_err()
    );
}

#[tokio::test]
async fn capture_page_takes_photos_and_queues_them_with_the_servers_field_names() {
    let app = server();
    let (s, _, html) = send(&app, get("/capture", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains(r#"<input id="camera" type="file" accept="image/jpeg,image/*" capture="environment" hidden>"#));
    // Or one from the library, which goes with its own EXIF location.
    assert!(
        html.contains(r#"<input id="library" type="file" accept="image/jpeg,image/*" hidden>"#)
    );
    for script in [
        "/web/common.js",
        "/web/sensors.js",
        "/web/pretend.js",
        "/web/capture.js",
    ] {
        assert!(
            html.contains(&format!(r#"<script src="{script}" defer></script>"#)),
            "{script}"
        );
        let (s, h, _) = send(&app, get(script, None)).await;
        assert_eq!(s, StatusCode::OK, "{script}");
        assert_eq!(h[header::CONTENT_TYPE], "text/javascript");
    }
    let (_, _, js) = send(&app, get("/web/capture.js", None)).await;
    assert!(js.contains(r#"climbid.call("/web/captures""#));
    assert!(
        js.contains(r#"climbid.call("/desk/api/climbs/all")"#),
        "searches a kept list, so it works with no signal"
    );
    // Walls near the fix, search and left-to-right come from the same list, in
    // the server's own Rust catalogue (issue 181), not a JS copy.
    assert!(html.contains(r#"<div id="near" class="chips muted"></div>"#));
    assert!(js.contains("await climbidLines.catalog(all)"));
    assert!(js.contains("catalog.wallsNear(") && js.contains("catalog.search(q, 8)"));
    assert!(!js.contains("function metres") && !js.contains("function placeOf"));
    assert!(js.contains("requireSignIn({ editor: true })"));
    // Every field the page sends is one the server reads, and the id matches.
    for f in [
        "client_id",
        "captured_at_millis",
        "lat",
        "lng",
        "accuracy_m",
        "fix_age_ms",
        "heading_deg",
        "pitch_deg",
        "roll_deg",
        "shot_type",
        "targets",
        "pretend",
    ] {
        assert!(
            js.contains(&format!("\"{f}\"")) || js.contains(&format!("{f}:")),
            "{f}"
        );
    }
    assert!(js.contains("id: `web_${at}_${client_id}`"));
    assert!(
        js.contains("/^[a-z0-9]{8,32}$/"),
        "same client id rule as the server"
    );
    assert!(
        js.contains("indexedDB.open"),
        "queued on the phone while offline"
    );
    let limit = format!(
        "MAX_ORIGINAL = {} * 1024 * 1024",
        climbid_engine_server::serve::MAX_PHOTO_BYTES >> 20
    );
    assert!(js.contains(&limit));
    // The shot types offered are ones the server takes.
    for v in ["wide", "base", "up", "test"] {
        assert!(html.contains(&format!(r#"value="{v}""#)), "{v}");
        assert!(climbid_engine_store::capture::SHOT_TYPES.contains(&v));
    }
    // Every shot type the server takes is offered, the gold-set "test" too.
    for v in climbid_engine_store::capture::SHOT_TYPES {
        assert!(html.contains(&format!(r#"value="{v}""#)), "{v}");
    }
    // The app's home page offers it to editors only, under Crag tools.
    let (_, _, index) = send(&app, get(APP_HOME, None)).await;
    let tools = &index[index
        .find(r#"<section class="editor-only" hidden>"#)
        .unwrap()..];
    assert!(tools[..tools.find("</section>").unwrap()].contains(r#"href="/capture""#));
}
