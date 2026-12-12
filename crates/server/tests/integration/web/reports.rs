//! "This is wrong" reports

use super::*;

#[tokio::test]
async fn anyone_signed_in_can_report_and_only_editors_review() {
    let app = server();
    let friend = signed_in(&app, FRIEND).await;
    let crag = signed_in(&app, CRAG).await;
    // Signed out, or from another site: refused.
    let (s, _, _) = send(&app, report_req(None, Some(ORIGIN), None, REPORT)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, _) = send(&app, report_req(Some(&friend), Some(EVIL), None, REPORT)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, body) = send(&app, report_req(Some(&friend), Some(ORIGIN), None, REPORT)).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = json(&body)["id"].as_str().unwrap().to_string();
    assert_eq!(json(&body)["photo_kept"], false);

    // A regular climber can't read reports.
    let (s, _, _) = send(&app, get("/web/reports", Some(&friend))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = send(&app, get("/reports", Some(&crag))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, h, body) = send(&app, get("/web/reports", Some(&crag))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h[header::CACHE_CONTROL], "no-store");
    let r = &json(&body)["reports"][0];
    assert_eq!(r["id"], id.as_str());
    assert_eq!(r["reporter"], FRIEND);
    assert_eq!(r["what"], "wrong_wall");
    assert_eq!(r["climbs"][1]["climb_uuid"], "local:new-one");
    assert_eq!(r["has_photo"], false);

    // Resolving: editors only, from our origin.
    let path = format!("/web/reports/{id}");
    let done = serde_json::json!({"resolved": true});
    let (s, _, _) = send(
        &app,
        admin_req(
            "PUT",
            &path,
            Some(&friend),
            Some(ORIGIN),
            Some(done.clone()),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = send(
        &app,
        admin_req("PUT", &path, Some(&crag), Some(EVIL), Some(done.clone())),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = send(
        &app,
        admin_req("PUT", &path, Some(&crag), Some(ORIGIN), Some(done.clone())),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = send(
        &app,
        admin_req(
            "PUT",
            "/web/reports/nope",
            Some(&crag),
            Some(ORIGIN),
            Some(done),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, _, body) = send(&app, get("/web/reports", Some(&crag))).await;
    assert_eq!(json(&body)["reports"], serde_json::json!([]));
    let (_, _, body) = send(&app, get("/web/reports?all=true", Some(&crag))).await;
    assert_eq!(json(&body)["reports"][0]["resolved_by"], CRAG);
}

#[tokio::test]
async fn reports_refuse_bad_fields() {
    let app = server();
    let friend = signed_in(&app, FRIEND).await;
    for (k, v) in [
        ("what", "rude"),
        ("status", "maybe"),
        ("request_id", "../../x"),
        ("area_uuid", "<b>"),
        ("lat", "123"),
    ] {
        let mut fs: Vec<(&str, &str)> = REPORT.iter().filter(|(n, _)| *n != k).copied().collect();
        fs.push((k, v));
        let (s, _, body) = send(&app, report_req(Some(&friend), Some(ORIGIN), None, &fs)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{k}={v}: {body}");
    }
}

#[tokio::test]
async fn a_reports_photo_is_kept_only_when_the_climber_shares_it() {
    let dir = tempfile::tempdir().unwrap();
    let app = build(Opts {
        keep_dir: Some(dir.path().to_path_buf()),
        ..Default::default()
    });
    let friend = signed_in(&app, FRIEND).await;
    let crag = signed_in(&app, CRAG).await;
    let photo = jpeg(7);
    // Sent without the tick: dropped.
    let (s, _, body) = send(
        &app,
        report_req(Some(&friend), Some(ORIGIN), Some(&photo), REPORT),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body)["photo_kept"], false);
    let kept_dir = dir.path().join("reports");
    assert!(!kept_dir.exists() || std::fs::read_dir(&kept_dir).unwrap().count() == 0);
    let id = json(&body)["id"].as_str().unwrap().to_string();
    let (s, _, _) = send(&app, get(&format!("/web/reports/{id}/photo"), Some(&crag))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // With it: kept, and only editors see it.
    let mut fs = REPORT.to_vec();
    fs.push(("share_photo", "true"));
    let (s, _, body) = send(
        &app,
        report_req(Some(&friend), Some(ORIGIN), Some(&photo), &fs),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body)["photo_kept"], true);
    let id = json(&body)["id"].as_str().unwrap().to_string();
    let path = format!("/web/reports/{id}/photo");
    let (s, _, _) = send(&app, get(&path, Some(&friend))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let res = app.clone().oneshot(get(&path, Some(&crag))).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "image/jpeg");
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], &photo[..]);

    // A shared "photo" that isn't a JPEG is refused, and nothing is stored.
    let (s, _, _) = send(
        &app,
        report_req(Some(&friend), Some(ORIGIN), Some(b"not a jpeg"), &fs),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(std::fs::read_dir(&kept_dir).unwrap().count(), 1);
}

#[tokio::test]
async fn a_report_goes_in_without_its_photo_when_the_disk_is_nearly_full() {
    let dir = tempfile::tempdir().unwrap();
    let app = build(Opts {
        keep_dir: Some(dir.path().into()),
        storage: Some(low_disk()),
        ..Default::default()
    });
    let friend = signed_in(&app, FRIEND).await;
    let crag = signed_in(&app, CRAG).await;
    let mut fs = REPORT.to_vec();
    fs.push(("share_photo", "true"));
    let (s, _, body) = send(
        &app,
        report_req(Some(&friend), Some(ORIGIN), Some(&jpeg(7)), &fs),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body)["photo_kept"], false);
    let kept_dir = dir.path().join("reports");
    assert!(!kept_dir.exists() || std::fs::read_dir(&kept_dir).unwrap().count() == 0);
    // The report itself is there for the crag admin.
    let (_, _, body) = send(&app, get("/web/reports", Some(&crag))).await;
    let reports = json(&body)["reports"].as_array().unwrap().clone();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["has_photo"], false);
    assert_eq!(reports[0]["note"], "It's the Pedestal");
}
