//! Delete my data

use super::*;

#[tokio::test]
async fn delete_my_data_removes_a_climbers_photos_and_name_and_signs_them_out() {
    let (d, kept) = suggest_server(true);
    // Reports that keep shared photos, next to the suggestions.
    let report_photos = d.dir.path().join("kept").join("reports");
    let Desk {
        dir,
        server,
        app,
        photos,
        annotations,
        captures,
        cache,
    } = d;
    drop(app);
    let server = Arc::try_unwrap(server).ok().expect("one owner");
    let server = Arc::new(
        server
            .with_reports(
                climbid_engine_store::reports::Reports::open(
                    &annotations,
                    Some(report_photos.clone()),
                )
                .unwrap(),
            )
            .unwrap(),
    );
    let d = Desk {
        app: climbid_engine_server::serve::app(server.clone()),
        server,
        photos,
        annotations,
        captures,
        cache,
        dir,
    };

    let phone = signed_in(&d.app, FRIEND).await;
    let laptop = signed_in(&d.app, FRIEND).await;
    let crag = signed_in(&d.app, CRAG).await;
    // One suggestion approved (now a reference photo), one still waiting.
    let (_, _, body) = send(
        &d.app,
        suggest_req(&phone, ORIGIN, "friend0001", true, LINE, 11),
    )
    .await;
    let approved = json(&body)["id"].as_str().unwrap().to_string();
    let (s, _, body) = send(
        &d.app,
        admin_req(
            "POST",
            &format!("/web/suggestions/{approved}/approve"),
            Some(&crag),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, _, _) = send(
        &d.app,
        suggest_req(&phone, ORIGIN, "friend0002", true, LINE, 12),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    assert_eq!(files_in(&kept), 1);
    // A report with the photo shared, and the crag admin's own report.
    let mut fs = REPORT.to_vec();
    fs.extend([("share_photo", "true"), ("lat", "43.41"), ("lng", "-89.71")]);
    for cookie in [&phone, &crag] {
        let (s, _, body) = send(
            &d.app,
            report_req(Some(cookie), Some(ORIGIN), Some(&jpeg(7)), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(json(&body)["photo_kept"], true);
    }
    assert_eq!(files_in(&report_photos), 2);
    let origins = || {
        d.server
            .desk()
            .unwrap()
            .store()
            .origins_of_photo(&approved)
            .unwrap()
    };
    assert!(
        origins()
            .iter()
            .any(|o| climbid_engine_topo::db::email_of(&o.by) == Some(FRIEND))
    );
    // The approved photo names the climber who sent it, on the crag admin's desk.
    let uploader_of = |rows: Vec<(String, Option<String>)>| {
        rows.into_iter().find(|(id, _)| *id == approved).unwrap().1
    };
    assert_eq!(
        uploader_of(desk_uploaders(&d, &crag).await).as_deref(),
        Some(FRIEND)
    );

    // Refused without our origin or a session, and nothing changes.
    let del = |cookie: Option<&str>, origin: Option<&str>| {
        admin_req("DELETE", "/web/me", cookie, origin, None)
    };
    for (cookie, origin, want) in [
        (Some(phone.as_str()), None, StatusCode::FORBIDDEN),
        (Some(phone.as_str()), Some(EVIL), StatusCode::FORBIDDEN),
        (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
        (
            Some("climbid_session=forged"),
            Some(ORIGIN),
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        let (s, _, _) = send(&d.app, del(cookie, origin)).await;
        assert_eq!(s, want, "{cookie:?} {origin:?}");
    }
    assert_eq!(files_in(&kept), 1);
    assert_eq!(files_in(&report_photos), 2);
    let (s, _, _) = send(&d.app, get("/web/me", Some(&laptop))).await;
    assert_eq!(s, StatusCode::OK);

    let (s, h, body) = send(&d.app, del(Some(&phone), Some(ORIGIN))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        json(&body),
        serde_json::json!({
            "suggestions": 1, "reports": 1, "report_photos": 1,
            "lines": origins().len(), "checks": 0, "uploads": 1, "sessions": 2
        })
    );
    assert!(
        h[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    // Signed out on every device.
    for c in [&phone, &laptop] {
        let (s, _, _) = send(&d.app, get("/web/me", Some(c))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }
    // Their address is left in one place only: the fresh users row that lets
    // them sign in again.
    assert_eq!(places_naming(&d.annotations, FRIEND), ["users.email"]);
    // The waiting photo is gone; the approved one stays a reference photo,
    // without the climber's name.
    assert_eq!(files_in(&kept), 0);
    let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
    let list = json(&body)["suggestions"].as_array().unwrap().clone();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], approved.as_str());
    assert_eq!(
        list[0]["suggester"],
        climbid_engine_store::accounts::DELETED_ACCOUNT
    );
    assert!(desk_photo_ids(&d, &crag).await.contains(&approved));
    assert_eq!(uploader_of(desk_uploaders(&d, &crag).await), None);
    assert!(
        origins()
            .iter()
            .all(|o| climbid_engine_topo::db::unnamed(&o.by))
    );
    assert!(
        origins()
            .iter()
            .all(|o| climbid_engine_topo::db::email_of(&o.approved_by) == Some(CRAG))
    );
    // Their report stays for the crag admin, without photo, name, note or place;
    // the crag admin's own report is untouched.
    assert_eq!(files_in(&report_photos), 1);
    let (_, _, body) = send(&d.app, get("/web/reports?all=true", Some(&crag))).await;
    let reports = json(&body)["reports"].as_array().unwrap().clone();
    assert_eq!(reports.len(), 2);
    let theirs = reports
        .iter()
        .find(|r| r["reporter"] == climbid_engine_store::accounts::DELETED_ACCOUNT)
        .unwrap();
    assert_eq!(theirs["has_photo"], false);
    assert_eq!(theirs["note"], "");
    assert!(theirs["lat"].is_null() && theirs["lng"].is_null());
    assert_eq!(theirs["what"], "wrong_wall");
    let mine = reports.iter().find(|r| r["reporter"] == CRAG).unwrap();
    assert_eq!(mine["has_photo"], true);
    assert_eq!(mine["note"], "It's the Pedestal");
    // The crag admin is still signed in, and the climber can sign in again.
    let (s, _, _) = send(&d.app, get("/web/me", Some(&crag))).await;
    assert_eq!(s, StatusCode::OK);
    let again = signed_in(&d.app, FRIEND).await;
    let (s, _, body) = send(&d.app, get("/web/me", Some(&again))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(json(&body)["role"], "regular");
    // Nothing left to delete the second time.
    let (_, _, body) = send(&d.app, del(Some(&again), Some(ORIGIN))).await;
    assert_eq!(
        json(&body),
        serde_json::json!({
            "suggestions": 0, "reports": 0, "report_photos": 0, "lines": 0, "checks": 0,
            "uploads": 0, "sessions": 1
        })
    );
}

/// Every `table.column` in the database with a value that holds `email`.
fn places_naming(db: &Path, email: &str) -> Vec<String> {
    let c = rusqlite::Connection::open(db).unwrap();
    let tables: Vec<String> = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut out = Vec::new();
    for t in tables {
        let cols: Vec<String> = c
            .prepare("SELECT name FROM pragma_table_info(?1)")
            .unwrap()
            .query_map([&t], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for col in cols {
            let n: i64 = c
                .query_row(
                    &format!(
                        "SELECT COUNT(*) FROM \"{t}\" WHERE instr(CAST(\"{col}\" AS TEXT), ?1) > 0"
                    ),
                    [email],
                    |r| r.get(0),
                )
                .unwrap();
            // The test tokens' Google subject is made from the address; a
            // real one is a number.
            if n > 0 && (t.as_str(), col.as_str()) != ("sessions", "google_sub") {
                out.push(format!("{t}.{col}"));
            }
        }
    }
    out
}

#[tokio::test]
async fn an_admin_who_deletes_their_data_is_unnamed_everywhere_and_keeps_their_crags() {
    let (d, _kept) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let crag = signed_in(&d.app, CRAG).await;
    let perry = signed_in(&d.app, PERRY).await;
    // The crag admin approves a climber's lines, and deletes a photo.
    let (_, _, body) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "friend0001", true, LINE, 11),
    )
    .await;
    let id = json(&body)["id"].as_str().unwrap().to_string();
    let (s, _, body) = send(
        &d.app,
        admin_req(
            "POST",
            &format!("/web/suggestions/{id}/approve"),
            Some(&crag),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, _, body) = send(
        &d.app,
        admin_req(
            "DELETE",
            "/desk/api/photos/wall",
            Some(&crag),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let store = d.server.desk().unwrap().store();
    assert!(
        store
            .origins_of_photo(&id)
            .unwrap()
            .iter()
            .all(|o| climbid_engine_topo::db::email_of(&o.approved_by) == Some(CRAG))
    );
    assert_eq!(
        climbid_engine_topo::db::email_of(&store.trash().unwrap()[0].deleted_by),
        Some(CRAG)
    );
    // However much they did, their address is in one place: the users table.
    assert_eq!(places_naming(&d.annotations, CRAG), ["users.email"]);
    assert_eq!(places_naming(&d.annotations, FRIEND), ["users.email"]);

    let (s, _, body) = send(
        &d.app,
        admin_req("DELETE", "/web/me", Some(&crag), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    // What they approved and deleted stays, and names nobody.
    let origins = store.origins_of_photo(&id).unwrap();
    assert!(!origins.is_empty(), "no origins");
    assert!(
        origins
            .iter()
            .all(|o| climbid_engine_topo::db::unnamed(&o.approved_by))
    );
    assert!(
        origins
            .iter()
            .any(|o| climbid_engine_topo::db::email_of(&o.by) == Some(FRIEND))
    );
    let trash = store.trash().unwrap();
    assert_eq!(trash.len(), 1);
    let by = trash[0].deleted_by.as_ref().expect("still their old row");
    assert_eq!(by.email, None);
    let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&perry))).await;
    let row = &json(&body)["suggestions"][0];
    assert_eq!(row["suggester"], FRIEND);
    assert_eq!(
        row["decided_by"],
        climbid_engine_store::accounts::DELETED_ACCOUNT
    );
    assert_eq!(places_naming(&d.annotations, CRAG), ["users.email"]);
    // Signed out, but still a crag admin of the same crags on signing in again.
    let (s, _, _) = send(&d.app, get("/web/me", Some(&crag))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let crag = signed_in(&d.app, CRAG).await;
    let (_, _, body) = send(&d.app, get("/web/me", Some(&crag))).await;
    assert_eq!(json(&body)["role"], "crag_admin");
    assert!(desk_photo_ids(&d, &crag).await.contains(&id));
    // And the photo they deleted can still be restored by them.
    let (s, _, body) = send(
        &d.app,
        admin_req(
            "POST",
            "/desk/api/trash/wall/restore",
            Some(&crag),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn delete_my_data_works_for_any_role_and_touches_only_that_account() {
    let app = server();
    let perry = signed_in(&app, PERRY).await;
    let friend = signed_in(&app, FRIEND).await;
    let (s, _, body) = send(
        &app,
        admin_req("DELETE", "/web/me", Some(&perry), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["sessions"], 1);
    let (s, _, _) = send(&app, get("/web/me", Some(&perry))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, _) = send(&app, get("/web/me", Some(&friend))).await;
    assert_eq!(s, StatusCode::OK);
    // Still a super admin once signed in again: roles aren't data to delete.
    let perry = signed_in(&app, PERRY).await;
    let (_, _, body) = send(&app, get("/web/me", Some(&perry))).await;
    assert_eq!(json(&body)["role"], "super_admin");
}

#[test]
fn the_home_page_offers_delete_my_data_and_clears_the_phone_on_sign_out() {
    assert!(INDEX_HTML.contains(r#"<button id="delete-data" class="link danger">"#));
    let js = INDEX_JS;
    assert!(js.contains(r#"climbid.call("/web/me", { method: "DELETE" })"#));
    // Both sign-outs and the delete clear what the phone keeps.
    assert_eq!(js.matches("await clearLocalData();").count(), 2);
    assert!(STORE_JS.contains(r#"indexedDB.deleteDatabase("climbid-identify")"#));
    assert!(STORE_JS.contains(
        r#"const PRIVATE_CACHED = ["/web/me", "/desk/api/climbs/all", "/suggest/api/climbs/all"];"#
    ));
    // What the service worker keeps per person is what sign-out clears.
    assert!(SW_JS.contains(
        r#"const DATA = ["/web/me", "/desk/api/climbs/all", "/suggest/api/climbs/all"];"#
    ));
}

#[tokio::test]
async fn a_climbers_lines_wait_for_review_and_join_identify_once_approved() {
    let (d, kept) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let crag = signed_in(&d.app, CRAG).await;

    // No consent: refused, and nothing is kept.
    let (s, _, body) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "friend0001", false, LINE, 11),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(files_in(&kept), 0);
    // From another site: refused.
    let (s, _, _) = send(
        &d.app,
        suggest_req(&friend, EVIL, "friend0001", true, LINE, 11),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Lines off the photo: refused before anything is written.
    let bad = LINE.replace("0.9]", "1.9]");
    let (s, _, body) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "friend0001", true, &bad, 11),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(files_in(&kept), 0);

    let (s, _, body) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "friend0001", true, LINE, 11),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body)["state"], "pending");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    assert_eq!(files_in(&kept), 1);
    // Pending: not on the desk, not in identify.
    assert!(!desk_photo_ids(&d, &crag).await.contains(&id));
    let left = index_lines(&d.server);
    assert!(left.is_empty(), "{left:?}");

    // Only editors review.
    let (s, _, _) = send(&d.app, get("/web/suggestions", Some(&friend))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let approve = format!("/web/suggestions/{id}/approve");
    let (s, _, _) = send(
        &d.app,
        admin_req("POST", &approve, Some(&friend), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
    assert_eq!(s, StatusCode::OK);
    let row = &json(&body)["suggestions"][0];
    assert_eq!(row["id"], id.as_str());
    assert_eq!(row["suggester"], FRIEND);
    assert_eq!(row["lines"][0]["climb_name"], "Left Crack");
    let (s, h, _) = send(
        &d.app,
        get(&format!("/web/suggestions/{id}/photo"), Some(&crag)),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h[header::CONTENT_TYPE], "image/jpeg");

    let (s, _, _) = send(
        &d.app,
        admin_req("POST", &approve, Some(&crag), Some(EVIL), None),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, body) = send(
        &d.app,
        admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    wait_for_index(&d.server, &["Left Crack"]).await;
    assert!(desk_photo_ids(&d, &crag).await.contains(&id));
    assert!(
        d.captures
            .join("photos")
            .join(format!("{id}.jpg"))
            .is_file()
    );
    assert!(climbid_engine_server::testing::db::has(&d.annotations, &id));
    // The pending copy is gone, and it can't be approved twice.
    assert_eq!(files_in(&kept), 0);
    let (s, _, _) = send(
        &d.app,
        admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
    assert_eq!(json(&body)["suggestions"], serde_json::json!([]));
    let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
    assert_eq!(json(&body)["suggestions"][0]["state"], "approved");
    assert_eq!(json(&body)["suggestions"][0]["decided_by"], CRAG);
}
