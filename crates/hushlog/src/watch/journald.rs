//! Following the systemd journal. **Owner: WP6.**
//!
//! `--journald` follows the journal the same way `--watch` follows files. The
//! source is `journalctl -f -o json`, not an FFI binding to `libsystemd`:
//!
//! * the journald rule pack in `hushlog-rules` is written against
//!   `journalctl -o json`, so the records that reach the classifier are exactly
//!   the records the rules were tested with;
//! * `journalctl` is the tool that is present wherever the journal is, and it
//!   owns the journal-format versioning that an FFI binding would have to track;
//! * no `unsafe` and no C dependency, which `AGENTS.md` section 6 asks for.
//!
//! The child's stderr is inherited rather than filtered, so `journalctl`'s own
//! complaints ("Failed to look up boot", permission errors) are visible instead
//! of being swallowed by the very tool that is supposed to be lossless.
//!
//! On shutdown the child is killed and reaped. Killing `journalctl` does not
//! touch the journal: it is a reader, not a writer.
//!
//! This module compiles everywhere but only produces a source on Linux; the
//! argument layer refuses `--journald` elsewhere, so the stub below exists only
//! to keep the type available to `watch`.

use std::io;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crossbeam_channel::Sender;

use super::{Chunk, Handle};

/// The journal, followed through `journalctl`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct JournaldSource {
    units: Vec<String>,
    from_start: bool,
}

impl JournaldSource {
    /// A journal source, optionally restricted to `units`.
    pub(crate) fn new(units: Vec<String>, from_start: bool) -> Self {
        Self { units, from_start }
    }

    /// Start following the journal on its own thread.
    ///
    /// # Errors
    ///
    /// Returns an error if `journalctl` cannot be started. That is a real
    /// failure -- the user asked for the journal and there is no way to read
    /// it -- so it stops the run instead of leaving a watcher with no source.
    #[cfg(target_os = "linux")]
    pub(crate) fn spawn(self, tx: Sender<Chunk>, stop: Arc<AtomicBool>) -> io::Result<Handle> {
        use std::process::{Command, Stdio};
        use std::sync::Mutex;
        use std::thread;

        use std::io::Read as _;

        use super::SourceKey;

        let mut command = Command::new("journalctl");
        command.arg("--no-pager").arg("-f").arg("-o").arg("json");
        if self.from_start {
            // Every stored entry, then follow. Without this, `-f` shows only
            // the last ten entries, which is "from the end" by another name.
            command.arg("--no-tail");
        } else {
            // Follow from now: no historical entries.
            command.arg("-n").arg("0");
        }
        for unit in &self.units {
            command.arg("-u").arg(unit);
        }
        command.stdout(Stdio::piped()).stderr(Stdio::inherit());

        let mut child = command
            .spawn()
            .map_err(|err| io::Error::new(err.kind(), format!("cannot start journalctl: {err}")))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("journalctl started without a stdout pipe"))?;
        let child = Arc::new(Mutex::new(child));
        let killer = Arc::clone(&child);

        let join = thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = Chunk {
                            key: SourceKey::Journald,
                            bytes: buf[..n].to_vec(),
                        };
                        // A dead channel means the run is over.
                        if tx.send(chunk).is_err() {
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(err) => {
                        if !stop.load(std::sync::atomic::Ordering::Relaxed) {
                            eprintln!("hushlog: reading the journal failed: {err}");
                        }
                        break;
                    }
                }
            }
            // Reap the child so a shutdown does not leave a zombie behind. A
            // non-zero status while we were not stopping means the journal
            // could not be read; journalctl has already said why on the stderr
            // it inherited, and we repeat the status so it is not mistaken for
            // a clean end.
            if let Ok(mut child) = child.lock() {
                if let Ok(status) = child.wait() {
                    let interrupted = stop.load(std::sync::atomic::Ordering::Relaxed);
                    if !status.success() && !interrupted {
                        eprintln!("hushlog: journalctl exited with {status}");
                    }
                }
            }
        });

        let stopper = Box::new(move || {
            if let Ok(mut child) = killer.lock() {
                let _ = child.kill();
            }
        });

        Ok(Handle {
            join,
            stopper: Some(stopper),
        })
    }

    /// The journal is Linux-only; the argument layer refuses it elsewhere.
    ///
    /// # Errors
    ///
    /// Always, on every other platform.
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn spawn(self, _tx: Sender<Chunk>, _stop: Arc<AtomicBool>) -> io::Result<Handle> {
        let _ = (self.units, self.from_start);
        Err(io::Error::other(
            "--journald is only available on Linux; pipe `journalctl -f` into hushlog instead",
        ))
    }
}
