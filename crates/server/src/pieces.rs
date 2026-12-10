//! Rock pieces: a reference photo split into pieces by a segmentation model,
//! each with a guess of rock or not, so the desk can build the photo's rock mask
//! from a few taps instead of drawing it.
//!
//! The model (MobileSAM) is too heavy for the Droplet. It runs as a nightly batch
//! on GitHub Actions (`scripts/rock_pieces/`, workflow `rock-pieces.yml`), which
//! asks this server for photos that have no pieces yet and sends their pieces
//! back, with a batch key:
//!
//! - `GET  /v1/batch/pieces/todo?model=M`: photos with no pieces from model `M`.
//! - `GET  /v1/batch/photos/{id}/image`: the photo as stored.
//! - `PUT  /v1/batch/pieces/{id}`: the photo's pieces ([`PiecesIn`]).
//!
//! The desk reads them and turns the pieces a person picked into a rock mask:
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

/// The mask grid's long side, in cells. Fine enough for a mask that only has to
/// keep features off trees and sky; coarse enough to be quick on the Droplet.
const GRID: usize = 400;
/// Gaps up to this many cells between chosen pieces are closed, so neighbouring
/// pieces of one wall join into one mask.
const CLOSE_CELLS: usize = 3;
/// The most points a mask made from pieces has.
pub const MAX_MASK_POINTS: usize = 80;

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

/// The rock mask for the pieces flagged in `rock`: the chosen pieces drawn on a
/// grid with the photo's shape, small gaps closed, the biggest joined group kept
/// with its holes filled, and its outline simplified. None when nothing is chosen
/// or what is chosen is too small to outline.
pub fn mask_from(width: u32, height: u32, pieces: &[Piece], rock: &[bool]) -> Option<MaskOut> {
    let (gw, gh) = if width >= height {
        (
            GRID,
            ((GRID as f64 * height as f64 / width as f64).round() as usize).max(2),
        )
    } else {
        (
            ((GRID as f64 * width as f64 / height as f64).round() as usize).max(2),
            GRID,
        )
    };
    let mut grid = vec![false; gw * gh];
    for (p, _) in pieces.iter().zip(rock).filter(|(_, r)| **r) {
        fill_even_odd(&mut grid, gw, gh, &p.rings);
    }
    let chosen = grid.iter().filter(|c| **c).count();
    if chosen == 0 {
        return None;
    }
    let grid = erode(&dilate(&grid, gw, gh, CLOSE_CELLS), gw, gh, CLOSE_CELLS);
    let blob = fill_holes(&biggest_group(&grid, gw, gh), gw, gh);
    let kept_cells = blob.iter().zip(&grid).filter(|(b, g)| **b && **g).count();
    let outline = trace_outline(&blob, gw, gh)?;
    let simple = simplify(&outline, 1.0, MAX_MASK_POINTS - 2);
    // The outline is closed; RDP keeps its first point twice (start and end).
    let mut pts: Vec<[f64; 2]> = simple
        .iter()
        .map(|p| [round5(p[0] / gw as f64), round5(p[1] / gh as f64)])
        .collect();
    pts.dedup();
    if pts.len() > 1 && pts.first() == pts.last() {
        pts.pop();
    }
    if pts.len() < 3 {
        return None;
    }
    Some(MaskOut {
        rock_mask: pts,
        kept: (kept_cells as f64 / grid.iter().filter(|c| **c).count().max(1) as f64).min(1.0),
    })
}

/// Ramer-Douglas-Peucker: drops points within `eps` of the simplified outline,
/// raising `eps` until at most `max_inner` points sit between the two ends.
fn simplify(pts: &[[f64; 2]], eps: f64, max_inner: usize) -> Vec<[f64; 2]> {
    // Close the ring so the last stretch back to the start is simplified too.
    let mut ring = pts.to_vec();
    if let Some(&f) = pts.first() {
        ring.push(f);
    }
    let mut eps = eps;
    loop {
        let out = rdp(&ring, eps);
        if out.len() <= max_inner + 2 {
            return out;
        }
        eps *= 1.5;
    }
}

