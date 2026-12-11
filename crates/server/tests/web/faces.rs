//! Faces: annotate the key photo once, carry to the angles

use super::*;

fn face_req(cookie: &str, method: &str, path: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn faces_group_a_key_and_its_angles_and_refuse_bad_changes() {
    let d = desk_server_photos(
        true,
        false,
        &[("key", 7), ("left", 7), ("gold", 7), ("k2", 9)],
    );
    let c = signed_in(&d.app, PERRY).await;
    // No faces yet.
    assert_eq!(faces_listed(&d, &c).await, serde_json::json!([]));

    let (s, _, body) = send(
        &d.app,
        face_req(
            &c,
            "POST",
            "/desk/api/faces",
            r#"{"key_photo": "key", "name": "Gill's Nose"}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let f = json(&body);
    assert_eq!(f["id"], "face-key");
    assert_eq!(f["name"], "Gill's Nose");
    assert_eq!(f["angles"], serde_json::json!([]));
    // Creating it again (a retry) is the same face.
    let (s, _, body) = send(
        &d.app,
        face_req(&c, "POST", "/desk/api/faces", r#"{"key_photo": "key"}"#),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(faces_listed(&d, &c).await.as_array().unwrap().len(), 1);

    // Refusals: unknown photo, unknown field, too long a name, a test photo.
    for (body, want) in [
        (r#"{"key_photo": "nope"}"#, StatusCode::NOT_FOUND),
        (
            r#"{"key_photo": "k2", "colour": "red"}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            &format!(r#"{{"key_photo": "k2", "name": "{}"}}"#, "x".repeat(81))[..],
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let (s, _, b) = send(&d.app, face_req(&c, "POST", "/desk/api/faces", body)).await;
        assert_eq!(s, want, "{body}: {b}");
    }
    let (_, _, body) = send(&d.app, get("/desk/api/photos/gold/annotation", Some(&c))).await;
    let mut sc = json(&body)["sidecar"].clone();
    sc["photo"]["role"] = "test".into();
    let mut req = desk_put(Some(&c), Some(ORIGIN), sc.to_string());
    *req.uri_mut() = "/desk/api/photos/gold/annotation".parse().unwrap();
    let (s, _, body) = send(&d.app, req).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, _, body) = send(
        &d.app,
        face_req(
            &c,
            "POST",
            "/desk/api/faces/face-key/angles",
            r#"{"photo": "gold"}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("test photo"), "{body}");

    // Angles: never the key itself; adding twice is one angle.
    for _ in 0..2 {
        let (s, _, body) = send(
            &d.app,
            face_req(
                &c,
                "POST",
                "/desk/api/faces/face-key/angles",
                r#"{"photo": "left"}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
    }
    let (s, _, body) = send(
        &d.app,
        face_req(
            &c,
            "POST",
            "/desk/api/faces/face-key/angles",
            r#"{"photo": "key"}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    let (s, _, _) = send(
        &d.app,
        face_req(
            &c,
            "POST",
            "/desk/api/faces/nope/angles",
            r#"{"photo": "left"}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let f = &faces_listed(&d, &c).await[0];
    assert_eq!(f["angles"].as_array().unwrap().len(), 1);

    // A key can't be another face's key too.
    send(
        &d.app,
        face_req(&c, "POST", "/desk/api/faces", r#"{"key_photo": "k2"}"#),
    )
    .await;
    let (s, _, body) = send(
        &d.app,
        face_req(
            &c,
            "PUT",
            "/desk/api/faces/face-key",
            r#"{"key_photo": "k2"}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    // Rename, and swap the key: the old key becomes an angle.
    let (s, _, body) = send(
        &d.app,
        face_req(
            &c,
            "PUT",
            "/desk/api/faces/face-key",
            r#"{"name": "Gill's Nose, east", "key_photo": "left"}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let f = json(&body);
    assert_eq!(f["name"], "Gill's Nose, east");
    assert_eq!(f["key_photo"], "left");
    assert_eq!(f["angles"][0]["photo"], "key");

    // Regular climbers can't see or change faces; nor can a request from elsewhere.
    let friend = signed_in(&d.app, FRIEND).await;
    let (s, _, _) = send(&d.app, get("/desk/api/faces", Some(&friend))).await;
    assert!(s.is_client_error(), "{s}");
    let mut evil = face_req(&c, "DELETE", "/desk/api/faces/face-key", "");
    evil.headers_mut()
        .insert(header::ORIGIN, HeaderValue::from_static(EVIL));
    let (s, _, _) = send(&d.app, evil).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Taking an angle out, then deleting the face: the photos stay.
    let (s, _, body) = send(
        &d.app,
        face_req(&c, "DELETE", "/desk/api/faces/face-key/angles/key", ""),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["removed"], true);
    let (s, _, body) = send(
        &d.app,
        face_req(&c, "DELETE", "/desk/api/faces/face-key", ""),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["deleted"], true);
    let (s, _, _) = send(
        &d.app,
        face_req(&c, "DELETE", "/desk/api/faces/face-key", ""),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(d.server.desk().unwrap().has_photo("left"));
}

#[tokio::test]
async fn a_keys_lines_carry_to_its_angles_and_hand_fixes_stay_pinned() {
    use climbid_engine_server::faces::recarry;
    // "left" and "right" show the key's rock; "other" shows another rock.
    let d = desk_server_photos(
        true,
        false,
        &[("key", 7), ("left", 7), ("right", 7), ("other", 55)],
    );
    let c = signed_in(&d.app, PERRY).await;
    let st = d.server.clone();
    send(
        &d.app,
        face_req(&c, "POST", "/desk/api/faces", r#"{"key_photo": "key"}"#),
    )
    .await;
    // Angles taken before the key is drawn: nothing to carry yet.
    for p in ["left", "other"] {
        let (s, _, body) = send(
            &d.app,
            face_req(
                &c,
                "POST",
                "/desk/api/faces/face-key/angles",
                &format!(r#"{{"photo": "{p}"}}"#),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
    }
    assert_eq!(
        recarry(st.clone(), "face-key".into(), None, false).await,
        Vec::new()
    );
    assert!(lines_if_any(&d, "left").is_none());

    // Drawing the key fills the angles in, as guesses from the key.
    draw(&d, &c, "key", &[("Left Crack", 0.3), ("Right Face", 0.6)]).await;
    wait_until("left carried", || {
        lines_if_any(&d, "left").is_some_and(|l| l.len() == 2)
    })
    .await;
    // Same rock, same lines (carried lines come back simplified: ends kept).
    for ((n, carried), (m, drawn)) in saved_lines(&d, "left").iter().zip(saved_lines(&d, "key")) {
        assert_eq!(n, &m);
        for (a, b) in [
            (carried[0], drawn[0]),
            (*carried.last().unwrap(), *drawn.last().unwrap()),
        ] {
            assert!(
                (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01,
                "{n}: {a:?} vs {b:?}"
            );
        }
    }
    let o = origins_of(&d, &c, "left").await;
    assert_eq!(o["local:left-crack"].1, "guess");
    assert_eq!(o["local:left-crack"].2, "key");
    // The other rock can't take them: listed to draw by hand.
    let other = angle_row(&d, &c, "face-key", "other").await;
    assert_eq!(
        names(&other["to_draw"]),
        vec!["local:left-crack", "local:right-face"]
    );
    assert!(lines_if_any(&d, "other").is_none_or(|l| l.is_empty()));
    let left = angle_row(&d, &c, "face-key", "left").await;
    assert_eq!(
        names(&left["carried"]),
        vec!["local:left-crack", "local:right-face"]
    );
    assert_eq!(left["to_draw"], serde_json::json!([]));

    // "All look right" on the angle: checked, and nothing spreads from it.
    let (s, _, body) = send(
        &d.app,
        confirm_req(
            Some(&c),
            Some(ORIGIN),
            "left",
            r#"{"climbs": ["local:left-crack", "local:right-face"]}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let left = angle_row(&d, &c, "face-key", "left").await;
    assert_eq!(
        names(&left["checked"]),
        vec!["local:left-crack", "local:right-face"]
    );

    // A hand fix on the angle is pinned: it stays there and doesn't reach the key.
    let key_before = saved_lines(&d, "key");
    draw(&d, &c, "left", &[("Left Crack", 0.32), ("Right Face", 0.6)]).await;
    climbid_engine_server::testing::settled(&st).await;
    assert_eq!(
        saved_lines(&d, "key"),
        key_before,
        "an angle fix stays on the angle"
    );
    let left = angle_row(&d, &c, "face-key", "left").await;
    assert!(
        names(&left["pinned"]).contains(&"local:left-crack".to_string()),
        "{left}"
    );

    // The key changes: Left Crack moves, Pine is added. The pinned line stays,
    // Pine arrives, and Right Face (checked, unchanged on the key) is untouched.
    draw(
        &d,
        &c,
        "key",
        &[("Left Crack", 0.28), ("Right Face", 0.6), ("Pine", 0.8)],
    )
    .await;
    wait_until("pine carried", || {
        saved_lines(&d, "left").iter().any(|(n, _)| n == "Pine")
    })
    .await;
    let left_lines = saved_lines(&d, "left");
    let lc = left_lines.iter().find(|(n, _)| n == "Left Crack").unwrap();
    assert!((lc.1[0][0] - 0.32).abs() < 1e-9, "pinned: {lc:?}");
    // Another angle added now gets everything from the key.
    send(
        &d.app,
        face_req(
            &c,
            "POST",
            "/desk/api/faces/face-key/angles",
            r#"{"photo": "right"}"#,
        ),
    )
    .await;
    wait_until("right carried", || {
        lines_if_any(&d, "right").is_some_and(|l| l.len() == 3)
    })
    .await;

    // A climb taken off the key comes off the angles, unless pinned there.
    draw(&d, &c, "key", &[("Left Crack", 0.28), ("Right Face", 0.6)]).await;
    wait_until("pine gone from right", || {
        !saved_lines(&d, "right").iter().any(|(n, _)| n == "Pine")
    })
    .await;
    wait_until("pine gone from left", || {
        !saved_lines(&d, "left").iter().any(|(n, _)| n == "Pine")
    })
    .await;

    // Replace drawn: the key's line wins over the hand fix.
    let got = recarry(st.clone(), "face-key".into(), None, true).await;
    let left_got = got.iter().find(|r| r.photo == "left").unwrap();
    assert!(left_got.pinned.is_empty(), "{left_got:?}");
    assert!(left_got.carried.contains(&"local:left-crack".to_string()));
    let lc = saved_lines(&d, "left")
        .into_iter()
        .find(|(n, _)| n == "Left Crack")
        .unwrap();
    assert!((lc.1[0][0] - 0.28).abs() < 1e-6, "{lc:?}");
}

#[tokio::test]
async fn spreading_from_other_photos_leaves_face_angles_to_their_key() {
    // "wall" isn't in any face; "angle" is an angle of "key"'s face. All one rock.
    let d = desk_server_photos(true, false, &[("key", 7), ("angle", 7), ("wall", 7)]);
    let c = signed_in(&d.app, PERRY).await;
    send(
        &d.app,
        face_req(&c, "POST", "/desk/api/faces", r#"{"key_photo": "key"}"#),
    )
    .await;
    draw(&d, &c, "key", &[("Left Crack", 0.3)]).await;
    send(
        &d.app,
        face_req(
            &c,
            "POST",
            "/desk/api/faces/face-key/angles",
            r#"{"photo": "angle"}"#,
        ),
    )
    .await;
    wait_until("angle carried", || lines_if_any(&d, "angle").is_some()).await;
    draw(&d, &c, "wall", &[("Left Crack", 0.3)]).await;
    climbid_engine_server::testing::settled(&d.server).await;
    let before = saved_lines(&d, "angle");
    // Moving Left Crack on "wall" spreads to the key (newest wins, as before) ...
    draw(&d, &c, "wall", &[("Left Crack", 0.35)]).await;
    wait_until("key follows wall", || {
        (saved_lines(&d, "key")[0].1[0][0] - 0.35).abs() < 1e-6
    })
    .await;
    // ... and the angle follows its key, as a guess to check, not the wall directly.
    wait_until("angle follows key", || {
        (saved_lines(&d, "angle")[0].1[0][0] - 0.35).abs() < 1e-6
    })
    .await;
    assert_ne!(saved_lines(&d, "angle"), before);
    assert_eq!(
        origins_of(&d, &c, "angle").await["local:left-crack"].2,
        "key"
    );
}
