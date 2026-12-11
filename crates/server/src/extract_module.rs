//! The browser's `XFeat` extraction module (`crates/extract-wasm`), served so the
//! identify page can extract features on the phone (issue 151).
//!
//! The release build builds it in (see `build.rs`); a build without it has no
//! module, `/web/me` never turns phone features on, and the page uploads photos.
//!
//! Both files live under `/web/extract/<version>/`, where the version is a hash
//! of the module, so they are cached for a year and a new module is a new URL.
//! The module is about 17 MB, so it is built in already gzipped (about 6 MB) and
//! sent as is with `Content-Encoding: gzip`: compressing it on every request
//! would cost the small server a second of CPU each time.

use crate::serve::Server;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use std::sync::Arc;

/// The JS glue `wasm-bindgen --target web` writes.
pub const JS_FILE: &str = "climbid_engine_extract_wasm.js";
/// The module itself, as the glue names it.
pub const WASM_FILE: &str = "climbid_engine_extract_wasm_bg.wasm";

/// One build of the module.
#[derive(Debug, Clone, Copy)]
pub struct ExtractModule {
    /// 16 hex digits of the module's hash (`scripts/build_extract_wasm.sh`).
    pub version: &'static str,
    /// The JS glue, an ES module.
    pub js: &'static [u8],
    /// The `.wasm`, gzipped.
    pub wasm_gz: &'static [u8],
}

impl ExtractModule {
    /// The module this binary was built with, if any.
    #[must_use]
    pub fn built_in() -> Option<Self> {
        include!(concat!(env!("OUT_DIR"), "/extract_module.rs"))
    }

    /// Where the page imports the glue from.
    #[must_use]
    pub fn js_path(&self) -> String {
        format!("/web/extract/{}/{JS_FILE}", self.version)
    }

    /// Where the page fetches the module from.
    #[must_use]
    pub fn wasm_path(&self) -> String {
        format!("/web/extract/{}/{WASM_FILE}", self.version)
    }
}

pub fn routes() -> Router<Arc<Server>> {
    Router::new().route("/web/extract/{version}/{file}", get(serve_file))
}

/// A year, and never revalidated: the URL changes when the module does.
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

async fn serve_file(
    State(st): State<Arc<Server>>,
    Path((version, file)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let Some(m) = st.extract.filter(|m| m.version == version) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if crate::web::web(&st).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut r = match file.as_str() {
        JS_FILE => {
            let mut r = m.js.into_response();
            r.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/javascript"),
            );
            r
        }
        WASM_FILE => {
            if !accepts_gzip(&headers) {
                // Every browser accepts gzip; anything else can upload the photo.
                return StatusCode::NOT_ACCEPTABLE.into_response();
            }
            let mut r = m.wasm_gz.into_response();
            let h = r.headers_mut();
            // application/wasm lets the browser compile while it downloads.
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/wasm"),
            );
            h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            r
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(IMMUTABLE));
    h.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    r
}

/// Whether `Accept-Encoding` takes gzip (and doesn't refuse it with `q=0`).
fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|item| {
            let mut parts = item.split(';').map(str::trim);
            let coding = parts.next().unwrap_or_default();
            let refused = parts.any(|p| {
                p.strip_prefix("q=")
                    .and_then(|q| q.parse::<f32>().ok())
                    .is_some_and(|q| q <= 0.0)
            });
            (coding.eq_ignore_ascii_case("gzip") || coding == "*") && !refused
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(v: &str) -> HeaderMap {
        let mut m = HeaderMap::new();
        m.insert(header::ACCEPT_ENCODING, HeaderValue::from_str(v).unwrap());
        m
    }

    #[test]
    fn reads_accept_encoding() {
        for yes in [
            "gzip",
            "gzip, deflate, br, zstd",
            "br;q=1.0, GZIP;q=0.5",
            "*",
            "identity, *;q=0.1",
        ] {
            assert!(accepts_gzip(&h(yes)), "{yes}");
        }
        for no in [
            "",
            "br",
            "identity",
            "gzip;q=0",
            "br, gzip; q=0.0",
            "x-gzip-ish",
        ] {
            assert!(!accepts_gzip(&h(no)), "{no}");
        }
        assert!(!accepts_gzip(&HeaderMap::new()));
    }

    #[test]
    fn paths_carry_the_version() {
        let m = ExtractModule {
            version: "0123456789abcdef",
            js: b"",
            wasm_gz: b"",
        };
        assert_eq!(
            m.js_path(),
            "/web/extract/0123456789abcdef/climbid_engine_extract_wasm.js"
        );
        assert_eq!(
            m.wasm_path(),
            "/web/extract/0123456789abcdef/climbid_engine_extract_wasm_bg.wasm"
        );
    }
}