fn rdp(pts: &[[f64; 2]], eps: f64) -> Vec<[f64; 2]> {
    if pts.len() <= 2 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;
    let mut stack = vec![(0, pts.len() - 1)];
    while let Some((s, e)) = stack.pop() {
        let (mut far, mut at) = (0.0, 0);
        for (i, p) in pts.iter().enumerate().take(e).skip(s + 1) {
            let d = dist_to_segment(*p, pts[s], pts[e]);
            if d > far {
                far = d;
                at = i;
            }
        }
        if far > eps {
            keep[at] = true;
            stack.push((s, at));
            stack.push((at, e));
        }
    }
    pts.iter()
        .zip(keep)
        .filter_map(|(p, k)| k.then_some(*p))
        .collect()
}

fn dist_to_segment(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    let t = if l2 == 0.0 {
        0.0
    } else {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0)
    };
    (p[0] - a[0] - t * dx).hypot(p[1] - a[1] - t * dy)
}

fn round5(v: f64) -> f64 {
    ((v * 1e5).round() / 1e5).clamp(0.0, 1.0)
}

/// Sets every cell whose centre is inside `rings` (even-odd), flipping cells
/// already set by other pieces only to set, never to clear.
fn fill_even_odd(grid: &mut [bool], gw: usize, gh: usize, rings: &[Vec<[f64; 2]>]) {
    let mut xs = Vec::new();
    for y in 0..gh {
        let v = (y as f64 + 0.5) / gh as f64;
        xs.clear();
        for r in rings {
            for k in 0..r.len() {
                let (a, b) = (r[k], r[(k + 1) % r.len()]);
                if (a[1] <= v) != (b[1] <= v) {
                    xs.push(a[0] + (v - a[1]) / (b[1] - a[1]) * (b[0] - a[0]));
                }
            }
        }
        xs.sort_by(f64::total_cmp);
        for pair in xs.as_chunks::<2>().0 {
            // Cells whose centres lie between the two crossings.
            let x0 = (pair[0] * gw as f64 - 0.5).ceil().max(0.0) as usize;
            let x1 = ((pair[1] * gw as f64 - 0.5).floor()).min(gw as f64 - 1.0);
            if x1 < 0.0 {
                continue;
            }
            for x in x0..=(x1 as usize) {
                grid[y * gw + x] = true;
            }
        }
    }
}

fn dilate(g: &[bool], w: usize, h: usize, r: usize) -> Vec<bool> {
    square(g, w, h, r, true)
}

fn erode(g: &[bool], w: usize, h: usize, r: usize) -> Vec<bool> {
    square(g, w, h, r, false)
}

/// Dilation (any set within `r`) or erosion (all set within `r`) by a square,
/// done as two passes. Off the grid counts as unset for dilation and set for
/// erosion, so a mask touching the photo's edge keeps touching it.
fn square(g: &[bool], w: usize, h: usize, r: usize, any: bool) -> Vec<bool> {
    let pass = |src: &[bool], horizontal: bool| -> Vec<bool> {
        let mut out = vec![false; w * h];
        for y in 0..h {
            for x in 0..w {
                let mut hit = !any;
                for d in 0..=2 * r {
                    let off = d as isize - r as isize;
                    let (xx, yy) = if horizontal {
                        (x as isize + off, y as isize)
                    } else {
                        (x as isize, y as isize + off)
                    };
                    let v = if xx < 0 || yy < 0 || xx >= w as isize || yy >= h as isize {
                        !any
                    } else {
                        src[yy as usize * w + xx as usize]
                    };
                    if any && v {
                        hit = true;
                        break;
                    }
                    if !any && !v {
                        hit = false;
                        break;
                    }
                }
                out[y * w + x] = hit;
            }
        }
        out
    };
    pass(&pass(g, true), false)
}

