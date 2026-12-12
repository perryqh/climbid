//! `climbid-engine mcp` as an MCP client such as Claude Code starts it: the
//! real binary, JSON-RPC over its stdin and stdout. Nothing but protocol may
//! reach stdout; notes go to stderr.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

/// The response to request `id`, skipping anything else the server sends.
fn response(
    lines: &mut impl Iterator<Item = std::io::Result<String>>,
    id: u64,
) -> serde_json::Value {
    for line in lines {
        let line = line.unwrap();
        let v: serde_json::Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("not JSON-RPC on stdout: {line:?}: {e}"));
        if v["id"] == id {
            return v;
        }
    }
    panic!("the server closed stdout before answering {id}");
}

#[test]
fn starts_over_stdio_lists_its_tools_and_answers_a_tool() {
    let dir = tempfile::tempdir().unwrap();
    // A pack is all lookup_climb needs: the database isn't opened for it.
    climbid_engine_topo::pack::testing::write(&dir.path().join("pack.db"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_climbid-engine"))
        .args(["mcp", "--data"])
        .arg(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut send = move |v: serde_json::Value| {
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    };
    send(
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "test", "version": "0"}}}),
    );
    let init = response(&mut lines, 1);
    assert_eq!(init["result"]["serverInfo"]["name"], "climbid", "{init}");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    assert!(init["result"]["capabilities"]["resources"].is_object());
    send(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    send(serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let tools = response(&mut lines, 2);
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"identify_photo") && names.contains(&"approve_suggestion"),
        "{names:?}"
    );

    send(
        serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
        "name": "lookup_climb", "arguments": {"name": "pedestal"}}}),
    );
    let found = response(&mut lines, 3);
    assert_eq!(
        found["result"]["structuredContent"]["climbs"][0]["name"], "Pedestal Route",
        "{found}"
    );

    drop(send); // Closes stdin.
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "exits cleanly when stdin closes: {out:?}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("climbid mcp: lookup_climb ok"), "{stderr}");
    assert!(stderr.contains("writes off"), "{stderr}");
}
