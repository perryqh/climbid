//! Installable, and opens with no signal

use super::*;

/// The quoted paths in the service worker's `name = [ ... ];` list.
fn sw_list(name: &str) -> Vec<String> {
    let start = SW_JS.find(&format!("const {name} = [")).expect(name);
    let body = &SW_JS[start..start + SW_JS[start..].find("];").unwrap()];
    body.split('"')
        .skip(1)
        .step_by(2)
        .map(String::from)
        .collect()
}

fn png_size(png: &[u8]) -> (u32, u32) {
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let n = |i: usize| u32::from_be_bytes(png[i..i + 4].try_into().unwrap());
    (n(16), n(20))
}

#[tokio::test]
async fn the_app_is_installable() {
    let app = server();
    let (s, _, body) = send(&app, get("/manifest.webmanifest", None)).await;
    assert_eq!(s, StatusCode::OK);
    let m = json(&body);
    assert_eq!(m["name"], "ClimbID");
    assert_eq!(m["start_url"], APP_HOME);
    assert_eq!(m["scope"], "/");
    assert_eq!(m["display"], "standalone");
    let mut sizes = vec![];
    for icon in m["icons"].as_array().unwrap() {
        let src = icon["src"].as_str().unwrap();
        let (s, h, _) = send(&app, get(src, None)).await;
        assert_eq!(s, StatusCode::OK, "{src}");
        assert_eq!(h[header::CONTENT_TYPE], "image/png");
        let png = if src.ends_with("192.png") {
            ICON_192
        } else {
            ICON_512
        };
        let (w, ht) = png_size(png);
        assert_eq!(icon["sizes"], format!("{w}x{ht}"), "{src}");
        sizes.push(w);
    }
    assert!(sizes.contains(&192) && sizes.contains(&512));
    for html in [LANDING_HTML, INDEX_HTML, IDENTIFY_HTML, CAPTURE_HTML] {
        assert!(html.contains(r#"<link rel="manifest" href="/manifest.webmanifest">"#));
    }
    assert!(COMMON_JS.contains(r#"navigator.serviceWorker.register("/sw.js")"#));
}

#[tokio::test]
async fn the_service_worker_keeps_the_pages_and_nothing_private_or_written() {
    let app = server();
    let (s, h, _) = send(&app, get("/sw.js", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        h[header::CACHE_CONTROL],
        "no-cache",
        "a fixed worker reaches phones"
    );
    let shell = sw_list("SHELL");
    for page in [APP_HOME, "/identify", "/history", "/sends", "/capture"] {
        assert!(shell.iter().any(|p| p == page), "{page}");
    }
    // The worker that reads features on the phone too: a photo taken with no
    // signal can still be read, and its features wait for signal.
    assert!(PHONE_JS.contains(r#"new Worker("/web/extract-worker.js")"#));
    assert!(shell.iter().any(|p| p == "/web/extract-worker.js"));
    // Every file the pages load is kept, and every kept path exists.
    for html in [
        INDEX_HTML,
        IDENTIFY_HTML,
        HISTORY_HTML,
        SENDS_HTML,
        CAPTURE_HTML,
    ] {
        for part in html.split("=\"/").skip(1) {
            let path = format!("/{}", &part[..part.find('"').unwrap()]);
            if path.starts_with("/web/") || path.ends_with(".webmanifest") {
                assert!(shell.contains(&path), "not kept offline: {path}");
            }
        }
    }
    for path in &shell {
        let (s, _, _) = send(&app, get(path, None)).await;
        assert_eq!(s, StatusCode::OK, "{path}");
    }
    // The suggest page, kept only for a signed-in browser: fetched without
    // following the sign-in redirect, and never a redirected page.
    let mut want = vec!["/suggest/".to_string()];
    want.extend(
        climbid_engine_server::desk::DESK_SCRIPTS
            .iter()
            .map(|(name, _)| format!("/suggest/desk/{name}")),
    );
    want.push("/suggest/desk.css".into());
    assert_eq!(sw_list("SIGNED_IN"), want);
    assert!(SW_JS.contains(r#"redirect: "manual""#));
    assert!(SW_JS.contains("res.ok && !res.redirected"));
    // Answers kept: who is signed in, the climb lists, and coverage (Field
    // Mode's to-do list with no signal). Never photos, the identify API,
    // uploads or the desk's photos.
    assert_eq!(
        sw_list("DATA"),
        [
            "/web/me",
            "/desk/api/climbs/all",
            "/suggest/api/climbs/all",
            "/web/coverage"
        ]
    );
    // Each one is forgotten on sign-out (store.js).
    for path in sw_list("DATA") {
        assert!(
            STORE_JS.contains(&format!("\"{path}\"")),
            "not cleared on sign-out: {path}"
        );
    }
    assert!(SW_JS.contains(r#"if (req.method !== "GET") return;"#));
    // The one write: capture photos the page queued, sent from the
    // Background Sync handler at the end, never cached.
    let (gets, sync) = SW_JS
        .split_once("// ---- Capture photos, uploaded in the background ----")
        .expect("the capture sync section");
    assert!(sync.contains(r#"self.addEventListener("sync""#));
    assert!(!sync.contains("caches."), "uploads are never cached");
    for never in [
        "/v1/",
        "/web/identify\"",
        "/web/captures",
        "/web/reports",
        "/desk/api/photos",
    ] {
        assert!(!gets.contains(never), "{never}");
    }
    for never in [
        "/v1/",
        "/web/identify\"",
        "/web/reports",
        "/desk/api/photos",
    ] {
        assert!(!sync.contains(never), "{never}");
    }
}
