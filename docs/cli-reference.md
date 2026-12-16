---
description: Reference for the hushlog command line, including command forms, flags, defaults, output formats, and exit codes.
---

# CLI reference

This page is the complete reference for the `hushlog` command line. For a first run, start with [Quickstart](quickstart.md). For the product concept, see [What is Hushlog](what-is-hushlog.md).

## Command forms

```text
<command> | hushlog [OPTIONS]
hushlog [OPTIONS] -- <COMMAND>...
hushlog --watch <PATH> [OPTIONS]
hushlog --tui [FILE]... [OPTIONS]
hushlog serve --mcp [OPTIONS]
```

| Form | What it does |
|---|---|
| `<command> \| hushlog [OPTIONS]` | Reads stdin, filters it, and writes the result to stdout. |
| `hushlog [OPTIONS] -- <COMMAND>...` | Runs a command, captures its stdout and stderr, filters them, and exits with the child command's exit code. |
| `hushlog --watch <PATH> [OPTIONS]` | Follows one or more files/globs (and optionally journald) until Ctrl-C. |
| `hushlog --tui [FILE]... [OPTIONS]` | Opens an interactive terminal viewer. With no file, reads stdin first. |
| `hushlog serve --mcp [OPTIONS]` | Runs an MCP JSON-RPC server over stdin/stdout. |

## Global options

| Flag | Default | Description |
|---|---:|---|
| `--tee <FILE>` | off | Write the full verbatim input log to `FILE`, byte for byte. The file is created or truncated. In watch mode with more than one source, use `--tee-dir` instead. |
| `--raw` | off | Pass every input byte through with no filtering. Conflicts with `--explain`, `--max-tokens`, and `--query`. |
| `--explain` | off | Write filtering decisions to stderr (kept/folded/classified). Conflicts with `--raw`. |
| `--no-summary` | off | Suppress the end-of-run summary. |
| `--anonymize` | off | Replace sensitive values in rendered output (IPs, UUIDs, MAC addresses, emails, URLs, credit-card numbers, hex dumps) with consistent fake values. The tee file is never anonymized. |
| `--collapse-errors` | off | Allow repeated error lines to be folded. By default, errors are never folded. |
| `--pty` | off | Run the wrapped command on a pseudo-terminal instead of pipes. |
| `--format <FORMAT>` | `plain` | Output format. One of `tty`, `plain`, `github`, `gitlab`, `json`, `csv`. |
| `--rules <FILE>` | none | Load an extra rule pack TOML file. Repeatable. Built-in packs always load. |
| `--max-tracked <N>` | `10000` | Maximum number of distinct fingerprints kept in memory (LRU capacity). |
| `--max-tokens <N>` | off | Aim for at most `N` output tokens. Never hides errors. Conflicts with `--raw`. Use with `--tee` to keep full recovery. |
| `--query <EXPR>` | off | Emit only lines whose classified fields match the predicate. Implies `--format json` unless `--format csv` is selected. Conflicts with `--raw`. |
| `-h`, `--help` |  | Print help. |
| `-V`, `--version` |  | Print version. |

## Watch mode options

These options apply when using `--watch` or `--journald`.

| Flag | Default | Description |
|---|---:|---|
| `--watch <PATH>` | none | Follow a file or glob pattern live. Repeatable. |
| `--journald` | off | Follow the systemd journal (Linux only). |
| `--journald-unit <UNIT>` | none | Restrict journald to a unit. Repeatable. Requires `--journald`. |
| `--from-start` | off | Read existing files from the beginning instead of following from the end. |
| `--poll-interval <MS>` | `250` | Milliseconds between source polls. |
| `--tee-dir <DIR>` | none | Write one verbatim log per source into `DIR`. Required when watching more than one source and you want tee recovery. |
| `--anomaly` | off | Emit anomaly signals (error-rate spikes and silence). |
| `--anomaly-window <SECS>` | `60` | Counting window size for anomaly detection. Requires `--anomaly`. |
| `--anomaly-sigma <F>` | `2` | Standard deviations above the baseline mean to count as a spike. Requires `--anomaly`. |
| `--anomaly-silence <SECS>` | `120` | Seconds without a line before silence is reported. Requires `--anomaly`. |

## Forwarding options (watch mode)

| Flag | Default | Description |
|---|---:|---|
| `--loki <URL>` | none | Push rendered records to a Loki server. Watch mode only. |
| `--otlp <URL>` | none | Push rendered records to an OTLP/HTTP logs endpoint. Watch mode only. |
| `--webhook <URL>` | none | POST every anomaly to a webhook as JSON. Watch mode only. |
| `--forward-header <NAME: VALUE>` | none | Extra header for forwarded requests. Repeatable. The value can be `env:VAR` to read from the environment. |

## TUI mode

| Flag | Default | Description |
|---|---:|---|
| `--tui` | off | Open the interactive viewer. Fold groups expand; `n` jumps to next error; `q` quits. |
| `[FILE]...` | none | Files to open. If omitted, piped stdin is read first. |

## MCP server mode

| Flag | Default | Description |
|---|---:|---|
| `--mcp` | off | Serve MCP JSON-RPC 2.0 over stdin/stdout. Tool results are v1 JSON records. |
| `--allow <DIR>` | current directory | Directory whose log files the server may read. Repeatable. Paths outside allowed roots are refused. |

## Output formats

| Format | Use |
|---|---|
| `plain` | Default human-readable text. |
| `tty` | Human-readable text with terminal-aware color. |
| `github` | GitHub Actions-friendly annotations/grouping. |
| `gitlab` | GitLab CI-friendly output. |
| `json` | One JSON record per event (v1 contract). See [JSON contract](json-contract.md). |
| `csv` | One CSV record per event. |

## Query (`--query`)

`--query` filters classified lines using a small predicate language over fields such as `level`, `stream`, `rule_id`, and text/regex matches. It is intended for selecting records, not for changing classification.

Examples:

```sh
# Only warnings
mycmd 2>&1 | hushlog --query 'level == warning' --format json

# Match message text with regex
mycmd 2>&1 | hushlog --query 'message =~ "timeout"' --format json
```

Notes:

- `--query` implies `--format json` unless you set `--format csv`.
- `--query` conflicts with `--raw`.

## Exit codes

- **Pipe, watch, TUI, and MCP modes:** exit `0` on normal completion, or `1` when Hushlog itself fails (for example, a bad flag or an I/O error).
- **Wrap mode (`-- <COMMAND>`):** Hushlog propagates the child command's exit code. If the child is terminated by a signal, Hushlog exits with `128 + signal number` when possible.

!!! note "Pipes and shell exit status"
    In a pipe like `mycmd | hushlog`, most shells report the exit status of the last command (`hushlog`), not `mycmd`. If you need the pipeline to fail when `mycmd` fails, use shell pipefail settings or run `hushlog -- mycmd`.

## Recovery and safety

- `--tee <FILE>` is the recovery path: it contains the full input bytes, even if the rendered output is filtered or budgeted.
- `--raw` disables filtering completely.
- Errors are never folded unless `--collapse-errors` is set.
- `--max-tokens` never hides errors. Suppressed lines are counted in the summary and in the `budget_summary` record.

## Examples

```sh
# Pipe and keep a full copy
mycmd 2>&1 | hushlog --tee full.log

# Wrap a command (exit code preserved)
hushlog -- cargo test

# JSON records for tooling
mycmd 2>&1 | hushlog --format json --no-summary

# Budget output but keep everything recoverable
mycmd 2>&1 | hushlog --max-tokens 2000 --tee full.log

# Follow logs
hushlog --watch /var/log/app.log --tee-dir ./tees
```
