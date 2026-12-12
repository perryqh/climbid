//! The licence for contributed lines

use super::*;

fn grants_of(d: &Desk, id: &str) -> Vec<(String, String)> {
    d.server.suggestions().cloned().unwrap().grants(id).unwrap()
}

#[tokio::test]
async fn lines_sent_without_the_licence_are_refused_and_nothing_is_kept() {
    let (d, kept) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let crag = signed_in(&d.app, CRAG).await;
    let before = captured(&d).len();
    // Missing (an empty field is no field), an old or unknown version, or
    // a "yes": the climber didn't tick this licence's text.
    for (i, bad) in ["", "lines-v0", "lines-v2", "yes", "true", "LINES-V1"]
        .into_iter()
        .enumerate()
    {
        // A regular climber's waiting photo and a crag admin's applied
        // one both need it, and so do lines named in `edited`.
        for (who, cookie) in [("friend", &friend), ("crag", &crag)] {
            for edited in [None, Some("local:left-crack")] {
                let client = format!("{who}lic{i:02}{}", u8::from(edited.is_some()));
                let mut more = vec![("licence", bad)];
                if let Some(e) = edited {
                    more.push(("edited", e));
                }
                let (s, _, body) = send(
                    &d.app,
                    suggest_req_with(cookie, ORIGIN, &client, true, LINE, 7, &more),
                )
                .await;
                assert_eq!(s, StatusCode::BAD_REQUEST, "{bad:?} {who}: {body}");
                assert!(body.contains("licence=lines-v1"), "{body}");
            }
        }
    }
    assert_eq!(files_in(&kept), 0, "no photo kept");
    assert_eq!(captured(&d).len(), before, "no reference photo added");
    let left = index_lines(&d.server);
    assert!(left.is_empty(), "{left:?}");
    let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
    assert_eq!(json(&body)["suggestions"], serde_json::json!([]));
}

#[tokio::test]
async fn a_licence_grant_is_kept_once_with_the_photo_it_came_with() {
    let (d, kept) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let crag = signed_in(&d.app, CRAG).await;
    let grant = |who: &str| vec![(who.to_string(), "lines-v1".to_string())];

    // Waiting for review: the grant is there from the start.
    let (s, _, body) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "licgrant01", true, LINE, 21),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let waiting = json(&body)["id"].as_str().unwrap().to_string();
    assert_eq!(grants_of(&d, &waiting), grant(FRIEND));
    // A retry of the same photo records nothing new.
    let (s, _, _) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "licgrant01", true, LINE, 21),
    )
    .await;
    assert!(s.is_success());
    assert_eq!(grants_of(&d, &waiting), grant(FRIEND));

    // A crag admin's lines apply at once, with their grant.
    let (s, _, body) = send(
        &d.app,
        suggest_req(&crag, ORIGIN, "licgrant02", true, LINE, 22),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body)["state"], "applied");
    let applied = json(&body)["id"].as_str().unwrap().to_string();
    assert_eq!(grants_of(&d, &applied), grant(CRAG));

    // Approving keeps the climber's grant with the lines it covers.
    let (s, _, body) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "licgrant03", true, LINE, 23),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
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
    assert_eq!(grants_of(&d, &approved), grant(FRIEND));

    // Rejected lines are never used, so their grant goes with the photo.
    let (s, _, _) = send(
        &d.app,
        admin_req(
            "POST",
            &format!("/web/suggestions/{waiting}/reject"),
            Some(&crag),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let left = grants_of(&d, &waiting);
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(files_in(&kept), 0);
}

#[tokio::test]
async fn a_new_view_with_only_identifys_lines_needs_no_licence() {
    let (d, _) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let mut more = NEW_VIEW.to_vec();
    more.push(("licence", ""));
    let (s, _, body) = send(
        &d.app,
        suggest_req_with(&friend, ORIGIN, "licview01", true, LINE, 31, &more),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    assert!(grants_of(&d, &id).is_empty(), "nothing of theirs to grant");
    // A new view that does change a line is the climber's line again.
    let more = [
        ("reason", "new_view"),
        ("answer", "match"),
        ("edited", "local:left-crack"),
        ("licence", ""),
    ];
    let (s, _, body) = send(
        &d.app,
        suggest_req_with(&friend, ORIGIN, "licview02", true, LINE, 32, &more),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn the_suggest_page_shows_the_licence_text_word_for_word() {
    let (d, _) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let (s, _, body) = send(&d.app, get("/suggest/", Some(&friend))).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        body.contains(climbid_engine_store::suggestions::LICENCE_TEXT),
        "page text and LICENCE_TEXT differ"
    );
    assert!(body.contains(r#"id="licence-tick""#));
    let js = include_str!("../../../web/desk/state.js");
    assert!(js.contains(&format!(
        "const LICENCE_VERSION = '{}';",
        climbid_engine_store::suggestions::LICENCE_VERSION
    )));
}

#[tokio::test]
async fn a_suggestion_with_bad_line_methods_is_refused_and_keeps_nothing() {
    let (d, kept) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    for (i, bad) in [
        "snapped",
        r#"{"local:left-crack": "carried"}"#,
        r#"{"local:left-crack": "guess"}"#,
        r#"{"local:left-crack": "magic"}"#,
        r#"["hand"]"#,
    ]
    .into_iter()
    .enumerate()
    {
        let client = format!("badmeth{i:03}");
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(&friend, ORIGIN, &client, true, LINE, 7, &[("methods", bad)]),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {body}");
        assert!(
            json(&body)["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("methods:"),
            "{body}"
        );
    }
    assert_eq!(files_in(&kept), 0, "no photo kept");
    let crag = signed_in(&d.app, CRAG).await;
    let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
    assert_eq!(json(&body)["suggestions"], serde_json::json!([]));
}

#[tokio::test]
async fn a_crag_admins_own_lines_record_their_methods_at_once() {
    let (d, _) = suggest_server(true);
    let crag = signed_in(&d.app, CRAG).await;
    let (s, _, body) = send(
        &d.app,
        suggest_req_with(
            &crag,
            ORIGIN,
            "cragmeth01",
            true,
            LINE,
            7,
            &[("methods", r#"{"local:left-crack": "manual_aligned"}"#)],
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body)["state"], "applied");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    let rows = d
        .server
        .desk()
        .unwrap()
        .store()
        .origins_of_photo(&id)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].method.as_deref(), Some("manual_aligned"));
    // With no methods sent, a line the climber drew is by hand.
    let (s, _, body) = send(
        &d.app,
        suggest_req(&crag, ORIGIN, "cragmeth02", true, LINE, 8),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    let rows = d
        .server
        .desk()
        .unwrap()
        .store()
        .origins_of_photo(&id)
        .unwrap();
    assert_eq!(rows[0].method.as_deref(), Some("hand"));
}
