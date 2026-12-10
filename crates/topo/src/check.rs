//! Validate every sidecar in the annotations.

use crate::folder::Folder;
use crate::format::Sidecar;
use crate::pack::Pack;
use crate::photo::PhotoFacts;
use crate::store::Store;
use crate::validate::{self, Issue, Level};
use anyhow::Result;
use serde::Serialize;
use std::path::Path;

#[derive(Serialize)]
pub struct FileReport {
    pub file: String,
    pub lines: usize,
    pub issues: Vec<Issue>,
}

/// Checks every sidecar in `annotations` (a database, or a folder of `*.json`).
/// Returns the reports, sorted by photo id.
pub fn check_folder(
    annotations: &Path,
    photos: Option<&Path>,
    pack: Option<&Pack>,
) -> Result<Vec<FileReport>> {
    check_store(&Store::open_any(annotations)?, photos, pack)
}

/// Checks every sidecar in `store`. Each report's `file` is `<photo id>.json`.
pub fn check_store(
    store: &Store,
    photos: Option<&Path>,
    pack: Option<&Pack>,
) -> Result<Vec<FileReport>> {
    let folder = photos.map(Folder::open).transpose()?;
    let mut out = Vec::new();
    for (stem, text) in store.sidecars()? {
        let file = format!("{stem}.json");
        let sidecar = match Sidecar::from_json(&text) {
            Ok(s) => s,
            Err(e) => {
                out.push(FileReport {
                    file,
                    lines: 0,
                    issues: vec![Issue {
                        level: Level::Error,
                        at: "(file)".into(),
                        message: e.to_string(),
                    }],
                });
                continue;
            }
        };
        let mut issues = Vec::new();
        let facts = match folder.as_ref() {
            None => None,
            Some(f) => {
                if let Some(entry) = f.photos.get(&stem) {
                    Some(PhotoFacts::read(&entry.path)?)
                } else {
                    issues.push(Issue {
                        level: Level::Warning,
                        at: "photo".into(),
                        message: format!("no photo named {stem}.jpg in the photo folder"),
                    });
                    None
                }
            }
        };
        let ctx = validate::Context {
            file_stem: Some(&stem),
            photo: facts.as_ref(),
            pack,
        };
        issues.splice(0..0, validate::validate(&sidecar, &ctx));
        out.push(FileReport {
            file,
            lines: sidecar.lines.len(),
            issues,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_every_sidecar_in_a_database_or_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let ok = r#"{"schema": "climbid-engine/topo@1",
            "photo": {"id": "a", "width": 40, "height": 30},
            "lines": [], "updated_at": "2026-12-04T00:00:00Z"}"#;
        let db = dir.path().join("annotations.db");
        let s = Store::open(&db).unwrap();
        s.put_sidecar("a", ok, false).unwrap();
        s.put_sidecar("b", ok, false).unwrap(); // stored under the wrong photo
        s.put_sidecar("c", "{oops", false).unwrap();
        s.set_name("a", Some("not a sidecar")).unwrap();
        s.export_folder(&dir.path().join("folder")).unwrap();
        for path in [db, dir.path().join("folder")] {
            let r = check_folder(&path, None, None).unwrap();
            let files: Vec<_> = r.iter().map(|r| r.file.as_str()).collect();
            assert_eq!(files, ["a.json", "b.json", "c.json"], "{}", path.display());
            assert!(r[0].issues.is_empty(), "{:?}", r[0].issues);
            assert!(r[1].issues.iter().any(|i| i.level == Level::Error));
            assert_eq!(r[2].issues[0].at, "(file)");
        }
    }
}
