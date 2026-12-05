//! The four MCP tools and the allow-list that bounds what they can read.
//!
//! Each tool runs the same pipeline as the CLI, against one file, and returns
//! v1 JSON records. The file is read in chunks and decompressed on the fly, so
//! a tool call does not load a whole log into memory; the one exception is the
//! list of matching records a tool returns, which is capped by `limit`.

use std::fs::File;
use std::io::{BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Context as _, Result, bail};
use hushlog_core::Stream;
use hushlog_render::Format;
use serde_json::{Value, json};

use crate::args::{Config, Mode, ServeConfig};
use crate::decompress::Decompressor;
use crate::pipeline::Pipeline;
use crate::sink::SharedOut;

/// How much of a file is read per pass. Small enough to keep memory flat,
/// large enough that a big log is not thousands of syscalls.
const CHUNK: usize = 64 * 1024;

/// Records returned when the caller does not ask for a limit.
const DEFAULT_LIMIT: usize = 200;

/// The largest limit a caller may ask for.
const MAX_LIMIT: usize = 5000;

/// The tool catalogue, in the shape `tools/list` expects.
pub(crate) fn list() -> Value {
    json!({
        "tools": [
            {
                "name": "get_errors",
                "description": "Return the lines hushlog classifies as errors, as v1 JSON records.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Log file, relative to an allowed root or absolute inside one."},
                        "limit": {"type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": "Maximum records to return (default 200)."},
                    },
                    "required": ["path"],
                    "additionalProperties": false,
                },
            },
            {
                "name": "get_summary",
                "description": "Return the exact end-of-run summary for a log: lines in, out, folded, errors and groups.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Log file, relative to an allowed root or absolute inside one."},
                    },
                    "required": ["path"],
                    "additionalProperties": false,
                },
            },
            {
                "name": "search",
                "description": "Return records matching a --query predicate, e.g. 'level == error && plain =~ \"retry\"'.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Log file, relative to an allowed root or absolute inside one."},
                        "query": {"type": "string", "description": "A hushlog --query expression over level, stream, no, raw, plain and rule_id."},
                        "limit": {"type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": "Maximum records to return (default 200)."},
                    },
                    "required": ["path", "query"],
                    "additionalProperties": false,
                },
            },
            {
                "name": "get_health",
                "description": "Report server status, version, loaded rule and pack counts, and the allowed roots.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                },
            },
        ],
    })
}

/// The directories a tool may read, already canonicalised.
pub(crate) struct Paths {
    roots: Vec<PathBuf>,
}

impl Paths {
    fn new(config: &Config) -> Result<Self> {
        let raw = config.serving.as_ref().map_or_else(
            || vec![PathBuf::from(".")],
            |serve: &ServeConfig| serve.roots.clone(),
        );
        let mut roots = Vec::with_capacity(raw.len());
        for root in raw {
            let canonical = root
                .canonicalize()
                .with_context(|| format!("resolving the allowed root {}", root.display()))?;
            if !canonical.is_dir() {
                bail!("allowed root {} is not a directory", canonical.display());
            }
            if !roots.contains(&canonical) {
                roots.push(canonical);
            }
        }
        if roots.is_empty() {
            bail!("no allowed root to read logs from");
        }
        Ok(Self { roots })
    }

    /// Resolve a request path, refusing anything outside the allow-list.
    ///
    /// A relative path is tried against each allowed root in order, so a client
    /// that names a file in the second root is served rather than being told to
    /// spell out a root it already allowed. An absolute path is checked as it
    /// is. Either way, symlinks are resolved first and the *canonical* path must
    /// still be inside a root, so a link cannot escape the allow-list.
    fn resolve(&self, requested: &str) -> Result<PathBuf, String> {
        let requested_path = Path::new(requested);
        let candidates: Vec<PathBuf> = if requested_path.is_absolute() {
            vec![requested_path.to_path_buf()]
        } else {
            self.roots
                .iter()
                .map(|root| root.join(requested_path))
                .collect()
        };

        let mut first_error = None;
        for candidate in candidates {
            match candidate.canonicalize() {
                Ok(canonical) => {
                    if !canonical.is_file() {
                        return Err(format!("{requested} is not a regular file"));
                    }
                    if !self.roots.iter().any(|root| canonical.starts_with(root)) {
                        return Err(format!("{requested} is outside the allowed roots"));
                    }
                    return Ok(canonical);
                }
                Err(err) => {
                    first_error.get_or_insert(err);
                }
            }
        }
        Err(match first_error {
            Some(err) => format!("cannot read {requested}: {err}"),
            None => format!("cannot read {requested}"),
        })
    }

