//! `climbid-engine references archive|restore`: move every reference photo and
//! its records aside, to start again with none, and put them back.

use crate::cli::ReferencesAction;
use climbid_engine_store::archive::{self, Folders};

pub fn run(action: ReferencesAction) -> anyhow::Result<()> {
    match action {
        ReferencesAction::Archive {
            db,
            photos,
            captures,
            keep_dir,
            to,
        } => {
            let folders = Folders {
                photos,
                captures,
                keep_dir,
            };
            let m = archive::archive(&db, &folders, &to)?;
            print!(
                "Archived {} rows and {} folders into {}:\n{m}",
                m.total_rows(),
                m.folders.len(),
                to.display()
            );
        }
        ReferencesAction::Restore { db, from } => {
            let m = archive::restore(&db, &from)?;
            print!(
                "Put back {} rows and {} folders from {}:\n{m}",
                m.total_rows(),
                m.folders.len(),
                from.display()
            );
        }
    }
    Ok(())
}
