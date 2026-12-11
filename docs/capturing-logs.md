---
description: Capture a real noisy log with Hushlog and turn it into a useful fixture or bug report.
---

# Capturing logs

A real log is the fastest way to understand what Hushlog is doing.

If Hushlog folded the wrong line, missed an error, or produced a confusing summary, capture the original log and the filtered result. That gives you something concrete to inspect, share, or turn into a test fixture.

!!! note "For contributors"
    This page is mainly for people reporting issues or improving rule packs. If you just want to use Hushlog, start with [Quickstart](quickstart.md).

## Before you start

- Build or install the `hushlog` binary you want to test.
- Know which command produces the noisy output.
- Decide where to save the raw log. Pick a local path; raw logs can contain secrets.

If you are testing a local build:

```sh
cargo build --release
```

The binary will be:

- Linux/macOS: `./target/release/hushlog`
- Windows: `.\target\release\hushlog.exe`

## 1. Capture the raw log

Pick one of these capture styles.

### Filter a command live and keep the raw bytes

=== "Linux / macOS"

    ```sh
    mycmd 2>&1 | hushlog --tee raw.log
    ```

=== "Windows PowerShell"

    ```powershell
    mycmd 2>&1 | hushlog --tee raw.log
    ```

### Let Hushlog run the command

```sh
hushlog --tee raw.log -- mycmd
```

This is useful when you also want Hushlog to preserve the child command's exit code.

### Save first, then filter

If the process is interactive or hard to pipe, capture it first and filter the saved file:

```sh
hushlog --tee filtered-copy.log < raw.log > filtered.txt
```

## 2. Check the result

Look at three things:

1. **The filtered output**: did the important error stay visible?
2. **The summary**: do the counts make sense?
3. **The tee file**: it should contain the original input bytes.

Useful checks:

```sh
# Show why lines were kept or folded
hushlog --explain --format plain < raw.log

# Extract only errors as JSON records
hushlog --query 'level == error' --format json < raw.log
```

## 3. Redact before sharing

Raw logs often contain hostnames, IPs, tokens, emails, URLs, or customer data.

- `--anonymize` replaces common sensitive values in the **rendered output**.
- `--tee` keeps the original bytes and is **not** anonymized.
- Before sharing a raw capture, review it and remove secrets manually.

## 4. Reduce it to a small fixture

If you want to report a bug or add a test, trim the log:

- keep the lines needed to reproduce the behavior;
- remove unrelated lines;
- do not rewrite or "clean up" the remaining lines.

A good fixture is small, real, and still triggers the same decision.

## What to include in a bug report

- the command you ran;
- the Hushlog version (`hushlog --version`);
- the relevant raw log (or a trimmed fixture);
- the filtered output;
- what you expected to happen instead.

That is enough for someone else to reproduce the classification or folding decision.