    fn display(&self) -> Vec<String> {
        self.roots
            .iter()
            .map(|root| root.display().to_string())
            .collect()
    }
}

/// Everything a tool call needs, resolved once when the server starts.
pub(crate) struct Tools {
    paths: Paths,
    rule_count: usize,
    pack_count: usize,
}

impl Tools {
    /// Resolve the allow-list and record the counts `get_health` reports.
    ///
    /// # Errors
    ///
    /// Returns an error when an allowed root cannot be resolved or is not a
    /// directory. Starting a server with a root it cannot read would only turn
    /// every later call into the same error, without saying which flag was
    /// wrong.
    pub(crate) fn new(config: &Config, rule_count: usize, pack_count: usize) -> Result<Self> {
        Ok(Self {
            paths: Paths::new(config)?,
            rule_count,
            pack_count,
        })
    }

    /// Run the named tool. An `Err` becomes an MCP tool error (`isError: true`),
    /// not a protocol error: the request was valid, the file was not.
    pub(crate) fn call(&self, config: &Config, name: &str, args: &Value) -> Result<Value, String> {
        match name {
            "get_errors" => self.get_errors(config, args),
            "get_summary" => self.get_summary(config, args),
            "search" => self.search(config, args),
            "get_health" => Ok(self.get_health()),
            other => Err(format!("unknown tool `{other}`")),
        }
    }

    fn get_errors(&self, config: &Config, args: &Value) -> Result<Value, String> {
        let path = self.paths.resolve(&required_string(args, "path")?)?;
        let limit = limit(args)?;
        let (records, truncated) = run_query(config, &path, "level == error", limit)?;
        Ok(json!({
            "path": path.display().to_string(),
            "count": records.len(),
            "truncated": truncated,
            "records": records,
        }))
    }

    fn search(&self, config: &Config, args: &Value) -> Result<Value, String> {
        let path = self.paths.resolve(&required_string(args, "path")?)?;
        let query = required_string(args, "query")?;
        let limit = limit(args)?;
        let (records, truncated) = run_query(config, &path, &query, limit)?;
        Ok(json!({
            "path": path.display().to_string(),
            "count": records.len(),
            "truncated": truncated,
            "records": records,
        }))
    }

    fn get_summary(&self, config: &Config, args: &Value) -> Result<Value, String> {
        let path = self.paths.resolve(&required_string(args, "path")?)?;
        let summary = run_summary(config, &path)?;
        Ok(json!({
            "path": path.display().to_string(),
            "summary": summary,
        }))
    }

    fn get_health(&self) -> Value {
        json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "protocol_version": super::LATEST_PROTOCOL,
            "rules": self.rule_count,
            "packs": self.pack_count,
            "allowed_roots": self.paths.display(),
        })
    }
}

/// Run a `--query` over one file and return its matching records.
fn run_query(
    base: &Config,
    path: &Path,
    query: &str,
    limit: usize,
) -> Result<(Vec<Value>, bool), String> {
    let cfg = tool_config(base, Some(query), false);
    let (out, bytes) = SharedOut::buffer();
    let check = out.clone();
    let mut pipeline = Pipeline::new(&cfg, out, None, None).map_err(|err| format!("{err:#}"))?;
    let mut truncated = feed(&mut pipeline, path, &check, &bytes, Some(limit))?;
    // A truncated read stops at a chunk boundary, so a partial line may still
    // be held in the framer. Finishing would emit that fragment as a whole
    // record; a cut result must not present half a line as complete. `feed`
    // flushed the sink, so every complete record is already in `bytes`.
    if !truncated {
        pipeline
            .finish()
            .map_err(|err| format!("reading {}: {err}", path.display()))?;
    }
    let text = take(&bytes);
    let mut records = parse_records(&text)?;
    if records.len() > limit {
        records.truncate(limit);
        truncated = true;
    }
    Ok((records, truncated))
}