/// The biggest 8-connected group of set cells.
fn biggest_group(g: &[bool], w: usize, h: usize) -> Vec<bool> {
    let mut label = vec![0u32; w * h];
    let (mut best, mut best_n, mut next) = (0u32, 0usize, 0u32);
    let mut stack = Vec::new();
    for start in 0..w * h {
        if !g[start] || label[start] != 0 {
            continue;
        }
        next += 1;
        label[start] = next;
        stack.push(start);
        let mut n = 0;
        while let Some(i) = stack.pop() {
            n += 1;
            let (x, y) = ((i % w) as isize, (i / w) as isize);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                        continue;
                    }
                    let j = ny as usize * w + nx as usize;
                    if g[j] && label[j] == 0 {
                        label[j] = next;
                        stack.push(j);
                    }
                }
            }
        }
        if n > best_n {
            (best, best_n) = (next, n);
        }
    }
    label.iter().map(|&l| l != 0 && l == best).collect()
}

/// Sets every unset cell that can't reach the grid's edge through unset cells.
fn fill_holes(g: &[bool], w: usize, h: usize) -> Vec<bool> {
    let mut outside = vec![false; w * h];
    let mut stack: Vec<usize> = (0..w * h)
        .filter(|&i| {
            let (x, y) = (i % w, i / w);
            (x == 0 || y == 0 || x == w - 1 || y == h - 1) && !g[i]
        })
        .collect();
    for &i in &stack {
        outside[i] = true;
    }
    while let Some(i) = stack.pop() {
        let (x, y) = ((i % w) as isize, (i / w) as isize);
        for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let (nx, ny) = (x + dx, y + dy);
            if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                continue;
            }
            let j = ny as usize * w + nx as usize;
            if !g[j] && !outside[j] {
                outside[j] = true;
                stack.push(j);
            }
        }
    }
    outside.iter().map(|o| !o).collect()
}

