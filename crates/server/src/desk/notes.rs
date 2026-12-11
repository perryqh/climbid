//! Notes and voice clips on a photo.

use super::{ApiError, Scope, Shared, crags};
use anyhow::Result;
use axum::Extension;
use axum::Json;
use axum::extract::{Path as UrlPath, Query, State as AxState};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use climbid_engine_topo::store::VoiceInfo;
use serde::{Deserialize, Serialize};

/// The longest note, in characters: a few sentences about the rock.
pub const MAX_NOTE_CHARS: usize = 1000;
/// The biggest voice clip. A minute of speech is ~250 KB as Opus (Chrome) and
/// ~500 KB as AAC (Safari).
pub const MAX_VOICE_BYTES: usize = 1536 * 1024;
/// The longest voice clip, in ms. The capture page stops recording at 60 s.
pub const MAX_VOICE_MS: i64 = 120_000;
/// The kinds of audio browsers record (MediaRecorder): Chrome and Firefox
/// record `WebM` or Ogg Opus, Safari MP4 (AAC).
const VOICE_TYPES: &[&str] = &["audio/webm", "audio/ogg", "audio/mp4"];

/// Trims a note and tidies its line breaks; None when nothing is left.
fn clean_note(raw: &str) -> Result<Option<String>, String> {
    let lines: Vec<String> = raw
        .replace("\r\n", "\n")
        .split('\n')
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    let note = lines.join("\n").trim().to_string();
    if note.is_empty() {
        return Ok(None);
    }
    if note.chars().count() > MAX_NOTE_CHARS {
        return Err(format!("a note has at most {MAX_NOTE_CHARS} characters"));
    }
    if note.chars().any(|c| c.is_control() && c != '\n') {
        return Err("a note can't have control characters".into());
    }
    Ok(Some(note))
}

/// The audio's kind from its first bytes, if it's one browsers record.
fn voice_type(audio: &[u8]) -> Option<&'static str> {
    if audio.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        Some("audio/webm")
    } else if audio.starts_with(b"OggS") {
        Some("audio/ogg")
    } else if audio.len() > 8 && &audio[4..8] == b"ftyp" {
        Some("audio/mp4")
    } else {
        None
    }
}

#[derive(Deserialize)]
struct NoteIn {
    /// The new note; empty or missing clears it.
    #[serde(default)]
    note: Option<String>,
}

#[derive(Serialize)]
pub(super) struct NoteOut {
    id: String,
    note: Option<String>,
    voice: Option<VoiceInfo>,
}

/// Sets what a photo shows in words, typed at the crag (the capture page) or
/// on the desk, or clears it. Lines and matching are untouched.
pub(super) async fn put_note(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<Json<NoteOut>, ApiError> {
    let input: NoteIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    let note = clean_note(input.note.as_deref().unwrap_or("")).map_err(ApiError::unprocessable)?;
    let _w = st.lock_writes();
    st.entry_in(&id, &crags(scope))?;
    let mut notes = st
        .notes
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    st.store
        .set_note(&id, note.as_deref())
        .map_err(ApiError::internal)?;
    let n = notes.entry(id.clone()).or_default();
    n.text.clone_from(&note);
    let voice = n.voice.clone();
    if n.is_empty() {
        notes.remove(&id);
    }
    Ok(Json(NoteOut { id, note, voice }))
}

#[derive(Deserialize)]
pub(super) struct VoiceQuery {
    /// The clip's length in ms, as the recorder measured it.
    #[serde(default)]
    ms: Option<i64>,
}

/// Keeps a voice clip about the photo, replacing any earlier one. The body is
/// the audio as recorded, with its `Content-Type`.
pub(super) async fn put_voice(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<VoiceQuery>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<NoteOut>, ApiError> {
    if body.len() > MAX_VOICE_BYTES {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("a voice clip is at most {} KB", MAX_VOICE_BYTES / 1024),
        ));
    }
    let said = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map_or_default(|v| v.trim().to_ascii_lowercase());
    let mime = voice_type(&body).ok_or_else(|| {
        ApiError::unprocessable(
            "a voice clip must be WebM, Ogg or MP4 audio, as browsers record it",
        )
    })?;
    // The bytes decide; the header only has to agree on being audio.
    if !said.is_empty()
        && !said.starts_with("audio/")
        && said != "video/webm"
        && said != "video/mp4"
    {
        return Err(ApiError::unprocessable(format!(
            "Content-Type {said} isn't audio; send one of {VOICE_TYPES:?}"
        )));
    }
    let ms = q.ms.unwrap_or(0);
    if !(0..=MAX_VOICE_MS).contains(&ms) {
        return Err(ApiError::unprocessable(format!(
            "ms must be between 0 and {MAX_VOICE_MS}"
        )));
    }
    let st2 = st.clone();
    let out = tokio::task::spawn_blocking(move || -> Result<NoteOut, ApiError> {
        let st = st2;
        let _w = st.lock_writes();
        st.entry_in(&id, &crags(scope))?;
        let mut notes = st
            .notes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let voice = st
            .store
            .set_voice(&id, Some((mime, ms, &body)))
            .map_err(ApiError::internal)?;
        let n = notes.entry(id.clone()).or_default();
        n.voice.clone_from(&voice);
        Ok(NoteOut {
            note: n.text.clone(),
            id,
            voice,
        })
    })
    .await
    .map_err(ApiError::internal)??;
    Ok(Json(out))
}

