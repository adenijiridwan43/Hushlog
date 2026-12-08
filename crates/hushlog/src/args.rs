//! The argument surface: clap definition, validation, and the resolved
//! [`Config`] the run actually uses. **Owner: WP6.**
//!
//! Two shapes of invocation, one flag surface:
//!
//! ```text
//! cmd | hushlog [flags]            pipe mode
//! hushlog [flags] -- cmd [args]    wrap mode
//! ```
//!
//! Everything after a bare `--` is the child command and is never parsed as a
//! hushlog flag, so `hushlog -- cargo build --release` works without quoting.
//!
//! No flag here is allowed to make hushlog silently drop something. See
//! `AGENTS.md` section 1: the recovery paths are `--tee`, `--raw`, `--explain`
//! and the end-of-run summary, and the flags below are exactly those.

use std::path::PathBuf;

use clap::{ArgAction, Parser};
use hushlog_core::CollapsePolicy;
use hushlog_render::Format;

use anyhow::{Context as _, Result, bail};

use crate::anomaly::AnomalyConfig;
use crate::forward::ForwardConfig;

/// Which of the run shapes the arguments asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Read stdin, filter, write stdout.
    Pipe,
    /// Spawn a child, filter its two streams, propagate its exit code.
    Wrap,
    /// As [`Mode::Wrap`], but the child runs on a pseudo-terminal.
    Pty,
    /// Follow log files or the journal until interrupted.
    Watch,
    /// Serve the Model Context Protocol over stdin/stdout.
    Serve,
    /// Explore a log interactively in the terminal.
    Tui,
}

/// What the MCP server may do, resolved from the flags.
#[derive(Debug, Clone)]
pub(crate) struct ServeConfig {
    /// Directories whose files the server may read. Resolved to canonical paths
    /// when the server starts; anything outside is refused, not filtered.
    pub(crate) roots: Vec<PathBuf>,
}

/// Everything `--watch` and `--journald` need, resolved from the flags.
#[derive(Debug, Clone)]
pub(crate) struct WatchConfig {
    /// Files or glob patterns to follow, in command-line order.
    pub(crate) paths: Vec<String>,
    /// Follow the systemd journal (Linux only).
    pub(crate) journald: bool,
    /// Restrict journald to these units; empty means the whole journal.
    pub(crate) journald_units: Vec<String>,
    /// Start at the beginning of existing files rather than at the end.
    pub(crate) from_start: bool,
    /// How long to wait between polls.
    pub(crate) poll: std::time::Duration,
    /// One verbatim log per source, for runs with more than one source.
    pub(crate) tee_dir: Option<PathBuf>,
    /// Emit anomaly signals (error-rate spikes and silence) as they are found.
    pub(crate) anomaly: Option<AnomalyConfig>,
    /// Ship the filtered stream and alerts to a backend, if asked.
    pub(crate) forward: Option<ForwardConfig>,
}

/// Everything a run needs, after parsing and after every "this combination does
/// not make sense" check has passed.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Config {
    pub(crate) mode: Mode,
    /// Where to write the verbatim input, if anywhere.
    pub(crate) tee: Option<PathBuf>,
    /// Pass every input byte straight through, unfiltered.
    pub(crate) raw: bool,
    /// Annotate every decision on stderr.
    pub(crate) explain: bool,
    pub(crate) format: Format,
    /// Extra rule packs, in command-line order, appended after the built-ins.
    pub(crate) rules: Vec<PathBuf>,
    pub(crate) policy: CollapsePolicy,
    /// Optional target for output tokens. No line is hidden by default.
    pub(crate) max_tokens: Option<u64>,
    /// Emit the end-of-run summary.
    pub(crate) summary: bool,
    /// Anonymize sensitive data in the rendered output.
    pub(crate) anonymize: bool,
    /// A predicate over each classified line; only matching lines are emitted
    /// as structured records (CSV or JSON). Implies `--format json` unless
    /// `--format csv` is given; `--format tty|github|gitlab` are rejected.
    pub(crate) query: Option<String>,
    /// The child command and its arguments, for wrap and PTY mode.
    pub(crate) command: Vec<String>,
    /// The `--watch` / `--journald` run, if one was asked for.
    pub(crate) watch: Option<WatchConfig>,
    /// The `--mcp` server, if one was asked for.
    pub(crate) serving: Option<ServeConfig>,
    /// Whether format auto-detection may lock onto one pack. Off when several
    /// sources are merged: the first source's format must not reorder the rules
    /// that classify the rest.
    pub(crate) detect_format: bool,
}

/// `hushlog` -- smart noise filter for terminal and CI logs.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "hushlog",
    version,
    about = "Smart noise filter for terminal and CI logs",
    long_about = "\
hushlog sits in a pipe or wraps a command, and keeps what failed.

It is lossless by default: error lines are never collapsed, nothing is dropped
without being counted in the end-of-run summary, and --tee writes the complete
verbatim input to disk byte for byte -- including bytes that are not valid
UTF-8.

  cmd | hushlog [flags]           pipe mode
  hushlog [flags] -- cmd [args]   wrap mode, child's exit code propagated
  hushlog --watch FILE [flags]    follow files live, until Ctrl-C
  hushlog --tui FILE [flags]      explore a log interactively
  hushlog serve --mcp [flags]     Model Context Protocol server

