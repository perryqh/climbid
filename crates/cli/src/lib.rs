//! `climbid-engine`: tools for climbid-engine's reference photos.
//!
//! - `climbid-engine check <annotations>`: validate route-line sidecars.
//! - `climbid-engine backup-db <src> <dest>`: copy a database while the server runs.
//! - `climbid-engine annotations import|export`: move annotations between the
//!   database and the older folder layout.
//! - `climbid-engine desk <photos>`: draw route lines in the browser.
//! - `climbid-engine serve`: the web app at climbid.app and the identify API (`POST /v1/identify`).
//! - `climbid-engine sessions list|revoke`: see and end sign-in sessions.
//! - `climbid-engine users list|set|remove`: see and change who is invited, and their roles.
//!
//! [`cli`] parses the command line; [`run`] hands each command to its module.

pub mod accounts;
pub mod check;
pub mod cli;
pub mod database;
pub mod serve;

use cli::{CheckArgs, Cli, Command, DeskArgs};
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
        Command::Serve(args) => serve::run(args)?,
        Command::Sessions { db, action } => accounts::sessions(&db, action)?,
        Command::Users { db, action } => accounts::users(&db, action)?,
        Command::BackupDb { src, dest } => database::backup(&src, &dest)?,
        Command::Db { action } => database::db(action)?,
        Command::Annotations { action } => database::annotations(action)?,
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
    }
    Ok(ExitCode::SUCCESS)
}
