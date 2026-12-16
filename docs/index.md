---
description: Hushlog is a streaming log filter that makes noisy terminal and CI logs readable without losing evidence.
---

# Hushlog

Hushlog is a streaming log filter for noisy terminal and CI output. It makes logs easier to read **without losing evidence**: repeated noise can be folded, but errors stay visible and the full input can be preserved byte-for-byte with `--tee`.

<div class="grid cards" markdown>

-   :material-filter-variant: **What is Hushlog**

    ---

    Understand the problem Hushlog solves, who it is for, and what makes it different.

    [Read the concept](what-is-hushlog.md)

-   :material-download-outline: **Install**

    ---

    Install the `hushlog` binary with a script, Cargo, Homebrew, Docker, or from source.

    [Install Hushlog](install.md)

-   :material-rocket-launch-outline: **Quickstart**

    ---

    Run one command, see a folded log, and confirm the full log is still recoverable.

    [Start here](quickstart.md)

-   :material-console: **CLI reference**

    ---

    Every flag, default, and command form.

    [Open reference](cli-reference.md)

-   :material-code-json: **JSON contract**

    ---

    The stable v1 record format for scripts and agents.

    [View contract](json-contract.md)

</div>

## The core promise

- **Lossless by default.** If a line is hidden from view, it is still recoverable.
- **Errors stay visible.** Repeated errors are not folded unless you explicitly ask.
- **Exact accounting.** The summary tells you what came in, what was shown, and what was folded.
- **Built for real logs.** Works as a pipe or wrapped command, handles ANSI/progress output, and ships rule packs for common tools.

## A tiny example

=== "Linux / macOS"

    ```sh
    printf 'error: build failed\nwarning: retrying download\nwarning: retrying download\nwarning: retrying download\ninfo: build finished\n' | hushlog --tee demo.log
    ```

=== "Windows PowerShell"

    ```powershell
    @(
      'error: build failed'
      'warning: retrying download'
      'warning: retrying download'
      'warning: retrying download'
      'info: build finished'
    ) | hushlog --tee demo.log
    ```

```text
error: build failed
warning: retrying download
  ... 2 similar lines folded
info: build finished

hushlog: 5 lines -> 3 shown | 1 error | 1 group (2 lines folded) | full log: demo.log
```

The readable output is shorter. The `demo.log` tee file still contains every original line.

## Project status

The latest published release is `v0.1.0-alpha.3`. This documentation describes the current `hushlog` command-line interface and the v1 JSON/CSV record contract.
