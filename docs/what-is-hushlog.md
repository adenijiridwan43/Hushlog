---
description: Learn what Hushlog is, what problem it solves, and how it makes noisy logs readable without losing evidence.
---

# What is Hushlog

When a build fails, the log is usually there. The problem is that the useful line is buried under hundreds of lines that look urgent but are not. A retry loop prints the same warning again and again. Progress bars redraw. Installers repeat deprecations. By the time you find the real error, you no longer trust the log enough to share it.

Hushlog is for that moment.

It is a small command-line tool that sits in front of noisy terminal or CI output. It makes the output easier to read, but it does not throw information away. If a line matters, you can still get back to it.

## The problem

Most log noise is not random. It is repetition.

A job prints the same warning 400 times. A test runner prints a long stack trace after a short failure. A deploy script mixes progress, warnings, and one real error in the same stream. The log is complete, but it is hard to use.

The usual fix is to filter harder: grep for `error`, tail the end, collapse everything, or let a summary tool decide what mattered. That can help, until the one line you needed was not an error string, or it was folded away, or it disappeared from the record.

For logs, convenience is not enough. You also need evidence.

## What Hushlog does

Hushlog reads a log as a stream, line by line. It can run in a pipe or wrap a command:

```sh
some-command 2>&1 | hushlog
hushlog -- some-command
```

As lines pass through, Hushlog classifies them, groups repeated noise, and prints a shorter result. Repeated warnings can become one clear notice with a count. Errors stay visible. At the end, Hushlog prints a summary that accounts for what it saw.

The important part is not only that the output gets shorter. The important part is that the shorter output is still honest.

## What makes it different

### It is lossless by default

Hushlog treats filtering as a display decision, not as deletion.

If a line is not shown, there is still a way to recover it:

- `--tee <file>` writes the full input log to disk, byte for byte.
- `--raw` passes everything through unchanged.
- `--explain` shows why a line was kept, folded, or classified the way it was.
- The end-of-run summary reports exact counts.

This means you can make a log readable without turning it into a guess.

### Errors are not treated as noise

A repeated warning is often noise. A repeated error is still an error.

Hushlog keeps error lines visible by default. It will not fold them away just because they repeat. Folding errors is only possible when you explicitly ask for it.

That rule exists because the cost of hiding a failure is much higher than the cost of showing it twice.

### It is built for real command output

Hushlog is not trying to understand your whole system. It understands log lines.

It handles the unglamorous parts of real output: ANSI color codes, progress updates that use carriage returns, mixed stdout and stderr, and logs that end abruptly. It ships with built-in rule packs for common tools, and you can add your own rules when your logs have their own shape.

For scripts and AI tools, Hushlog can also emit structured records as JSON or CSV. The filtered view is for people; the records are for programs.

## Who Hushlog is for

Hushlog is useful when you need to read logs, but the logs are getting in your way.

- **Developers** can run it around local builds and tests to see failures without scrolling through repeated noise.
- **CI maintainers** can use it to make job output shorter while keeping the full log available as evidence.
- **Operators** can use it on noisy service or container logs when the same warning is drowning out the signal.
- **People building agent workflows** can give a tool a smaller log view while keeping the complete input on disk.

## Where to go next

If you want to see Hushlog work now, continue to [Quickstart](quickstart.md).

If you want the command details, go to [CLI Reference](cli-reference.md). For the machine-readable JSON shape, see [JSON Contract](json-contract.md).
