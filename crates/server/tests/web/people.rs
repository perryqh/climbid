//! People (super admins)

use super::*;

#[tokio::test]
async fn only_super_admins_see_the_people_list() {
    let app = server();
    let (s, h, body) = send(&app, get("/admin", None)).await;
    assert_eq!(s, StatusCode::OK, "the page itself is static: {body}");
    assert!(
        h[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("default-src 'self'")
    );
    let (s, _, _) = send(&app, get("/web/admin/users", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    for who in [CRAG, FRIEND] {
        let c = signed_in(&app, who).await;
        let (s, _, _) = send(&app, get("/web/admin/users", Some(&c))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{who}");
    }
    let perry = signed_in(&app, PERRY).await;
    let (s, h, body) = send(&app, get("/web/admin/users", Some(&perry))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(h[header::CACHE_CONTROL], "no-store");
    assert_eq!(json(&body)["me"], PERRY);
    assert_eq!(
        roles(&body),
        vec![
            (PERRY.into(), "super_admin".into()),
            (CRAG.into(), "crag_admin".into()),
            (FRIEND.into(), "regular".into()),
        ]
    );
}

#[tokio::test]
async fn only_super_admins_change_roles_and_only_from_our_origin() {
    let app = server();
    let perry = signed_in(&app, PERRY).await;
    let crag = signed_in(&app, CRAG).await;
    let friend = signed_in(&app, FRIEND).await;
    let promote = || Some(serde_json::json!({ "role": "super_admin" }));
    let path = "/web/admin/users/friend%40example.com";
    let cases = [
        (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
        (Some(friend.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
        (Some(crag.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
        (Some(perry.as_str()), Some(EVIL), StatusCode::FORBIDDEN),
        (Some(perry.as_str()), None, StatusCode::FORBIDDEN),
    ];
    for (cookie, origin, want) in cases {
        let (s, _, body) = send(&app, admin_req("PUT", path, cookie, origin, promote())).await;
        assert_eq!(s, want, "{cookie:?} {origin:?}: {body}");
        let (s, _, body) = send(&app, admin_req("DELETE", path, cookie, origin, None)).await;
        assert_eq!(s, want, "delete {cookie:?} {origin:?}: {body}");
    }
    // Nothing changed: friend is still regular.
    let (_, _, body) = send(&app, get("/web/me", Some(&friend))).await;
    assert_eq!(json(&body)["role"], "regular");

    // Perry makes friend a crag admin; it counts on friend's next request.
    let (s, _, body) = send(
        &app,
        admin_req(
            "PUT",
            path,
            Some(&perry),
            Some(ORIGIN),
            Some(serde_json::json!({ "role": "crag_admin" })),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        json(&body),
        serde_json::json!({ "email": FRIEND, "role": "crag_admin" })
    );
    let (_, _, body) = send(&app, get("/web/me", Some(&friend))).await;
    assert_eq!(json(&body)["editor"], true);

    // A role that doesn't exist, or no body.
    let (s, _, _) = send(
        &app,
        admin_req(
            "PUT",
            path,
            Some(&perry),
            Some(ORIGIN),
            Some(serde_json::json!({ "role": "owner" })),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = send(
        &app,
        admin_req("PUT", path, Some(&perry), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_super_admin_invites_and_removes_people() {
    let app = server();
    let perry = signed_in(&app, PERRY).await;
    let (s, _, _) = send(&app, sign_in_req("new@example.com", Some(ORIGIN))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "not invited yet");
    let path = "/web/admin/users/New%40Example.com";
    let (s, _, body) = send(
        &app,
        admin_req(
            "PUT",
            path,
            Some(&perry),
            Some(ORIGIN),
            Some(serde_json::json!({ "role": "regular" })),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let new = signed_in(&app, "new@example.com").await;
    let (s, _, _) = send(
        &app,
        admin_req("DELETE", path, Some(&perry), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = send(&app, get("/web/me", Some(&new))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "signed out at once");
    let (s, _, _) = send(
        &app,
        admin_req("DELETE", path, Some(&perry), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = send(
        &app,
        admin_req(
            "PUT",
            "/web/admin/users/not-an-email",
            Some(&perry),
            Some(ORIGIN),
            Some(serde_json::json!({ "role": "regular" })),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_last_super_admin_cant_step_down() {
    let app = server();
    let perry = signed_in(&app, PERRY).await;
    let me = "/web/admin/users/perry%40example.com";
    let (s, _, body) = send(
        &app,
        admin_req(
            "PUT",
            me,
            Some(&perry),
            Some(ORIGIN),
            Some(serde_json::json!({ "role": "regular" })),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    let (s, _, _) = send(
        &app,
        admin_req("DELETE", me, Some(&perry), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (_, _, body) = send(&app, get("/web/me", Some(&perry))).await;
    assert_eq!(json(&body)["role"], "super_admin");
}
