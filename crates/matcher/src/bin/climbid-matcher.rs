//! `climbid-matcher`: the matcher's own tools, run against a copy of the reference
//! photos and annotations.
//!
//! - `climbid-matcher eval-lines <photos>`: project each photo's lines onto the others and score them.
//! - `climbid-matcher identify <photo>`: find which reference photo a new photo shows and draw its lines.
//! - `climbid-matcher eval-identify <photos>`: measure false matches and answer rate.
//!
//! These lived in `climbid-engine` until the matcher moved to its own repo; the
//! server binary keeps only what serves the app.

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "climbid-matcher", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Project every annotated photo's lines onto the other photos of the same rock and
    /// score them against the lines drawn there. Writes report.md, report.json and overlays.
    EvalLines {
        /// Photo folder (as for `desk`).
        photos: PathBuf,
        /// The database (climbid.db), or a folder of <photo-id>.json sidecars (read-only).
        #[arg(long, default_value = "climbid.db")]
        annotations: PathBuf,
        /// Output folder.
        #[arg(long, default_value = "eval-lines")]
        out: PathBuf,
        /// Score only the gold test set: reference photos' lines projected onto
        /// held-out test photos, against the test lines a person drew.
        #[arg(long)]
        gold: bool,
        /// Use only lines a person drew, on both photos of every pair: leaves out
        /// lines that were carried, pre-filled as guesses, or confirmed as guessed,
        /// which would agree with a carry by construction.
        #[arg(long)]
        hand_only: bool,
    },
    /// Identify the wall in a photo: match it against the annotated reference photos taken
    /// nearby and draw their route lines onto it. Writes identify.json and overlay.jpg.
    Identify {
        /// The new photo (JPEG).
        photo: PathBuf,
        /// Reference photo folder (as for `desk`).
        #[arg(long)]
        photos: PathBuf,
        /// The database (climbid.db), or a folder of <photo-id>.json sidecars (read-only).
        #[arg(long, default_value = "climbid.db")]
        annotations: PathBuf,
        /// Where reference features are cached between runs.
        #[arg(long, default_value = "target/feature-cache")]
        cache: PathBuf,
        /// Skip references farther than this from the photo's GPS, in metres.
        #[arg(long, default_value_t = climbid_engine_matcher::identify::RADIUS_M)]
        radius: f64,
        /// Use the photo's own sidecar as a reference too (by default a photo is held out
        /// from its own identification, so reference photos can be used as tests).
        #[arg(long)]
        include_self: bool,
        /// Output folder.
        #[arg(long, default_value = "identify")]
        out: PathBuf,
    },
    /// Measure identify's precision and answer rate: on reference photos held out, on
    /// the same photos with their whole rock held out, on labelled field photos and on
    /// a folder of negative photos. Writes report.md and report.json.
    EvalIdentify {
        /// Reference photo folder (as for `desk`).
        photos: PathBuf,
        /// The database (climbid.db), or a folder of <photo-id>.json sidecars (read-only).
        #[arg(long, default_value = "climbid.db")]
        annotations: PathBuf,
        /// labels.json: which references' rock each unannotated field photo shows.
        #[arg(long)]
        labels: Option<PathBuf>,
        /// Folder of JPEGs that show no reference rock (`scripts/fetch_negatives.sh`).
        #[arg(long)]
        negatives: Option<PathBuf>,
        /// Where features are cached between runs.
        #[arg(long, default_value = "target/feature-cache")]
        cache: PathBuf,
        #[arg(long, default_value_t = climbid_engine_matcher::identify::RADIUS_M)]
        radius: f64,
        /// Folder of features read on the phone (`<sha256>.xfd`, from
        /// crates/extract-wasm/bench/browser_extract.cjs): run each query with them
        /// too, and report every answer that changes (issue 151).
        #[arg(long)]
        phone_features: Option<PathBuf>,
        /// Output folder.
        #[arg(long, default_value = "eval-identify")]
        out: PathBuf,
    },
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::EvalLines {
            photos,
            annotations,
            out,
            gold,
            hand_only,
        } => {
            let params = climbid_engine_matcher::transfer::Params::default();
            let report = climbid_engine_matcher::eval::run(
                &photos,
                &annotations,
                &out,
                &params,
                gold,
                hand_only,
            )?;
            print!(
                "{}",
                climbid_engine_matcher::eval::markdown(&report)
                    .split("\n## Pairs")
                    .next()
                    .unwrap_or("")
            );
            println!("\nFull report: {}", out.join("report.md").display());
            Ok(())
        }
        Command::Identify {
            photo,
            photos,
            annotations,
            cache,
            radius,
            include_self,
            out,
        } => {
            use climbid_engine_matcher::identify;
            let index = identify::Index::build(&photos, &annotations, &cache)?;
            let stem = photo
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let exclude: Vec<&str> = if include_self {
                vec![]
            } else {
                vec![stem.as_str()]
            };
            let params = climbid_engine_matcher::transfer::Params::default();
            let id = identify::run(&index, &photo, &exclude, radius, &out, &params)?;
            print!("{}", identify::summary(&id));
            println!(
                "Wrote {} and {}",
                out.join("identify.json").display(),
                out.join("overlay.jpg").display()
            );
            Ok(())
        }
        Command::EvalIdentify {
            photos,
            annotations,
            labels,
            negatives,
            cache,
            radius,
            phone_features,
            out,
        } => {
            use climbid_engine_matcher::eval_identify as ev;
            let labels: ev::Labels = match &labels {
                Some(f) => serde_json::from_str(&std::fs::read_to_string(f)?)?,
                None => ev::Labels::default(),
            };
            let index =
                climbid_engine_matcher::identify::Index::build(&photos, &annotations, &cache)?;
            let params = climbid_engine_matcher::transfer::Params::default();
            let report = ev::run(
                &index,
                &photos,
                &labels,
                negatives.as_deref(),
                &cache,
                radius,
                &params,
                phone_features.as_deref(),
            )?;
            std::fs::create_dir_all(&out)?;
            let md = ev::markdown(&report);
            std::fs::write(out.join("report.md"), &md)?;
            std::fs::write(
                out.join("report.json"),
                serde_json::to_string_pretty(&report)?,
            )?;
            print!("{}", md.split("\n## Every query").next().unwrap_or(""));
            println!("\nFull report: {}", out.join("report.md").display());
            Ok(())
        }
    }
}
