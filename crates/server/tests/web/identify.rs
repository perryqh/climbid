//! Web identify

use super::*;

#[tokio::test]
async fn web_identify_finds_the_wall_and_its_lines() {
    let app = build(Opts {
        references: true,
        ..Default::default()
    });
    let c = signed_in(&app, FRIEND).await; // identify needs no editor
    let fix = near();
    let (s, _, body) = send(
        &app,
        identify_req(Some(&c), Some(ORIGIN), Some(&jpeg(7)), &fields(&fix)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let v = json(&body);
    assert_fits("IdentifyResponse", &v);
    assert_eq!(v["status"], "match");
    assert_eq!(v["area_uuid"], AREA);
    assert!(
        !v["climbs"].as_array().unwrap().is_empty(),
        "no climbs: {v}"
    );
    assert_eq!(v["photo_kept"], false);
}

/// `photo` with an EXIF APP1 segment holding only a GPS position, the way a
/// phone's camera app writes it.
fn with_exif_gps(photo: &[u8], [lat, lng]: [f64; 2]) -> Vec<u8> {
    let rationals = |v: f64| {
        let v = v.abs();
        let (d, m) = (v.trunc(), (v.fract() * 60.0).trunc());
        let s = ((v * 3600.0 - d * 3600.0 - m * 60.0) * 10_000.0).round() as u32;
        [(d as u32, 1u32), (m as u32, 1), (s, 10_000)]
    };
    let entry = |tag: u16, kind: u16, count: u32, value: [u8; 4]| {
        let mut e = tag.to_be_bytes().to_vec();
        e.extend_from_slice(&kind.to_be_bytes());
        e.extend_from_slice(&count.to_be_bytes());
        e.extend_from_slice(&value);
        e
    };
    let ascii = |c: u8| [c, 0, 0, 0];
    // Big-endian TIFF: IFD0 at 8 (one entry pointing at the GPS IFD at 26), the
    // GPS IFD (four entries), then latitude at 80 and longitude at 104.
    let mut tiff = b"MM\0\x2a\0\0\0\x08".to_vec();
    tiff.extend_from_slice(&1u16.to_be_bytes());
    tiff.extend(entry(0x8825, 4, 1, 26u32.to_be_bytes()));
    tiff.extend_from_slice(&[0; 4]);
    tiff.extend_from_slice(&4u16.to_be_bytes());
    tiff.extend(entry(1, 2, 2, ascii(if lat < 0.0 { b'S' } else { b'N' })));
    tiff.extend(entry(2, 5, 3, 80u32.to_be_bytes()));
    tiff.extend(entry(3, 2, 2, ascii(if lng < 0.0 { b'W' } else { b'E' })));
    tiff.extend(entry(4, 5, 3, 104u32.to_be_bytes()));
    tiff.extend_from_slice(&[0; 4]);
    assert_eq!(tiff.len(), 80);
    for v in [lat, lng] {
        for (n, d) in rationals(v) {
            tiff.extend_from_slice(&n.to_be_bytes());
            tiff.extend_from_slice(&d.to_be_bytes());
        }
    }
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend(tiff);
    let mut out = photo[..2].to_vec();
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
    out.extend(app1);
    out.extend_from_slice(&photo[2..]);
    out
}

/// A photo chosen from the library goes up with its own EXIF and no fix from the
/// browser, because where the phone is now says nothing about where it was taken.
#[tokio::test]
async fn web_identify_uses_a_chosen_photos_own_location() {
    let app = build(Opts {
        references: true,
        ..Default::default()
    });
    let c = signed_in(&app, FRIEND).await;
    let far = [-33.8568, 151.2153]; // nowhere near any reference
    let status = |photo: Vec<u8>, fs: Vec<(&'static str, String)>| {
        let (app, c) = (app.clone(), c.clone());
        async move {
            let fs: Vec<(&str, &str)> = fs.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let (s, _, body) = send(
                &app,
                identify_req(Some(&c), Some(ORIGIN), Some(&photo), &fs),
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{body}");
            let v = json(&body);
            assert_fits("IdentifyResponse", &v);
            assert_eq!(v["photo_kept"], false);
            v["status"].as_str().unwrap().to_string()
        }
    };
    let fix = |at: [f64; 2]| {
        vec![
            ("lat", at[0].to_string()),
            ("lng", at[1].to_string()),
            ("accuracy_m", "10".to_string()),
        ]
    };

    // The wall, taken at the wall, chosen from home: no fix sent, still a match.
    assert_eq!(status(with_exif_gps(&jpeg(7), AT), vec![]).await, "match");
    // Another rock with no location at all: compared against everything.
    assert_eq!(status(jpeg(1234), vec![]).await, "no_match");
    // Another rock whose EXIF says it was taken far away: the server believes
    // the photo, so it says there's no coverage there, not "no match".
    assert_eq!(
        status(with_exif_gps(&jpeg(1234), far), vec![]).await,
        "no_coverage"
    );
    // A fix in the form wins over the EXIF, as the camera flow relies on.
    assert_eq!(
        status(with_exif_gps(&jpeg(1234), far), fix(AT)).await,
        "no_match"
    );
    assert_eq!(
        status(with_exif_gps(&jpeg(1234), AT), fix(far)).await,
        "no_coverage"
    );
}

#[tokio::test]
async fn identify_page_offers_the_camera_and_the_library() {
    let (s, _, html) = send(&server(), get("/identify", None)).await;
    assert_eq!(s, StatusCode::OK);
    let input = |id: &str| {
        let at = html
            .find(&format!("<input id=\"{id}\""))
            .unwrap_or_else(|| panic!("no #{id} input"));
        html[at..at + html[at..].find('>').unwrap()].to_string()
    };
    let (camera, library) = (input("camera"), input("library"));
    // capture="environment" opens the camera and skips the library, which was the bug.
    assert!(camera.contains("capture=\"environment\""), "{camera}");
    assert!(!library.contains("capture"), "{library}");
    for i in [&camera, &library] {
        assert!(
            i.contains("type=\"file\"") && i.contains("accept=\"image/jpeg,image/*\""),
            "{i}"
        );
    }
    assert!(html.contains("for=\"camera\"") && html.contains("for=\"library\""));
    assert!(
        !html.contains("for=\"photo\""),
        "the old single picker is gone"
    );

    // The script wires both, and keeps the browser's fix off a library photo.
    let (_, _, js) = send(&server(), get("/web/identify.js", None)).await;
    assert!(js.contains("[\"camera\", \"library\"]"));
    assert!(js.contains("if (!fromLibrary && fix)"));
    assert!(js.contains("if (!fromLibrary && heading != null)"));
    // With no signal the photo waits on the phone and goes when signal is back.
    assert!(js.contains("await waitingQueue.add(item)"));
    assert!(js.contains("await waitingQueue.start()"));
    assert!(STORE_JS.contains(r#"indexedDB.open("climbid-identify", 3)"#));
    assert!(STORE_JS.contains(r#"window.addEventListener("online", () => this.flush())"#));
    assert!(html.contains(r#"<p id="waiting" class="muted" hidden></p>"#));
    // Originals stay under the server's photo limit, or get shrunk.
    let limit = format!(
        "MAX_ORIGINAL = {} * 1024 * 1024",
        climbid_engine_server::serve::MAX_PHOTO_BYTES >> 20
    );
    assert!(js.contains(&limit), "{limit}");
    // Uploads are shrunk to the size the matcher works at: bigger only costs signal.
    let edge = format!("const MAX_EDGE = {};", climbid_engine_matcher::WORK_SIZE);
    assert!(js.contains(&edge), "{edge}");
    // A library photo's own location survives the shrinking, sent beside it.
    assert!(js.contains("if (fromLibrary && own)"));
}

#[tokio::test]
async fn auto_shoot_share_and_sends_are_served_and_wired_in() {
    let app = server();
    for (path, body) in [
        ("/web/autoshoot.js", AUTOSHOOT_JS),
        ("/web/share.js", SHARE_JS),
        ("/web/sends.js", SENDS_JS),
    ] {
        let (s, h, got) = send(&app, get(path, None)).await;
        assert_eq!(s, StatusCode::OK, "{path}");
        assert_eq!(h[header::CONTENT_TYPE], "text/javascript", "{path}");
        assert_eq!(h[header::CACHE_CONTROL], "no-cache", "{path}");
        assert_eq!(got, body, "{path}");
    }
    // Both identify pages load the share and auto-shoot scripts before
    // identify.js, which uses them, and offer the button only once the
    // script finds a camera.
    for html in [INDEX_HTML, IDENTIFY_HTML] {
        let at = |src: &str| html.find(&format!("<script src=\"{src}\"")).expect(src);
        assert!(at("/web/store.js") < at("/web/share.js"));
        assert!(at("/web/share.js") < at("/web/identify.js"));
        assert!(at("/web/autoshoot.js") < at("/web/identify.js"));
        let button = html
            .split("<button id=\"autoshoot\"")
            .nth(1)
            .expect("auto-shoot button");
        assert!(button[..button.find('>').unwrap()].contains(" hidden"));
        assert!(html.contains("href=\"/sends\""), "a way to the sends");
    }
    assert!(IDENTIFY_JS.contains("autoshoot.available()"));
    assert!(IDENTIFY_JS.contains("onShot: (file) => identify(file, false)"));
    assert!(IDENTIFY_JS.contains("slot.append(shareButton(entry))"));
    assert!(IDENTIFY_JS.contains("addSendToggles(resp,"));
    assert!(HISTORY_HTML.contains("<script src=\"/web/share.js\""));
    // The share image's layout comes from the route-line module (issue 145).
    assert!(SHARE_JS.contains("climbidLines.shareScene("));
    for html in [INDEX_HTML, IDENTIFY_HTML, HISTORY_HTML] {
        assert!(html.contains("<script src=\"/web/lines.js\" defer>"));
    }
    assert!(HISTORY_JS.contains("shareButton(e)") && HISTORY_JS.contains("addSendToggles("));
    for src in ["/web/common.js", "/web/store.js", "/web/sends.js"] {
        assert!(
            SENDS_HTML.contains(&format!("<script src=\"{src}\" defer>")),
            "{src}"
        );
    }
    // Auto-shoot's darkness limit is the one identify.js warns at.
    let dark = IDENTIFY_JS
        .split("const TOO_DARK = ")
        .nth(1)
        .and_then(|r| r.split(';').next())
        .unwrap();
    assert!(AUTOSHOOT_JS.contains(&format!("DARK: {dark},")), "{dark}");
    // The camera isn't turned off for the page by a permissions policy.
    let (_, h, _) = send(&app, get("/identify", None)).await;
    if let Some(p) = h.get("permissions-policy") {
        assert!(!p.to_str().unwrap().contains("camera=()"));
    }
}

#[tokio::test]
async fn web_identify_takes_only_the_cookie_and_the_api_only_the_bearer() {
    let app = build(Opts {
        references: true,
        ..Default::default()
    });
    let c = signed_in(&app, PERRY).await;
    let token = c.trim_start_matches("climbid_session=").to_string();

    // No session at all.
    let (s, _, _) = send(&app, identify_req(None, Some(ORIGIN), Some(&jpeg(7)), &[])).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // The app's API key or a bearer session isn't a web session.
    for bearer in ["app-key", token.as_str()] {
        let (ct, body) = form(Some(&jpeg(7)), &[]);
        let req = Request::post("/web/identify")
            .header(header::CONTENT_TYPE, ct)
            .header(header::ORIGIN, ORIGIN)
            .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
            .body(Body::from(body))
            .unwrap();
        let (s, _, _) = send(&app, req).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }
    // And the API ignores the cookie, so another site can't ride it there.
    let (ct, body) = form(Some(&jpeg(7)), &[]);
    let req = Request::post("/v1/identify")
        .header(header::CONTENT_TYPE, ct)
        .header(header::COOKIE, &c)
        .body(Body::from(body))
        .unwrap();
    let (s, _, _) = send(&app, req).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Nor does a web session's token open the API as a bearer: it takes API keys only.
    let (ct, body) = form(Some(&jpeg(7)), &[]);
    let req = Request::post("/v1/identify")
        .header(header::CONTENT_TYPE, ct)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(body))
        .unwrap();
    let (s, _, _) = send(&app, req).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // The Android app's sign-in route is gone.
    let req = Request::post("/v1/session")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"id_token":"x"}"#))
        .unwrap();
    let (s, _, _) = send(&app, req).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn web_identify_refuses_bad_uploads() {
    type Case = (Option<Vec<u8>>, Vec<(&'static str, &'static str)>);
    let app = build(Opts {
        references: true,
        ..Default::default()
    });
    let c = signed_in(&app, PERRY).await;
    let cases: Vec<Case> = vec![
        (None, vec![]),                                       // no photo
        (Some(b"not a jpeg".to_vec()), vec![]),               // not a JPEG
        (Some(jpeg(7)), vec![("lat", "43.4")]),               // lat without lng
        (Some(jpeg(7)), vec![("lat", "91"), ("lng", "-89")]), // out of range
        (Some(jpeg(7)), vec![("lat", "x"), ("lng", "-89")]),  // not a number
    ];
    for (photo, fs) in cases {
        let (s, _, body) = send(
            &app,
            identify_req(Some(&c), Some(ORIGIN), photo.as_deref(), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{fs:?}: {body}");
        assert_fits("Error", &json(&body));
    }
}

#[tokio::test]
async fn web_identify_never_keeps_the_photo_unless_opted_in() {
    let dir = tempfile::tempdir().unwrap();
    let app = build(Opts {
        references: true,
        keep_dir: Some(dir.path().to_path_buf()),
        ..Default::default()
    });
    let c = signed_in(&app, PERRY).await;
    let fix = near();
    for extra in [
        vec![],
        vec![("keep_photo", "false")],
        vec![("keep_photo", "yes")],
    ] {
        let mut fs = fields(&fix);
        fs.extend(extra);
        let (s, _, body) = send(
            &app,
            identify_req(Some(&c), Some(ORIGIN), Some(&jpeg(7)), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(json(&body)["photo_kept"], false);
    }
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "nothing written without opt-in"
    );
}

#[tokio::test]
async fn web_identify_counts_against_the_account_rate_limit() {
    let app = build(Opts {
        rate_per_hour: Some(1),
        ..Default::default()
    });
    let c = signed_in(&app, PERRY).await;
    // A burst of 10, then busy with a long wait.
    let mut last = (StatusCode::OK, HeaderMap::new(), String::new());
    for _ in 0..11 {
        last = send(
            &app,
            identify_req(Some(&c), Some(ORIGIN), Some(&jpeg(7)), &[]),
        )
        .await;
    }
    assert_eq!(last.0, StatusCode::SERVICE_UNAVAILABLE, "{}", last.2);
    assert!(
        last.1[header::RETRY_AFTER]
            .to_str()
            .unwrap()
            .parse::<u32>()
            .unwrap()
            > 3000
    );
    // A second browser session for the same account shares the bucket.
    let c2 = signed_in(&app, PERRY).await;
    let (s, _, _) = send(
        &app,
        identify_req(Some(&c2), Some(ORIGIN), Some(&jpeg(7)), &[]),
    )
    .await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    // Another account has its own.
    let f = signed_in(&app, FRIEND).await;
    let (s, _, _) = send(
        &app,
        identify_req(Some(&f), Some(ORIGIN), Some(&jpeg(7)), &[]),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
}
