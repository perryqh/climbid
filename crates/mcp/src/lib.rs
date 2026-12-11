//! The operator's MCP server (Model Context Protocol): run, debug and maintain
//! `ClimbID` from an AI agent such as Claude Code. It's for Perry and crag
//! admins, not a public API (docs/GOALS.md: `ClimbID` is not an open platform),
//! so there are no tools for browsing or planning climbs.
//!
//! `climbid-engine mcp --data <dir>` serves it over stdio on the operator's
//! own machine; `climbid-engine serve --mcp` serves the same tools at `/mcp`
//! on the live server ([`http`]). It opens the same data folder `serve` uses (photos, captures,
//! `climbid.db`, `pack.db`) and calls the matcher, the stores and the server's
//! own logic in process: never the HTTP API. The tools and resources are in
//! [`tools`]; setup and the tool list are in docs/mcp.md.
//!
//! Privacy, as for the server: logs name the tool and how it ended, never a
//! location or a photo, and nothing a tool reads is copied anywhere.

pub mod eval;
pub mod explain;
pub mod http;
pub mod tools;

use anyhow::{Context, Result};
use climbid_engine_matcher::identify::Index;
use climbid_engine_server::desk;
use climbid_engine_server::serve::{OperatorParts, Server};
use climbid_engine_store::accounts::{Accounts, Who};
use climbid_engine_topo::folder::Folder;
use climbid_engine_topo::pack::Pack;
use climbid_engine_topo::store::Store;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where the data is, and what the operator may do.
#[derive(Debug, Clone)]
pub struct Config {
    /// Reference photo folder (`<data>/photos`).
    pub photos: PathBuf,
    /// The server's one database (`<data>/climbid.db`). Must exist.
    pub db: PathBuf,
    /// climbid-data's pack, when there is one (`<data>/pack.db`).
    pub pack: Option<PathBuf>,
    /// Reference features cached between runs (`<data>/cache`).
    pub cache: PathBuf,
    /// Photos from the web capture page, read with the photos (`<data>/captures`).
    pub captures: Option<PathBuf>,
    /// Opted-in photos: suggestions' photos are under `suggestions/` (`<data>/kept`).
    pub keep_dir: Option<PathBuf>,
    /// Where `eval-identify` reports are (`report-*.md`), for the newest one.
    pub eval_dir: PathBuf,
    /// Skip references farther than this from a photo's location, in metres.
    pub radius_m: f64,
    /// Turn on the write tools (approve and reject suggestions).
    pub allow_writes: bool,
    /// The invited account the operator acts as: scopes the review queues and
    /// coverage to its crags, and is who write tools decide as. None: read
    /// everything, write nothing.
    pub operator: Option<String>,
}

impl Config {
    /// The layout `serve` keeps under one folder (as on the server,
    /// `/srv/climbid-engine`). Optional parts are on only when they exist.
    pub fn from_data(data: &Path) -> Self {
        let there = |name: &str| Some(data.join(name)).filter(|p| p.exists());
        Self {
            photos: data.join("photos"),
            db: data.join("climbid.db"),
            pack: there("pack.db"),
            cache: data.join("cache"),
            captures: there("captures"),
            keep_dir: there("kept"),
            eval_dir: PathBuf::from("eval"),
            radius_m: climbid_engine_matcher::identify::RADIUS_M,
            allow_writes: false,
            operator: None,
        }
    }
}

impl Config {
    /// For the tools served from inside `serve`, which act on the live server
    /// and read no data folder of their own: nothing here is read.
    pub(crate) fn served() -> Self {
        Self {
            photos: PathBuf::new(),
            db: PathBuf::new(),
            pack: None,
            cache: PathBuf::new(),
            captures: None,
            keep_dir: None,
            eval_dir: PathBuf::new(),
            radius_m: climbid_engine_matcher::identify::RADIUS_M,
            allow_writes: false,
            operator: None,
        }
    }
}

/// The data, opened once: the server's state with every part this folder has.
pub struct Opened {
    pub server: Arc<Server>,
    /// The operator's account, from [`Config::operator`].
    pub who: Option<Who>,
}

impl Opened {
    /// Opens the database and folders and builds the reference index (features
    /// come from the cache, so only new photos cost time). Blocking.
    pub fn open(c: &Config) -> Result<Self> {
        anyhow::ensure!(
            c.db.is_file(),
            "{} doesn't exist: pass --data with the folder `serve` uses, or --db",
            c.db.display()
        );
        anyhow::ensure!(
            c.photos.is_dir(),
            "{} isn't a folder: pass --data with the folder `serve` uses, or --photos",
            c.photos.display()
        );
        let captures = c
            .captures
            .as_deref()
            .map(climbid_engine_store::capture::Store::open)
            .transpose()?;
        let extra: Vec<&Path> = captures
            .iter()
            .map(climbid_engine_store::capture::Store::dir)
            .collect();
        let store = Arc::new(Store::open(&c.db)?);
        let mut indexed = Folder::open_all(&c.photos, &extra)?;
        let deleted = desk::deleted_ids(&store)?;
        indexed.photos.retain(|id, _| !deleted.contains(id));
        std::fs::create_dir_all(&c.cache)
            .with_context(|| format!("creating {}", c.cache.display()))?;
        let index = Index::build_from(&indexed, &store, &c.cache)?;
        let desk = desk::State::from_folder(
            Folder::open_all(&c.photos, &extra)?,
            store.clone(),
            c.pack.as_deref(),
        )?;
        let keep = |sub: &str| c.keep_dir.as_ref().map(|k| k.join(sub));
        let parts = OperatorParts {
            desk: Some((desk, c.cache.clone())),
            reports: Some(climbid_engine_store::reports::Reports::open(
                &c.db,
                keep("reports"),
            )?),
            captures,
            suggestions: Some(climbid_engine_store::suggestions::Suggestions::open(
                &c.db,
                keep("suggestions"),
            )?),
            metrics: Some(climbid_engine_store::metrics::Metrics::open(&c.db)?),
        };
        let who = match &c.operator {
            Some(email) => Some(
                Accounts::open(&c.db, &[], &[])?
                    .who_by_email(email)?
                    .with_context(|| format!("{email} isn't invited in {}", c.db.display()))?,
            ),
            None => None,
        };
        Ok(Self {
            server: Arc::new(Server::operator(index, c.radius_m, parts)),
            who,
        })
    }

    /// The pack, when the data has one.
    pub fn pack(&self) -> Option<Arc<Pack>> {
        self.server.desk().and_then(|d| d.pack())
    }
}

/// Serves the tools over stdin and stdout until the client hangs up.
pub fn run(config: Config) -> Result<()> {
    tokio::runtime::Runtime::new()?.block_on(async {
        use rmcp::ServiceExt;
        eprintln!(
            "climbid mcp: data {}, writes {}",
            config.db.display(),
            if config.allow_writes { "on" } else { "off" }
        );
        let service = tools::Operator::new(config)
            .serve(rmcp::transport::stdio())
            .await
            .context("starting the MCP server on stdio")?;
        service.waiting().await?;
        Ok(())
    })
}
