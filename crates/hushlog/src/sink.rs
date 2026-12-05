//! The output handle shared with a renderer. **Owner: WP6.**
//!
//! `hushlog_render::renderer` takes its sink by value and hands back a
//! `Box<dyn Renderer>`, which does not expose `flush`. So the CLI cannot own a
//! plain `BufWriter<Stdout>`, pass it in, and flush it afterwards: the write
//! handle is gone the moment the renderer is built.
//!
//! [`SharedOut`] is the fix. The CLI keeps a clone, the renderer gets another,
//! and both refer to the same buffer. That gives us three things the contract
//! needs and a bare `Box<dyn Renderer>` cannot:
//!
//! * an explicit `flush` whose **error** we can report -- a `BufWriter` dropped
//!   inside the renderer would flush and discard the failure, which is exactly
//!   the silent loss `AGENTS.md` section 1 forbids;
//! * a buffer flushed on every code path out of a run, including a panic,
//!   because flushing is a method call rather than a `Drop`;
//! * a sink that survives a panic poisoning the mutex, so a half-written line
//!   does not take the rest of the run down with it.

use std::io::{self, BufWriter, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The buffered output, shared with whichever renderer owns a clone.
///
/// Normally this is stdout, but [`SharedOut::buffer`] and [`SharedOut::tail`]
/// build one over an in-memory sink so a tool call can run the real pipeline and
/// read its records back without touching the process's stdout.
#[derive(Clone)]
pub(crate) struct SharedOut(Arc<Mutex<BufWriter<Box<dyn Write + Send>>>>);

impl SharedOut {
    /// Wrap this process's stdout in a buffer.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::from_writer(io::stdout())
    }

    /// Wrap any writer in the same shared, flushable handle.
    #[must_use]
    pub(crate) fn from_writer<W>(writer: W) -> Self
    where
        W: Write + Send + 'static,
    {
        Self(Arc::new(Mutex::new(BufWriter::new(Box::new(writer)))))
    }

    /// A sink that keeps every byte written, for reading records back.
    ///
    /// Returns the handle for the pipeline and the shared buffer to drain once
    /// the run has finished.
    #[must_use]
    pub(crate) fn buffer() -> (Self, Arc<Mutex<Vec<u8>>>) {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        (Self::from_writer(VecSink(Arc::clone(&bytes))), bytes)
    }

    /// A sink that keeps only the last line written.
    ///
    /// The MCP `get_summary` tool runs the whole pipeline but needs only the
    /// final `summary` record, so this keeps memory bounded by one line instead
    /// of buffering an entire log's worth of output.
    #[must_use]
    pub(crate) fn tail() -> (Self, Arc<Mutex<Vec<u8>>>) {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        (Self::from_writer(TailSink(Arc::clone(&bytes))), bytes)
    }

    /// Push everything the renderers have written out to the operating system.
    ///
    /// # Errors
    ///
    /// Returns the first write failure. Callers must surface it; dropping the
    /// error would lose the tail of the run without saying so.
    pub(crate) fn flush(&self) -> io::Result<()> {
        self.lock().flush()
    }
}

impl SharedOut {
    /// Take the lock, ignoring poisoning.
    ///
    /// A renderer that panicked mid-line leaves the mutex poisoned but the
    /// buffer perfectly usable: a poisoned mutex is a warning about unwinding,
    /// not a corrupt memory. Refusing to write afterwards would turn one bad
    /// line into a silently truncated log, which is the worse failure.
    fn lock(&self) -> MutexGuard<'_, BufWriter<Box<dyn Write + Send>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An in-memory sink whose bytes are shared with the caller of
/// [`SharedOut::buffer`].
struct VecSink(Arc<Mutex<Vec<u8>>>);

impl Write for VecSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A sink that discards everything but the line currently being written, and
/// keeps the previous line only until the next one is complete.
struct TailSink(Arc<Mutex<Vec<u8>>>);

impl Write for TailSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        bytes.extend_from_slice(buf);
        // Keep the last complete line plus any partial line after it. The
        // previous complete line is dead weight: the summary is always last.
        if let Some(last_nl) = bytes.iter().rposition(|b| *b == b'\n') {
            let start = bytes[..last_nl]
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |p| p + 1);
            if start > 0 {
                bytes.drain(..start);
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Write for SharedOut {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.lock().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        SharedOut::flush(self)
    }
}
