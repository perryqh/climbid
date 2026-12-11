//! Pages and assets, and every route off when the web app is off.

use super::*;

#[tokio::test]
async fn every_web_route_is_404_when_the_web_app_is_off() {
    let app = build(Opts {
        web: false,
        ..Default::default()
    });
    for path in [
        "/",
        "/web/landing.css",
        "/web/landing.js",
        "/web/pedestal-buttress.webp",
        APP_HOME,
        "/identify",
        "/web/app.css",
        "/web/common.js",
        "/web/index.js",
        "/web/identify.js",
        "/history",
        "/web/history.js",
        "/web/store.js",
        "/sends",
        "/web/sends.js",
        "/web/share.js",
        "/web/autoshoot.js",
        "/reports",
        "/web/reports.js",
        "/web/reports",
        "/capture",
        "/web/capture.js",
        "/web/sensors.js",
        "/web/pretend.js",
        "/web/extract-worker.js",
        "/web/phone.js",
        "/web/offline.js",
        "/web/photo-check.js",
        "/sw.js",
        "/manifest.webmanifest",
        "/web/icon-192.png",
        "/web/icon-512.png",
        "/web/config",
        "/web/me",
        "/web/admin/areas",
        "/web/digest",
        "/digest/off?t=abc",
    ] {
        let (s, _, _) = send(&app, get(path, None)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
    }
    let (s, _, _) = send(&app, sign_in_req(PERRY, Some(ORIGIN))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // The API itself is unaffected.
    let (s, _, _) = send(&app, get("/v1/health", None)).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn pages_carry_security_headers() {
    let app = server();
    for path in ["/", APP_HOME, "/identify", "/history", "/sends", "/capture"] {
        let (s, h, body) = send(&app, get(path, None)).await;
        assert_eq!(s, StatusCode::OK, "{path}");
        assert!(body.contains("ClimbID"), "{path}");
        assert_eq!(h[header::CONTENT_TYPE], "text/html; charset=utf-8");
        let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(csp.contains("default-src 'self'"));
        assert!(csp.contains("frame-ancestors 'none'"));
        // WebAssembly may compile (the extraction module), and nothing else off-site.
        assert!(csp.contains(
            "script-src 'self' 'wasm-unsafe-eval' https://accounts.google.com/gsi/client;"
        ));
        assert!(!csp.contains("unsafe-inline"), "no inline script or style");
        // The capture page plays back a voice clip it just recorded.
        assert!(csp.contains("media-src 'self' blob:;"));
        assert_eq!(h[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(h["x-content-type-options"], "nosniff");
        assert_eq!(h[header::REFERRER_POLICY], "same-origin");
        assert_eq!(h["cross-origin-opener-policy"], "same-origin-allow-popups");
    }
}