Watch mode follows one or more files (or a glob) with a rotation-safe tail,
merges them into one pipeline with a framer per source, and stops on Ctrl-C
with a final summary. --tee-dir keeps one byte-exact log per source;
--journald follows the systemd journal on Linux.

TUI mode opens files in an interactive viewer: fold groups expand into their
sample and running count, `n` jumps to the next error, `q` quits. With no file
argument, a piped stdin is read to the end first. The view keeps the same
pipeline as a batch run, and the summary (with the --tee path) is printed after
the terminal is restored.

Serve mode speaks JSON-RPC 2.0 over stdin/stdout for an MCP client. Its tools
return the same v1 JSON records as --format json, read only files inside an
--allow root (the current directory by default), and make no network calls.
",
    after_long_help = "\
Recovery paths, in the words of AGENTS.md section 1:
  --tee FILE        the full input, byte for byte, written upstream of the
                    pipeline so a log containing invalid UTF-8 survives intact
  --raw             no filtering at all; every input byte reaches stdout
                    unchanged
  --explain         every decision (kept, folded, classified as) annotated
                    on stderr, so the rendered output stays clean
  summary           exact counts and the --tee path at the end of the run
                    (--no-summary turns this off; it is then the only way left
                    to find out what was folded, so use it deliberately)

Wrap mode reads the child's stdout and stderr as two tagged streams through one
pipeline -- so their line numbers, fingerprints and multi-line blocks stay
correct -- and writes the combined filtered output to stdout. The JSON format
keeps the origin stream on every record. A child's stderr is merged rather than
mirrored, so `hushlog -- cargo build > build.log` captures the build. Under
--raw, which is a pass-through, each stream stays where the child put it.

In watch mode, --tee-dir DIR writes one byte-exact log per source and names
every path at shutdown; that is the recovery path when a single --tee file
could not hold several interleaved inputs.
"
)]
pub(crate) struct Cli {
    #[command(flatten)]
    pub(crate) lossless: Lossless,

    #[command(flatten)]
    pub(crate) collapsing: Collapsing,

    #[command(flatten)]
    pub(crate) terminal: Terminal,

    #[command(flatten)]
    pub(crate) watching: Watching,

    #[command(flatten)]
    pub(crate) viewing: Viewing,

    #[command(flatten)]
    pub(crate) serving: Serving,

    /// Output format
    #[arg(long, value_name = "FORMAT", default_value = "plain", value_parser = parse_format)]
    pub(crate) format: Format,

    /// Load an extra rule pack (repeatable; the built-in packs always load)
    #[arg(long = "rules", value_name = "FILE", action = ArgAction::Append)]
    pub(crate) rules: Vec<PathBuf>,

    /// Upper bound on distinct fingerprints held in memory (LRU capacity)
    #[arg(long, value_name = "N", default_value_t = CollapsePolicy::default().max_tracked)]
    pub(crate) max_tracked: usize,

    /// Aim for at most N output tokens; never hides errors and is recoverable
    /// through `--tee` and `budget_summary`
    #[arg(long, value_name = "N", conflicts_with = "raw")]
    pub(crate) max_tokens: Option<u64>,

    /// Only emit lines whose classified fields match this predicate, as CSV or
    /// JSON records. Implies `--format json` (or `--format csv`); conflicts
    /// with `--raw`.
    #[arg(long, value_name = "EXPR", conflicts_with = "raw")]
    pub(crate) query: Option<String>,

    /// Command to run, after `--`
    #[arg(value_name = "CMD")]
    pub(crate) command: Vec<String>,
}

/// The three switches that keep a hidden line reachable. `AGENTS.md` section 1
/// names them, and they are grouped here for the same reason.
///
/// Split out as its own struct so the help text can head them as a group, and
/// so this one struct does not carry every boolean in the binary.
#[derive(Debug, Clone, clap::Args)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Lossless {
    /// Write the full verbatim input log to FILE, byte for byte (created or
    /// truncated). A watch run with more than one source needs `--tee-dir`
    /// instead: one file cannot hold two interleaved inputs.
    #[arg(long, value_name = "FILE")]
    pub(crate) tee: Option<PathBuf>,

    /// Pass every input byte through with no filtering at all
    #[arg(long, conflicts_with = "explain")]
    pub(crate) raw: bool,

    /// Annotate every filtering decision on stderr
    #[arg(long)]
    pub(crate) explain: bool,

    /// Suppress the end-of-run summary
    #[arg(long = "no-summary")]
    pub(crate) no_summary: bool,

    /// Anonymize sensitive data in the rendered output: IPs, UUIDs, MACs,
    /// emails, URLs, credit-card numbers and hex dumps are replaced with
    /// consistent fake values. Opt-in: the full-log tee file is always written
    /// byte-exact from the input and is never anonymized, so `--tee` plus
    /// `--anonymize` gives both a private display and a complete recovery copy.
    #[arg(long)]
    pub(crate) anonymize: bool,
}

