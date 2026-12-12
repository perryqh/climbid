//! The command line's integration tests, one test binary: flags and defaults
//! (`cli`), the real binary as an MCP server (`mcp_stdio`), and opening the
//! annotations database (`open_annotations`), and archiving and restoring the
//! reference photos (`references`).

mod cli;
mod mcp_stdio;
mod open_annotations;
mod references;
