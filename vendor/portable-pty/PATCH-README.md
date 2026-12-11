# Vendored `portable-pty` 0.9.0 — hushlog patch

## Why this exists

hushlog depends on `portable-pty` for one thing: the opt-in `--pty` mode.

`portable-pty` 0.8.1 pulled in `serial` 0.4.0, which is unmaintained
(RUSTSEC-2017-0008) and whose advisory the Audit workflow filed as issue #1.
Upstream replaced `serial` with the maintained `serial2` in 0.9.0, so the
upgrade is the real fix — no ignore entry, no dead code left behind.

0.9.0 also depends on `nix` 0.28 instead of `nix` 0.25. `nix` 0.28's `default`
feature list is empty, so the `aio` -> `pin-utils` leak that the previous
`vendor/nix` patch removed no longer exists: that patch and directory are gone.

## The one change

Upstream 0.9.0 passes `PSUEDOCONSOLE_INHERIT_CURSOR` (0x1) to
`CreatePseudoConsole` unconditionally (`src/win/psuedocon.rs`). That flag makes
the pseudoconsole inherit the cursor position from its parent console, and on a
machine with no interactive console to inherit from, the call blocks forever.
The symptom is a `--pty` run that produces no output and never exits.

In this copy the flag is removed from the `CreatePseudoConsole` call, restoring
0.8.1's behaviour on Windows:

```rust
PSEUDOCONSOLE_RESIZE_QUIRK | PSEUDOCONSOLE_WIN32_INPUT_MODE,
```

Nothing else was changed. The public API and every other platform are
untouched, so `crates/hushlog/src/pty.rs` compiles against 0.9.0 unchanged.

The registry crate also ships its own `Cargo.lock`; it is not used (the
workspace lockfile is the only one Cargo reads for a path dependency) and was
removed so no stale dependency snapshot sits in the tree. Every other file is
as published.

The regression this guards is `windows_pty_smoke_exits_within_the_deadline` in
`crates/hushlog/tests/pty_mode.rs`, which trips a 15-second deadline on
`hushlog --pty -- cmd /c "echo smoke-marker"` in a headless Windows session.

## To redo this when portable-pty updates

1. Find the new version in `~/.cargo/registry/src/*/portable-pty-X.Y.Z`.
2. Replace this directory:
   `Copy-Item -Path "...\portable-pty-X.Y.Z" -Destination "vendor/portable-pty" -Recurse`
   (make it writable — registry copies are read-only).
3. Check `src/win/psuedocon.rs` for `PSUEDOCONSOLE_INHERIT_CURSOR`:
   - if it is gone, delete this directory and the `[patch.crates-io]` entry in
     the workspace `Cargo.toml` — the patch is no longer needed;
   - if it is still there, remove the constant and the flag from the
     `CreatePseudoConsole` call again.
4. Delete the vendored copy's `Cargo.lock`: the workspace lockfile is the one
   Cargo uses, and a stale one only misleads a reader.
5. Update the version pin: `portable-pty = "X.Y"` in
   `[workspace.dependencies]`, and the directory name if it embeds the version.
6. `cargo generate-lockfile`, then verify:
   - `cargo tree -i serial` reports no match;
   - `cargo tree -i pin-utils` reports no match;
   - `cargo deny check advisories` passes;
   - `cargo test -p hushlog --test pty_mode` passes, including the Windows
     headless smoke test.
