//! The command line's integration tests, one test binary: flags and defaults
//! (`cli`), trying a running server's identify on its own photos
//! (`identify_check`), the real binary as an MCP server (`mcp_stdio`), opening
//! the annotations database (`open_annotations`), and archiving and restoring
//! the reference photos (`references`).

mod cli;
mod identify_check;
mod mcp_stdio;
mod open_annotations;
mod references;
