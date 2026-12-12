//! New views offered as reference photos

use super::*;

#[tokio::test]
async fn a_new_view_is_refused_without_consent_or_a_match_and_nothing_is_kept() {
    let (d, kept) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let crag = signed_in(&d.app, CRAG).await;
    let before = captured(&d).len();
    // No consent, from a regular climber or a crag admin: refused.
    for cookie in [&friend, &crag] {
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(cookie, ORIGIN, "view0001", false, LINE, 11, NEW_VIEW),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("consent=true"), "{body}");
    }
    // consent=yes or 1 is not consent.
    for not_yes in ["yes", "1", "TRUE", ""] {
        let mut more = NEW_VIEW.to_vec();
        more.push(("consent", not_yes));
        let (s, _, _) = send(
            &d.app,
            suggest_req_with(&friend, ORIGIN, "view0001", false, LINE, 11, &more),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{not_yes:?}");
    }
    // A new view of a wall Identify didn't recognise isn't one.
    for answer in ["no_match", "no_coverage"] {
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(
                &friend,
                ORIGIN,
                "view0001",
                true,
                LINE,
                11,
                &[("reason", "new_view"), ("answer", answer)],
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{answer}: {body}");
        assert!(body.contains("needs answer match"), "{body}");
    }
    // Reasons the server doesn't know are refused, not stored.
    let (s, _, body) = send(
        &d.app,
        suggest_req_with(
            &friend,
            ORIGIN,
            "view0001",
            true,
            LINE,
            11,
            &[("reason", "<b>hi</b>"), ("answer", "match")],
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    // From another site: refused.
    let (s, _, _) = send(
        &d.app,
        suggest_req_with(&friend, EVIL, "view0001", true, LINE, 11, NEW_VIEW),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Signed out: refused.
    let (s, _, _) = send(
        &d.app,
        suggest_req_with("", ORIGIN, "view0001", true, LINE, 11, NEW_VIEW),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Nothing kept anywhere: no pending photo, no reference photo, no row.
    assert_eq!(files_in(&kept), 0);
    assert_eq!(captured(&d).len(), before);
    let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
    assert_eq!(json(&body)["suggestions"], serde_json::json!([]));
}

#[tokio::test]
async fn a_new_view_waits_for_review_and_its_guessed_lines_overwrite_nothing() {
    // The climber's photo shows the same rock as "wall".
    let (d, kept) = suggest_server_over(true, &[("wall", 7)]);
    let crag = signed_in(&d.app, CRAG).await;
    let friend = signed_in(&d.app, FRIEND).await;
    draw(&d, &crag, "wall", &[("Left Crack", 0.3)]).await;
    wait_until("wall in the index", || {
        d.server.index.read().unwrap().references.len() == 1
    })
    .await;

    // Identify's line, a little off, sent untouched with the photo.
    let guess = r#"[{"climb_uuid": "local:left-crack", "climb_name": "Left Crack",
         "points": [[0.5, 0.9], [0.55, 0.5], [0.6, 0.1]], "hidden": [[1, 2]]}]"#;
    let (s, _, body) = send(
        &d.app,
        suggest_req_with(&friend, ORIGIN, "view0002", true, guess, 7, NEW_VIEW),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body)["state"], "pending");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    assert_eq!(files_in(&kept), 1);
    // A retry from the page changes nothing.
    let (s, _, body) = send(
        &d.app,
        suggest_req_with(&friend, ORIGIN, "view0002", true, guess, 7, NEW_VIEW),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(files_in(&kept), 1);
    // Pending: not a reference photo yet.
    assert!(!desk_photo_ids(&d, &crag).await.contains(&id));

    // The review list says why it came, and that no line was the climber's.
    let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
    let row = &json(&body)["suggestions"][0];
    assert_eq!(row["id"], id.as_str());
    assert_eq!(row["reason"], "new_view");
    assert_eq!(row["answer"], "match");
    assert_eq!(row["edited"], serde_json::json!([]));
    assert_eq!(row["lines"][0]["hidden"], serde_json::json!([[1, 2]]));

    let approve = format!("/web/suggestions/{id}/approve");
    let (s, _, body) = send(
        &d.app,
        admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    wait_until("the new view on the desk", || {
        climbid_engine_server::testing::db::has(&d.annotations, &id)
    })
    .await;
    assert!(desk_photo_ids(&d, &crag).await.contains(&id));
    assert_eq!(files_in(&kept), 0, "the pending copy moved, not copied");
    // Let every background job finish, then check no wrong spread landed: a
    // guess never overwrites the wall's own line.
    climbid_engine_server::testing::settled(&d.server).await;
    assert_eq!(
        saved_lines(&d, "wall"),
        vec![(
            "Left Crack".to_string(),
            vec![[0.3, 0.9], [0.3 + 0.05, 0.5], [0.3 + 0.1, 0.1]]
        )]
    );
    // The new reference photo keeps Identify's line as sent.
    assert_eq!(
        saved_lines(&d, &id),
        vec![(
            "Left Crack".to_string(),
            vec![[0.5, 0.9], [0.55, 0.5], [0.6, 0.1]]
        )]
    );
    let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
    let row = &json(&body)["suggestions"][0];
    assert_eq!(row["state"], "approved");
    assert_eq!(row["reason"], "new_view");
}

#[tokio::test]
async fn a_crag_admins_new_view_is_a_reference_photo_at_once() {
    let (d, kept) = suggest_server(true);
    let crag = signed_in(&d.app, CRAG).await;
    let (s, _, body) = send(
        &d.app,
        suggest_req_with(&crag, ORIGIN, "view0003", true, LINE, 13, NEW_VIEW),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body)["state"], "applied");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    wait_for_index(&d.server, &["Left Crack"]).await;
    assert!(desk_photo_ids(&d, &crag).await.contains(&id));
    // The crag admin who sent it is its uploader.
    assert!(
        desk_uploaders(&d, &crag)
            .await
            .contains(&(id.clone(), Some(CRAG.to_string())))
    );
    // Nothing waits for review, and no pending copy is kept.
    assert_eq!(files_in(&kept), 0);
    let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
    assert_eq!(json(&body)["suggestions"], serde_json::json!([]));
}

#[tokio::test]
async fn new_views_count_toward_the_waiting_cap_and_stop_when_the_disk_is_nearly_full() {
    let (d, kept) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let max = climbid_engine_store::suggestions::MAX_PENDING_PER_ACCOUNT;
    for i in 0..max {
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(
                &friend,
                ORIGIN,
                &format!("view{i:04}"),
                true,
                LINE,
                11,
                NEW_VIEW,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{i}: {body}");
    }
    let (s, _, body) = send(
        &d.app,
        suggest_req_with(&friend, ORIGIN, "viewmore", true, LINE, 11, NEW_VIEW),
    )
    .await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(json(&body)["error"]["code"], "too_many_pending");
    assert_eq!(files_in(&kept), max as usize, "nothing more written");

    // Nearly out of disk: refused before the photo is read, for anyone.
    let (d, kept) = suggest_server(true);
    let d = with_storage(d, low_disk());
    for who in [FRIEND, CRAG] {
        let cookie = signed_in(&d.app, who).await;
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(&cookie, ORIGIN, "view0001", true, LINE, 11, NEW_VIEW),
        )
        .await;
        assert_eq!(s, StatusCode::INSUFFICIENT_STORAGE, "{who}: {body}");
    }
    assert_eq!(files_in(&kept), 0);
}

#[test]
fn the_new_view_offer_sends_nothing_until_the_climber_ticks_the_box() {
    let js = REFERENCE_JS;
    // The only upload is inside Send's handler, after the tick is checked
    // there, and consent=true is set only in the form that handler sends.
    assert_eq!(js.matches("climbid.call(").count(), 1);
    assert_eq!(js.matches("\"/web/suggestions\"").count(), 1);
    assert_eq!(js.matches("form.append(\"consent\", \"true\")").count(), 1);
    assert_eq!(js.matches("form.append(\"photo\"").count(), 1);
    let handler = js.find("send.addEventListener(\"click\"").unwrap();
    let guard = js.find("if (!tick.checked) return;").unwrap();
    let call = js.find("climbid.call(").unwrap();
    assert!(handler < guard && guard < call);
    // Send starts disabled and every way back unticks the box.
    assert!(js.contains("send.disabled = true;\n  const cancel"));
    assert!(js.matches("tick.checked = false;").count() >= 2);
    // It is offered only for a new view of a wall Identify recognised.
    assert!(js.contains("resp.status === \"match\" && resp.new_view === true"));
    // The guesses stay guesses: nothing counts as drawn by the climber.
    assert!(js.contains("form.append(\"edited\", \"\");"));
    assert!(js.contains("form.append(\"reason\", \"new_view\");"));
    // Every page that can show an answer loads it before using it.
    for html in [IDENTIFY_HTML, HISTORY_HTML, INDEX_HTML] {
        let store = html.find("/web/store.js").unwrap();
        let lines = html.find("/web/lines.js").expect("loads lines.js");
        let reference = html.find("/web/reference.js").expect("loads reference.js");
        assert!(store < reference && lines < reference);
    }
    // Identify's lines become editable ones in the shared Rust module, not a JS copy.
    assert!(js.contains("await climbidLines.answerLines(entry.resp)"));
    assert!(!js.contains("function refSimplify"));
    assert!(IDENTIFY_JS.contains("referenceOffer(entry) : null"));
    assert!(HISTORY_JS.contains("referenceOffer(e) : null"));
}

#[tokio::test]
async fn a_suggestion_being_approved_cant_be_decided_again_and_a_failed_approval_waits_again() {
    let (d, kept) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let crag = signed_in(&d.app, CRAG).await;
    let (s, _, body) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "friend0005", true, LINE, 15),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    let approve = format!("/web/suggestions/{id}/approve");
    let reject = format!("/web/suggestions/{id}/reject");
    let store = d.server.suggestions().cloned().unwrap();

    // Another admin's approval is under way: both decisions get a conflict,
    // and nothing is applied or deleted.
    assert!(store.claim(&id, store.uid("other@example.com")).unwrap());
    for path in [&approve, &reject] {
        let (s, _, body) = send(
            &d.app,
            admin_req("POST", path, Some(&crag), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{path}: {body}");
        assert!(body.contains("reload"), "{body}");
    }
    assert_eq!(files_in(&kept), 1);
    assert!(!desk_photo_ids(&d, &crag).await.contains(&id));
    // The photo still shows while it's applied.
    let (s, _, _) = send(
        &d.app,
        get(&format!("/web/suggestions/{id}/photo"), Some(&crag)),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(store.release(&id).unwrap());

    // An approval that fails part way leaves it waiting, not stuck.
    let photo = kept.join(format!("{id}.jpg"));
    let bytes = std::fs::read(&photo).unwrap();
    std::fs::remove_file(&photo).unwrap();
    let (s, _, body) = send(
        &d.app,
        admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{body}");
    let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
    let row = &json(&body)["suggestions"][0];
    assert_eq!(row["id"], id.as_str());
    assert_eq!(row["state"], "pending");
    assert_eq!(row["decided_by"], serde_json::Value::Null);
    assert!(!desk_photo_ids(&d, &crag).await.contains(&id));

    // With the photo back, it approves once, and then nothing more.
    std::fs::write(&photo, bytes).unwrap();
    let (s, _, body) = send(
        &d.app,
        admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(desk_photo_ids(&d, &crag).await.contains(&id));
    for path in [&approve, &reject] {
        let (s, _, _) = send(
            &d.app,
            admin_req("POST", path, Some(&crag), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
    }
    let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
    assert_eq!(json(&body)["suggestions"][0]["state"], "approved");
    assert_eq!(json(&body)["suggestions"][0]["decided_by"], CRAG);
    assert!(!store.release(&id).unwrap());
}

#[tokio::test]
async fn two_approvals_at_once_apply_the_suggestion_once() {
    let (d, kept) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let crag = signed_in(&d.app, CRAG).await;
    let (s, _, body) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "friend0006", true, LINE, 16),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    let approve = format!("/web/suggestions/{id}/approve");
    let reject = format!("/web/suggestions/{id}/reject");
    let (a, b) = tokio::join!(
        send(
            &d.app,
            admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None)
        ),
        send(
            &d.app,
            admin_req("POST", &reject, Some(&crag), Some(ORIGIN), None)
        ),
    );
    let ok = [a.0, b.0].iter().filter(|s| **s == StatusCode::OK).count();
    assert_eq!(ok, 1, "approve {} / reject {}", a.0, b.0);
    for s in [a.0, b.0] {
        assert!(
            [StatusCode::OK, StatusCode::CONFLICT, StatusCode::NOT_FOUND].contains(&s),
            "{s}"
        );
    }
    assert_eq!(files_in(&kept), 0);
    let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
    let state = json(&body)["suggestions"][0]["state"].clone();
    // Whichever won, the reference set agrees with the record.
    let on_desk = desk_photo_ids(&d, &crag).await.contains(&id);
    if a.0 == StatusCode::OK {
        assert_eq!(state, "approved");
        assert!(on_desk);
    } else {
        assert_eq!(state, "rejected");
        assert!(!on_desk);
    }
}

#[tokio::test]
async fn a_rejected_suggestions_photo_is_deleted() {
    let (d, kept) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let crag = signed_in(&d.app, CRAG).await;
    let (s, _, body) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "friend0002", true, LINE, 12),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    // A retry of the same photo changes nothing.
    let (s, _, _) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "friend0002", true, LINE, 12),
    )
    .await;
    assert!(s.is_success());
    assert_eq!(files_in(&kept), 1);
    let reject = format!("/web/suggestions/{id}/reject");
    let (s, _, _) = send(
        &d.app,
        admin_req("POST", &reject, Some(&crag), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(files_in(&kept), 0);
    assert!(!d.captures.join("photos").join(format!("{id}.jpg")).exists());
    let (s, _, _) = send(
        &d.app,
        get(&format!("/web/suggestions/{id}/photo"), Some(&crag)),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let left = index_lines(&d.server);
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn an_editors_lines_apply_at_once_even_without_a_keep_folder() {
    let (d, kept) = suggest_server(false);
    let friend = signed_in(&d.app, FRIEND).await;
    let crag = signed_in(&d.app, CRAG).await;
    // Nowhere to keep a pending photo: regular climbers are turned away.
    let (s, _, _) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "friend0003", true, LINE, 13),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // An editor still needs to say yes to keeping the photo.
    let (s, _, _) = send(
        &d.app,
        suggest_req(&crag, ORIGIN, "crag00001", false, LINE, 13),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, body) = send(
        &d.app,
        suggest_req(&crag, ORIGIN, "crag00001", true, LINE, 13),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body)["state"], "applied");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    wait_for_index(&d.server, &["Left Crack"]).await;
    assert!(desk_photo_ids(&d, &crag).await.contains(&id));
    assert_eq!(files_in(&kept), 0);
}

fn check_req(cookie: Option<&str>, origin: Option<&str>, method: &str) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri("/desk/api/photos/wall/checks/local:left-crack")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    b.body(Body::from(r#"{"checked_on": "2026-12-01"}"#))
        .unwrap()
}

#[tokio::test]
async fn only_editors_from_our_origin_check_lines_and_delete_my_data_drops_their_name() {
    let (d, _) = suggest_server(true);
    let crag = signed_in(&d.app, CRAG).await;
    let friend = signed_in(&d.app, FRIEND).await;
    draw(&d, &crag, "wall", &[("Left Crack", 0.3)]).await;
    let store = || d.server.desk().unwrap().store();
    for (what, cookie, origin, want) in [
        ("signed out", None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
        (
            "a regular climber",
            Some(friend.as_str()),
            Some(ORIGIN),
            StatusCode::FORBIDDEN,
        ),
        (
            "no origin",
            Some(crag.as_str()),
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            "another origin",
            Some(crag.as_str()),
            Some(EVIL),
            StatusCode::FORBIDDEN,
        ),
    ] {
        for m in ["PUT", "DELETE"] {
            let (s, _, body) = send(&d.app, check_req(cookie, origin, m)).await;
            assert_eq!(s, want, "{what} {m}: {body}");
        }
    }
    assert!(store().checks_of_photo("wall").unwrap().is_empty());

    // A crag admin at the crag checks it: recorded with their address.
    let (s, _, body) = send(&d.app, check_req(Some(&crag), Some(ORIGIN), "PUT")).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["by"], CRAG);
    let (_, _, body) = send(&d.app, get("/desk/api/photos/wall/origins", Some(&crag))).await;
    assert_eq!(json(&body)[0]["check"]["checked_on"], "2026-12-01");

    // "Delete my data": the check stays, without their name.
    let (s, _, body) = send(
        &d.app,
        admin_req("DELETE", "/web/me", Some(&crag), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["checks"], 1);
    let checks = store().checks_of_photo("wall").unwrap();
    let by = checks["local:left-crack"].by.as_ref();
    assert_eq!(by.map(|p| p.email.clone()), Some(None), "kept, unnamed");
    assert_eq!(checks["local:left-crack"].checked_on, "2026-12-01");
}

#[tokio::test]
async fn only_editors_from_our_origin_link_local_climbs() {
    let (d, _) = suggest_server(true);
    let crag = signed_in(&d.app, CRAG).await;
    let friend = signed_in(&d.app, FRIEND).await;
    let req = |cookie: Option<&str>, origin: Option<&str>, method: &str| {
        let mut b = Request::builder()
            .method(method)
            .uri("/desk/api/aliases/local:left-crack")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(r#"{"climb_uuid": "x"}"#)).unwrap()
    };
    for (what, cookie, origin, want) in [
        ("signed out", None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
        (
            "a regular climber",
            Some(friend.as_str()),
            Some(ORIGIN),
            StatusCode::FORBIDDEN,
        ),
        (
            "no origin",
            Some(crag.as_str()),
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            "another origin",
            Some(crag.as_str()),
            Some(EVIL),
            StatusCode::FORBIDDEN,
        ),
    ] {
        for m in ["PUT", "DELETE"] {
            let (s, _, body) = send(&d.app, req(cookie, origin, m)).await;
            assert_eq!(s, want, "{what} {m}: {body}");
        }
    }
    let (s, _, _) = send(&d.app, get("/desk/api/aliases", Some(&friend))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, body) = send(&d.app, get("/desk/api/aliases", Some(&crag))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(
        d.server
            .desk()
            .unwrap()
            .store()
            .aliases()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn an_approved_line_is_redrawn_on_the_walls_other_photos_or_set_aside() {
    // "wall" and the climber's photo show the same rock; "other" and "lonely" don't.
    let (d, _) = suggest_server_over(true, &[("wall", 7), ("other", 99), ("lonely", 55)]);
    let crag = signed_in(&d.app, CRAG).await;
    draw(
        &d,
        &crag,
        "wall",
        &[("Left Crack", 0.3), ("Right Face", 0.6)],
    )
    .await;
    draw(&d, &crag, "other", &[("Left Crack", 0.2), ("Pine", 0.7)]).await;
    draw(&d, &crag, "lonely", &[("Left Crack", 0.4)]).await;
    wait_until("all three photos in the index", || {
        d.server.index.read().unwrap().references.len() == 3
    })
    .await;
    assert_eq!(index_ids(&d.server).len(), 3, "{:?}", index_ids(&d.server));

    // A crag admin fixes Left Crack from Identify, on a photo of the same rock as "wall".
    let fixed = r#"[{"climb_uuid": "local:left-crack", "climb_name": "Left Crack",
        "points": [[0.5, 0.9], [0.55, 0.5], [0.6, 0.1]]}]"#;
    let (s, _, body) = send(
        &d.app,
        suggest_req(&crag, ORIGIN, "crag00002", true, fixed, 7),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let fix = json(&body)["id"].as_str().unwrap().to_string();

    // The job carries the fix onto one photo at a time, then flags the crag
    // admins: wait for all of it before checking any photo.
    climbid_engine_server::testing::settled(&d.server).await;
    // "wall": Left Crack now follows the fix; Right Face is untouched.
    let wall = saved_lines(&d, "wall");
    let left = &wall.iter().find(|l| l.0 == "Left Crack").unwrap().1;
    let (a, b) = (left[0], left[left.len() - 1]);
    assert!(
        (a[0] - 0.5).abs() < 0.02 && (a[1] - 0.9).abs() < 0.02,
        "{left:?}"
    );
    assert!(
        (b[0] - 0.6).abs() < 0.02 && (b[1] - 0.1).abs() < 0.02,
        "{left:?}"
    );
    assert_eq!(
        wall.iter().find(|l| l.0 == "Right Face").unwrap().1,
        vec![[0.6, 0.9], [0.65, 0.5], [0.7, 0.1]]
    );
    // The version before is in the history.
    let history = climbid_engine_server::testing::db::history(&d.annotations, "wall").len();
    assert!(history >= 1);

    // "other" doesn't match: its Left Crack is set aside, Pine stays.
    let other: Vec<String> = saved_lines(&d, "other").into_iter().map(|l| l.0).collect();
    assert_eq!(other, vec!["Pine".to_string()]);
    // "lonely" doesn't match either, but Left Crack is its only line: kept, so the
    // photo still helps matching.
    let lonely: Vec<String> = saved_lines(&d, "lonely").into_iter().map(|l| l.0).collect();
    assert_eq!(lonely, vec!["Left Crack".to_string()]);

    // Both are flagged for the crag admins.
    let (_, _, body) = send(&d.app, get("/web/reports", Some(&crag))).await;
    let mut flags: Vec<(String, String)> = json(&body)["reports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            assert_eq!(r["reporter"], climbid_engine_store::reports::CLIMBID);
            (
                r["request_id"].as_str().unwrap().to_string(),
                r["what"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    flags.sort();
    assert_eq!(
        flags,
        vec![
            (
                "lonely".into(),
                climbid_engine_store::reports::LINE_KEPT.into()
            ),
            (
                "other".into(),
                climbid_engine_store::reports::LINE_SET_ASIDE.into()
            ),
        ]
    );

    // The desk says where each photo's Left Crack came from.
    let (s, _, body) = send(&d.app, get("/desk/api/lines/local:left-crack", Some(&crag))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let v = json(&body);
    let statuses: Vec<(String, String)> = v["photos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["photo_id"].as_str().unwrap().to_string(),
                p["status"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(statuses.len(), 4, "{statuses:?}");
    let newest = &v["photos"][0];
    assert_eq!(newest["kind"], "suggested");
    assert_eq!(newest["by"], CRAG);
    assert_eq!(v["photos"][1]["from_photo"], fix.as_str());
    let want: Vec<(String, String)> = [
        (fix.as_str(), "newest"),
        ("wall", "in_sync"),
        ("lonely", "kept"),
        ("other", "set_aside"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    assert_eq!(statuses, want);
    // Right Face was drawn on "wall" itself, and nowhere else.
    let (_, _, body) = send(&d.app, get("/desk/api/photos/wall/origins", Some(&crag))).await;
    let right = json(&body)
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["climb_uuid"] == "local:right-face")
        .cloned()
        .unwrap();
    assert_eq!(right["status"], "newest");
    assert_eq!(right["kind"], "drawn");
    assert_eq!(right["by"], CRAG);
    // Finding the climb by name: three photos still have its line.
    let (_, _, body) = send(&d.app, get("/desk/api/lines?q=left", Some(&crag))).await;
    assert_eq!(
        json(&body),
        serde_json::json!([{"uuid": "local:left-crack", "name": "Left Crack", "photos": 3}])
    );
}
