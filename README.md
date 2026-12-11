# hushlog

[![CI](https://github.com/adenijiridwan43/Hushlog/actions/workflows/ci.yml/badge.svg)](https://github.com/adenijiridwan43/Hushlog/actions/workflows/ci.yml)
[![license](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](#licence)
[![crates.io](https://img.shields.io/crates/v/hushlog.svg)](https://crates.io/crates/hushlog)
[![docs.rs](https://img.shields.io/docsrs/hushlog)](https://docs.rs/hushlog)
[![rust](https://img.shields.io/badge/rust-1.88%2B-blue.svg)](https://www.rust-lang.org)
[![release](https://img.shields.io/github/v/release/adenijiridwan43/Hushlog?include_prereleases&label=release)](https://github.com/adenijiridwan43/Hushlog/releases)

**Logs are fine in small doses number. At three in the morning, a thousand near-identical warnings are not.** hushlog turns a noisy stream into something a person can read — while keeping a complete copy of everything it hides.

Put it in a pipe:

```sh
cargo build 2>&1 | hushlog
```

Or let it run the command for you:

```sh
hushlog -- cargo build
```

It highlights what failed, folds repeated lines into counted notices, and tells you exactly what it did. **Nothing is silently dropped:** the full input can always be written to a `--tee` file, byte for byte, and `--raw` passes everything through untouched.

---

## What it looks like

This is a real capture from a Node backend under a rate-limit storm: ANSI-coloured access logs, a genuine Postgres `FATAL 08P01`, and roughly four hundred repetitions of six request shapes.

```sh
hushlog < real-relanflow-ratelimit-storm.log
```

```
hushlog: 441 lines -> 41 shown | 1 errors | 2 groups (400 lines folded)
```

441 lines become 43: 41 readable lines and two fold notices. The database failure is still there, the repeats are counted instead of printed, and every one of the 400 hidden lines is recoverable from the tee file.

---

## Install

The current release is `v0.1.0-alpha.3`. This is an alpha: the tool works, the rule packs are still being proven against real logs, and the command line may change before 1.0.

Pick whichever suits your machine:

```sh
# Linux / macOS
curl -LsSf https://github.com/adenijiridwan43/Hushlog/releases/download/v0.1.0-alpha.3/hushlog-installer.sh | sh

# Windows (PowerShell)
irm https://github.com/adenijiridwan43/Hushlog/releases/download/v0.1.0-alpha.3/hushlog-installer.ps1 | iex

# crates.io
cargo install hushlog --version 0.1.0-alpha.3

# Homebrew
brew install adenijiridwan43/tap/hushlog

# Container
docker run --rm -i ghcr.io/adenijiridwan43/hushlog
```

Or build from source:

```sh
git clone https://github.com/adenijiridwan43/Hushlog
cd Hushlog
cargo build --release
./target/release/hushlog --help
```

Release binaries are built for Linux (x86_64 and aarch64, musl), macOS (x86_64 and aarch64) and Windows (x86_64).

---

## Everyday use

```sh
# Make a build readable
cargo build 2>&1 | hushlog

# Wrap a command and keep its exit code
hushlog -- cargo test

# Keep the original log on disk while showing the clean version
hushlog --tee build.log -- cargo build

# See nothing but the failures
hushlog --query 'level == error' -- npm test

# Explain every decision: what was kept, what was folded, and why
hushlog --explain --format plain -- cargo build

# Native fold markers for CI logs
hushlog --format github -- cargo test
```

By default, errors are **never** folded. If you really want them collapsed, you have to ask for it with `--collapse-errors`, and the summary will still account for every line.

`--pty` is available for programs that need a real terminal for colours or progress bars. It is opt-in; normal pipes and wrapped commands do not use it.

---

## Watching live logs

`--watch` follows files as they grow instead of reading once. It is the same
pipeline, so folding, classification and the summary behave exactly as they do
in a pipe:

```sh
# Tail an application log, with repeats folded
hushlog --watch app.log

# Follow several files, or a glob, merged into one stream
hushlog --watch app.log --watch 'logs/*.log'

# Replay a file from the beginning instead of only new lines
hushlog --watch old.log --from-start

# Follow the systemd journal (Linux), optionally one unit
hushlog --journald
hushlog --journald --journald-unit nginx.service

# Keep one complete, byte-exact log per watched source
hushlog --watch app.log --watch worker.log --tee-dir traces/
```

By default a watched file starts at its current end: you see what happens next,
not the history. `--from-start` reads the file from the beginning first. Files
are checked every `--poll-interval` milliseconds (default 250), and a rotation
or truncation is detected, so a log that is moved aside and recreated keeps
being followed without losing or repeating lines.

Follow runs until **Ctrl-C** and then prints the usual end-of-run summary. Exit
status is `130` for SIGINT and `143` for SIGTERM, so a wrapper script can tell
an interrupted watch from a crash. `--max-tokens` is rejected here: an endless
run has no end to budget against. `--raw` is also rejected; use a plain tail if
you want no filtering at all.

`--tee-dir <DIR>` writes one verbatim file per source, named after the source,
and lists every path when the run stops. It is the exact recovery path for a
merged watch, where a single `--tee` file could not hold two interleaved inputs
in order. The format is not auto-detected once more than one source is merged,
so the first file's format cannot reorder the rules that classify the rest.

---

## Exploring a log in the terminal

`--tui` opens a log in an interactive viewer instead of printing it. The rows
are the same filtered stream: fold groups collapse into one row, errors are
kept, and the header carries the exact counts.

```sh
# Open one or more files
hushlog --tui app.log worker.log

# Or read a pipe first, then interact
cat ci.log | hushlog --tui
```

| Key | Action |
|---|---|
| `j` / `k`, arrows | Move one row |
| PgUp / PgDn, Ctrl-U / Ctrl-D | Move one page |
| `g` / `G` | First / last row |
| `e`, Enter, Space | Expand or collapse a fold group |
| `n` / `N` | Jump to the next / previous error |
| `h` / `l`, arrows | Scroll horizontally |
| `q`, Esc, Ctrl-C | Quit |

A fold group is one row, not its members: the pipeline keeps one sample per
group and a bounded number of groups, so replaying every repeat would be the
unbounded memory it exists to avoid. Expanding shows the sample, the running
count and where the exact repeats are. The view itself is capped; when it is,
the header says exactly how many earlier rows left it, and the file is still
the full log. `--tee` is not needed here (the input file *is* the full log); for
a pipe, keep a copy with `tee` if you want one. The usual summary is printed
after you quit.

---

## What it understands

Sixteen rule packs ship inside the binary, so they cannot go missing between release and run:

| Pack | Covers |
|---|---|
| cargo | Rust compiler warnings and errors, including cargo-deny advisories |
| pytest | Failed tests, traceback details and suite summaries |
| jest-vitest | Jest and Vitest failures and summaries |
| go | `go test` failures, panics and build errors |
| github-actions | `##[error]`, `##[warning]` and other workflow commands |
| npm | Install output and deprecation notices |
| docker | BuildKit lines and multi-stage build output |
| kubectl | Kubernetes events and object output |
| syslog | Traditional syslog facility/severity lines |
| journald | systemd journal entries |
| otel | OpenTelemetry log records |
| pino | Node.js structured JSON logs |
| bunyan | Node.js structured JSON logs |
| spdlog | C++ structured log lines |
| error_log | Apache HTTP Server error logs |
| scoped | Bracketed scope-and-level prefixes, e.g. `[db:error] ...` |

Unrecognised lines are treated as ordinary output, never thrown away. You can add your own pack with `--rules <FILE>`; the format is documented with the built-in packs in the repository.

Input can also be gzip or bzip2 compressed, and hushlog detects the log format from the first lines rather than requiring you to name it.

### Redaction

`--anonymize` replaces IP addresses, UUIDs, MAC addresses, email addresses, URLs, credit-card numbers and hex dumps in the **displayed output** with consistent fake values. The same real value always maps to the same fake, so you can follow a thread through the log without exposing the original data.

The `--tee` file is written before redaction and is never anonymised. If you need a safe output for sharing and a complete copy for yourself, use both flags together.

---

## Flags

| Flag | Default | What it does |
|---|---|---|
| `--tee <FILE>` | off | Write the verbatim input log, byte-exact. Created or truncated. |
| `--raw` | off | Pass everything through, unchanged. |
| `--explain` | off | Annotate each fold decision on stderr. |
| `--format <fmt>` | `plain` | `tty`, `plain`, `github`, `gitlab`, `json`, `csv`. |
| `--query <EXPR>` | off | Emit only lines matching the predicate. |
| `--rules <FILE>` | built-ins | Add a TOML rule pack. Repeatable. |
| `--collapse-errors` | **off** | Opt in to folding errors. |
| `--max-tracked <N>` | `10000` | LRU capacity; the bound on memory use. |
| `--max-tokens <N>` | off | Aim for at most N output tokens. Never hides errors; conflicts with `--raw`. |
| `--no-summary` | off | Suppress the end-of-run summary. |
| `--pty` | off | Run the child on a pseudo-terminal. |
| `--watch <FILE\|GLOB>` | off | Follow a file or glob live; repeatable. |
| `--tui` | off | Explore a log interactively: expand fold groups, jump to errors. Positional arguments are the files to open. |
| `--journald` | off | Follow the systemd journal (Linux only). |
| `--journald-unit <UNIT>` | all | Restrict `--journald` to a unit; repeatable. |
| `--from-start` | off | In watch mode, read existing files from the beginning. |
| `--poll-interval <MS>` | `250` | How often watched files are checked. |
| `--tee-dir <DIR>` | off | One byte-exact log per watched source. |
| `--anomaly` | off | Watch mode only: report error-rate spikes and silence as additive records. |
| `--anomaly-window <SECS>` | `60` | Seconds per anomaly counting window. |
| `--anomaly-sigma <F>` | `2.0` | Standard deviations above the baseline that count as a spike. |
| `--anomaly-silence <SECS>` | `120` | Seconds without a line before silence is reported. |
| `--loki <URL>` | off | Watch mode only: push rendered records to Loki. |
| `--otlp <URL>` | off | Watch mode only: push rendered records to an OTLP/HTTP logs endpoint. |
| `--webhook <URL>` | off | Watch mode only: POST each anomaly to `<URL>` as JSON. |
| `--forward-header <NAME: VALUE>` | off | Extra header on forwarded requests; write `VALUE` as `env:VAR` to keep a token out of the process list. Repeatable. |
| `--anonymize` | off | Redact sensitive values in the rendered output; the tee file stays untouched. |
| `--mcp` | off | Serve the Model Context Protocol over stdin/stdout. |
| `--allow <DIR>` | `.` | Directory the MCP server may read; repeatable. |

### Limiting output for an agent

`--max-tokens <N>` aims for a shorter result when a log would overwhelm an LLM
context or a chat transcript. It is opt-in, and it never hides an error. Tokens
are estimated at four bytes each, and as the estimate closes on the cap the
gate suppresses the least useful levels first: debug/trace, then info and
progress, then warnings. Errors still pass, even if that puts the run over the
cap.

Nothing is lost: the end-of-run summary reports the exact number of suppressed
lines, a `budget_summary` record (JSON) or line (all other formats) reports the
cap, estimate and suppressed token count, and `--tee` holds every input byte.
Add `--tee` whenever you use a budget and you want the suppressed lines back.
The machine-readable shape is documented in [docs/JSON-CONTRACT.md](docs/JSON-CONTRACT.md).

### Noticing that a live stream changed

`--anomaly` (watch mode only) compares a live stream against its own recent
past and reports two things:

- **an error-rate spike**: errors are counted in windows (`--anomaly-window`,
  default 60 seconds); a completed window is reported when its count is at
  least `--anomaly-sigma` standard deviations above the mean of the previous
  windows. The baseline needs a few warm-up windows before it reports anything.
- **silence**: no complete line for `--anomaly-silence` seconds (default 120)
  is reported once, followed by a resume signal when activity returns.

An anomaly is **additive**. It is a new signal, never a replacement for a line:
every line that produced it is still emitted, and the end-of-run summary and
`--tee` are unchanged. With `--format json` it is a record of type `anomaly`
with a `schema_version` and `sequence` like every other record (see
[docs/JSON-CONTRACT.md](docs/JSON-CONTRACT.md)); in the human formats it is a
single `[hushlog] anomaly: ...` line.

```sh
# Follow a service and tell me when its error rate jumps or it goes quiet
hushlog --watch app.log --anomaly

# A tighter window for a fast service
hushlog --watch app.log --anomaly --anomaly-window 10 --anomaly-sigma 3 --anomaly-silence 30
```

### Sending the stream to Loki, OTLP or a webhook

`--loki`, `--otlp` and `--webhook` (watch mode only) push a second copy of what
hushlog already shows. They are **additive**: stdout, the end-of-run summary and
the byte-exact `--tee` file do not change. A backend that is slow or down can
only fail to receive its copy; it can never hide a line, and the loss is counted.

- `--loki <URL>` sends a Loki push body, grouped into streams by level, source
  and rule. Give a bare origin (`http://loki:3100`) and hushlog appends
  `/loki/api/v1/push`, or give the full endpoint.
- `--otlp <URL>` sends an OTLP/HTTP JSON logs body. A bare origin gets
  `/v1/logs`. Levels map to OTLP severities (`Error` → 17, `Warning` → 13,
  `Info`/`Progress` → 9, `Trace` → 5).
- `--webhook <URL>` receives one JSON POST per anomaly, the same shape the
  `anomaly` JSON record carries.

The text sent is the plain (colour-stripped) line, because a backend stores
text, not terminal escapes; `--tee` remains the byte-exact copy. Like `json`
and `csv`, forwarding is a record stream: a folded group appears once per fold
event, each with its running `fold_count`, and the end-of-run summary carries
the exact total.

Network I/O runs on its own thread behind a bounded queue, so a slow endpoint
never stalls the pipeline. Requests are batched, retried with backoff, and a
permanent `4xx` is not retried. If the queue fills, records are **dropped and
counted**, never discarded silently: the summary reports how many were
forwarded, dropped and failed, and `--format json` adds a `forward_summary`
record. Put an endpoint token in an environment variable and pass it as
`env:VAR`, so it never appears in `ps` or shell history:

```sh
# Ship to Loki and alert a chat webhook on anomalies, token from the environment
hushlog --watch app.log --anomaly \
  --loki http://loki:3100 \
  --webhook https://hooks.example/alerts \
  --forward-header "Authorization: env:LOKI_TOKEN"
```

---

## How it works

Five small stages, one line at a time:

1. **Ingest** turns bytes into lines, handles carriage-return progress frames and ANSI colour, and flushes a final partial line.
2. **Normalize** strips colour for matching, masks volatile tokens and fingerprints the line.
3. **Classify** decides the level and which rule fired.
4. **Group** detects multi-line blocks and folds repeated shapes into counted groups, with a bounded LRU.
5. **Render** writes the result for a terminal, a CI system, or a machine, plus the summary.

The core is pure Rust with no I/O, clock or environment reads, and all pipeline stages talk through a small set of contracts. That is why it is easy to test, and why the same logic can be reused outside the CLI. See [AGENTS.md](https://github.com/adenijiridwan43/Hushlog/blob/main/AGENTS.md) for the contracts and the design rules.

---

## Speed

Absolute throughput varies by machine, so the number that matters is the ratio to a bare byte scan on the same hardware. On a 64 MB CI corpus with a release build:

| Stage | MB/s |
|---|---|
| byte scan + split | ~980 |
| ingest | ~117 |
| normalise (mask + fingerprint) | ~37 |
| classify (104 rules) | ~80 |
| **the full pipeline** | **~15** |

A 100 MB build log takes a few seconds. The benchmark measures the pipeline the binary actually runs, on both a corpus of mostly unique lines and a real capture of mostly repeats. The project's floor is 1% of the byte-scan baseline. You can check it yourself with `cargo run --release --example stage_bench`.

---

## Machine-readable output

For scripts, dashboards and AI assistants, `--format json` or `--format csv` emits one compact record per event. `--query` filters by level, text, rule, stream or line number:

```sh
hushlog --query 'level == error && plain =~ "retry"' --format json -- cargo build
hushlog --query 'level == warning' --format csv -- cargo build
```

`--query` implies JSON output unless you ask for CSV. Every record carries a `type`, so a consumer can tell an emitted line, a folded group, a block or the final summary apart without guessing. The grammar and measured examples are in [docs/AGENT-INTERFACE.md](https://github.com/adenijiridwan43/Hushlog/blob/main/docs/AGENT-INTERFACE.md).

## Model Context Protocol server

`hushlog serve --mcp` runs an MCP server over stdin/stdout, so an agent can ask
about a log file directly instead of scraping rendered text:

```sh
hushlog serve --mcp --allow ./logs
```

The server exposes four tools, all returning the same v1 JSON records as
`--format json`:

| Tool | Answers |
|---|---|
| `get_errors` | The lines classified as errors, exactly as `--query 'level == error'` finds them. |
| `get_summary` | The exact end-of-run summary: lines in, out, folded, suppressed, errors and groups. |
| `search` | Records matching any `--query` expression. |
| `get_health` | Version, protocol revision, loaded rule and pack counts, and the allowed roots. |

Every path argument must resolve inside an `--allow` root; the current
directory is the default. Anything outside is refused, not filtered. A `limit`
caps a result and `truncated: true` says it was cut. Add `--anonymize` to
redact the records the tools return, which is what you want when the transcript
is shared or runs in a sandbox.

There is no account, no API key and no network call: the tools read local files
through the same pipeline as the CLI, and nothing leaves the machine.

---

## Contributing

Start with [AGENTS.md](https://github.com/adenijiridwan43/Hushlog/blob/main/AGENTS.md). It is the contract: lossless by default, bounded memory, a pure core, and a gate that must stay green (`fmt`, `clippy -D warnings`, rustdoc, tests and the release dry run).

The real logs under `tests/fixtures/` are the specification. Synthetic logs are useful for bootstrapping, but every real capture so far has found a bug that synthetic ones missed. [docs/CAPTURING-LOGS.md](https://github.com/adenijiridwan43/Hushlog/blob/main/docs/CAPTURING-LOGS.md) explains how to capture one safely, including scanning it for secrets first.

---

## Licence

Apache-2.0.
