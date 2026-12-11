//! Rock pieces: a reference photo split into pieces by a segmentation model,
//! each with a guess of rock or not, so the desk can build the photo's rock mask
//! from a few taps instead of drawing it.
//!
//! The model (`MobileSAM`) is too heavy for the Droplet. It runs as a nightly batch
//! on GitHub Actions (`scripts/rock_pieces/`, workflow `rock-pieces.yml`), which
//! asks this server for photos that have no pieces yet and sends their pieces
//! back, with a batch key:
//!
//! - `GET  /v1/batch/pieces/todo?model=M`: photos with no pieces from model `M`.
//! - `GET  /v1/batch/photos/{id}/image`: the photo as stored.
//! - `PUT  /v1/batch/pieces/{id}`: the photo's pieces ([`PiecesIn`]).
//!
//! The desk reads them and turns the pieces a person picked into a rock mask,
//! in the browser with `climbid_engine_lines::mask` (issue 183). The server keeps
//! the same code behind a route for other clients:
//!
//! - `GET  /desk/api/photos/{id}/pieces`
//! - `POST /desk/api/photos/{id}/pieces/mask` `{rock: [bool per piece]}`

use crate::desk::{ApiError as DeskError, Scope, State, crags};
use crate::serve::Server;
use axum::Router;
use axum::extract::{Extension, Json, Path as UrlPath, Query, State as AxState};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Limits on what a batch may send for one photo.
pub const MAX_PIECES: usize = 400;
pub const MAX_RINGS_PER_PIECE: usize = 50;
pub const MAX_POINTS: usize = 40_000;
pub const MAX_MODEL_CHARS: usize = 80;

/// The most points a mask made from pieces has.
pub use climbid_engine_lines::mask::MAX_MASK_POINTS;

/// One piece: the outlines of its area, in 0-1 fractions of the upright photo.
/// Rings are combined even-odd, so a ring inside another is a hole.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Piece {
    pub rings: Vec<Vec<[f64; 2]>>,
    /// The model's guess: rock (true) or sky, trees, ground (false).
    pub rock: bool,
}

/// What a batch sends for one photo.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PiecesIn {
    /// Model and settings, e.g. `mobile_sam-amg16-v1`. A new value makes the
    /// batch redo every photo.
    pub model: String,
    /// Size of the upright image the pieces were made on (any scale).
    pub width: u32,
    pub height: u32,
    pub pieces: Vec<Piece>,
}

impl PiecesIn {
    /// Checks the pieces, or says what's wrong.
    pub fn check(&self) -> Result<(), String> {
        let m = self.model.trim();
        if m.is_empty() || m.chars().count() > MAX_MODEL_CHARS {
            return Err(format!("model must be 1 to {MAX_MODEL_CHARS} characters"));
        }
        if self.width == 0 || self.height == 0 || self.width > 20_000 || self.height > 20_000 {
            return Err("width and height must be 1 to 20000".into());
        }
        if self.pieces.is_empty() || self.pieces.len() > MAX_PIECES {
            return Err(format!("send 1 to {MAX_PIECES} pieces"));
        }
        let mut points = 0;
        for (i, p) in self.pieces.iter().enumerate() {
            if p.rings.is_empty() || p.rings.len() > MAX_RINGS_PER_PIECE {
                return Err(format!(
                    "pieces[{i}] needs 1 to {MAX_RINGS_PER_PIECE} rings"
                ));
            }
            for (j, r) in p.rings.iter().enumerate() {
                if r.len() < 3 {
                    return Err(format!("pieces[{i}].rings[{j}] needs at least 3 points"));
                }
                if let Some(bad) = r
                    .iter()
                    .find(|q| !q.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)))
                {
                    return Err(format!(
                        "pieces[{i}].rings[{j}] has {bad:?}; points are 0-1 fractions"
                    ));
                }
                points += r.len();
            }
        }
        if points > MAX_POINTS {
            return Err(format!("{points} points; at most {MAX_POINTS}"));
        }
        Ok(())
    }
}

/// What the desk gets: the stored pieces and who made them.
#[derive(Serialize, Deserialize, Debug)]
pub struct PiecesOut {
    pub model: String,
    pub made_at: String,
    pub width: u32,
    pub height: u32,
    pub pieces: Vec<Piece>,
}

/// A rock mask built from the chosen pieces.
#[derive(Serialize, Debug, PartialEq)]
pub struct MaskOut {
    /// One outline, in 0-1 fractions, ready for the sidecar's `rock_mask`.
    pub rock_mask: Vec<[f64; 2]>,
    /// Share of the chosen pieces' area inside it, 0 to 1. Below 1 when chosen
    /// pieces lie apart and only the biggest group could be kept.
    pub kept: f64,
}

/// The rock mask for the pieces flagged in `rock`
/// ([`climbid_engine_lines::mask::from_pieces`], the same code the desk runs in
/// the browser). None when nothing is chosen or what is chosen is too small to
/// outline.
pub fn mask_from(width: u32, height: u32, pieces: &[Piece], rock: &[bool]) -> Option<MaskOut> {
    let chosen = pieces
        .iter()
        .zip(rock)
        .filter(|(_, r)| **r)
        .map(|(p, _)| p.rings.as_slice());
    let m = climbid_engine_lines::mask::from_pieces(width, height, chosen)?;
    Some(MaskOut {
        rock_mask: m.points,
        kept: m.kept,
    })
}

