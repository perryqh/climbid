//! `climbid-engine check`: validate every sidecar in a folder.

use anyhow::Result;
use climbid_engine_topo::check::check_folder;
use climbid_engine_topo::pack::Pack;
use climbid_engine_topo::validate::Level;
use std::path::Path;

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