/// What may be folded. `AGENTS.md` section 1.1 is the reason errors need a flag
/// here at all.
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct Collapsing {
    /// Allow repeated error lines to be folded (off by default; see --help)
    #[arg(long = "collapse-errors")]
    pub(crate) collapse_errors: bool,
}

/// How the wrapped command is given a terminal, if any. `AGENTS.md` section 8:
/// pipes are the default, so this has to be asked for.
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct Terminal {
    /// Run the wrapped command on a pseudo-terminal instead of pipes
    #[arg(long, requires = "command")]
    pub(crate) pty: bool,
}

/// `--watch` and `--journald`: follow live sources instead of reading once.
///
/// Flags rather than a `watch` subcommand, because `hushlog watch app.log`
/// already means "run the `watch` command and filter it" in wrap mode. A
/// subcommand would silently change that.
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct Watching {
    /// Follow a file or glob live, e.g. `--watch app.log --watch 'logs/*.log'`
    /// (repeatable)
    #[arg(
        long = "watch",
        value_name = "PATH",
        action = ArgAction::Append,
        conflicts_with = "command"
    )]
    pub(crate) watch: Vec<String>,

    /// Follow the systemd journal (Linux only)
    #[arg(long, conflicts_with = "command")]
    pub(crate) journald: bool,

    /// Restrict the journal to UNIT (repeatable, needs --journald)
    #[arg(long = "journald-unit", value_name = "UNIT", requires = "journald")]
    pub(crate) journald_unit: Vec<String>,

    /// Start at the beginning of each file instead of following from the end
    #[arg(long = "from-start")]
    pub(crate) from_start: bool,

    /// Milliseconds between polls of the sources
    #[arg(long = "poll-interval", value_name = "MS", default_value_t = 250)]
    pub(crate) poll_interval: u64,

    /// One verbatim log per source, written into DIR (needed when watching
    /// more than one source)
    #[arg(long = "tee-dir", value_name = "DIR", conflicts_with = "tee")]
    pub(crate) tee_dir: Option<PathBuf>,

    /// Emit anomaly signals: error-rate spikes over a 60s baseline and
    /// silences longer than 2 minutes, as additive records (never a lost line)
    #[arg(long)]
    pub(crate) anomaly: bool,

    /// Seconds per anomaly counting window (needs --anomaly)
    #[arg(
        long = "anomaly-window",
        value_name = "SECS",
        default_value_t = 60,
        requires = "anomaly"
    )]
    pub(crate) anomaly_window: u64,

    /// How many standard deviations above the baseline mean counts as a spike
    /// (needs --anomaly)
    #[arg(
        long = "anomaly-sigma",
        value_name = "F",
        default_value_t = 2.0,
        requires = "anomaly"
    )]
    pub(crate) anomaly_sigma: f64,

    /// Seconds without a line before silence is reported (needs --anomaly)
    #[arg(
        long = "anomaly-silence",
        value_name = "SECS",
        default_value_t = 120,
        requires = "anomaly"
    )]
    pub(crate) anomaly_silence: u64,

    /// Push rendered records to a Loki server (watch mode only)
    #[arg(long, value_name = "URL")]
    pub(crate) loki: Option<String>,

    /// Push rendered records to an OTLP/HTTP logs endpoint (watch mode only)
    #[arg(long, value_name = "URL")]
    pub(crate) otlp: Option<String>,

    /// POST every anomaly to URL as JSON (watch mode only)
    #[arg(long, value_name = "URL")]
    pub(crate) webhook: Option<String>,

    /// Extra header for every forwarded request, `NAME: VALUE` (repeatable).
    /// Write `VALUE` as `env:VAR` to read the secret from the environment
    /// instead of the process list.
    #[arg(
        long = "forward-header",
        value_name = "NAME: VALUE",
        action = ArgAction::Append
    )]
    pub(crate) forward_header: Vec<String>,
}

/// `--tui`: explore a log interactively.
///
/// A flag rather than a `tui` subcommand, for the same reason `--watch` is: a
/// wrapped command may itself be called `tui`. The leading `tui` token is
/// accepted for readability (`hushlog tui --tui app.log`), exactly as `serve`
/// is for `--mcp`, and positional arguments are the files to open.
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct Viewing {
    /// Open the interactive viewer. Fold groups expand, `n` jumps to the next
    /// error, `q` quits. Positional arguments are the files to open; with none,
    /// a piped stdin is read first.
    #[arg(
        long,
        conflicts_with_all = [
            "watch",
            "journald",
            "pty",
            "mcp",
            "raw",
            "tee",
            "tee_dir",
            "explain"
        ]
    )]
    pub(crate) tui: bool,
}

/// `--mcp`: serve the Model Context Protocol over stdin/stdout.
///
/// The transport is the process's own standard streams, so a client starts
/// `hushlog serve --mcp` and speaks JSON-RPC to it. `serve` is accepted as the
/// first positional token for readability, but the flag alone
/// (`hushlog --mcp`) is the real switch; a wrapped command of any other name is
/// refused rather than silently ignored.
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct Serving {
    /// Serve the Model Context Protocol over stdin/stdout (tool results are
    /// always v1 JSON records)
    #[arg(
        long,
        conflicts_with_all = [
            "watch",
            "journald",
            "pty",
            "tee",
            "tee_dir",
            "raw",
            "max_tokens",
            "query",
            "no_summary",
            "anomaly",
            "loki",
            "otlp",
            "webhook",
            "forward_header"
        ]
    )]
    pub(crate) mcp: bool,

    /// Directory whose log files the server may read (repeatable; default: the
    /// current directory)
    #[arg(long = "allow", value_name = "DIR", action = ArgAction::Append, requires = "mcp")]
    pub(crate) allow: Vec<PathBuf>,
}

