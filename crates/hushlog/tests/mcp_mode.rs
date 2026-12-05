//! MCP server: protocol handshake, the four tools, and the allow-list.
//!
//! Each test starts the real binary as `hushlog serve --mcp`, writes JSON-RPC
//! requests to its stdin and reads one response line at a time. The tools run
//! the real pipeline over fixtures, so the records asserted here are the same
//! v1 records the CLI emits.

mod common;

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

/// A running server, killed when the test ends.
struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Server {
    fn start(args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hushlog"))
            .args(args)
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("hushlog serve should start");
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    /// Start against the shared fixture directory, using the `serve` spelling.
    fn fixture_server() -> Self {
        let root = fixtures_root();
        Self::start(&["serve", "--mcp", "--allow", &root.to_string_lossy()])
    }

    fn send(&mut self, message: &Value) -> Value {
        writeln!(self.stdin, "{message}").expect("write a request");
        self.stdin.flush().expect("flush a request");
        let mut line = String::new();
        let read = self
            .stdout
            .read_line(&mut line)
            .expect("read a response line");
        assert!(read > 0, "the server closed stdout without a response");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad response {line:?}: {e}"))
    }

    fn call(&mut self, method: &str, params: &Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
    }

    fn initialize(&mut self) {
        let response = self.call(
            "initialize",
            &json!({"protocolVersion": "2025-06-18", "capabilities": {}}),
        );
        assert!(
            response.get("result").is_some(),
            "initialize failed: {response}"
        );
        // The client acknowledges initialization; the server must not reply.
        writeln!(
            self.stdin,
            "{}",
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        )
        .expect("write the initialized notification");
        self.stdin.flush().expect("flush");
    }

    fn tool(&mut self, name: &str, arguments: &Value) -> Value {
        let response = self.call("tools/call", &json!({"name": name, "arguments": arguments}));
        response
            .get("result")
            .unwrap_or_else(|| panic!("{name} returned an error: {response}"))
            .clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn fixtures_root() -> PathBuf {
    common::fixture("rust-test-panic.log")
        .parent()
        .expect("a fixture has a parent directory")
        .to_path_buf()
}

fn records(result: &Value) -> &Vec<Value> {
    result["structuredContent"]["records"]
        .as_array()
        .unwrap_or_else(|| panic!("expected a records array: {result}"))
}

#[test]
fn initialize_negotiates_and_lists_the_four_tools() {
    let mut server = Server::fixture_server();
    let response = server.call(
        "initialize",
        &json!({"protocolVersion": "2024-11-05", "capabilities": {}}),
    );
    let result = &response["result"];
    assert_eq!(result["protocolVersion"], "2024-11-05");
    assert_eq!(result["serverInfo"]["name"], "hushlog");
    assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(result["capabilities"]["tools"]["listChanged"], false);

    let listed = server.call("tools/list", &json!({}));
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("tools is an array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("a tool has a name"))
        .collect();
    assert_eq!(
        names,
        ["get_errors", "get_summary", "search", "get_health"],
        "every documented tool must be listed"
    );
}

#[test]
fn get_errors_returns_v1_error_records() {
    let mut server = Server::fixture_server();
    server.initialize();
    let result = server.tool(
        "get_errors",
        &json!({"path": "rust-test-panic.log", "limit": 10}),
    );

    assert_eq!(result["isError"], false, "{result}");
    let records = records(&result);
    assert!(!records.is_empty(), "the fixture has real errors");
    for record in records {
        assert_eq!(record["schema_version"], "1");
        assert_eq!(record["type"], "emit");
        assert_eq!(record["level"], "error");
        assert!(record["message"].as_str().is_some_and(|m| !m.is_empty()));
        assert_eq!(record["folded"], false);
    }
}

#[test]
fn get_summary_accounts_for_every_line() {
    let mut server = Server::fixture_server();
    server.initialize();
    let result = server.tool("get_summary", &json!({"path": "rust-test-panic.log"}));
    let summary = &result["structuredContent"]["summary"];

    assert_eq!(summary["type"], "summary");
    assert_eq!(summary["schema_version"], "1");
    let lines_in = summary["lines_in"].as_u64().expect("lines_in");
    let lines_out = summary["lines_out"].as_u64().expect("lines_out");
    let folded = summary["lines_folded"].as_u64().expect("lines_folded");
    let suppressed = summary["lines_suppressed"]
        .as_u64()
        .expect("lines_suppressed");
    assert!(lines_in > 0);
    assert!(
        summary["errors"].as_u64().is_some_and(|errors| errors > 0),
        "the fixture has real errors"
    );
    assert_eq!(
        lines_in,
        lines_out + folded + suppressed,
        "AGENTS.md section 1: every input line is emitted, folded or counted"
    );
}

#[test]
fn search_uses_the_query_grammar() {
    let mut server = Server::fixture_server();
    server.initialize();
    let result = server.tool(
        "search",
        &json!({
            "path": "rust-test-panic.log",
            "query": "level == error && plain =~ \"panicked\"",
            "limit": 10,
        }),
    );

    assert_eq!(result["isError"], false, "{result}");
    let records = records(&result);
    assert!(!records.is_empty(), "the fixture has panics");
    for record in records {
        assert_eq!(record["level"], "error");
        assert!(
            record["message"]
                .as_str()
                .is_some_and(|message| message.contains("panicked")),
            "the query must filter: {record}"
        );
    }
}

#[test]
fn a_limit_caps_the_records_and_says_so() {
    let mut server = Server::fixture_server();
    server.initialize();
    let result = server.tool(
        "get_errors",
        &json!({"path": "rust-test-panic.log", "limit": 1}),
    );

    assert_eq!(records(&result).len(), 1);
    assert_eq!(
        result["structuredContent"]["truncated"], true,
        "a cut result must admit it was cut"
    );
    assert_eq!(result["structuredContent"]["count"], 1);
}

#[test]
fn get_health_reports_the_loaded_rules_and_roots() {
    // The flag alone is the switch; `serve` is optional.
    let root = fixtures_root();
    let mut server = Server::start(&["--mcp", "--allow", &root.to_string_lossy()]);
    server.initialize();
    let result = server.tool("get_health", &json!({}));
    let health = &result["structuredContent"];

    assert_eq!(health["status"], "ok");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert!(
        health["rules"].as_u64().is_some_and(|rules| rules > 0),
        "rule count must be real: {health}"
    );
    assert!(
        health["packs"].as_u64().is_some_and(|packs| packs >= 16),
        "the built-in packs must be loaded: {health}"
    );
    let roots = health["allowed_roots"]
        .as_array()
        .expect("allowed roots is an array");
    assert_eq!(roots.len(), 1, "one --allow root was given");
}

#[test]
fn a_path_outside_the_allow_list_is_refused() {
    let outside = std::env::temp_dir().join(format!(
        "hushlog-mcp-outside-{}-{}.log",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ));
    std::fs::write(&outside, "error: outside the root\n").expect("write the outside file");

    let mut server = Server::fixture_server();
    server.initialize();
    let result = server.tool(
        "get_errors",
        &json!({"path": outside.to_string_lossy(), "limit": 10}),
    );
    let _ = std::fs::remove_file(&outside);

    assert_eq!(result["isError"], true, "{result}");
    let message = result["content"][0]["text"].as_str().expect("error text");
    assert!(
        message.contains("outside the allowed roots"),
        "the refusal must name the allow-list: {message}"
    );
}

#[test]
fn missing_arguments_and_unknown_tools_are_tool_errors() {
    let mut server = Server::fixture_server();
    server.initialize();

    let missing = server.tool("get_errors", &json!({}));
    assert_eq!(missing["isError"], true);
    assert!(
        missing["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("path")),
        "{missing}"
    );

    let unknown = server.tool("get_everything", &json!({}));
    assert_eq!(unknown["isError"], true);
    assert!(
        unknown["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("unknown tool")),
        "{unknown}"
    );
}

#[test]
fn anonymize_masks_values_in_returned_records() {
    let dir = std::env::temp_dir().join(format!("hushlog-mcp-anon-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the scratch root");
    let log = dir.join("app.log");
    std::fs::write(&log, "error: upstream 203.0.113.9 refused the request\n")
        .expect("write the log");

    let mut server = Server::start(&[
        "serve",
        "--mcp",
        "--anonymize",
        "--allow",
        &dir.to_string_lossy(),
    ]);
    server.initialize();
    let result = server.tool("get_errors", &json!({"path": "app.log", "limit": 10}));
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(result["isError"], false, "{result}");
    let records = records(&result);
    assert_eq!(records.len(), 1, "{result}");
    let raw = records[0]["raw"].as_str().expect("raw text");
    assert!(
        !raw.contains("203.0.113.9"),
        "the address must be masked: {raw}"
    );
    assert!(
        raw.contains("10."),
        "the replacement is a private address: {raw}"
    );
}

#[test]
fn a_relative_path_is_tried_against_every_allowed_root() {
    let tag = format!(
        "{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    );
    let first = std::env::temp_dir().join(format!("hushlog-mcp-root-a-{tag}"));
    let second = std::env::temp_dir().join(format!("hushlog-mcp-root-b-{tag}"));
    for dir in [&first, &second] {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).expect("create a scratch root");
    }
    std::fs::write(second.join("app.log"), "error: in the second root\n").expect("write the log");

    let mut server = Server::start(&[
        "serve",
        "--mcp",
        "--allow",
        &first.to_string_lossy(),
        "--allow",
        &second.to_string_lossy(),
    ]);
    server.initialize();
    let result = server.tool("get_errors", &json!({"path": "app.log", "limit": 5}));
    for dir in [&first, &second] {
        let _ = std::fs::remove_dir_all(dir);
    }

    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(records(&result).len(), 1, "{result}");
}

#[test]
fn a_parse_error_is_reported_and_does_not_stop_the_server() {
    let mut server = Server::fixture_server();
    writeln!(server.stdin, "{{ not json").expect("write malformed input");
    server.stdin.flush().expect("flush");

    let mut line = String::new();
    server
        .stdout
        .read_line(&mut line)
        .expect("read the parse error");
    let error: Value = serde_json::from_str(&line).expect("a JSON-RPC error response");
    assert_eq!(error["error"]["code"], -32700);
    assert_eq!(error["id"], Value::Null);

    let pong = server.call("ping", &json!({}));
    assert_eq!(pong["result"], json!({}), "the server is still alive");
}
