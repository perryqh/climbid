//! Where lines came from.

use super::{ApiError, Scope, Shared, State, crags};
use anyhow::Result;
use axum::Extension;
use axum::Json;
use axum::extract::{Path as UrlPath, State as AxState};
use climbid_engine_store::accounts::Crags;
use climbid_engine_topo::store::{Check, Origin, line_hash};
use serde::Serialize;

// ---- Where lines came from ----

/// Kinds of origin that are a line someone drew themselves: the newest of these
/// is the climb's current line, which the other photos follow.
const SOURCES: [&str; 3] = ["drawn", "suggested", "confirmed"];

/// Origin kinds of a line nobody has checked yet: `guess` (carried onto a new
/// photo from a matching one) and `identify` (Identify's guess on a suggested
/// photo). They never spread, and are never carried onto another new photo.
pub const GUESSES: [&str; 2] = ["guess", "identify"];

/// One photo's line for a climb, and where it came from.
#[derive(Serialize, Debug, Clone)]
pub struct LineOrigin {
    pub photo_id: String,
    /// The photo's name on the desk.
    pub photo_name: String,
    pub climb_uuid: String,
    /// `newest` (the climb's newest drawn line is on this photo), `in_sync`
    /// (redrawn from the newest), `behind` (redrawn from an older line),
    /// `own_line` (couldn't be redrawn from a newer line, kept its own),
    /// `older` (drawn here before the newest), `guess` (Identify's guess, left
    /// as it was), `kept` (couldn't be redrawn, kept and flagged because it's the
    /// photo's only line), `set_aside` (couldn't be redrawn, taken off the photo),
    /// `untracked` (drawn before lines' origins were recorded).
    pub status: &'static str,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub origin: Option<OriginOut>,
    /// When the line was confirmed standing at the base of the climb, if it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckOut>,
    /// The photo with the climb's newest drawn line, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest_photo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest_name: Option<String>,
}

/// A line's latest check at the crag.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct CheckOut {
    /// `YYYY-MM-DD`, the checker's own day.
    pub checked_on: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// False when the line has changed since (redrawn, carried, moved), so the
    /// check was of an older line.
    pub current: bool,
}

impl CheckOut {
    pub(super) fn of(c: &Check, line: &climbid_engine_topo::format::Line) -> Self {
        Self {
            checked_on: c.checked_on.clone(),
            by: climbid_engine_topo::db::email_of(&c.by).map(String::from),
            current: c.line_hash == line_hash(line),
        }
    }
}

#[derive(Serialize, Debug, Clone)]
pub struct OriginOut {
    pub kind: String,
    /// How the line was made (see `store::LINE_METHODS`), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_photo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,
    pub at: String,
}

impl State {
    /// Records where lines came from. A failure is logged: the lines themselves
    /// are saved already.
    pub fn record_origins(&self, rows: &[Origin]) {
        if let Err(e) = self.store.set_origins(rows) {
            eprintln!("line origins: {e:#}");
        }
    }

    /// What the desk calls photo `id`: its name, else its area, else its file.
    fn display_name(&self, id: &str) -> String {
        if let Some(n) = self.name(id) {
            return n;
        }
        match self.folder().photos.get(id) {
            Some(e) => e
                .area
                .as_ref()
                .map_or_else(|| e.rel.clone(), |a| a.name.clone()),
            None => id.to_string(),
        }
    }

    /// Whether photo `id` is on the desk with a drawn line for `climb`.
    fn has_line(&self, id: &str, climb: &str) -> bool {
        self.folder().photos.contains_key(id)
            && self.read_sidecar(id).ok().flatten().is_some_and(|s| {
                s.lines
                    .iter()
                    .any(|l| l.climb_uuid == climb && l.points.len() >= 2)
            })
    }

