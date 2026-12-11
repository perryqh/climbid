//! Landing page

use super::*;

#[tokio::test]
async fn landing_is_at_the_root_and_the_app_at_app_home() {
    let app = server();
    let (s, _, landing) = send(&app, get("/", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(landing.contains("Point your phone at the rock. See every climb."));
    assert!(
        !landing.contains("Android"),
        "the web app is the product now"
    );
    assert!(
        !landing.contains("google-button"),
        "no sign-in on the landing page"
    );
    let (s, _, home) = send(&app, get(APP_HOME, None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(home.contains(r#"<div id="google-button">"#));
    // Identify works on the home page itself: one tap to the camera.
    assert!(home.contains(r#"<label class="button primary" for="camera">"#));
    assert!(home.contains(r#"<script src="/web/identify.js" defer></script>"#));
    // A trailing slash is not a second copy of either page.
    let (s, _, _) = send(&app, get("/app/", None)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn landing_offers_open_climbid_to_a_signed_in_visitor() {
    // Every Sign in button is one the signed-in copy replaces.
    assert_eq!(LANDING_HTML.matches(">Sign in</a>").count(), 3);
    assert_eq!(LANDING_HTML.matches(SIGN_IN_LINK).count(), 3);
    let app = server();
    let (_, h, out) = send(&app, get("/", None)).await;
    assert_eq!(out.matches(">Sign in</a>").count(), 3);
    assert!(!out.contains("Open ClimbID"));
    assert_eq!(h.get(header::VARY).unwrap(), "Cookie");
    assert!(
        h.get(header::CACHE_CONTROL)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("private")
    );
    // A cookie that is no one's session is a stranger.
    let (_, _, out) = send(&app, get("/", Some("climbid_session=nope"))).await;
    assert!(out.contains(">Sign in</a>") && !out.contains("Open ClimbID"));
    let c = signed_in(&app, FRIEND).await;
    let (s, _, out) = send(&app, get("/", Some(&c))).await;
    assert_eq!(s, StatusCode::OK);
    assert!(!out.contains(">Sign in</a>"), "signed in: no Sign in left");
    assert_eq!(out.matches(SIGNED_IN_LINK).count(), 3);
}

#[tokio::test]
async fn landing_links_and_loads_only_things_we_serve() {
    let app = server();
    let mut paths = vec![];
    for attr in ["href=\"/", "src=\"/"] {
        for rest in LANDING_HTML.split(attr).skip(1) {
            paths.push(format!("/{}", &rest[..rest.find('"').unwrap()]));
        }
    }
    for p in [APP_HOME, "/web/landing.css", "/web/landing.js"] {
        assert!(paths.iter().any(|x| x == p), "landing should use {p}");
    }
    for p in &paths {
        let (s, _, _) = send(&app, get(p, None)).await;
        assert_eq!(s, StatusCode::OK, "{p}");
    }
    // Nothing off-site: the only URL is the SVG namespace in the favicon.
    let off_site = LANDING_HTML
        .replace("http://www.w3.org/2000/svg", "")
        .contains("http");
    assert!(
        !off_site,
        "the landing page loads or links something off-site"
    );
}

#[tokio::test]
async fn assets_have_their_types() {
    let app = server();
    for (path, ty) in [
        ("/web/landing.css", "text/css"),
        ("/web/landing.js", "text/javascript"),
        ("/web/pedestal-buttress.webp", "image/webp"),
        ("/web/app.css", "text/css"),
        ("/web/common.js", "text/javascript"),
        ("/web/index.js", "text/javascript"),
        ("/web/identify.js", "text/javascript"),
        ("/web/reference.js", "text/javascript"),
        ("/web/lines.js", "text/javascript"),
        ("/web/lines-glue.js", "text/javascript"),
        ("/web/lines.wasm", "application/wasm"),
        ("/web/trace-worker.js", "text/javascript"),
        ("/web/extract-worker.js", "text/javascript"),
        ("/web/phone.js", "text/javascript"),
        ("/web/offline.js", "text/javascript"),
        ("/web/photo-check.js", "text/javascript"),
        ("/sw.js", "text/javascript"),
        ("/manifest.webmanifest", "application/manifest+json"),
        ("/web/icon-192.png", "image/png"),
        ("/web/icon-512.png", "image/png"),
    ] {
        let (s, h, body) = send(&app, get(path, None)).await;
        assert_eq!(s, StatusCode::OK, "{path}");
        assert_eq!(h[header::CONTENT_TYPE], ty, "{path}");
        assert_eq!(h["x-content-type-options"], "nosniff");
        if !ty.starts_with("image/") {
            assert_eq!(h[header::CACHE_CONTROL], "no-cache", "{path}");
        }
        assert!(!body.is_empty(), "empty body");
    }
}

#[tokio::test]
async fn the_route_line_module_is_small_real_wasm_with_matching_glue() {
    // The module and its glue are checked in (scripts/build_lines_wasm.sh; CI
    // rebuilds them and fails on a difference). Small, so pages that only handle
    // lines never pay for the extraction model. The desk's rock tracing (issue
    // 165) took it from about 75 KB to about 100 KB.
    assert_eq!(&LINES_WASM[..4], b"\0asm");
    // Rock pieces (issue 183), Follow tracing (issue 165), the climb catalogue
    // (issue 181, with serde_json), the save checks (issue 182), Carry by picks
    // (issue 184) and the EXIF reader (issue 185) live here too: about 480 KB,
    // still a small fraction of the 6 MB extraction module.
    assert!(LINES_WASM.len() < 500_000, "{} bytes", LINES_WASM.len());
    assert!(LINES_GLUE_JS.starts_with("let climbidLinesWasm = (function(exports) {"));
    assert!(LINES_GLUE_JS.contains("exports.editable = editable;"));
    // The share image's layout (issue 145) is in the same module.
    assert!(LINES_GLUE_JS.contains("exports.ShareScene = ShareScene;"));
    // So is the desk's rock tracing (issue 165).
    assert!(LINES_GLUE_JS.contains("exports.EdgeMap = EdgeMap;"));
    // So are the desk's rock pieces (issue 183).
    assert!(LINES_GLUE_JS.contains("exports.RockPieces = RockPieces;"));
    // And the climb catalogue and distances (issue 181), which Field Mode and
    // Coverage load before their own scripts.
    assert!(LINES_GLUE_JS.contains("exports.Catalog = Catalog;"));
    assert!(LINES_GLUE_JS.contains("exports.metres = metres;"));
    // And the desk's save checks (issue 182).
    assert!(LINES_GLUE_JS.contains("exports.Checker = Checker;"));
    // And Carry by picks, which the desk runs to show where lines will land
    // before sending the spots (issue 184), with the server's spot limits.
    assert!(LINES_GLUE_JS.contains("exports.CarryPicks = CarryPicks;"));
    assert!(LINES_GLUE_JS.contains("exports.carry_min_picks = carry_min_picks;"));
    assert!(LINES_GLUE_JS.contains("exports.carry_max_picks = carry_max_picks;"));
    // And the server's EXIF reader, for a library photo's place and time
    // (issue 185), on every page that takes one.
    assert!(LINES_GLUE_JS.contains("exports.exif = exif;"));
    for html in [INDEX_HTML, IDENTIFY_HTML, CAPTURE_HTML] {
        assert!(html.contains(r#"<script src="/web/sensors.js" defer>"#));
        assert!(html.contains(r#"<script src="/web/lines.js" defer>"#));
    }
    for html in [CAPTURE_HTML, COVERAGE_HTML] {
        let lines = html.find("/web/lines.js").expect("loads lines.js");
        assert!(
            lines
                < html
                    .find("/web/capture.js")
                    .or(html.find("/web/coverage.js"))
                    .unwrap()
        );
    }
    // The loader fetches the glue and the module from where the server serves them.
    // (beside lines.js itself: /web/ here, the desk's own copy on the desk).
    assert!(LINES_JS.contains(r#"new URL("lines-glue.js", HERE)"#));
    assert!(LINES_JS.contains(r#"new URL("lines.wasm", HERE)"#));
    let (s, _, body) = send(&server(), get("/web/lines.wasm", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.starts_with("\0asm"));
    // Pages may compile it.
    let (_, h, _) = send(&server(), get("/identify", None)).await;
    let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(csp.contains("'wasm-unsafe-eval'"), "{csp}");
}

#[tokio::test]
async fn config_gives_the_client_id_and_nothing_secret() {
    let (s, _, body) = send(&server(), get("/web/config", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        json(&body),
        serde_json::json!({
            "google_client_id": CLIENT_ID,
            "email_sign_in": false,
            "staging": false,
        })
    );
}

#[tokio::test]
async fn the_landing_page_says_staging_only_on_a_staging_copy() {
    let real = desk_server_with(true, true);
    let (s, _, body) = send(&real.app, get("/", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("<html lang=\"en\">"), "unmarked");
    assert!(!body.contains("Staging"));
    let d = staged(desk_server_with(true, true));
    let (s, _, body) = send(&d.app, get("/", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        body.contains("<html lang=\"en\" class=\"staging\">"),
        "marked"
    );
    assert!(body.contains("<title>Staging · ClimbID"), "titled");
    let (_, _, css) = send(&d.app, get("/web/landing.css", None)).await;
    assert!(
        css.contains(".staging header .logo::after"),
        "the badge is drawn"
    );
}

#[tokio::test]
async fn config_says_when_the_server_is_a_staging_copy() {
    let d = staged(desk_server_with(true, true));
    let (s, _, body) = send(&d.app, get("/web/config", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(json(&body)["staging"], true);
}