impl Cli {
    /// Validate the combination and resolve it into a [`Config`].
    ///
    /// # Errors
    ///
    /// Returns an error when the flags contradict each other -- `--pty` with
    /// nothing to run, a wrapped command whose executable is missing -- rather
    /// than picking a silent default.
    pub(crate) fn config(self) -> Result<Config> {
        let watching = !self.watching.watch.is_empty() || self.watching.journald;
        let multi_source = self.multi_source();
        let serving = self.serving.mcp;
        let viewing = self.viewing.tui;

        let mode = if serving {
            Mode::Serve
        } else if viewing {
            Mode::Tui
        } else {
            match (watching, self.terminal.pty, self.command.is_empty()) {
                (true, _, _) => Mode::Watch,
                (false, true, true) => {
                    bail!("--pty needs a command to run: hushlog --pty -- <cmd>")
                }
                (false, true, false) => Mode::Pty,
                (false, false, false) => Mode::Wrap,
                (false, false, true) => Mode::Pipe,
            }
        };

        if self.command.first().is_some_and(String::is_empty) {
            bail!("the wrapped command's program name is empty");
        }

        // The viewer draws its own layout: a render format would be silently
        // ignored, so refuse one instead of pretending it applies. `plain` is
        // the default, so only an explicit non-plain choice can reach here.
        if viewing && self.format != Format::Plain {
            bail!("--tui draws its own view; --format does not apply to it");
        }

        // `hushlog serve --mcp` reads well, but `serve` is not a subcommand: it
        // is the wrapped command slot, and any other token there would be a
        // command the server silently ignored. Refuse that instead.
        if serving
            && !self.command.is_empty()
            && (self.command.len() != 1 || self.command[0] != "serve")
        {
            bail!(
                "--mcp serves the Model Context Protocol; only `hushlog serve --mcp` is accepted"
            );
        }

        let watch = if serving {
            None
        } else {
            self.watch_config(watching, multi_source)?
        };
        let serve = serving.then(|| ServeConfig {
            roots: if self.serving.allow.is_empty() {
                vec![PathBuf::from(".")]
            } else {
                self.serving.allow.clone()
            },
        });

        // `--query` emits structured records, so it needs a machine-readable
        // format. Plain is the default format, so upgrade it to JSON; TTY and
        // the CI fold formats cannot carry structured records.
        let format = match self.query {
            Some(_) => match self.format {
                Format::Tty | Format::Github | Format::Gitlab => {
                    bail!("--query requires --format json or csv")
                }
                Format::Plain => Format::Json,
                other => other,
            },
            None => self.format,
        };

        // `hushlog tui --tui app.log` reads better, exactly as `serve` does for
        // `--mcp`; the token is stripped only when the viewer is actually on.
        let command = if viewing && self.command.first().is_some_and(|c| c == "tui") {
            self.command[1..].to_vec()
        } else {
            self.command
        };

        Ok(Config {
            mode,
            tee: self.lossless.tee,
            raw: self.lossless.raw,
            explain: self.lossless.explain,
            format,
            rules: self.rules,
            policy: CollapsePolicy {
                collapse_errors: self.collapsing.collapse_errors,
                max_tracked: self.max_tracked,
            },
            max_tokens: self.max_tokens,
            summary: !self.lossless.no_summary,
            anonymize: self.lossless.anonymize,
            query: self.query,
            command,
            watch,
            serving: serve,
            detect_format: !multi_source,
        })
    }

    /// Whether the watch run has more than one source, so one format must not
    /// win the detection race. A glob counts as several: it may expand to more
    /// than one file, and the answer cannot depend on what is on disk now.
    fn multi_source(&self) -> bool {
        let patterns = self.watching.watch.len() + usize::from(self.watching.journald);
        patterns > 1
            || self
                .watching
                .watch
                .iter()
                .any(|path| path.contains(['*', '?', '[']))
    }

