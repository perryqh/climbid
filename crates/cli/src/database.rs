//! `climbid-engine backup-db`, `db merge` and `annotations import|export`: work
//! on the database file itself.

use crate::cli::{AnnotationsAction, DbAction};
use climbid_engine_topo::store::Store;
use std::path::Path;

/// `backup-db`: a consistent copy, safe while the server writes.
pub fn backup(src: &Path, dest: &Path) -> anyhow::Result<()> {
    climbid_engine_topo::store::snapshot(src, dest)?;
    println!("Copied {} to {}", src.display(), dest.display());
    Ok(())
}

/// `db merge`.
pub fn db(action: DbAction) -> anyhow::Result<()> {
    match action {
        DbAction::Merge { from, to } => {
            let merged = climbid_engine_server::merge::merge(&from, &to)?;
            print!("{}: {merged}", to.display());
        }
    }
    Ok(())
}

/// `annotations import|export`.
pub fn annotations(action: AnnotationsAction) -> anyhow::Result<()> {
    match action {
        AnnotationsAction::Import { folder, db } => {
            let n = Store::open(&db)?.import_folder(&folder)?;
            println!(
                "Imported {n} from {} into {}",
                folder.display(),
                db.display()
            );
        }
        AnnotationsAction::Export { db, folder } => {
            anyhow::ensure!(db.is_file(), "no database at {}", db.display());
            Store::open(&db)?.export_folder(&folder)?;
            println!("Wrote {} out to {}", db.display(), folder.display());
        }
    }
    Ok(())
}
