//! `climbid-engine`: tools for climbid-engine's reference photos.
//!
//! - `climbid-engine check <annotations>`: validate route-line sidecars.
//! - `climbid-engine backup-db <src> <dest>`: copy a database while the server runs.
//! - `climbid-engine annotations import|export`: move annotations between the
//!   database and the older folder layout.
//! - `climbid-engine references archive|restore`: move every reference photo
//!   and its records aside to start again, and back.
//! - `climbid-engine identify-check --url <server>`: try a running server's
//!   identify on its own photos (staging runs it on each build).
//! - `climbid-engine desk <photos>`: draw route lines in the browser.
//! - `climbid-engine serve`: the web app at climbid.app and the identify API (`POST /v1/identify`).
//! - `climbid-engine sessions list|revoke`: see and end sign-in sessions.
//! - `climbid-engine users list|set|remove`: see and change who is invited, and their roles.
//! - `climbid-engine mcp --data <dir>`: the operator's MCP server over stdio
//!   (`serve --mcp` serves the same tools at `/mcp`).
//!
//! [`cli`] parses the command line; [`run`] hands each command to its module.

pub mod accounts;
pub mod check;
pub mod cli;
pub mod database;
pub mod identify_check;
pub mod references;
pub mod serve;

use cli::{CheckArgs, Cli, Command, DeskArgs, McpArgs};
use climbid_engine_server::desk;
use std::process::ExitCode;

/// Runs one parsed command. Fails only on errors; `check` finding problems in the
/// sidecars is an exit code of 1, not an error.
pub fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    match cli.command {
        Command::Check(CheckArgs {
            annotations,
            photos,
            pack,
            json,
        }) => {
            let ok = check::run(&annotations, photos.as_deref(), pack.as_deref(), json)?;
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Command::IdentifyCheck(a) => {
            let ok = identify_check::run(&a)?;
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Command::Serve(args) => serve::run(args)?,
        Command::Sessions { db, action } => accounts::sessions(&db, action)?,
        Command::Users { db, action } => accounts::users(&db, action)?,
        Command::BackupDb { src, dest } => database::backup(&src, &dest)?,
        Command::Db { action } => database::db(action)?,
        Command::Annotations { action } => database::annotations(action)?,
        Command::References { action } => references::run(action)?,
        Command::Desk(DeskArgs {
            photos,
            annotations,
            pack,
            host,
            port,
        }) => {
            let state = desk::State::load(&photos, &annotations, pack.as_deref())?;
            tokio::runtime::Runtime::new()?.block_on(desk::serve(state, &host, port))?;
        }
        Command::Mcp(args) => climbid_engine_mcp::run(mcp_config(args))?,
    }
    Ok(ExitCode::SUCCESS)
}

/// The MCP server's config: the data folder's layout, with each flag given
/// taking the place of its part.
pub fn mcp_config(a: McpArgs) -> climbid_engine_mcp::Config {
    let mut c = climbid_engine_mcp::Config::from_data(&a.data);
    if let Some(p) = a.photos {
        c.photos = p;
    }
    if let Some(p) = a.db {
        c.db = p;
    }
    if let Some(p) = a.pack {
        c.pack = Some(p);
    }
    if let Some(p) = a.cache {
        c.cache = p;
    }
    if let Some(p) = a.captures {
        c.captures = Some(p);
    }
    if let Some(p) = a.keep_dir {
        c.keep_dir = Some(p);
    }
    c.eval_dir = a.eval;
    c.radius_m = a.radius;
    c.operator = a.operator;
    c.allow_writes = a.allow_writes;
    c
}