    /// Validate and resolve the watch flags.
    ///
    /// # Errors
    ///
    /// Refuses the combinations that cannot mean anything: a budget on an
    /// endless run, `--raw` with no tail, one `--tee` file for several sources,
    /// `--journald` off Linux, and watch flags with no source to watch.
    fn watch_config(&self, watching: bool, multi_source: bool) -> Result<Option<WatchConfig>> {
        if !watching {
            if self.watching.tee_dir.is_some() {
                bail!("--tee-dir needs --watch or --journald");
            }
            if self.watching.from_start {
                bail!("--from-start needs --watch or --journald");
            }
            if self.watching.poll_interval != 250 {
                bail!("--poll-interval needs --watch or --journald");
            }
            if self.watching.anomaly {
                bail!("--anomaly needs --watch or --journald: it judges a stream over time");
            }
            if self.watching.loki.is_some()
                || self.watching.otlp.is_some()
                || self.watching.webhook.is_some()
                || !self.watching.forward_header.is_empty()
            {
                bail!("--loki, --otlp and --webhook need --watch or --journald");
            }
            return Ok(None);
        }
        if self.watching.journald && !cfg!(target_os = "linux") {
            bail!(
                "--journald is only available on Linux; elsewhere pipe \
                 `journalctl -f` into hushlog"
            );
        }
        if self.max_tokens.is_some() {
            bail!("--max-tokens does not apply to an endless watch run");
        }
        if self.lossless.raw {
            bail!("--raw has no tail; use `tail -F FILE` for an unfiltered follow");
        }
        if self.lossless.tee.is_some() && multi_source {
            bail!(
                "--tee writes one file, but this run has several sources; \
                 use --tee-dir <DIR> instead"
            );
        }
        if self.watching.poll_interval == 0 {
            bail!("--poll-interval must be at least 1 ms");
        }
        let anomaly = self.watching.anomaly.then(|| {
            let defaults = AnomalyConfig::default();
            AnomalyConfig {
                window: std::time::Duration::from_secs(self.watching.anomaly_window),
                sigma: self.watching.anomaly_sigma,
                silence: std::time::Duration::from_secs(self.watching.anomaly_silence),
                ..defaults
            }
        });
        if let Some(config) = &anomaly {
            if config.window.is_zero() {
                bail!("--anomaly-window must be at least 1 second");
            }
            if config.silence.is_zero() {
                bail!("--anomaly-silence must be at least 1 second");
            }
            if !config.sigma.is_finite() || config.sigma <= 0.0 {
                bail!("--anomaly-sigma must be a positive number");
            }
        }
        Ok(Some(WatchConfig {
            paths: self.watching.watch.clone(),
            journald: self.watching.journald,
            journald_units: self.watching.journald_unit.clone(),
            from_start: self.watching.from_start,
            poll: std::time::Duration::from_millis(self.watching.poll_interval),
            tee_dir: self.watching.tee_dir.clone(),
            anomaly,
            forward: self.forward_config()?,
        }))
    }

    /// Resolve `--loki`, `--otlp`, `--webhook` and `--forward-header`.
    ///
    /// # Errors
    ///
    /// Refuses a header with no endpoint, a URL that is not http(s), and a
    /// header whose `env:` value names an unset variable. The variable name is
    /// reported, never its value, so a secret cannot leak into a log through an
    /// error message.
    fn forward_config(&self) -> Result<Option<ForwardConfig>> {
        let has_endpoint = self.watching.loki.is_some()
            || self.watching.otlp.is_some()
            || self.watching.webhook.is_some();
        if !has_endpoint {
            if !self.watching.forward_header.is_empty() {
                bail!("--forward-header needs --loki, --otlp or --webhook");
            }
            return Ok(None);
        }
        for (flag, url) in [
            ("--loki", &self.watching.loki),
            ("--otlp", &self.watching.otlp),
            ("--webhook", &self.watching.webhook),
        ] {
            if let Some(url) = url {
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    // Do not echo the URL: it may carry credentials in its
                    // userinfo, and an error can end up in a log.
                    bail!("{flag} needs an http:// or https:// URL");
                }
            }
        }
        let mut headers = Vec::with_capacity(self.watching.forward_header.len());
        for raw in &self.watching.forward_header {
            headers.push(parse_forward_header(raw)?);
        }
        Ok(Some(ForwardConfig {
            loki: self.watching.loki.clone(),
            otlp: self.watching.otlp.clone(),
            webhook: self.watching.webhook.clone(),
            headers,
        }))
    }
}

/// Parse one `--forward-header` value.
///
/// A value written `env:VAR` is read from the environment at startup, so a
/// token never appears in the process list or in shell history. The variable's
/// name is reported on failure, never its value, so a secret cannot leak
/// through an error message.
///
/// # Errors
///
/// Refuses a missing colon, an empty name or value, a name that is not an HTTP
/// token, a value containing a line break (which could inject a header), and an
/// `env:` reference to an unset variable.
fn parse_forward_header(raw: &str) -> Result<(String, String)> {
    // Never echo `raw`: the value may be a token typed literally, and an error
    // message can end up in a log.
    let (name, value) = raw
        .split_once(':')
        .context("--forward-header needs `NAME: VALUE`")?;
    let name = name.trim();
    let value = value.trim();
    if name.is_empty() {
        bail!("--forward-header has an empty name");
    }
    if value.is_empty() {
        bail!("--forward-header {name:?} has an empty value");
    }
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        bail!("--forward-header name {name:?} must be letters, digits and '-'");
    }
    if value.contains('\r') || value.contains('\n') {
        bail!("--forward-header {name:?} contains a line break");
    }
    let value = if let Some(var) = value.strip_prefix("env:") {
        let var = var.trim();
        if var.is_empty() {
            bail!("--forward-header {name:?} names no environment variable");
        }
        std::env::var(var).with_context(|| {
            format!("--forward-header {name:?} reads unset environment variable {var}")
        })?
    } else {
        value.to_string()
    };
    Ok((name.to_string(), value))
}