// ---- desk routes (behind the desk's sign-in guard) ----

fn stored(st: &State, id: &str) -> Result<PiecesIn, DeskError> {
    let row = st
        .store()
        .rock_pieces(id)
        .map_err(DeskError::internal)?
        .ok_or_else(|| DeskError::not_found(format!("{id} has no rock pieces yet")))?;
    serde_json::from_str(&row.pieces).map_err(DeskError::internal)
}

pub async fn desk_pieces(
    AxState(st): AxState<Arc<State>>,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<PiecesOut>, DeskError> {
    st.entry_in(&id, &crags(scope))?;
    let row = st
        .store()
        .rock_pieces(&id)
        .map_err(DeskError::internal)?
        .ok_or_else(|| DeskError::not_found(format!("{id} has no rock pieces yet")))?;
    let p: PiecesIn = serde_json::from_str(&row.pieces).map_err(DeskError::internal)?;
    Ok(Json(PiecesOut {
        model: row.model,
        made_at: row.made_at,
        width: p.width,
        height: p.height,
        pieces: p.pieces,
    }))
}

#[derive(Deserialize)]
pub struct MaskIn {
    /// One flag per stored piece, in order: true for rock.
    rock: Vec<bool>,
}

pub async fn desk_mask(
    AxState(st): AxState<Arc<State>>,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<MaskIn>,
) -> Result<Json<MaskOut>, DeskError> {
    st.entry_in(&id, &crags(scope))?;
    let p = stored(&st, &id)?;
    if body.rock.len() != p.pieces.len() {
        return Err(DeskError::unprocessable(format!(
            "send one flag per piece: {} pieces, {} flags",
            p.pieces.len(),
            body.rock.len()
        )));
    }
    let out =
        tokio::task::spawn_blocking(move || mask_from(p.width, p.height, &p.pieces, &body.rock))
            .await
            .map_err(DeskError::internal)?
            .ok_or_else(|| DeskError::unprocessable("pick at least one rock piece"))?;
    Ok(Json(out))
}

// ---- batch routes (batch key) ----

pub fn batch_routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/v1/batch/pieces/todo", get(batch_todo))
        .route("/v1/batch/photos/{id}/image", get(batch_image))
        .route("/v1/batch/pieces/{id}", put(batch_put))
}

fn batch_error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": message.into() }))).into_response()
}

/// The desk, if the request has a batch key and the server has a desk.
#[allow(clippy::result_large_err)]
fn batch_desk(st: &Server, headers: &HeaderMap) -> Result<Arc<State>, Response> {
    if !st.batch_authorised(headers) {
        return Err(batch_error(
            StatusCode::UNAUTHORIZED,
            "a batch key is needed",
        ));
    }
    st.desk
        .clone()
        .ok_or_else(|| batch_error(StatusCode::NOT_FOUND, "this server has no desk"))
}

#[derive(Deserialize)]
pub struct TodoQuery {
    model: String,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Serialize, Debug, Deserialize, PartialEq)]
pub struct TodoRow {
    pub id: String,
    /// Where to fetch it, relative to the server.
    pub image: String,
}

