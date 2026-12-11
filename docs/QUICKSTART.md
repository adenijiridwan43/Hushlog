# Quickstart

If you have ever watched the same warning scroll past until the real error disappeared above it, this is the fastest way to see what Hushlog changes.

In this quickstart, you will run a small noisy log through Hushlog. You will see the repeated lines fold into one notice, keep the error visible, and save the full original log to a file.

## Before you begin

You need a working `hushlog` command.

If you already installed Hushlog, check it:

```sh
hushlog --version
```

You should see a version number, for example:

```text
hushlog 0.1.0-alpha.3
```

If you have not installed it yet, build it from this repository:

```sh
cargo build -p hushlog
```

The binary will be at `target/debug/hushlog` (or `target\debug\hushlog.exe` on Windows).

## 1. Create a small noisy log

In your terminal, run this command:

```sh
printf 'error: build failed\nwarning: retrying download\nwarning: retrying download\nwarning: retrying download\ninfo: build finished\n' | hushlog --tee demo.log
```

This gives Hushlog five lines: one error, the same warning three times, and one normal info line.

The `--tee demo.log` part tells Hushlog to save the full input to `demo.log` while it prints the filtered result.

## 2. Read the output

You should see output like this:

```text
error: build failed
warning: retrying download
  ... 2 similar lines folded
info: build finished

hushlog: 5 lines -> 3 shown | 1 errors | 1 groups (2 lines folded) | full log: demo.log
```

Take a moment to notice three things:

- The `error: build failed` line is still there. Hushlog did not hide it.
- The repeated `warning: retrying download` lines were folded. You still see the warning, and you also see how many repeats were folded.
- The summary tells you exactly what happened: 5 lines came in, 3 were shown, 1 error was present, and 2 lines were folded.

The output is shorter, but it did not become vague.

## 3. Check the saved log

Because you used `--tee demo.log`, Hushlog also wrote the original input to `demo.log`.

Open that file and you will see the full log, including every repeated warning:

```text
error: build failed
warning: retrying download
warning: retrying download
warning: retrying download
info: build finished
```

This is the safety net. The terminal shows the readable view. The tee file keeps the complete evidence.

## What you just learned

You did not configure rules, write a config file, or change your command’s output format. You put Hushlog in the path of the log and got a result you can read and verify.

That is the basic Hushlog habit:

- use Hushlog to make noise manageable;
- keep the error visible;
- keep the full log when you need proof.

## Next steps

- Read [What is Hushlog](WHAT-IS-HUSHLOG.md) for the bigger picture.
- Use [CLI Reference](CLI-REFERENCE.md) when you need a specific flag or default.
- See [JSON Contract](JSON-CONTRACT.md) if you want to consume Hushlog output from a script or agent.