impl Config {
    /// Build the process to spawn for wrap mode.
    ///
    /// # Errors
    ///
    /// Returns an error in pipe mode, where there is no command to build.
    pub(crate) fn command_line(&self) -> Result<std::process::Command> {
        let Some(program) = self.command.first() else {
            bail!("no command given: hushlog filters stdin in pipe mode");
        };
        let mut command = std::process::Command::new(program);
        command.args(&self.command[1..]);
        Ok(command)
    }
}

/// Parse a `--format` value, reporting the accepted spellings on a typo.
fn parse_format(value: &str) -> std::result::Result<Format, String> {
    value.parse::<Format>().map_err(|e| e.to_string())
}

/// Load the built-in packs plus every `--rules` file, in order.
///
/// Built-ins come first so that they win when two rules match the same line:
/// first match wins in `hushlog-rules`, and an explicitly loaded pack is an
/// addition rather than a replacement.
///
/// # Errors
///
/// Fails loudly, naming the file and line, if a pack cannot be read or does
/// not compile -- see `AGENTS.md` section 1.
pub(crate) fn load_packs(extra: &[PathBuf]) -> Result<Vec<hushlog_rules::RulePack>> {
    let mut packs = hushlog_rules::builtin::packs().context("loading the built-in rule packs")?;
    for path in extra {
        let pack = hushlog_rules::load_pack(path)
            .with_context(|| format!("loading rule pack {}", path.display()))?;
        packs.push(pack);
    }
    Ok(packs)
}