async fn batch_todo(
    AxState(st): AxState<Arc<Server>>,
    headers: HeaderMap,
    Query(q): Query<TodoQuery>,
) -> Response {
    let desk = match batch_desk(&st, &headers) {
        Ok(d) => d,
        Err(r) => return r,
    };
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    let out = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<TodoRow>> {
        let done = desk.store().rock_piece_models()?;
        let mut ids: Vec<String> = desk
            .photo_areas()
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| !desk.is_deleted(id) && done.get(id) != Some(&q.model))
            .collect();
        ids.sort();
        ids.truncate(limit);
        Ok(ids
            .into_iter()
            .map(|id| TodoRow {
                image: format!("/v1/batch/photos/{id}/image"),
                id,
            })
            .collect())
    })
    .await;
    match out {
        Ok(Ok(rows)) => Json(rows).into_response(),
        Ok(Err(e)) => batch_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        Err(e) => batch_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn batch_image(
    AxState(st): AxState<Arc<Server>>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let desk = match batch_desk(&st, &headers) {
        Ok(d) => d,
        Err(r) => return r,
    };
    let Some(path) = desk.photo_path(&id).filter(|_| !desk.is_deleted(&id)) else {
        return batch_error(StatusCode::NOT_FOUND, format!("no photo {id}"));
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "image/jpeg")], bytes).into_response(),
        Err(e) => batch_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn batch_put(
    AxState(st): AxState<Arc<Server>>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
    body: axum::body::Bytes,
) -> Response {
    let desk = match batch_desk(&st, &headers) {
        Ok(d) => d,
        Err(r) => return r,
    };
    if !desk.has_photo(&id) || desk.is_deleted(&id) {
        return batch_error(StatusCode::NOT_FOUND, format!("no photo {id}"));
    }
    let p: PiecesIn = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(e) => return batch_error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    if let Err(e) = p.check() {
        return batch_error(StatusCode::UNPROCESSABLE_ENTITY, e);
    }
    let saved = tokio::task::spawn_blocking(move || {
        let json = serde_json::to_string(&p)?;
        desk.store().set_rock_pieces(&id, p.model.trim(), &json)?;
        anyhow::Ok(p.pieces.len())
    })
    .await;
    match saved {
        Ok(Ok(n)) => Json(serde_json::json!({ "saved": n })).into_response(),
        Ok(Err(e)) => batch_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        Err(e) => batch_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<[f64; 2]> {
        vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
    }

    fn piece(rings: Vec<Vec<[f64; 2]>>, rock: bool) -> Piece {
        Piece { rings, rock }
    }

    fn inside(poly: &[[f64; 2]], p: [f64; 2]) -> bool {
        climbid_engine_lines::mask::inside(&[poly.to_vec()], p)
    }

    fn area(poly: &[[f64; 2]]) -> f64 {
        climbid_engine_lines::mask::area(&[poly.to_vec()])
    }

    #[test]
    fn one_rectangle_piece_becomes_a_four_corner_mask() {
        let pieces = [piece(vec![rect(0.2, 0.3, 0.7, 0.9)], true)];
        let m = mask_from(4000, 3000, &pieces, &[true]).unwrap();
        assert!(
            m.rock_mask.len() >= 4 && m.rock_mask.len() <= 6,
            "{:?}",
            m.rock_mask
        );
        assert!(
            (area(&m.rock_mask) - 0.5 * 0.6).abs() < 0.01,
            "{}",
            area(&m.rock_mask)
        );
        assert!(inside(&m.rock_mask, [0.45, 0.6]));
        assert!(!inside(&m.rock_mask, [0.1, 0.1]));
        assert!((m.kept - 1.0).abs() < 1e-9);
    }

    #[test]
    fn only_the_flagged_pieces_go_into_the_mask() {
        // The geometry is tested in climbid_engine_lines::mask; this checks the
        // flags pick the pieces, whatever the model guessed.
        let pieces = [
            piece(vec![rect(0.0, 0.0, 1.0, 0.3)], true),
            piece(vec![rect(0.0, 0.3, 1.0, 1.0)], false),
        ];
        let m = mask_from(1000, 800, &pieces, &[false, true]).unwrap();
        assert!(inside(&m.rock_mask, [0.5, 0.6]));
        assert!(!inside(&m.rock_mask, [0.5, 0.1]));
        assert!(mask_from(1000, 800, &pieces, &[false, false]).is_none());
        // Fewer flags than pieces: the rest count as not rock.
        let m = mask_from(1000, 800, &pieces, &[true]).unwrap();
        assert!(inside(&m.rock_mask, [0.5, 0.1]) && !inside(&m.rock_mask, [0.5, 0.6]));
    }

    #[test]
    fn a_tiny_piece_that_covers_no_cell_gives_no_mask() {
        let pieces = [piece(vec![rect(0.5, 0.5, 0.5005, 0.5005)], true)];
        assert!(mask_from(1000, 1000, &pieces, &[true]).is_none());
    }

    fn ok_in() -> PiecesIn {
        PiecesIn {
            model: "mobile_sam-amg16-v1".into(),
            width: 1024,
            height: 768,
            pieces: vec![piece(vec![rect(0.1, 0.1, 0.5, 0.5)], true)],
        }
    }

    #[test]
    fn checks_refuse_bad_pieces_with_a_reason() {
        type Breaks = Box<dyn Fn(&mut PiecesIn)>;
        assert_eq!(ok_in().check(), Ok(()));
        let cases: Vec<(&str, Breaks)> = vec![
            ("model", Box::new(|p| p.model = " ".into())),
            ("model", Box::new(|p| p.model = "x".repeat(81))),
            ("width", Box::new(|p| p.width = 0)),
            ("width", Box::new(|p| p.height = 30_000)),
            ("pieces", Box::new(|p| p.pieces.clear())),
            (
                "pieces",
                Box::new(|p| p.pieces = vec![p.pieces[0].clone(); MAX_PIECES + 1]),
            ),
            ("rings", Box::new(|p| p.pieces[0].rings.clear())),
            ("3 points", Box::new(|p| p.pieces[0].rings[0].truncate(2))),
            (
                "fractions",
                Box::new(|p| p.pieces[0].rings[0][1] = [1.2, 0.5]),
            ),
            (
                "fractions",
                Box::new(|p| p.pieces[0].rings[0][1] = [f64::NAN, 0.5]),
            ),
            (
                "points",
                Box::new(|p| p.pieces = vec![piece(vec![vec![[0.5, 0.5]; 30_000]; 2], true)]),
            ),
        ];
        for (want, f) in cases {
            let mut p = ok_in();
            f(&mut p);
            let e = p.check().unwrap_err();
            assert!(e.contains(want), "{want}: {e}");
        }
    }
}