    /// The climb's newest line drawn by someone (on the desk, or after Identify)
    /// that is still on its photo.
    fn newest_source<'a>(&self, rows: &'a [Origin]) -> Option<&'a Origin> {
        rows.iter()
            .filter(|o| SOURCES.contains(&o.kind.as_str()))
            .find(|o| self.has_line(&o.photo_id, &o.climb_uuid))
    }

    fn origin_out(&self, o: &Origin) -> OriginOut {
        OriginOut {
            kind: o.kind.clone(),
            method: o.method.clone(),
            from_photo: o.from_photo.clone(),
            from_name: o.from_photo.as_deref().map(|p| self.display_name(p)),
            by: climbid_engine_topo::db::email_of(&o.by).map(String::from),
            approved_by: climbid_engine_topo::db::email_of(&o.approved_by).map(String::from),
            at: o.at.clone(),
        }
    }

    /// Where photo `photo`'s line for the climb came from, given what's recorded
    /// for the climb (`rows`, newest first) and whether the photo has the line.
    fn line_origin(&self, photo: &str, rows: &[Origin], has_line: bool) -> Option<LineOrigin> {
        let newest = self.newest_source(rows);
        let own = rows.iter().find(|o| o.photo_id == photo);
        let status = match (has_line, own) {
            (false, Some(o)) if o.kind == "set_aside" => "set_aside",
            (false, _) => return None,
            (true, _) if newest.is_some_and(|n| n.photo_id == photo) => "newest",
            (true, None) => "untracked",
            (true, Some(o)) => match o.kind.as_str() {
                "redrawn" => match newest {
                    Some(n) if o.from_photo.as_deref() == Some(&n.photo_id) && o.seq > n.seq => {
                        "in_sync"
                    }
                    None => "in_sync",
                    _ => "behind",
                },
                "own" => "own_line",
                "kept" => "kept",
                "identify" | "guess" => "guess",
                _ => "older",
            },
        };
        let climb = rows.first().map_or_default(|o| o.climb_uuid.clone());
        Some(LineOrigin {
            photo_id: photo.to_string(),
            photo_name: self.display_name(photo),
            climb_uuid: climb,
            status,
            origin: own.map(|o| self.origin_out(o)),
            check: None,
            newest_photo: newest.map(|n| n.photo_id.clone()),
            newest_name: newest.map(|n| self.display_name(&n.photo_id)),
        })
    }

    /// Where each line on photo `id` came from, in the sidecar's order.
    pub fn photo_origins(&self, id: &str) -> Vec<LineOrigin> {
        let Some(sidecar) = self.read_sidecar(id).ok().flatten() else {
            return vec![];
        };
        let checks = self.store.checks_of_photo(id).unwrap_or_default();
        sidecar
            .lines
            .iter()
            .filter(|l| l.points.len() >= 2)
            .filter_map(|l| {
                let rows = self
                    .store
                    .origins_of_climb(&l.climb_uuid)
                    .unwrap_or_default();
                let mut o = self.line_origin(id, &rows, true)?;
                o.climb_uuid.clone_from(&l.climb_uuid);
                o.check = checks.get(&l.climb_uuid).map(|c| CheckOut::of(c, l));
                Some(o)
            })
            .collect()
    }

    /// Every photo in `crags` with a line for `climb` (or one set aside), the
    /// newest first, then in step with it, then the rest.
    pub fn climb_origins(&self, climb: &str, crags: &Crags) -> Vec<LineOrigin> {
        let rows = self.store.origins_of_climb(climb).unwrap_or_default();
        let photos: Vec<String> = self
            .folder()
            .photos
            .values()
            .filter(|e| self.check_area(e, crags).is_ok())
            .map(|e| e.id.clone())
            .collect();
        let mut out: Vec<LineOrigin> = photos
            .iter()
            .filter_map(|p| {
                let mut o = self.line_origin(p, &rows, self.has_line(p, climb))?;
                o.climb_uuid = climb.to_string();
                Some(o)
            })
            .collect();
        let rank = |s: &str| match s {
            "newest" => 0,
            "in_sync" => 1,
            "set_aside" => 3,
            _ => 2,
        };
        out.sort_by(|a, b| {
            (rank(a.status), &a.photo_name, &a.photo_id).cmp(&(
                rank(b.status),
                &b.photo_name,
                &b.photo_id,
            ))
        });
        out
    }
}

pub(super) async fn photo_origins(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<Vec<LineOrigin>>, ApiError> {
    st.entry_in(&id, &crags(scope))?;
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || Json(st2.photo_origins(&id)))
        .await
        .map_err(ApiError::internal)
}