/// Plays a photo's voice clip.
pub(super) async fn get_voice(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Response, ApiError> {
    st.entry_in(&id, &crags(scope))?;
    let st2 = st.clone();
    let id2 = id.clone();
    let clip = tokio::task::spawn_blocking(move || st2.store.voice(&id2))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
    let (mime, bytes) =
        clip.ok_or_else(|| ApiError::not_found(format!("{id} has no voice clip")))?;
    let mime = VOICE_TYPES
        .iter()
        .find(|t| **t == mime)
        .copied()
        .unwrap_or("application/octet-stream");
    Ok((
        [(header::CONTENT_TYPE, HeaderValue::from_static(mime))],
        bytes,
    )
        .into_response())
}

/// Removes a photo's voice clip; its typed note stays.
pub(super) async fn delete_voice(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<NoteOut>, ApiError> {
    let _w = st.lock_writes();
    st.entry_in(&id, &crags(scope))?;
    let mut notes = st
        .notes
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    st.store.set_voice(&id, None).map_err(ApiError::internal)?;
    let note = notes.get(&id).and_then(|n| n.text.clone());
    match notes.get_mut(&id) {
        Some(n) if n.text.is_some() => n.voice = None,
        _ => {
            notes.remove(&id);
        }
    }
    Ok(Json(NoteOut {
        id,
        note,
        voice: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::State;
    use crate::desk::test_fixtures::{call, fixture};
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn note_body(n: &str) -> Option<String> {
        Some(serde_json::json!({ "note": n }).to_string())
    }

    /// A raw request (a voice clip), answering status, content type and body.
    async fn send_bytes(
        app: &Router,
        method: &str,
        uri: &str,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> (StatusCode, Option<String>, Vec<u8>) {
        let mut b = Request::builder().method(method).uri(uri);
        if let Some(t) = content_type {
            b = b.header(header::CONTENT_TYPE, t);
        }
        let res = app
            .clone()
            .oneshot(b.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let ct = res
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        (status, ct, bytes)
    }

    /// The first bytes of a `WebM` file (EBML header), then some "audio".
    fn webm(n: usize) -> Vec<u8> {
        let mut v = vec![0x1A, 0x45, 0xDF, 0xA3];
        v.resize(n.max(4), 7);
        v
    }

    #[tokio::test]
    async fn notes_are_tidied_checked_kept_and_cleared() {
        let f = fixture();
        let long = "x".repeat(MAX_NOTE_CHARS + 1);
        for body in [
            note_body(&long),
            note_body("bad\u{7}bell"),
            Some("{not json".into()),
            Some(r#"{"note": 7}"#.into()),
        ] {
            let (s, _) = call(&f.app, "PUT", "/api/photos/flat_1/note", body.clone()).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
        }
        assert!(
            crate::testing::db::db(&f.annotations)
                .notes()
                .unwrap()
                .is_empty(),
            "nothing written"
        );
        let (s, _) = call(&f.app, "PUT", "/api/photos/nope/note", note_body("A")).await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        let exact = "é".repeat(MAX_NOTE_CHARS);
        let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/note", note_body(&exact)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        // Spaces tidied within each line; line breaks kept; ends trimmed.
        let (s, out) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/note",
            note_body("  big  roof,\tleft of\r\nthe gully \n\n"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            out,
            serde_json::json!({ "id": "flat_1", "note": "big roof, left of\nthe gully", "voice": null })
        );
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["note"], "big roof, left of\nthe gully");
        assert_eq!(list[0]["voice"], serde_json::Value::Null);
        // Kept in the database: a restarted desk still shows it.
        let again = State::load(&f.state.folder().root.clone(), &f.annotations, None).unwrap();
        assert_eq!(
            again.note("flat_1").text.as_deref(),
            Some("big roof, left of\nthe gully")
        );
        // Blank, or no note at all, clears it.
        for body in [note_body("  \n "), Some("{}".into())] {
            let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/note", body).await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(out["note"], serde_json::Value::Null);
        }
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["note"], serde_json::Value::Null);
        assert!(
            crate::testing::db::db(&f.annotations)
                .notes()
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn voice_clips_are_kept_played_replaced_and_removed() {
        let f = fixture();
        let uri = "/api/photos/flat_1/voice";
        let (s, _, _) = send_bytes(&f.app, "GET", uri, None, vec![]).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "no clip yet");

        // Refused: not audio, the header says not audio, too long, too big, no such photo.
        let refused = [
            (
                uri.to_string(),
                Some("audio/webm"),
                b"<html>not audio</html>".to_vec(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                uri.to_string(),
                Some("text/html"),
                webm(100),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                format!("{uri}?ms={}", MAX_VOICE_MS + 1),
                Some("audio/webm"),
                webm(100),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                format!("{uri}?ms=-1"),
                Some("audio/webm"),
                webm(100),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                uri.to_string(),
                Some("audio/webm"),
                webm(MAX_VOICE_BYTES + 1),
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            (
                "/api/photos/nope/voice".to_string(),
                Some("audio/webm"),
                webm(100),
                StatusCode::NOT_FOUND,
            ),
        ];
        for (u, t, body, want) in refused {
            let (s, _, out) = send_bytes(&f.app, "PUT", &u, t, body).await;
            assert_eq!(s, want, "{u} {t:?} {}", String::from_utf8_lossy(&out));
        }
        assert!(
            crate::testing::db::db(&f.annotations)
                .notes()
                .unwrap()
                .is_empty(),
            "nothing written"
        );

        // Chrome's recording: WebM with codecs in the type.
        let clip = webm(2000);
        let (s, _, out) = send_bytes(
            &f.app,
            "PUT",
            &format!("{uri}?ms=4200"),
            Some("audio/webm;codecs=opus"),
            clip.clone(),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&out));
        let out: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(out["voice"]["mime"], "audio/webm");
        assert_eq!(out["voice"]["duration_ms"], 4200);
        assert_eq!(out["voice"]["bytes"], 2000);
        let (s, ct, body) = send_bytes(&f.app, "GET", uri, None, vec![]).await;
        assert_eq!((s, ct.as_deref()), (StatusCode::OK, Some("audio/webm")));
        assert_eq!(body, clip);
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["voice"]["duration_ms"], 4200);

        // A typed note beside it; then Safari's MP4 replaces the clip, the note stays.
        call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/note",
            note_body("the arete"),
        )
        .await;
        let mut mp4 = vec![0, 0, 0, 0x18];
        mp4.extend_from_slice(b"ftypM4A ");
        mp4.resize(300, 1);
        let (s, _, out) = send_bytes(
            &f.app,
            "PUT",
            &format!("{uri}?ms=900"),
            Some("audio/mp4"),
            mp4.clone(),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let out: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(out["note"], "the arete");
        assert_eq!(out["voice"]["mime"], "audio/mp4");
        let (_, ct, body) = send_bytes(&f.app, "GET", uri, None, vec![]).await;
        assert_eq!((ct.as_deref(), body), (Some("audio/mp4"), mp4));
        // Ogg from Firefox; the bytes decide its type, not the header.
        let mut ogg = b"OggS".to_vec();
        ogg.resize(50, 0);
        let (s, _, out) = send_bytes(&f.app, "PUT", uri, Some("video/webm"), ogg).await;
        assert_eq!(s, StatusCode::OK);
        let out: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(out["voice"]["mime"], "audio/ogg");
        assert_eq!(out["voice"]["duration_ms"], 0, "no length sent");

        // Removing the clip keeps the typed note.
        let (s, out) = call(&f.app, "DELETE", uri, None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            out,
            serde_json::json!({ "id": "flat_1", "note": "the arete", "voice": null })
        );
        let (s, _, _) = send_bytes(&f.app, "GET", uri, None, vec![]).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["voice"], serde_json::Value::Null);
        assert_eq!(list[0]["note"], "the arete");
        // A clip alone, then removed, leaves nothing behind.
        call(&f.app, "PUT", "/api/photos/flat_1/note", note_body("")).await;
        send_bytes(&f.app, "PUT", uri, Some("audio/webm"), webm(10)).await;
        call(&f.app, "DELETE", uri, None).await;
        assert!(
            crate::testing::db::db(&f.annotations)
                .notes()
                .unwrap()
                .is_empty()
        );
        assert!(f.state.notes.read().unwrap().is_empty());
    }
}
