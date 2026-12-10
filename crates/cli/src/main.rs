//! The `climbid-engine` command. Parsing is in `cli.rs`, the work in the library.

use clap::Parser;

fn main() -> anyhow::Result<std::process::ExitCode> {
    climbid_engine::run(climbid_engine::cli::Cli::parse())
}
