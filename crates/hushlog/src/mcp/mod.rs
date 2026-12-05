//! The Model Context Protocol server. **Owner: WP6.**
//!
//! `hushlog serve --mcp` speaks JSON-RPC 2.0 over stdin/stdout, one message per
//! line, and exposes four tools over the v1 JSON contract: `get_errors`,
//! `get_summary`, `search` and `get_health`. Every tool reads a log file inside
//! the server's allow-list by running the real pipeline in-process; nothing is
//! sent off the machine, and the tool result says when a `limit` cut it short.
//!
//! # Framing
//!
//! MCP's stdio transport is newline-delimited JSON: each message is one line
//! with no embedded newline. Diagnostics go to stderr, never stdout, because
//! stdout carries the protocol and a stray byte would break the client.
//!
//! # Losslessness
//!
//! The tools are views, not filters: a record that is not returned is still in
//! the file, and `truncated: true` says a limit stopped the read. `get_health`
//! reports the exact rule and pack counts the binary loaded.

mod tools;

use std::io::{self, BufRead as _, BufWriter, Write};

use anyhow::Result;
use hushlog_rules::RuleClassifier;
use serde_json::{Value, json};

use crate::args::{self, Config};
use tools::Tools;

/// The newest MCP revision this server implements.
const LATEST_PROTOCOL: &str = "2025-06-18";

/// The revisions the server will echo back when a client asks for one.
const SUPPORTED_PROTOCOLS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];

/// Run the server until stdin closes, `shutdown` arrives, or the client exits.
///
/// # Errors
///
/// Returns an error if the rule packs cannot load, an allowed root cannot be
/// resolved, or stdin/stdout fails. A malformed request is answered with a
/// JSON-RPC error and does not stop the server.
pub(crate) fn run(config: &Config) -> Result<i32> {
    let packs = args::load_packs(&config.rules)?;
    let rule_count = RuleClassifier::new(&packs)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
        .rules()
        .len();
    let tools = Tools::new(config, rule_count, packs.len())?;
    Server {
        config: config.clone(),
        tools,
    }
    .serve()
}

/// The protocol loop and the state every request shares.
struct Server {
    config: Config,
    tools: Tools,
}

impl Server {
    fn serve(self) -> Result<i32> {
        let stdin = io::stdin();
        let mut reader = stdin.lock();
        let stdout = io::stdout();
        let mut out = BufWriter::new(stdout.lock());
        let mut line = String::new();

        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                return Ok(0);
            }
            if line.trim().is_empty() {
                continue;
            }

            let request: Value = match serde_json::from_str(&line) {
                Ok(request) => request,
                Err(err) => {
                    write_error(
                        &mut out,
                        &Value::Null,
                        -32700,
                        &format!("parse error: {err}"),
                    )?;
                    continue;
                }
            };

            let Some(id) = request.get("id").cloned() else {
                // A notification: `notifications/initialized` needs no answer,
                // and `exit` ends the process after `shutdown`.
                if request.get("method").and_then(Value::as_str) == Some("exit") {
                    return Ok(0);
                }
                continue;
            };
            let method = request
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let params = request.get("params").cloned().unwrap_or(Value::Null);

            match method {
                "initialize" => {
                    write_result(&mut out, &id, &Self::initialize(&params))?;
                }
                "ping" => write_result(&mut out, &id, &json!({}))?,
                "tools/list" => write_result(&mut out, &id, &tools::list())?,
                "tools/call" => write_result(&mut out, &id, &self.call_tool(&params))?,
                "shutdown" => {
                    write_result(&mut out, &id, &Value::Null)?;
                    return Ok(0);
                }
                other => write_error(&mut out, &id, -32601, &format!("method not found: {other}"))?,
            }
        }
    }

    /// Negotiate the protocol version and describe the server.
    fn initialize(params: &Value) -> Value {
        let asked = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let version = if SUPPORTED_PROTOCOLS.contains(&asked) {
            asked
        } else {
            LATEST_PROTOCOL
        };
        json!({
            "protocolVersion": version,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {
                "name": "hushlog",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "instructions": "hushlog filters logs losslessly. Call get_errors for \
                             error lines, get_summary for exact counts, search with \
                             the --query grammar, and get_health for server state. \
                             Every path must be inside an allowed root.",
        })
    }

    /// Run one tool and wrap its result in the MCP content envelope.
    fn call_tool(&self, params: &Value) -> Value {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        match self.tools.call(&self.config, name, &arguments) {
            Ok(value) => {
                let text = serde_json::to_string_pretty(&value)
                    .unwrap_or_else(|err| format!("could not render the result: {err}"));
                json!({
                    "content": [{"type": "text", "text": text}],
                    "structuredContent": value,
                    "isError": false,
                })
            }
            Err(message) => json!({
                "content": [{"type": "text", "text": message}],
                "isError": true,
            }),
        }
    }
}

/// Write one successful JSON-RPC response.
fn write_result(out: &mut impl Write, id: &Value, result: &Value) -> Result<()> {
    write_message(out, &json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// Write one JSON-RPC error response.
fn write_error(out: &mut impl Write, id: &Value, code: i64, message: &str) -> Result<()> {
    write_message(
        out,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": message},
        }),
    )
}

/// Write a message as one line and flush it, so a client waiting on a read
/// never blocks on our buffer.
fn write_message(out: &mut impl Write, message: &Value) -> Result<()> {
    serde_json::to_writer(&mut *out, message)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}