/// Help text shared by `--help` and the crate docs, kept next to the flags.
#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory as _;

    #[test]
    fn the_argument_surface_is_internally_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn every_format_is_accepted_by_name() {
        for format in Format::ALL {
            let cli = Cli::try_parse_from(["hushlog", "--format", format.as_str()])
                .unwrap_or_else(|e| panic!("`{}` must parse: {e}", format.as_str()));
            assert_eq!(cli.format, format);
        }
    }

    #[test]
    fn an_unknown_format_lists_the_real_ones() {
        let err = Cli::try_parse_from(["hushlog", "--format", "rtf"]).expect_err("not a format");
        let message = err.to_string();
        for name in ["tty", "plain", "github", "gitlab", "json"] {
            assert!(
                message.contains(name),
                "`{name}` should be offered: {message}"
            );
        }
    }

    #[test]
    fn a_bare_invocation_is_pipe_mode() {
        let config = Cli::try_parse_from(["hushlog"])
            .expect("no flags")
            .config()
            .unwrap();
        assert_eq!(config.mode, Mode::Pipe);
        assert!(config.summary, "the summary is on unless asked otherwise");
        assert!(
            !config.policy.collapse_errors,
            "AGENTS.md 1.1: errors never fold by default"
        );
        assert_eq!(config.format, Format::Plain);
    }

    #[test]
    fn everything_after_the_double_dash_is_the_child() {
        let cli = Cli::try_parse_from([
            "hushlog",
            "--format",
            "json",
            "--",
            "cargo",
            "build",
            "--release",
        ])
        .expect("the `--` marker ends option parsing");
        assert_eq!(cli.command, ["cargo", "build", "--release"]);
        assert_eq!(cli.format, Format::Json);
    }

    #[test]
    fn child_flags_are_not_eaten_by_hushlog() {
        let cli = Cli::try_parse_from(["hushlog", "--raw", "--", "ls", "--color=never", "-la"])
            .expect("child flags must reach the child");
        assert!(cli.lossless.raw);
        assert_eq!(cli.command, ["ls", "--color=never", "-la"]);
    }

    #[test]
    fn pty_without_a_command_is_refused() {
        let err = Cli::try_parse_from(["hushlog", "--pty"])
            .expect_err("--pty needs something to run")
            .to_string();
        assert!(err.contains("pty"), "{err}");
    }

    #[test]
    fn the_default_lru_capacity_matches_the_core_default() {
        let cli = Cli::try_parse_from(["hushlog"]).unwrap().config().unwrap();
        assert_eq!(
            cli.policy.max_tracked,
            CollapsePolicy::default().max_tracked
        );
    }

    #[test]
    fn max_tracked_takes_a_number() {
        let cli = Cli::try_parse_from(["hushlog", "--max-tracked", "17"])
            .unwrap()
            .config()
            .unwrap();
        assert_eq!(cli.policy.max_tracked, 17);
    }

    #[test]
    fn no_budget_is_set_by_default() {
        let config = Cli::try_parse_from(["hushlog"]).unwrap().config().unwrap();
        assert_eq!(config.max_tokens, None);
    }

    #[test]
    fn max_tokens_takes_a_number() {
        let config = Cli::try_parse_from(["hushlog", "--max-tokens", "4000"])
            .unwrap()
            .config()
            .unwrap();
        assert_eq!(config.max_tokens, Some(4000));
    }

    #[test]
    fn max_tokens_cannot_be_combined_with_raw() {
        let err = Cli::try_parse_from(["hushlog", "--raw", "--max-tokens", "10"])
            .expect_err("raw and a budget contradict each other")
            .to_string();
        assert!(err.contains("raw"), "{err}");
    }

    #[test]
    fn rules_accumulate_in_order() {
        let cli = Cli::try_parse_from(["hushlog", "--rules", "a.toml", "--rules", "b.toml"])
            .unwrap()
            .config()
            .unwrap();
        assert_eq!(
            cli.rules,
            [PathBuf::from("a.toml"), PathBuf::from("b.toml")]
        );
    }

    #[test]
    fn wrap_mode_keeps_the_child_verbatim() {
        let cli = Cli::try_parse_from(["hushlog", "--", "cargo", "build", "--jobs", "8"])
            .unwrap()
            .config()
            .unwrap();
        assert_eq!(cli.mode, Mode::Wrap);
        assert_eq!(cli.command, ["cargo", "build", "--jobs", "8"]);
    }

    #[test]
    fn mcp_defaults_to_the_current_directory_as_its_only_root() {
        let config = Cli::try_parse_from(["hushlog", "--mcp"])
            .unwrap()
            .config()
            .unwrap();
        assert_eq!(config.mode, Mode::Serve);
        assert!(config.watch.is_none());
        let serve = config.serving.expect("--mcp resolves a serve config");
        assert_eq!(serve.roots, [PathBuf::from(".")]);
    }

    #[test]
    fn mcp_accepts_the_serve_spelling_and_accumulates_roots() {
        let config = Cli::try_parse_from([
            "hushlog", "serve", "--mcp", "--allow", "logs", "--allow", "fixtures",
        ])
        .unwrap()
        .config()
        .unwrap();
        assert_eq!(config.mode, Mode::Serve);
        assert_eq!(
            config.serving.expect("--mcp resolves a serve config").roots,
            [PathBuf::from("logs"), PathBuf::from("fixtures")]
        );
    }

    #[test]
    fn mcp_refuses_any_other_positional_token() {
        let err = Cli::try_parse_from(["hushlog", "watch", "--mcp"])
            .unwrap()
            .config()
            .expect_err("`watch` is a command, not the MCP server")
            .to_string();
        assert!(err.contains("serve --mcp"), "{err}");
    }

    #[test]
    fn tui_takes_the_positional_slot_as_files() {
        let config = Cli::try_parse_from(["hushlog", "--tui", "a.log", "b.log"])
            .unwrap()
            .config()
            .unwrap();
        assert_eq!(config.mode, Mode::Tui);
        assert_eq!(config.command, ["a.log", "b.log"]);
        assert!(config.watch.is_none());
    }

    #[test]
    fn tui_strips_its_readability_token() {
        let config = Cli::try_parse_from(["hushlog", "tui", "--tui", "a.log"])
            .unwrap()
            .config()
            .unwrap();
        assert_eq!(config.mode, Mode::Tui);
        assert_eq!(config.command, ["a.log"]);
    }

    #[test]
    fn tui_refuses_a_render_format_and_takes_flags() {
        for argv in [
            &["--tui", "--format", "json"][..],
            &["--tui", "--raw"][..],
            &["--tui", "--tee", "full.log"][..],
            &["--tui", "--watch", "a.log"][..],
            &["--tui", "--mcp"][..],
        ] {
            let mut full = vec!["hushlog"];
            full.extend(argv);
            // `--format json` is a plain config error, the rest are clap ones.
            let refused = match Cli::try_parse_from(full.iter().copied()) {
                Err(_) => true,
                Ok(cli) => cli.config().is_err(),
            };
            assert!(refused, "{argv:?} must be refused");
        }
        // The flags that shape the view are accepted.
        let config = Cli::try_parse_from([
            "hushlog",
            "--tui",
            "--collapse-errors",
            "--anonymize",
            "--query",
            "level == \"error\"",
            "a.log",
        ])
        .unwrap()
        .config()
        .unwrap();
        assert_eq!(config.mode, Mode::Tui);
        assert!(config.policy.collapse_errors);
        assert!(config.anonymize);
        assert!(config.query.is_some());
    }

    #[test]
    fn allow_needs_mcp() {
        let err = Cli::try_parse_from(["hushlog", "--allow", "."])
            .expect_err("--allow only means something to the server")
            .to_string();
        assert!(err.contains("mcp"), "{err}");
    }

    #[test]
    fn anomaly_needs_a_watch_run() {
        let err = Cli::try_parse_from(["hushlog", "--anomaly"])
            .unwrap()
            .config()
            .expect_err("--anomaly judges a stream over time")
            .to_string();
        assert!(err.contains("--watch"), "{err}");
    }

    #[test]
    fn anomaly_resolves_into_the_watch_config() {
        let config = Cli::try_parse_from(["hushlog", "--watch", "app.log", "--anomaly"])
            .unwrap()
            .config()
            .unwrap();
        let anomaly = config
            .watch
            .expect("a watch config")
            .anomaly
            .expect("--anomaly resolves thresholds");
        assert_eq!(anomaly.window, std::time::Duration::from_secs(60));
        assert_eq!(anomaly.sigma, 2.0);
        assert_eq!(anomaly.silence, std::time::Duration::from_secs(120));
    }

    #[test]
    fn anomaly_thresholds_are_tunable_and_validated() {
        let config = Cli::try_parse_from([
            "hushlog",
            "--watch",
            "app.log",
            "--anomaly",
            "--anomaly-window",
            "5",
            "--anomaly-sigma",
            "3",
            "--anomaly-silence",
            "30",
        ])
        .unwrap()
        .config()
        .unwrap();
        let anomaly = config.watch.expect("a watch config").anomaly.expect("on");
        assert_eq!(anomaly.window, std::time::Duration::from_secs(5));
        assert_eq!(anomaly.sigma, 3.0);
        assert_eq!(anomaly.silence, std::time::Duration::from_secs(30));

        let zero = Cli::try_parse_from([
            "hushlog",
            "--watch",
            "app.log",
            "--anomaly",
            "--anomaly-window",
            "0",
        ])
        .unwrap()
        .config()
        .expect_err("a zero window cannot mean anything")
        .to_string();
        assert!(zero.contains("--anomaly-window"), "{zero}");
    }

    #[test]
    fn forwarding_resolves_into_the_watch_config() {
        let config = Cli::try_parse_from([
            "hushlog",
            "--watch",
            "app.log",
            "--loki",
            "http://127.0.0.1:3100",
            "--otlp",
            "http://127.0.0.1:4318/v1/logs",
            "--webhook",
            "https://hooks.example/anomaly",
            "--forward-header",
            "X-Scope-OrgID: tenant-a",
        ])
        .unwrap()
        .config()
        .unwrap();
        let forward = config
            .watch
            .expect("a watch config")
            .forward
            .expect("forwarding is on");
        assert_eq!(forward.loki.as_deref(), Some("http://127.0.0.1:3100"));
        assert_eq!(
            forward.otlp.as_deref(),
            Some("http://127.0.0.1:4318/v1/logs")
        );
        assert_eq!(
            forward.webhook.as_deref(),
            Some("https://hooks.example/anomaly")
        );
        assert_eq!(
            forward.headers,
            vec![("X-Scope-OrgID".to_string(), "tenant-a".to_string())]
        );
        assert_eq!(forward.destinations(), 3);
    }

    #[test]
    fn a_forward_header_env_reference_reports_the_variable_not_the_secret() {
        let error = Cli::try_parse_from([
            "hushlog",
            "--watch",
            "app.log",
            "--loki",
            "http://127.0.0.1:3100",
            "--forward-header",
            "Authorization: env:HUSHLOG_TEST_SURELY_UNSET_98765",
        ])
        .unwrap()
        .config()
        .expect_err("an unset variable cannot be read")
        .to_string();
        assert!(error.contains("HUSHLOG_TEST_SURELY_UNSET_98765"), "{error}");
        assert!(error.contains("Authorization"), "{error}");
    }

    #[test]
    fn forwarding_flags_are_refused_without_a_watch() {
        for argv in [
            &["--loki", "http://127.0.0.1:3100"][..],
            &["--otlp", "http://127.0.0.1:4318"][..],
            &["--webhook", "https://hooks.example/x"][..],
        ] {
            let mut full = vec!["hushlog"];
            full.extend(argv);
            let error = Cli::try_parse_from(full)
                .unwrap()
                .config()
                .expect_err("forwarding needs a live stream")
                .to_string();
            assert!(
                error.contains("--watch") || error.contains("--journald"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_forward_header_needs_an_endpoint_and_a_usable_url() {
        let header_only = Cli::try_parse_from([
            "hushlog",
            "--watch",
            "app.log",
            "--forward-header",
            "X-Test: 1",
        ])
        .unwrap()
        .config()
        .expect_err("a header with nowhere to go is a mistake")
        .to_string();
        assert!(header_only.contains("--forward-header"), "{header_only}");

        let bad_url = Cli::try_parse_from([
            "hushlog",
            "--watch",
            "app.log",
            "--loki",
            "ftp://127.0.0.1/loki",
        ])
        .unwrap()
        .config()
        .expect_err("only http(s) URLs can be posted to")
        .to_string();
        assert!(bad_url.contains("--loki"), "{bad_url}");
    }

    #[test]
    fn a_malformed_forward_header_does_not_echo_its_value() {
        // A typo must not turn a literal token into an error message, where it
        // would land in a terminal, a CI log or a pasted bug report.
        let error = Cli::try_parse_from([
            "hushlog",
            "--watch",
            "app.log",
            "--loki",
            "http://127.0.0.1:3100",
            "--forward-header",
            "Authorization Bearer s3cr3t-token",
        ])
        .unwrap()
        .config()
        .expect_err("a header without a colon is refused")
        .to_string();
        assert!(error.contains("--forward-header"), "{error}");
        assert!(!error.contains("s3cr3t-token"), "{error}");
    }

    #[test]
    fn mcp_cannot_be_combined_with_flags_a_tool_run_decides() {
        for extra in [
            &["--tee", "x.log"][..],
            &["--max-tokens", "10"][..],
            &["--query", "level == error"][..],
            &["--raw"][..],
            &["--anomaly"][..],
        ] {
            let mut argv = vec!["hushlog", "--mcp"];
            argv.extend(extra);
            assert!(
                Cli::try_parse_from(&argv).is_err(),
                "{extra:?} must not be silently ignored by the server"
            );
        }
    }
}