/// The outer boundary of a single solid group of set cells, as cell corners in
/// grid units, walked clockwise. None for an empty grid.
fn trace_outline(g: &[bool], w: usize, h: usize) -> Option<Vec<[f64; 2]>> {
    let set = |x: isize, y: isize| {
        x >= 0 && y >= 0 && x < w as isize && y < h as isize && g[y as usize * w + x as usize]
    };
    // Start at the top-left corner of the first set cell (row-major), heading
    // right along its top edge. Directions: 0 right, 1 down, 2 left, 3 up.
    let first = g.iter().position(|c| *c)?;
    let (sx, sy) = ((first % w) as isize, (first / w) as isize);
    let (mut x, mut y, mut dir) = (sx, sy, 0usize);
    let mut pts = vec![[x as f64, y as f64]];
    let limit = 4 * (w + 1) * (h + 1);
    for _ in 0..limit {
        // Corner (x, y); the cells around it: a above-left, b above-right,
        // c below-left, d below-right. Keep set cells on the right-hand side.
        let (dx, dy) = [(1, 0), (0, 1), (-1, 0), (0, -1)][dir];
        x += dx;
        y += dy;
        if (x, y) == (sx, sy) {
            return Some(pts);
        }
        let ul = set(x - 1, y - 1);
        let ur = set(x, y - 1);
        let dl = set(x - 1, y);
        let dr = set(x, y);
        // The cell ahead-right and ahead-left of the corner, for each heading.
        let (ahead_right, ahead_left) = match dir {
            0 => (dr, ur),
            1 => (dl, dr),
            2 => (ul, dl),
            _ => (ur, ul),
        };
        let new_dir = if ahead_left {
            (dir + 3) % 4 // turn left
        } else if ahead_right {
            dir // straight on
        } else {
            (dir + 1) % 4 // turn right
        };
        if new_dir != dir {
            pts.push([x as f64, y as f64]);
        }
        dir = new_dir;
    }
    None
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

    /// Whether `p` is inside polygon `poly` (even-odd).
    fn inside(poly: &[[f64; 2]], p: [f64; 2]) -> bool {
        let mut c = false;
        for k in 0..poly.len() {
            let (a, b) = (poly[k], poly[(k + 1) % poly.len()]);
            if (a[1] > p[1]) != (b[1] > p[1])
                && p[0] < a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0])
            {
                c = !c;
            }
        }
        c
    }

    fn area(poly: &[[f64; 2]]) -> f64 {
        let mut s = 0.0;
        for k in 0..poly.len() {
            let (a, b) = (poly[k], poly[(k + 1) % poly.len()]);
            s += a[0] * b[1] - b[0] * a[1];
        }
        (s / 2.0).abs()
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
    fn neighbouring_pieces_join_and_unchosen_ones_are_left_out() {
        // Two rock pieces side by side (a hairline gap between them), sky above.
        let pieces = [
            piece(vec![rect(0.0, 0.0, 1.0, 0.3)], false),
            piece(vec![rect(0.0, 0.3, 0.495, 1.0)], true),
            piece(vec![rect(0.5, 0.3, 1.0, 1.0)], true),
        ];
        let flags: Vec<bool> = pieces.iter().map(|p| p.rock).collect();
        let m = mask_from(1000, 1000, &pieces, &flags).unwrap();
        assert!(inside(&m.rock_mask, [0.25, 0.6]) && inside(&m.rock_mask, [0.75, 0.6]));
        assert!(inside(&m.rock_mask, [0.497, 0.6]), "the gap is closed");
        assert!(!inside(&m.rock_mask, [0.5, 0.15]), "sky stays out");
        assert!((area(&m.rock_mask) - 0.7).abs() < 0.01);
        assert!(m.kept > 0.99);
    }

    #[test]
    fn flipping_a_piece_changes_the_mask() {
        let pieces = [
            piece(vec![rect(0.0, 0.0, 1.0, 0.3)], false),
            piece(vec![rect(0.0, 0.3, 1.0, 1.0)], true),
        ];
        let rock_only = mask_from(1000, 800, &pieces, &[false, true]).unwrap();
        let both = mask_from(1000, 800, &pieces, &[true, true]).unwrap();
        assert!(!inside(&rock_only.rock_mask, [0.5, 0.1]));
        assert!(inside(&both.rock_mask, [0.5, 0.1]));
        assert!(mask_from(1000, 800, &pieces, &[false, false]).is_none());
    }

    #[test]
    fn apart_pieces_keep_the_biggest_and_say_how_much() {
        let pieces = [
            piece(vec![rect(0.05, 0.1, 0.55, 0.9)], true),
            piece(vec![rect(0.8, 0.4, 0.95, 0.6)], true),
        ];
        let m = mask_from(1000, 1000, &pieces, &[true, true]).unwrap();
        assert!(inside(&m.rock_mask, [0.3, 0.5]));
        assert!(!inside(&m.rock_mask, [0.87, 0.5]));
        let expect = 0.4 / (0.4 + 0.03);
        assert!((m.kept - expect).abs() < 0.02, "{} vs {expect}", m.kept);
    }

    #[test]
    fn a_hole_in_the_chosen_rock_is_filled_but_a_ring_hole_is_cut_while_drawing() {
        // A piece with a hole (even-odd ring inside), the hole being a tree piece.
        let pieces = [
            piece(
                vec![rect(0.1, 0.1, 0.9, 0.9), rect(0.4, 0.4, 0.6, 0.6)],
                true,
            ),
            piece(vec![rect(0.4, 0.4, 0.6, 0.6)], false),
        ];
        let m = mask_from(1000, 1000, &pieces, &[true, false]).unwrap();
        // The mask is one outline, so the hole is filled.
        assert!(inside(&m.rock_mask, [0.5, 0.5]));
        assert!((area(&m.rock_mask) - 0.64).abs() < 0.01);
    }

    #[test]
    fn a_wiggly_outline_is_simplified_to_at_most_the_point_cap() {
        // A comb: many teeth along the top edge.
        let mut ring = vec![[0.05, 0.95]];
        for k in 0..60 {
            let x = 0.05 + k as f64 * 0.015;
            ring.push([x, 0.3]);
            ring.push([x + 0.0075, 0.1]);
        }
        ring.push([0.95, 0.3]);
        ring.push([0.95, 0.95]);
        let m = mask_from(4000, 3000, &[piece(vec![ring], true)], &[true]).unwrap();
        assert!(
            m.rock_mask.len() <= MAX_MASK_POINTS,
            "{}",
            m.rock_mask.len()
        );
        assert!(m.rock_mask.len() >= 4);
        for p in &m.rock_mask {
            assert!((0.0..=1.0).contains(&p[0]) && (0.0..=1.0).contains(&p[1]));
        }
        for w in m.rock_mask.windows(2) {
            assert_ne!(w[0], w[1]);
        }
    }

    #[test]
    fn a_mask_reaching_the_photo_edge_keeps_reaching_it() {
        let pieces = [piece(vec![rect(0.0, 0.4, 1.0, 1.0)], true)];
        let m = mask_from(1600, 1200, &pieces, &[true]).unwrap();
        let (min_x, max_x, max_y) = m.rock_mask.iter().fold((1.0f64, 0.0f64, 0.0f64), |a, p| {
            (a.0.min(p[0]), a.1.max(p[0]), a.2.max(p[1]))
        });
        assert!(
            min_x < 0.005 && max_x > 0.995 && max_y > 0.995,
            "{:?}",
            m.rock_mask
        );
    }

    #[test]
    fn portrait_photos_use_a_portrait_grid() {
        let pieces = [piece(vec![rect(0.25, 0.25, 0.75, 0.75)], true)];
        let m = mask_from(3000, 4000, &pieces, &[true]).unwrap();
        assert!((area(&m.rock_mask) - 0.25).abs() < 0.01);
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
        assert_eq!(ok_in().check(), Ok(()));
        type Breaks = Box<dyn Fn(&mut PiecesIn)>;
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

    #[test]
    fn outline_of_a_single_cell_and_of_an_l_shape() {
        let g = vec![false, false, false, false, true, false, false, false, false];
        let o = trace_outline(&g, 3, 3).unwrap();
        assert_eq!(o, vec![[1.0, 1.0], [2.0, 1.0], [2.0, 2.0], [1.0, 2.0]]);
        // L: cells (0,0), (0,1), (1,1).
        let g = vec![true, false, true, true];
        let o = trace_outline(&g, 2, 2).unwrap();
        assert_eq!(o.len(), 6, "{o:?}");
        assert!((area(&o) - 3.0).abs() < 1e-9);
        assert!(trace_outline(&[false; 4], 2, 2).is_none());
    }

    // ---- routes ----

    use crate::auth::{Accounts, Crags};
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use std::path::Path;
    use tower::ServiceExt;

    const BATCH_KEY: &str = "batch-key-for-tests";
    const APP_KEY: &str = "identify-key";

    struct Fx {
        _dir: tempfile::TempDir,
        server: Arc<Server>,
        app: Router,
        desk: Router,
    }

    /// A server with the desk over two photos (a, b) and one batch key.
    fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        for id in ["a", "b"] {
            std::fs::write(
                photos.join(format!("{id}.jpg")),
                climbid_engine_topo::photo::testing::jpeg(40, 30, None),
            )
            .unwrap();
        }
        let accounts = Accounts::open(Path::new(":memory:"), &[], &[]).unwrap();
        let desk = State::load(&photos, &dir.path().join("annotations.db"), None).unwrap();
        let server = Server::new(
            climbid_engine_matcher::identify::Index { references: vec![] },
            &[APP_KEY.into()],
            None,
            150.0,
            1,
            None,
            Some((crate::auth::testing::verifier(), accounts)),
        )
        .unwrap()
        .with_web(crate::web::WebConfig::new(
            vec!["https://climbid.app".into()],
            crate::auth::testing::CLIENT_ID.into(),
        ))
        .unwrap()
        .with_desk(desk, dir.path().join("cache"))
        .unwrap()
        .with_batch_keys(&[BATCH_KEY.into(), "  ".into()]);
        let server = Arc::new(server);
        Fx {
            app: crate::serve::app(server.clone()),
            desk: crate::desk::app(server.desk.clone().unwrap()),
            server,
            _dir: dir,
        }
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        key: Option<&str>,
        body: Option<String>,
    ) -> (StatusCode, Vec<u8>) {
        let mut b = Request::builder().method(method).uri(uri);
        if let Some(k) = key {
            b = b.header(header::AUTHORIZATION, format!("Bearer {k}"));
        }
        if body.is_some() {
            b = b.header(header::CONTENT_TYPE, "application/json");
        }
        let res = app
            .clone()
            .oneshot(b.body(body.map(Body::from).unwrap_or_default()).unwrap())
            .await
            .unwrap();
        let s = res.status();
        (
            s,
            res.into_body().collect().await.unwrap().to_bytes().to_vec(),
        )
    }

    fn js(b: &[u8]) -> serde_json::Value {
        serde_json::from_slice(b).unwrap_or(serde_json::Value::Null)
    }

    fn body_for(model: &str) -> String {
        serde_json::json!({
            "model": model, "width": 1024, "height": 768,
            "pieces": [
                { "rings": [rect(0.0, 0.0, 1.0, 0.3)], "rock": false },
                { "rings": [rect(0.0, 0.3, 1.0, 1.0)], "rock": true }
            ]
        })
        .to_string()
    }

    #[tokio::test]
    async fn batch_routes_need_the_batch_key_not_an_identify_key() {
        let f = fx();
        for key in [None, Some(APP_KEY), Some("nope"), Some("")] {
            for (m, uri, body) in [
                ("GET", "/v1/batch/pieces/todo?model=m", None),
                ("GET", "/v1/batch/photos/a/image", None),
                ("PUT", "/v1/batch/pieces/a", Some(body_for("m"))),
            ] {
                let (s, _) = call(&f.app, m, uri, key, body).await;
                assert_eq!(s, StatusCode::UNAUTHORIZED, "{m} {uri} with {key:?}");
            }
        }
        assert!(
            f.server
                .desk
                .as_ref()
                .unwrap()
                .store()
                .rock_pieces("a")
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn the_batch_lists_photos_fetches_them_and_sends_pieces_once_per_model() {
        let f = fx();
        let (s, b) = call(
            &f.app,
            "GET",
            "/v1/batch/pieces/todo?model=m1",
            Some(BATCH_KEY),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let rows: Vec<TodoRow> = serde_json::from_slice(&b).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(rows[0].image, "/v1/batch/photos/a/image");

        let (s, img) = call(&f.app, "GET", &rows[0].image, Some(BATCH_KEY), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(&img[..2], &[0xFF, 0xD8], "the stored JPEG");

        let (s, b) = call(
            &f.app,
            "PUT",
            "/v1/batch/pieces/a",
            Some(BATCH_KEY),
            Some(body_for("m1")),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{}", js(&b));
        assert_eq!(js(&b)["saved"], 2);

        let (_, b) = call(
            &f.app,
            "GET",
            "/v1/batch/pieces/todo?model=m1",
            Some(BATCH_KEY),
            None,
        )
        .await;
        let rows: Vec<TodoRow> = serde_json::from_slice(&b).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["b"],
            "a is done"
        );
        // A new model redoes every photo.
        let (_, b) = call(
            &f.app,
            "GET",
            "/v1/batch/pieces/todo?model=m2&limit=1",
            Some(BATCH_KEY),
            None,
        )
        .await;
        let rows: Vec<TodoRow> = serde_json::from_slice(&b).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["a"],
            "limit 1"
        );
    }

    #[tokio::test]
    async fn bad_pieces_and_unknown_photos_are_refused_and_nothing_is_stored() {
        let f = fx();
        let (s, b) = call(
            &f.app,
            "PUT",
            "/v1/batch/pieces/zzz",
            Some(BATCH_KEY),
            Some(body_for("m")),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{}", js(&b));
        let (s, _) = call(
            &f.app,
            "GET",
            "/v1/batch/photos/zzz/image",
            Some(BATCH_KEY),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = call(
            &f.app,
            "PUT",
            "/v1/batch/pieces/a",
            Some(BATCH_KEY),
            Some("{".into()),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let bad = body_for("m").replace("[1.0,0.3]", "[1.5,0.3]");
        assert!(bad.contains("1.5"));
        let (s, b) = call(
            &f.app,
            "PUT",
            "/v1/batch/pieces/a",
            Some(BATCH_KEY),
            Some(bad),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            js(&b)["error"].as_str().unwrap().contains("fractions"),
            "{}",
            js(&b)
        );
        assert!(
            f.server
                .desk
                .as_ref()
                .unwrap()
                .store()
                .rock_pieces("a")
                .unwrap()
                .is_none()
        );
        let (s, _) = call(
            &f.app,
            "GET",
            "/v1/batch/pieces/todo",
            Some(BATCH_KEY),
            None,
        )
        .await;
        assert!(s.is_client_error(), "the model is required");
    }

    #[tokio::test]
    async fn the_desk_reads_pieces_and_turns_flags_into_a_rock_mask() {
        let f = fx();
        let (s, _) = call(&f.desk, "GET", "/api/photos/a/pieces", None, None).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "none yet");
        call(
            &f.app,
            "PUT",
            "/v1/batch/pieces/a",
            Some(BATCH_KEY),
            Some(body_for("m1")),
        )
        .await;
        let (s, b) = call(&f.desk, "GET", "/api/photos/a/pieces", None, None).await;
        assert_eq!(s, StatusCode::OK);
        let out: PiecesOut = serde_json::from_slice(&b).unwrap();
        assert_eq!(
            (out.model.as_str(), out.width, out.height),
            ("m1", 1024, 768)
        );
        assert_eq!(
            out.pieces.iter().map(|p| p.rock).collect::<Vec<_>>(),
            [false, true]
        );

        let (s, b) = call(
            &f.desk,
            "POST",
            "/api/photos/a/pieces/mask",
            None,
            Some(r#"{"rock": [false, true]}"#.into()),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{}", js(&b));
        let mask: Vec<[f64; 2]> = serde_json::from_value(js(&b)["rock_mask"].clone()).unwrap();
        assert!(inside(&mask, [0.5, 0.7]) && !inside(&mask, [0.5, 0.1]));
        assert!((js(&b)["kept"].as_f64().unwrap() - 1.0).abs() < 1e-9);

        // Flipping the sky piece to rock takes it in.
        let (_, b) = call(
            &f.desk,
            "POST",
            "/api/photos/a/pieces/mask",
            None,
            Some(r#"{"rock": [true, true]}"#.into()),
        )
        .await;
        let mask: Vec<[f64; 2]> = serde_json::from_value(js(&b)["rock_mask"].clone()).unwrap();
        assert!(inside(&mask, [0.5, 0.1]));

        for (bad, want) in [
            (r#"{"rock": [true]}"#, StatusCode::UNPROCESSABLE_ENTITY),
            (
                r#"{"rock": [false, false]}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            let (s, _) = call(
                &f.desk,
                "POST",
                "/api/photos/a/pieces/mask",
                None,
                Some(bad.into()),
            )
            .await;
            assert_eq!(s, want, "{bad}");
        }
        let (s, _) = call(
            &f.desk,
            "POST",
            "/api/photos/b/pieces/mask",
            None,
            Some(r#"{"rock": [true]}"#.into()),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "b has none");
    }

    #[tokio::test]
    async fn the_desk_routes_keep_to_the_editors_crags() {
        let f = fx();
        call(
            &f.app,
            "PUT",
            "/v1/batch/pieces/a",
            Some(BATCH_KEY),
            Some(body_for("m1")),
        )
        .await;
        let app = crate::desk::app(f.server.desk.clone().unwrap())
            .layer(Extension(Scope(Crags::Within(vec!["elsewhere".into()]))));
        let (s, _) = call(&app, "GET", "/api/photos/a/pieces", None, None).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = call(
            &app,
            "POST",
            "/api/photos/a/pieces/mask",
            None,
            Some(r#"{"rock": [false, true]}"#.into()),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn the_desk_routes_on_the_full_server_need_sign_in() {
        let f = fx();
        let (s, _) = call(
            &f.app,
            "GET",
            "/desk/api/photos/a/pieces",
            Some(BATCH_KEY),
            None,
        )
        .await;
        assert!(
            s == StatusCode::UNAUTHORIZED || s == StatusCode::FORBIDDEN,
            "{s}"
        );
    }
}
