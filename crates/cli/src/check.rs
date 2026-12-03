//! `climbid-engine check`: validate every sidecar in a folder.

use anyhow::{Context, Result};
use climbid_engine_topo::folder::Folder;
use climbid_engine_topo::format::Sidecar;
use climbid_engine_topo::pack::Pack;
use climbid_engine_topo::photo::PhotoFacts;
use climbid_engine_topo::validate::{self, Issue, Level};
use serde::Serialize;
use std::path::Path;

#[derive(Serialize)]
pub struct FileReport {
    pub file: String,
    pub lines: usize,
    pub issues: Vec<Issue>,
}

/// Checks every `*.json` in `annotations`. Returns the reports, sorted by file name.
pub fn check_folder(
    annotations: &Path,
    photos: Option<&Path>,
    pack: Option<&Pack>,
) -> Result<Vec<FileReport>> {
    let folder = photos.map(Folder::open).transpose()?;
    let mut files: Vec<_> = std::fs::read_dir(annotations)
        .with_context(|| format!("listing {}", annotations.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for path in files {
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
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
            Some(f) => match f.photos.get(&stem) {
                Some(entry) => Some(PhotoFacts::read(&entry.path)?),
                None => {
                    issues.push(Issue {
                        level: Level::Warning,
                        at: "photo".into(),
                        message: format!("no photo named {stem}.jpg in the photo folder"),
                    });
                    None
                }
            },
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

pub fn run(
    annotations: &Path,
    photos: Option<&Path>,
    pack: Option<&Path>,
    json: bool,
) -> Result<bool> {
    let pack = pack.map(Pack::open).transpose()?;
    let reports = check_folder(annotations, photos, pack.as_ref())?;
    let errors = reports
        .iter()
        .flat_map(|r| &r.issues)
        .filter(|i| i.level == Level::Error)
        .count();
    let warnings = reports
        .iter()
        .flat_map(|r| &r.issues)
        .filter(|i| i.level == Level::Warning)
        .count();
    if json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
    } else {
        for r in &reports {
            for i in &r.issues {
                let level = match i.level {
                    Level::Error => "error",
                    Level::Warning => "warning",
                };
                println!("{}: {level}: {}: {}", r.file, i.at, i.message);
            }
        }
        let lines: usize = reports.iter().map(|r| r.lines).sum();
        println!(
            "{} sidecars, {lines} lines: {errors} errors, {warnings} warnings{}",
            reports.len(),
            if pack.is_none() {
                " (no --pack, climb IDs not checked against OpenBeta)"
            } else {
                ""
            }
        );
    }
    Ok(errors == 0)
}
