# Hushlog

Hushlog is a streaming log filter for terminal and CI outputs. It makes logs easier to read **without losing evidence**: repeated noise can be folded, but errors stay visible and the full input can be preserved byte-for-byte with `--tee`.

<div class="grid cards" markdown>

-   :material-filter-variant: **What is Hushlog**

    ---

    Understand the problem Hushlog solves, who it is for, and what makes it different.

    [Read the concept](WHAT-IS-HUSHLOG.md)

-   :material-rocket-launch-outline: **Quickstart**

    ---

    Run one command, see a folded log, and confirm the full log is still recoverable.

    [Start here](QUICKSTART.md)

-   :material-console: **CLI Reference**

    ---

    Every flag, default, and command form.

    [Open reference](CLI-REFERENCE.md)

-   :material-code-json: **JSON Contract**

    ---

    The stable v1 record format for scripts and agents.

    [View contract](JSON-CONTRACT.md)

</div>

## The core promise

- **Lossless by default.** If a line is hidden from view, it is still recoverable.
- **Errors stay visible.** Repeated errors are not folded unless you explicitly ask.
- **Exact accounting.** The summary tells you what came in, what was shown, and what was folded.
- **Built for real logs.** Works as a pipe or wrapped command, handles ANSI/progress output, and ships rule packs for common tools.

## A tiny example

```sh
printf 'error: build failed\nwarning: retrying download\nwarning: retrying download\nwarning: retrying download\ninfo: build finished\n' | hushlog --tee demo.log
```

```text
error: build failed
warning: retrying download
  ... 2 similar lines folded
info: build finished

hushlog: 5 lines -> 3 shown | 1 errors | 1 groups (2 lines folded) | full log: demo.log
```

The readable output is shorter. The `demo.log` tee file still contains every original line.

## Project status

The latest published tag is `v0.1.0-alpha.3`. This documentation also includes Phase 1 work that is already on `main` but not yet tagged as a release (JSON contract v1 fields and `--max-tokens` behavior). Where behavior differs, the CLI reference and JSON contract pages call it out.
