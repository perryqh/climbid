//! The MCP server's integration tests, one test binary: over the in-memory
//! pipe (`mcp`) and over HTTP (`http`), sharing the fixtures in `common`.

mod common;
mod http;
mod mcp;