/// Run the whole pipeline without a query and return the final `summary` record.
fn run_summary(base: &Config, path: &Path) -> Result<Value, String> {
    let cfg = tool_config(base, None, true);
    let (out, bytes) = SharedOut::tail();
    let check = out.clone();
    let mut pipeline = Pipeline::new(&cfg, out, None, None).map_err(|err| format!("{err:#}"))?;
    let _ = feed(&mut pipeline, path, &check, &bytes, None)?;
    pipeline
        .finish()
        .map_err(|err| format!("reading {}: {err}", path.display()))?;
    let text = take(&bytes);
    let last = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .ok_or_else(|| "the pipeline produced no summary".to_string())?;
    serde_json::from_str(last)
        .map_err(|err| format!("the pipeline produced an invalid summary record: {err}"))
}

/// Feed a file through the pipeline, stopping once `limit` records are buffered.
///
/// Returns whether the read stopped early. A file that ends exactly at the limit
/// is not truncated: `record_count` only stops the read once the buffer holds
/// *more* than the limit, and the caller trims the surplus.
fn feed(
    pipeline: &mut Pipeline,
    path: &Path,
    out: &SharedOut,
    bytes: &Mutex<Vec<u8>>,
    limit: Option<usize>,
) -> Result<bool, String> {
    let file = File::open(path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut decompressor = Decompressor::new();
    let mut chunk = vec![0u8; CHUNK];

    loop {
        let read = reader
            .read(&mut chunk)
            .map_err(|err| format!("reading {}: {err}", path.display()))?;
        if read == 0 {
            break;
        }
        let decoded = decompressor
            .push(&chunk[..read])
            .map_err(|err| format!("decompressing {}: {err}", path.display()))?;
        if !decoded.is_empty() {
            pipeline
                .push(&decoded, Stream::Stdout)
                .map_err(|err| format!("filtering {}: {err}", path.display()))?;
        }
        if let Some(limit) = limit {
            out.flush()
                .map_err(|err| format!("collecting {}: {err}", path.display()))?;
            if record_count(bytes) > limit {
                return Ok(true);
            }
        }
    }

    let tail = decompressor
        .finish()
        .map_err(|err| format!("decompressing {}: {err}", path.display()))?;
    if !tail.is_empty() {
        pipeline
            .push(&tail, Stream::Stdout)
            .map_err(|err| format!("filtering {}: {err}", path.display()))?;
    }
    Ok(false)
}

/// The configuration for one tool run: the server's rules and policy, forced to
/// the JSON record stream, with no tee, budget or wrapper of its own.
fn tool_config(base: &Config, query: Option<&str>, summary: bool) -> Config {
    let mut config = base.clone();
    config.mode = Mode::Pipe;
    config.format = Format::Json;
    config.raw = false;
    // `--explain` is honoured, not dropped: a server run that wants every
    // decision annotated on stderr keeps the annotations, and stdout stays the
    // protocol. The other display flags are cleared because the tool decides
    // them per call.
    config.tee = None;
    config.max_tokens = None;
    config.query = query.map(str::to_string);
    config.summary = summary;
    config.command.clear();
    config.watch = None;
    config.serving = None;
    config.detect_format = true;
    config
}

/// A required string argument.
fn required_string(args: &Value, name: &str) -> Result<String, String> {
    args.get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("missing string argument `{name}`"))
}

/// The optional `limit`, validated against the range the schema advertises.
fn limit(args: &Value) -> Result<usize, String> {
    let Some(value) = args.get("limit") else {
        return Ok(DEFAULT_LIMIT);
    };
    let number = value
        .as_u64()
        .ok_or_else(|| "`limit` must be an integer".to_string())?;
    let number = usize::try_from(number).map_err(|_| "`limit` is too large".to_string())?;
    if number == 0 {
        return Err("`limit` must be at least 1".to_string());
    }
    Ok(number.min(MAX_LIMIT))
}

/// Count the newline-delimited records collected so far.
fn record_count(bytes: &Mutex<Vec<u8>>) -> usize {
    bytes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .split(|byte| *byte == b'\n')
        .count()
        .saturating_sub(1)
}

/// Take and decode everything the sink collected.
fn take(bytes: &Mutex<Vec<u8>>) -> String {
    let data = std::mem::take(&mut *bytes.lock().unwrap_or_else(PoisonError::into_inner));
    String::from_utf8_lossy(&data).into_owned()
}

/// Parse the newline-delimited records the pipeline produced.
fn parse_records(text: &str) -> Result<Vec<Value>, String> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .map_err(|err| format!("the pipeline produced an invalid JSON record: {err}"))
        })
        .collect()
}
