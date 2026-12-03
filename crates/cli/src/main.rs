//! `crag-sight`: tools for crag-sight's reference photos.
//!
//! - `crag-sight check <annotations>`: validate route-line sidecars.
//! - `crag-sight desk <photos>`: draw route lines in the browser.

mod check;
mod desk;

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "crag-sight", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Validate every sidecar (*.json) in a folder of annotations.
    Check {
        /// Folder holding <photo-id>.json sidecars.
        annotations: PathBuf,
        /// Photo folder, to check each sidecar's size and hash against its photo.
        #[arg(long)]
        photos: Option<PathBuf>,
        /// crag-pack pack.db, to check climb IDs.
        #[arg(long)]
        pack: Option<PathBuf>,
        /// Print issues as JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Serve the desk annotation tool for a folder of photos.
    Desk {
        /// Photo folder: a crag-map field dump with inventory.json, or any folder of JPEGs.
        photos: PathBuf,
        /// Where sidecars are read and written.
        #[arg(long, default_value = "annotations")]
        annotations: PathBuf,
        /// crag-pack pack.db for the climb list and ID checks.
        #[arg(long)]
        pack: Option<PathBuf>,
        /// Address to listen on. Use 0.0.0.0 to reach it from a tablet on the same network.
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8787)]
        port: u16,
    },
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Check {
            annotations,
            photos,
            pack,
            json,
        } => {
            let ok = check::run(&annotations, photos.as_deref(), pack.as_deref(), json)?;
            std::process::exit(if ok { 0 } else { 1 });
        }
        Command::Desk {
            photos,
            annotations,
            pack,
            host,
            port,
        } => {
            let state = desk::State::load(&photos, &annotations, pack.as_deref())?;
            tokio::runtime::Runtime::new()?.block_on(desk::serve(state, &host, port))
        }
    }
}
