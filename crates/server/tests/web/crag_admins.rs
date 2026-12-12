//! Crag admins' crags

use super::*;

/// A capture at `millis`, tagged with `area` and `climb`, taken at `at`.
fn capture_at(
    millis: i64,
    area: Option<&str>,
    climb: Option<&str>,
    at: Option<[f64; 2]>,
) -> Vec<(&'static str, String)> {
    let mut targets = vec![];
    if let Some(a) = area {
        targets.push(serde_json::json!({"uuid": a, "type": "area", "name": "A wall"}));
    }
    if let Some(c) = climb {
        targets.push(serde_json::json!({"uuid": c, "type": "climb", "name": "A climb"}));
    }
    let mut fs = vec![
        ("client_id", CLIENT.to_string()),
        ("captured_at_millis", millis.to_string()),
        ("targets", serde_json::Value::from(targets).to_string()),
    ];
    if let Some([lat, lng]) = at {
        fs.push(("lat", lat.to_string()));
        fs.push(("lng", lng.to_string()));
    }
    fs
}

#[tokio::test]
async fn a_crag_admin_adds_reference_photos_to_their_crags_only() {
    type Case<'a> = (&'a str, &'a str, Vec<(&'static str, String)>, StatusCode);
    use climbid_engine_topo::pack::testing as pk;
    let d = desk_server_full(true, true, &[("wall", 7)], true);
    crag_admin_of(&d.server, EAST, &[pk::PARK]);
    crag_admin_of(&d.server, "new@example.com", &[]);
    let east = signed_in(&d.app, EAST).await;
    let new = signed_in(&d.app, "new@example.com").await;
    let perry = signed_in(&d.app, PERRY).await;
    let t = now_ms() - 60_000;
    let pedestal = Some([43.41372, -89.71205]);
    let far_away = Some([10.0, 10.0]);
    let cases: Vec<Case> = vec![
        (
            "their wall",
            &east,
            capture_at(t, Some(pk::FLATIRON), None, None),
            StatusCode::CREATED,
        ),
        (
            "their crag itself",
            &east,
            capture_at(t + 1, Some(pk::PARK), None, None),
            StatusCode::CREATED,
        ),
        (
            "a climb on their crag",
            &east,
            capture_at(t + 2, None, Some(pk::PEDESTAL_CLIMB), None),
            StatusCode::CREATED,
        ),
        (
            "taken at their wall",
            &east,
            capture_at(t + 3, None, None, pedestal),
            StatusCode::CREATED,
        ),
        (
            "another crag",
            &east,
            capture_at(
                t + 4,
                Some(pk::WEST_BLUFF),
                Some(pk::PEDESTAL_CLIMB),
                pedestal,
            ),
            StatusCode::FORBIDDEN,
        ),
        (
            "a climb on another crag",
            &east,
            capture_at(t + 5, None, Some(pk::WEST_CLIMB), None),
            StatusCode::FORBIDDEN,
        ),
        (
            "nowhere known",
            &east,
            capture_at(t + 6, None, None, far_away),
            StatusCode::FORBIDDEN,
        ),
        (
            "no tags, no fix",
            &east,
            capture_at(t + 7, None, None, None),
            StatusCode::FORBIDDEN,
        ),
        (
            "no crags yet",
            &new,
            capture_at(t + 8, Some(pk::FLATIRON), None, None),
            StatusCode::FORBIDDEN,
        ),
        (
            "a super admin anywhere",
            &perry,
            capture_at(t + 9, Some(pk::WEST_BLUFF), None, None),
            StatusCode::CREATED,
        ),
        (
            "...even untagged",
            &perry,
            capture_at(t + 10, None, None, None),
            StatusCode::CREATED,
        ),
    ];
    for (what, cookie, fs, want) in &cases {
        let (s, _, body) = send(
            &d.app,
            capture_req(Some(cookie), Some(ORIGIN), Some(&jpeg(21)), fs),
        )
        .await;
        assert_eq!(s, *want, "{what}: {body}");
        if *want == StatusCode::FORBIDDEN {
            assert!(
                json(&body)["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("crags"),
                "{body}"
            );
        }
    }
    let id = |n: i64| format!("web_{}_{CLIENT}", t + n);
    assert_eq!(
        captured(&d),
        [0, 1, 2, 3, 9, 10].map(id),
        "refused ones aren't written"
    );
    // The desk lists East Bluff's photos to its admin, and everything to Perry.
    assert_eq!(desk_photo_ids(&d, &east).await, [0, 1, 2, 3].map(id));
    assert_eq!(desk_photo_ids(&d, &perry).await.len(), 7);
    assert_eq!(desk_photo_ids(&d, &new).await, Vec::<String>::new());
    // ...and won't open the others for them, even by id.
    for other in ["wall".to_string(), id(9)] {
        let (s, _, _) = send(
            &d.app,
            get(&format!("/desk/api/photos/{other}/annotation"), Some(&east)),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{other}");
    }
    let (s, _, _) = send(
        &d.app,
        get(&format!("/desk/api/photos/{}/image", id(0)), Some(&east)),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    // The photo list's thumbnail: a small JPEG, for their crags only.
    let res = tower::ServiceExt::oneshot(
        d.app.clone(),
        get(&format!("/desk/api/photos/{}/thumb", id(0)), Some(&east)),
    )
    .await
    .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "image/jpeg");
    let body = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    let thumb = image::load_from_memory(&body).unwrap();
    assert!(
        thumb.width().max(thumb.height()) <= 96,
        "{}x{}",
        thumb.width(),
        thumb.height()
    );
    let (s, _, _) = send(&d.app, get("/desk/api/photos/wall/thumb", Some(&east))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // The pages are told whose crags they are.
    let (_, _, body) = send(&d.app, get("/web/me", Some(&east))).await;
    assert_eq!(
        json(&body)["crags"],
        serde_json::json!([{"uuid": pk::PARK, "name": "East Bluff"}])
    );
    let (_, _, body) = send(&d.app, get("/web/me", Some(&new))).await;
    assert_eq!(json(&body)["crags"], serde_json::json!([]));
    let (_, _, body) = send(&d.app, get("/web/me", Some(&perry))).await;
    assert!(json(&body).get("crags").is_none(), "{body}");
}

#[tokio::test]
async fn a_crag_admin_moves_a_photos_wall_only_within_their_crags() {
    use climbid_engine_topo::pack::testing as pk;
    let d = desk_server_full(true, true, &[("wall", 7)], true);
    crag_admin_of(&d.server, EAST, &[pk::PARK]);
    let east = signed_in(&d.app, EAST).await;
    let perry = signed_in(&d.app, PERRY).await;
    let put = |cookie: &str, id: &str, area: &str| {
        admin_req(
            "PUT",
            &format!("/desk/api/photos/{id}/area"),
            Some(cookie),
            Some(ORIGIN),
            Some(serde_json::json!({ "area_uuid": area })),
        )
    };
    // "wall" has no area: Perry gives it one on East Bluff, and then it's theirs.
    let (s, _, _) = send(&d.app, put(&east, "wall", pk::FLATIRON)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, body) = send(&d.app, put(&perry, "wall", pk::FLATIRON)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(desk_photo_ids(&d, &east).await, ["wall"]);
    let (s, _, body) = send(&d.app, put(&east, "wall", pk::PEDESTAL)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    // Off to West Bluff: not theirs to give away.
    let (s, _, _) = send(&d.app, put(&east, "wall", pk::WEST_BLUFF)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(desk_photo_ids(&d, &east).await, ["wall"]);
    // A write still needs our origin.
    let mut req = put(&east, "wall", pk::FLATIRON);
    req.headers_mut()
        .insert(header::ORIGIN, HeaderValue::from_static(EVIL));
    assert_eq!(send(&d.app, req).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn super_admins_give_crag_admins_their_crags() {
    use climbid_engine_topo::pack::testing as pk;
    let d = desk_server_full(true, true, &[("wall", 7)], true);
    let perry = signed_in(&d.app, PERRY).await;
    let crag = signed_in(&d.app, CRAG).await;
    let friend = signed_in(&d.app, FRIEND).await;
    let path = format!("/web/admin/users/{CRAG}/crags");
    let set = |cookie: &str, origin: &str, body: serde_json::Value| {
        admin_req("PUT", &path, Some(cookie), Some(origin), Some(body))
    };
    let east = serde_json::json!({ "areas": [pk::PARK] });

    // Super admins only, from our origin.
    for (cookie, origin, want) in [
        (crag.as_str(), ORIGIN, StatusCode::FORBIDDEN),
        (friend.as_str(), ORIGIN, StatusCode::FORBIDDEN),
        (perry.as_str(), EVIL, StatusCode::FORBIDDEN),
    ] {
        let (s, _, body) = send(&d.app, set(cookie, origin, east.clone())).await;
        assert_eq!(s, want, "{body}");
    }
    assert_eq!(
        send(
            &d.app,
            admin_req("PUT", &path, None, Some(ORIGIN), Some(east.clone()))
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    // Areas the pack doesn't have, a bad body, someone not invited.
    let (s, _, body) = send(
        &d.app,
        set(
            &perry,
            ORIGIN,
            serde_json::json!({ "areas": ["00000000-0000-4000-8000-00000000dead"] }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    let (s, _, _) = send(
        &d.app,
        set(&perry, ORIGIN, serde_json::json!({ "areas": pk::PARK })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = send(
        &d.app,
        admin_req(
            "PUT",
            "/web/admin/users/nobody@example.com/crags",
            Some(&perry),
            Some(ORIGIN),
            Some(east.clone()),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // The crag admin still has every crag.
    let (_, _, body) = send(&d.app, get("/web/me", Some(&crag))).await;
    assert!(json(&body).get("crags").is_none(), "{body}");

    // East Bluff: counts on their next request, and the people list shows it.
    let (s, _, body) = send(&d.app, set(&perry, ORIGIN, east.clone())).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        json(&body),
        serde_json::json!({ "email": CRAG, "areas": [pk::PARK] })
    );
    let (_, _, body) = send(&d.app, get("/web/me", Some(&crag))).await;
    assert_eq!(json(&body)["crags"][0]["name"], "East Bluff");
    let (_, _, body) = send(&d.app, get("/web/admin/users", Some(&perry))).await;
    let row = json(&body)["users"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["email"] == CRAG)
        .cloned()
        .unwrap();
    assert_eq!(row["areas"], serde_json::json!([pk::PARK]));
    let (s, _, _) = send(&d.app, get("/desk/api/photos/wall/annotation", Some(&crag))).await;
    assert_eq!(
        s,
        StatusCode::FORBIDDEN,
        "wall has no area, so isn't East Bluff's"
    );
    // Back to every crag.
    let (s, _, _) = send(
        &d.app,
        set(&perry, ORIGIN, serde_json::json!({ "areas": ["*"] })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = send(&d.app, get("/desk/api/photos/wall/annotation", Some(&crag))).await;
    assert_eq!(s, StatusCode::OK);

    // The picker's list: areas with climbs, with their paths, for super admins.
    let (s, _, body) = send(&d.app, get("/web/admin/areas", Some(&perry))).await;
    assert_eq!(s, StatusCode::OK);
    let paths: Vec<String> = json(&body)
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["path"].as_str().unwrap().to_string())
        .collect();
    assert!(
        paths.contains(&"East Bluff › 4. Flatiron".to_string()),
        "{paths:?}"
    );
    assert!(paths.contains(&"West Bluff".to_string()));
    assert!(!paths.iter().any(|p| p.contains("Empty Wall")));
    let (s, _, _) = send(&d.app, get("/web/admin/areas", Some(&crag))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_people_page_offers_crags_for_crag_admins() {
    let app = server();
    let (s, _, html) = send(&app, get("/admin", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains(r#"<datalist id="area-list"></datalist>"#));
    let (_, _, js) = send(&app, get("/web/admin.js", None)).await;
    assert!(js.contains(r#"climbid.call("/web/admin/areas")"#));
    assert!(js.contains("`${path(email)}/crags`"));
    assert!(js.contains(r#"u.role === "crag_admin""#));
    // Without a pack (this server has no desk) the list is empty, not an error.
    let perry = signed_in(&app, PERRY).await;
    let (s, _, body) = send(&app, get("/web/admin/areas", Some(&perry))).await;
    assert_eq!((s, json(&body)), (StatusCode::OK, serde_json::json!([])));
}

#[tokio::test]
async fn a_crag_admin_reviews_suggestions_for_their_crags_only() {
    use climbid_engine_topo::pack::testing as pk;
    let (d, kept) = suggest_server_full(true, &[("wall", 7)], true);
    crag_admin_of(&d.server, EAST, &[pk::PARK]);
    let east = signed_in(&d.app, EAST).await;
    let friend = signed_in(&d.app, FRIEND).await;
    let perry = signed_in(&d.app, PERRY).await;
    let mut ids = vec![];
    for (client, area, seed) in [
        ("friend0011", pk::FLATIRON, 31),
        ("friend0012", pk::WEST_BLUFF, 32),
    ] {
        let (s, _, body) = send(&d.app, suggest_on(&friend, client, area, seed)).await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        ids.push(json(&body)["id"].as_str().unwrap().to_string());
    }
    let (east_one, west_one) = (&ids[0], &ids[1]);
    let listed = |body: &str| -> Vec<String> {
        json(body)["suggestions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect()
    };
    let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&east))).await;
    assert_eq!(listed(&body), std::slice::from_ref(east_one));
    let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&perry))).await;
    assert_eq!(listed(&body).len(), 2);
    // West Bluff's: not their photo to see or decide.
    let (s, _, _) = send(
        &d.app,
        get(&format!("/web/suggestions/{west_one}/photo"), Some(&east)),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    for verb in ["approve", "reject"] {
        let (s, _, body) = send(
            &d.app,
            admin_req(
                "POST",
                &format!("/web/suggestions/{west_one}/{verb}"),
                Some(&east),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{verb}: {body}");
    }
    assert_eq!(files_in(&kept), 2, "still pending, photo kept");
    // East Bluff's they approve.
    let (s, _, body) = send(
        &d.app,
        admin_req(
            "POST",
            &format!("/web/suggestions/{east_one}/approve"),
            Some(&east),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(desk_photo_ids(&d, &east).await.contains(east_one));
    // Their own lines go in at once on their crag, and wait elsewhere.
    let (s, _, body) = send(&d.app, suggest_on(&east, "east00021", pk::PEDESTAL, 33)).await;
    assert_eq!(
        (s, json(&body)["state"].clone()),
        (StatusCode::CREATED, "applied".into()),
        "{body}"
    );
    let (s, _, body) = send(&d.app, suggest_on(&east, "east00022", pk::WEST_BLUFF, 34)).await;
    assert_eq!(
        (s, json(&body)["state"].clone()),
        (StatusCode::CREATED, "pending".into()),
        "{body}"
    );
    // Perry decides West Bluff's.
    let (s, _, _) = send(
        &d.app,
        admin_req(
            "POST",
            &format!("/web/suggestions/{west_one}/reject"),
            Some(&perry),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
}

fn guessed(d: &Desk, photo: &str, climbs: &[&str]) {
    d.server.desk().unwrap().record_origins(
        &climbs
            .iter()
            .map(|c| climbid_engine_topo::store::Origin {
                photo_id: photo.into(),
                climb_uuid: (*c).into(),
                kind: "guess".into(),
                from_photo: Some("somewhere".into()),
                by: None,
                approved_by: None,
                at: climbid_engine_topo::folder::now_rfc3339(),
                seq: 0,
                method: Some("guess".into()),
            })
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn a_new_capture_of_an_annotated_wall_opens_with_its_lines_guessed() {
    // "wall" shows the capture's rock; "other" doesn't.
    let d = desk_server_photos(true, true, &[("wall", 7), ("other", 99)]);
    let c = signed_in(&d.app, PERRY).await;
    let refs = |d: &Desk| d.server.index.read().unwrap().references.len();
    draw(&d, &c, "wall", &[("Left Crack", 0.3), ("Right Face", 0.6)]).await;
    draw(&d, &c, "other", &[("Pine", 0.5)]).await;
    wait_until("both photos in the index", || refs(&d) == 2).await;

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
    wait_until("the capture's guessed lines", || {
        lines_if_any(&d, &id).is_some_and(|l| l.len() == 2)
    })
    .await;
    // The wall's two climbs, where the wall has them, simplified like any
    // carried line; nothing from the other rock.
    let got = saved_lines(&d, &id);
    assert_eq!(
        got.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(),
        ["Left Crack", "Right Face"]
    );
    for ((_, pts), x) in got.iter().zip([0.3, 0.6]) {
        let (a, b) = (pts[0], pts[pts.len() - 1]);
        assert!(
            (a[0] - x).abs() < 0.02 && (a[1] - 0.9).abs() < 0.02,
            "{got:?}"
        );
        assert!(
            (b[0] - x - 0.1).abs() < 0.02 && (b[1] - 0.1).abs() < 0.02,
            "{got:?}"
        );
    }
    // Marked as guesses from "wall", and the capture is a reference photo now.
    let o = origins_of(&d, &c, &id).await;
    let guess = |from: &str| ("guess".to_string(), "guess".to_string(), from.to_string());
    assert_eq!(o["local:left-crack"], guess("wall"));
    assert_eq!(o["local:right-face"], guess("wall"));
    wait_until("the capture in the index", || refs(&d) == 3).await;

    // Moving Right Face on the capture spreads that line only: the untouched
    // guess stays a guess and doesn't overwrite the wall's own Left Crack.
    let wall_left = saved_lines(&d, "wall")[0].1.clone();
    assert_eq!(wall_left.len(), 3, "the wall's line as drawn");
    let mut sc: climbid_engine_topo::format::Sidecar =
        climbid_engine_topo::format::Sidecar::from_json(&climbid_engine_server::testing::db::text(
            &d.annotations,
            &id,
        ))
        .unwrap();
    sc.lines[1].points = vec![[0.62, 0.9], [0.66, 0.5], [0.7, 0.1]];
    let mut req = desk_put(Some(&c), Some(ORIGIN), serde_json::to_string(&sc).unwrap());
    *req.uri_mut() = format!("/desk/api/photos/{id}/annotation").parse().unwrap();
    let (s, _, body) = send(&d.app, req).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    wait_until("the wall's Right Face to follow", || {
        saved_lines(&d, "wall")[1].1[0][0] > 0.61
    })
    .await;
    assert_eq!(
        saved_lines(&d, "wall")[0].1,
        wall_left,
        "Left Crack untouched"
    );
    let o = origins_of(&d, &c, &id).await;
    assert_eq!(o["local:left-crack"], guess("wall"));
    assert_eq!(o["local:right-face"].0, "newest");

    // Confirming the guess makes it count: it's the newest line and the wall follows it.
    let (s, _, body) = send(
        &d.app,
        confirm_req(
            Some(&c),
            Some(ORIGIN),
            &id,
            r#"{"climbs": ["local:left-crack"]}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        json(&body)["confirmed"],
        serde_json::json!(["local:left-crack"])
    );
    let o = origins_of(&d, &c, &id).await;
    assert_eq!(
        (
            o["local:left-crack"].0.as_str(),
            o["local:left-crack"].1.as_str()
        ),
        ("newest", "confirmed")
    );
    wait_until("the wall's Left Crack redrawn from the capture", || {
        saved_lines(&d, "wall")[0].1.len() == 2
    })
    .await;
    // The other rock was never touched.
    assert_eq!(saved_lines(&d, "other")[0].1.len(), 3);
}

#[tokio::test]
async fn a_new_photo_gets_no_guesses_without_a_match_or_once_it_has_lines() {
    use climbid_engine_server::prefill::prefill;
    // "twin" and "late" show "wall"'s rock; "lonely" shows nothing on the desk.
    let d = desk_server_photos(
        true,
        false,
        &[
            ("wall", 7),
            ("twin", 7),
            ("late", 7),
            ("lonely", 55),
            ("gone", 7),
            ("gold", 7),
        ],
    );
    let c = signed_in(&d.app, PERRY).await;
    let refs = |d: &Desk| d.server.index.read().unwrap().references.len();
    draw(&d, &c, "wall", &[("Left Crack", 0.3)]).await;
    wait_until("wall in the index", || refs(&d) == 1).await;
    let st = d.server.clone();

    // A held-out test photo (the gold set) of the same rock: never touched.
    let (_, _, body) = send(&d.app, get("/desk/api/photos/gold/annotation", Some(&c))).await;
    let mut sc = json(&body)["sidecar"].clone();
    sc["photo"]["role"] = "test".into();
    let mut req = desk_put(Some(&c), Some(ORIGIN), sc.to_string());
    *req.uri_mut() = "/desk/api/photos/gold/annotation".parse().unwrap();
    let (s, _, body) = send(&d.app, req).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let left = prefill(st.clone(), "gold".into()).await;
    assert!(left.is_empty(), "{left:?}");
    let left = saved_lines(&d, "gold");
    assert!(left.is_empty(), "{left:?}");

    // No reference of its rock: nothing written, not even an empty sidecar.
    let left = prefill(st.clone(), "lonely".into()).await;
    assert!(left.is_empty(), "{left:?}");
    assert!(lines_if_any(&d, "lonely").is_none());

    // A line that is itself a guess isn't carried on (a guess of a guess) ...
    guessed(&d, "wall", &["local:left-crack"]);
    let left = prefill(st.clone(), "twin".into()).await;
    assert!(left.is_empty(), "{left:?}");
    assert!(lines_if_any(&d, "twin").is_none());
    // ... until someone checks it.
    let (s, _, body) = send(
        &d.app,
        confirm_req(
            Some(&c),
            Some(ORIGIN),
            "wall",
            r#"{"climbs": ["local:left-crack"]}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let got = prefill(st.clone(), "twin".into()).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].from, "wall");
    assert_eq!(saved_lines(&d, "twin")[0].0, "Left Crack");
    // Running again (a retried upload) changes nothing: it has lines now.
    let left = prefill(st.clone(), "twin".into()).await;
    assert!(left.is_empty(), "{left:?}");

    // Lines drawn on the desk first are left exactly as they are.
    draw(&d, &c, "late", &[("Pine", 0.7)]).await;
    let left = prefill(st.clone(), "late".into()).await;
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(
        saved_lines(&d, "late"),
        vec![(
            "Pine".to_string(),
            vec![[0.7, 0.9], [0.7 + 0.05, 0.5], [0.7 + 0.1, 0.1]]
        )]
    );

    // A photo deleted on the desk gets nothing.
    let del = Request::delete("/desk/api/photos/gone")
        .header(header::COOKIE, &c)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::empty())
        .unwrap();
    let (s, _, body) = send(&d.app, del).await;
    assert!(s.is_success(), "{s}: {body}");
    let left = prefill(st.clone(), "gone".into()).await;
    assert!(left.is_empty(), "{left:?}");
    assert!(lines_if_any(&d, "gone").is_none());
}

#[tokio::test]
async fn confirming_needs_an_editor_our_origin_and_a_guessed_line() {
    let d = desk_server_photos(true, false, &[("wall", 7)]);
    let perry = signed_in(&d.app, PERRY).await;
    let friend = signed_in(&d.app, FRIEND).await;
    draw(
        &d,
        &perry,
        "wall",
        &[("Left Crack", 0.3), ("Right Face", 0.6)],
    )
    .await;
    guessed(&d, "wall", &["local:left-crack"]);
    let one = r#"{"climbs": ["local:left-crack"]}"#;
    let status = |r: (StatusCode, HeaderMap, String)| r.0;

    // Not signed in, a climber who doesn't edit, or another site: refused.
    assert_eq!(
        status(send(&d.app, confirm_req(None, Some(ORIGIN), "wall", one)).await),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(
            send(
                &d.app,
                confirm_req(Some(&friend), Some(ORIGIN), "wall", one)
            )
            .await
        ),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(send(&d.app, confirm_req(Some(&perry), None, "wall", one)).await),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(
            send(
                &d.app,
                confirm_req(Some(&perry), Some("https://evil.example"), "wall", one)
            )
            .await
        ),
        StatusCode::FORBIDDEN
    );
    // Bad bodies, no such photo, no such line, or a line that already counts.
    for body in [
        "",
        "{}",
        r#"{"climbs": []}"#,
        r#"{"climbs": "local:left-crack"}"#,
    ] {
        let (s, _, b) = send(
            &d.app,
            confirm_req(Some(&perry), Some(ORIGIN), "wall", body),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {b}");
    }
    let many =
        serde_json::json!({"climbs": (0..201).map(|i| format!("local:c{i}")).collect::<Vec<_>>()});
    let (s, _, _) = send(
        &d.app,
        confirm_req(Some(&perry), Some(ORIGIN), "wall", &many.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _, _) = send(&d.app, confirm_req(Some(&perry), Some(ORIGIN), "nope", one)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, b) = send(
        &d.app,
        confirm_req(
            Some(&perry),
            Some(ORIGIN),
            "wall",
            r#"{"climbs": ["local:pine"]}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    // One climb that isn't a guess refuses the lot: Left Crack stays a guess.
    let (s, _, b) = send(
        &d.app,
        confirm_req(
            Some(&perry),
            Some(ORIGIN),
            "wall",
            r#"{"climbs": ["local:left-crack", "local:right-face"]}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert!(b.contains("isn't a guess"), "{b}");
    let o = origins_of(&d, &perry, "wall").await;
    assert_eq!(o["local:left-crack"].0, "guess");

    // An editor from our origin: confirmed (a repeat is just the one climb).
    let (s, _, b) = send(
        &d.app,
        confirm_req(
            Some(&perry),
            Some(ORIGIN),
            "wall",
            r#"{"climbs": ["local:left-crack", "local:left-crack"]}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        json(&b)["confirmed"],
        serde_json::json!(["local:left-crack"])
    );
    let o = origins_of(&d, &perry, "wall").await;
    assert_eq!(
        (
            o["local:left-crack"].0.as_str(),
            o["local:left-crack"].1.as_str()
        ),
        ("newest", "confirmed")
    );
    // The lines themselves are unchanged.
    assert_eq!(
        saved_lines(&d, "wall")[0].1,
        vec![[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]]
    );
    // Twice is refused: it counts already.
    let (s, _, _) = send(&d.app, confirm_req(Some(&perry), Some(ORIGIN), "wall", one)).await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_guess_that_cant_follow_a_new_line_stays_a_guess() {
    // "lonely" doesn't show "other"'s rock, so a new Left Crack on "other" can't
    // be carried there. Its guess stays a guess, not "its own line".
    let d = desk_server_photos(true, false, &[("other", 99), ("lonely", 55), ("mine", 33)]);
    let c = signed_in(&d.app, PERRY).await;
    let refs = |d: &Desk| d.server.index.read().unwrap().references.len();
    draw(&d, &c, "lonely", &[("Left Crack", 0.4)]).await;
    draw(&d, &c, "mine", &[("Left Crack", 0.5)]).await;
    guessed(&d, "lonely", &["local:left-crack"]);
    wait_until("both in the index", || refs(&d) == 2).await;
    draw(&d, &c, "other", &[("Left Crack", 0.2)]).await;
    let spread = climbid_engine_server::suggest::spread(
        d.server.clone(),
        "other".into(),
        Some(vec!["local:left-crack".into()]),
        false,
    )
    .await;
    assert!(spread.is_empty(), "{spread:?}");
    let o = origins_of(&d, &c, "lonely").await;
    assert_eq!(o["local:left-crack"].0, "guess");
    // A drawn line in the same spot becomes its own line, as before.
    let o = origins_of(&d, &c, "mine").await;
    assert_eq!(o["local:left-crack"].0, "own_line");
    assert_eq!(
        saved_lines(&d, "lonely")[0].1,
        vec![[0.4, 0.9], [0.4 + 0.05, 0.5], [0.4 + 0.1, 0.1]]
    );
}

fn carry_req(cookie: Option<&str>, origin: Option<&str>, id: &str, body: &str) -> Request<Body> {
    let mut r = confirm_req(cookie, origin, id, body);
    *r.uri_mut() = format!("/desk/api/photos/{id}/carry").parse().unwrap();
    r
}

/// Four spots on "from" and where half size, moved right and down, puts them.
fn picks_json(from: &str, climbs: Option<&[&str]>) -> String {
    let spots = [[0.1, 0.1], [0.9, 0.15], [0.85, 0.9], [0.15, 0.85]];
    let picks: Vec<serde_json::Value> = spots
        .iter()
        .map(|q: &[f64; 2]| serde_json::json!({"from": q, "to": [0.25 + q[0] / 2.0, 0.2 + q[1] / 2.0]}))
        .collect();
    let mut v = serde_json::json!({"from": from, "picks": picks});
    if let Some(c) = climbs {
        v["climbs"] = serde_json::json!(c);
    }
    v.to_string()
}

#[tokio::test]
async fn lines_carry_by_spots_picked_by_hand_as_guesses() {
    // "steep" and "third" don't match "wall" by features: only the picked spots pair them.
    let d = desk_server_photos(true, false, &[("wall", 7), ("steep", 99), ("third", 55)]);
    let c = signed_in(&d.app, PERRY).await;
    draw(&d, &c, "wall", &[("Left Crack", 0.3), ("Right Face", 0.6)]).await;

    let (s, _, body) = send(
        &d.app,
        carry_req(Some(&c), Some(ORIGIN), "steep", &picks_json("wall", None)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        json(&body),
        serde_json::json!({"carried": ["local:left-crack", "local:right-face"], "unplaced": [], "skipped": []})
    );
    let got = saved_lines(&d, "steep");
    for ((name, pts), (want, x)) in got.iter().zip([("Left Crack", 0.3), ("Right Face", 0.6)]) {
        assert_eq!(name, want);
        let (a, b) = (pts[0], pts[pts.len() - 1]);
        assert!(
            (a[0] - (0.25 + x / 2.0)).abs() < 0.01 && (a[1] - 0.65).abs() < 0.01,
            "{got:?}"
        );
        assert!(
            (b[0] - (0.25 + f64::midpoint(x, 0.1))).abs() < 0.01 && (b[1] - 0.25).abs() < 0.01,
            "{got:?}"
        );
    }
    let o = origins_of(&d, &c, "steep").await;
    let guess = ("guess".to_string(), "guess".to_string(), "wall".to_string());
    assert_eq!(o["local:left-crack"], guess);
    assert_eq!(o["local:right-face"], guess);
    let (_, _, raw) = send(&d.app, get("/desk/api/photos/steep/origins", Some(&c))).await;
    assert_eq!(json(&raw)[0]["by"], PERRY, "who lined it up");
    assert_eq!(json(&raw)[0]["method"], "manual_aligned");
    // Guesses don't spread: the wall keeps its lines exactly.
    assert_eq!(
        saved_lines(&d, "wall")[0].1,
        vec![[0.3, 0.9], [0.3 + 0.05, 0.5], [0.3 + 0.1, 0.1]]
    );

    // Again: both climbs are there already, so nothing changes.
    let before = climbid_engine_server::testing::db::text(&d.annotations, "steep");
    let (s, _, body) = send(
        &d.app,
        carry_req(Some(&c), Some(ORIGIN), "steep", &picks_json("wall", None)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        json(&body),
        serde_json::json!({"carried": [], "unplaced": [], "skipped": ["local:left-crack", "local:right-face"]})
    );
    assert_eq!(
        climbid_engine_server::testing::db::text(&d.annotations, "steep"),
        before
    );

    // Just the climbs asked for, next to a line drawn there already.
    draw(&d, &c, "third", &[("Pine", 0.8)]).await;
    let (s, _, body) = send(
        &d.app,
        carry_req(
            Some(&c),
            Some(ORIGIN),
            "third",
            &picks_json("wall", Some(&["local:right-face"])),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        json(&body)["carried"],
        serde_json::json!(["local:right-face"])
    );
    let names: Vec<String> = saved_lines(&d, "third").into_iter().map(|l| l.0).collect();
    assert_eq!(names, ["Pine", "Right Face"]);

    // Confirming a hand-carried guess makes it count, like any guess.
    let (s, _, body) = send(
        &d.app,
        confirm_req(
            Some(&c),
            Some(ORIGIN),
            "steep",
            r#"{"climbs": ["local:left-crack"]}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        origins_of(&d, &c, "steep").await["local:left-crack"].0,
        "newest"
    );
}

#[tokio::test]
async fn carrying_by_spots_is_refused_without_an_editor_good_spots_or_lines() {
    let d = desk_server_photos(true, false, &[("wall", 7), ("steep", 99), ("blank", 33)]);
    let perry = signed_in(&d.app, PERRY).await;
    let friend = signed_in(&d.app, FRIEND).await;
    crag_admin_of(&d.server, "new@example.com", &[]);
    let new = signed_in(&d.app, "new@example.com").await;
    draw(&d, &perry, "wall", &[("Left Crack", 0.3)]).await;
    let ok = picks_json("wall", None);
    let go = |cookie: Option<&str>, origin: Option<&str>, id: &str, body: &str| {
        let r = carry_req(cookie, origin, id, body);
        let app = d.app.clone();
        async move {
            let (s, _, b) = send(&app, r).await;
            (
                s,
                json(&b)["error"].as_str().unwrap_or_default().to_string(),
            )
        }
    };

    assert_eq!(
        go(None, Some(ORIGIN), "steep", &ok).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        go(Some(&friend), Some(ORIGIN), "steep", &ok).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        go(Some(&perry), None, "steep", &ok).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        go(Some(&perry), Some("https://evil.example"), "steep", &ok)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    // A crag admin only carries within their crags (these photos have no area).
    let (s, e) = go(Some(&new), Some(ORIGIN), "steep", &ok).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");

    for (body, why) in [
        ("", "body"),
        ("{}", "body"),
        (r#"{"from": "wall"}"#, "body"),
        (&picks_json("steep", None) as &str, "another photo"),
        (&picks_json("blank", None), "no lines to carry"),
        (
            &picks_json("wall", Some(&["local:pine"])),
            "no line for local:pine",
        ),
    ] {
        let (s, e) = go(Some(&perry), Some(ORIGIN), "steep", body).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {e}");
        assert!(e.contains(why), "{body}: {e}");
    }
    assert_eq!(
        go(Some(&perry), Some(ORIGIN), "nope", &ok).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        go(
            Some(&perry),
            Some(ORIGIN),
            "steep",
            &picks_json("nope", None)
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    // Spots that can't give a view change, each with its reason.
    let spots = |pairs: &[([f64; 2], [f64; 2])]| {
        serde_json::json!({"from": "wall", "picks": pairs.iter()
            .map(|(a, b)| serde_json::json!({"from": a, "to": b})).collect::<Vec<_>>()})
        .to_string()
    };
    let corners = [[0.1, 0.1], [0.9, 0.15], [0.85, 0.9], [0.15, 0.85]];
    let same: Vec<([f64; 2], [f64; 2])> = corners.iter().map(|&q| (q, q)).collect();
    let mirrored: Vec<([f64; 2], [f64; 2])> =
        corners.iter().map(|&q| (q, [1.0 - q[0], q[1]])).collect();
    let bunched: Vec<([f64; 2], [f64; 2])> = [[0.1, 0.1], [0.12, 0.1], [0.12, 0.12], [0.1, 0.12]]
        .iter()
        .map(|&q| (q, q))
        .collect();
    let mut off = same.clone();
    off[0].1 = [1.5, 0.2];
    for (pairs, why) in [
        (&same[..3], "at least 4"),
        (&bunched[..], "spread the spots out"),
        (&mirrored[..], "flip or fold"),
        (&off[..], "on its photo"),
    ] {
        let (s, e) = go(Some(&perry), Some(ORIGIN), "steep", &spots(pairs)).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{e}");
        assert!(e.contains(why), "{why}: {e}");
    }
    // Nothing was written by any of them.
    assert!(lines_if_any(&d, "steep").is_none());

    // Nor onto a held-out test photo (the gold set), however good the spots.
    let (_, _, body) = send(
        &d.app,
        get("/desk/api/photos/steep/annotation", Some(&perry)),
    )
    .await;
    let mut sc = json(&body)["sidecar"].clone();
    sc["photo"]["role"] = "test".into();
    let mut req = desk_put(Some(&perry), Some(ORIGIN), sc.to_string());
    *req.uri_mut() = "/desk/api/photos/steep/annotation".parse().unwrap();
    let (s, _, body) = send(&d.app, req).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, e) = go(Some(&perry), Some(ORIGIN), "steep", &ok).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{e}");
    assert!(e.contains("test photo"), "{e}");
    let left = saved_lines(&d, "steep");
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn a_line_moved_on_the_desk_follows_onto_matching_photos_and_leaves_the_rest() {
    // "wall" and "twin" show the same rock; "other" doesn't.
    let (d, _) = suggest_server_over(true, &[("wall", 7), ("twin", 7), ("other", 99)]);
    let crag = signed_in(&d.app, CRAG).await;
    let refs = |d: &Desk| d.server.index.read().unwrap().references.len();
    draw(
        &d,
        &crag,
        "wall",
        &[("Left Crack", 0.3), ("Right Face", 0.6)],
    )
    .await;
    wait_until("wall in the index", || refs(&d) == 1).await;
    // Drawing Left Crack on "twin" already redraws it on "wall" (simplified to two points).
    draw(&d, &crag, "twin", &[("Left Crack", 0.3), ("Pine", 0.7)]).await;
    wait_until("wall's Left Crack redrawn from twin", || {
        saved_lines(&d, "wall")[0].1.len() == 2
    })
    .await;
    draw(&d, &crag, "other", &[("Left Crack", 0.2)]).await;
    wait_until("three references", || refs(&d) == 3).await;

    // Move Left Crack on "wall"; Right Face is saved again unchanged.
    draw(
        &d,
        &crag,
        "wall",
        &[("Left Crack", 0.5), ("Right Face", 0.6)],
    )
    .await;
    wait_until("twin's Left Crack to follow", || {
        saved_lines(&d, "twin")[0].1[0][0] > 0.45
    })
    .await;
    let twin = saved_lines(&d, "twin");
    let left = &twin[0].1;
    assert!(
        (left[0][0] - 0.5).abs() < 0.02 && (left[0][1] - 0.9).abs() < 0.02,
        "{left:?}"
    );
    assert_eq!(
        twin[1].1,
        vec![[0.7, 0.9], [0.7 + 0.05, 0.5], [0.7 + 0.1, 0.1]],
        "Pine untouched"
    );
    // The photo that doesn't match keeps its own line, and nothing is flagged.
    assert_eq!(
        saved_lines(&d, "other")[0].1,
        vec![[0.2, 0.9], [0.2 + 0.05, 0.5], [0.2 + 0.1, 0.1]]
    );
    let (_, _, body) = send(&d.app, get("/web/reports", Some(&crag))).await;
    assert_eq!(json(&body)["reports"], serde_json::json!([]));
    // The edited photo keeps exactly what was drawn on it.
    assert_eq!(
        saved_lines(&d, "wall")[0].1,
        vec![[0.5, 0.9], [0.5 + 0.05, 0.5], [0.5 + 0.1, 0.1]]
    );
}

#[tokio::test]
async fn a_crag_admin_reviews_reports_for_their_crags_only() {
    use climbid_engine_topo::pack::testing as pk;
    let (d, _) = suggest_server_full(true, &[("wall", 7)], true);
    crag_admin_of(&d.server, EAST, &[pk::PARK]);
    crag_admin_of(&d.server, "new@example.com", &[]);
    let east = signed_in(&d.app, EAST).await;
    let new = signed_in(&d.app, "new@example.com").await;
    let friend = signed_in(&d.app, FRIEND).await;
    let perry = signed_in(&d.app, PERRY).await;
    let file = |fs: Vec<(&'static str, &'static str)>| {
        let mut all = vec![
            ("request_id", "3f9c2a7e61b04d0c"),
            ("status", "match"),
            ("what", "wrong_lines"),
        ];
        all.extend(fs);
        all
    };
    let mut ids = std::collections::BTreeMap::new();
    for (what, fs) in [
        ("their wall", file(vec![("area_uuid", pk::FLATIRON)])),
        (
            "another crag",
            file(vec![
                ("area_uuid", pk::WEST_BLUFF),
                ("climbs", pk::PEDESTAL_CLIMB),
            ]),
        ),
        (
            "a climb on their crag",
            file(vec![("climbs", pk::PEDESTAL_CLIMB)]),
        ),
        (
            "taken at their wall",
            file(vec![("lat", "43.41372"), ("lng", "-89.71205")]),
        ),
        ("nowhere known", file(vec![])),
    ] {
        let (s, _, body) = send(&d.app, report_req(Some(&friend), Some(ORIGIN), None, &fs)).await;
        assert_eq!(s, StatusCode::CREATED, "{what}: {body}");
        ids.insert(what, json(&body)["id"].as_str().unwrap().to_string());
    }
    let listed = |body: &str| -> Vec<String> {
        let mut v: Vec<String> = json(body)["reports"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect();
        v.sort();
        v
    };
    let mut theirs: Vec<String> = ["their wall", "a climb on their crag", "taken at their wall"]
        .iter()
        .map(|w| ids[w].clone())
        .collect();
    theirs.sort();
    let (s, _, body) = send(&d.app, get("/web/reports", Some(&east))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(listed(&body), theirs);
    let (_, _, body) = send(&d.app, get("/web/reports", Some(&perry))).await;
    assert_eq!(listed(&body).len(), 5, "super admins see every report");
    let (_, _, body) = send(&d.app, get("/web/reports", Some(&new))).await;
    assert_eq!(listed(&body), Vec::<String>::new());

    let resolve = |cookie: &str, id: &str| {
        admin_req(
            "PUT",
            &format!("/web/reports/{id}"),
            Some(cookie),
            Some(ORIGIN),
            Some(serde_json::json!({ "resolved": true })),
        )
    };
    // Outside their crags, or nowhere known: not theirs to close or look at.
    for what in ["another crag", "nowhere known"] {
        let (s, _, _) = send(&d.app, resolve(&east, &ids[what])).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{what}");
        let (s, _, _) = send(
            &d.app,
            get(&format!("/web/reports/{}/photo", ids[what]), Some(&east)),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{what}");
    }
    let (_, _, body) = send(&d.app, get("/web/reports", Some(&perry))).await;
    assert_eq!(listed(&body).len(), 5, "still open");
    // Their own they close; it has no photo.
    let (s, _, _) = send(&d.app, resolve(&east, &ids["their wall"])).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = send(
        &d.app,
        get(
            &format!("/web/reports/{}/photo", ids["their wall"]),
            Some(&east),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = send(&d.app, resolve(&east, "0123456789abcdef")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Perry closes the rest.
    let (s, _, _) = send(&d.app, resolve(&perry, &ids["another crag"])).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, _, body) = send(&d.app, get("/web/reports?all=true", Some(&east))).await;
    assert_eq!(
        listed(&body),
        theirs,
        "resolved ones too, still only theirs"
    );
}

#[tokio::test]
async fn only_the_lines_a_climber_changed_are_redrawn_on_other_photos() {
    // The climber's photo shows the same rock as "wall".
    let (d, _) = suggest_server_over(true, &[("wall", 7)]);
    let crag = signed_in(&d.app, CRAG).await;
    let friend = signed_in(&d.app, FRIEND).await;
    draw(
        &d,
        &crag,
        "wall",
        &[("Left Crack", 0.3), ("Right Face", 0.6)],
    )
    .await;
    wait_until("wall in the index", || {
        d.server.index.read().unwrap().references.len() == 1
    })
    .await;

    // Identify drew both climbs on the climber's photo, Right Face a little off.
    // The climber fixed Left Crack only and sent both.
    let both = r#"[
        {"climb_uuid": "local:left-crack", "climb_name": "Left Crack",
         "points": [[0.5, 0.9], [0.55, 0.5], [0.6, 0.1]]},
        {"climb_uuid": "local:right-face", "climb_name": "Right Face",
         "points": [[0.7, 0.9], [0.75, 0.5], [0.8, 0.1]]}]"#;
    let (s, _, body) = send(
        &d.app,
        suggest_req_with(
            &friend,
            ORIGIN,
            "friend0009",
            true,
            both,
            7,
            &[
                ("edited", "local:left-crack,local:not-on-the-photo"),
                // Claims for a guess and a climb not on the photo don't count.
                (
                    "methods",
                    r#"{"local:left-crack": "snapped", "local:right-face": "hand",
                        "local:not-on-the-photo": "named_by_order"}"#,
                ),
            ],
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    // The review list says which lines the climber changed, and how.
    let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
    assert_eq!(
        json(&body)["suggestions"][0]["edited"],
        serde_json::json!(["local:left-crack"])
    );
    assert_eq!(
        json(&body)["suggestions"][0]["methods"],
        serde_json::json!({"local:left-crack": "snapped", "local:right-face": "hand"}),
        "kept while it waits; a climb not on the photo is dropped"
    );
    // Nothing recorded on the photo before approval.
    let methods = |photo: &str| -> Vec<(String, Option<String>, String)> {
        let mut v: Vec<_> = d
            .server
            .desk()
            .unwrap()
            .store()
            .origins_of_photo(photo)
            .unwrap()
            .into_iter()
            .map(|o| (o.climb_uuid, o.method, o.kind))
            .collect();
        v.sort();
        v
    };
    let left = methods(&id);
    assert!(left.is_empty(), "{left:?}");

    let approve = format!("/web/suggestions/{id}/approve");
    let (s, _, body) = send(
        &d.app,
        admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    wait_until("wall's Left Crack to follow the fix", || {
        saved_lines(&d, "wall")[0].1[0][0] > 0.45
    })
    .await;
    // Let every background job finish, then check no wrong spread of Right Face landed.
    climbid_engine_server::testing::settled(&d.server).await;
    let wall = saved_lines(&d, "wall");
    assert_eq!(
        wall.iter().find(|l| l.0 == "Right Face").unwrap().1,
        vec![[0.6, 0.9], [0.6 + 0.05, 0.5], [0.6 + 0.1, 0.1]],
        "Identify's untouched guess must not overwrite the wall's own line"
    );
    // The new reference keeps both lines as sent.
    assert_eq!(saved_lines(&d, &id).len(), 2);

    // How each line was made: the climber's fix as they said, Identify's
    // guess as a guess (whatever the page claimed), the wall's Left Crack
    // carried by the matcher, and its own Right Face still by hand.
    let s = |x: &str| x.to_string();
    assert_eq!(
        methods(&id),
        [
            (s("local:left-crack"), Some(s("snapped")), s("suggested")),
            (s("local:right-face"), Some(s("guess")), s("identify")),
        ]
    );
    let wall = methods("wall");
    assert!(
        wall.contains(&(s("local:left-crack"), Some(s("carried")), s("redrawn"))),
        "{wall:?}"
    );
    assert!(
        wall.contains(&(s("local:right-face"), Some(s("hand")), s("drawn"))),
        "{wall:?}"
    );
}
