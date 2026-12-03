//! `crag-sight`: tools for crag-sight's reference photos.
//!
//! - `crag-sight check <annotations>`: validate route-line sidecars.
//! - `crag-sight desk <photos>`: draw route lines in the browser.
//! - `crag-sight eval-lines <photos>`: project each photo's lines onto the others and score them.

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
    /// Project every annotated photo's lines onto the other photos of the same rock and
    /// score them against the lines drawn there. Writes report.md, report.json and overlays.
    EvalLines {
        /// Photo folder (as for `desk`).
        photos: PathBuf,
        #[arg(long, default_value = "annotations")]
        annotations: PathBuf,
        /// Output folder.
        #[arg(long, default_value = "eval-lines")]
        out: PathBuf,
        /// Feature matcher: xfeat (learned, default) or brief (baseline).
        #[arg(long, default_value = "xfeat")]
        matcher: String,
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
        Command::EvalLines {
            photos,
            annotations,
            out,
            matcher,
        } => {
            use crag_sight_project::matcher::Kind;
            let kind = match matcher.as_str() {
                "xfeat" => Kind::Xfeat,
                "brief" => Kind::Brief,
                other => anyhow::bail!("unknown matcher {other:?}; use xfeat or brief"),
            };
            let params = crag_sight_project::transfer::Params::default();
            let report = crag_sight_project::eval::run(&photos, &annotations, &out, &params, kind)?;
            print!(
                "{}",
                crag_sight_project::eval::markdown(&report)
                    .split("\n## Pairs")
                    .next()
                    .unwrap_or("")
            );
            println!("\nFull report: {}", out.join("report.md").display());
            Ok(())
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
