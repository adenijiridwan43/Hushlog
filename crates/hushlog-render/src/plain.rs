//! The default for pipes and files: the log, and nothing else.

use std::io::{self, Write};

use hushlog_core::{Event, Renderer};

use crate::common::{Sink, budget_note, write_fold};

/// One input line in, one line out, byte for byte.
///
/// No ANSI is added and no marker is injected, because the output of this
/// renderer is the thing engineers paste into a bug report. Whatever the
/// pipeline decided, this renderer shows it and stops.
#[derive(Debug)]
pub struct PlainRenderer {
    sink: Sink,
}

impl PlainRenderer {
    /// Write the log to `out` unchanged.
    #[must_use]
    pub fn new(out: impl Write + 'static) -> Self {
        Self {
            sink: Sink::new(out),
        }
    }

    /// Push anything the sink has buffered towards the destination.
    ///
    /// # Errors
    ///
    /// Returns the sink's failure, if any.
    pub fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}

impl Renderer for PlainRenderer {
    /// # Errors
    ///
    /// Returns the first write failure. It is never swallowed: see
    /// `AGENTS.md` section 1.
    fn render(&mut self, event: &Event) -> io::Result<()> {
        match event {
            Event::Emit(c) => self.sink.line(&c.line.raw),
            Event::Folded {
                count,
                sample,
                first_fold,
                ..
            } => {
                // Announce a group once, on its first fold. Later repeats only
                // raise its count, which the end-of-run summary reports exactly;
                // printing a notice per repeat would reproduce the whole storm
                // (AGENTS.md section 1, and the fold-note tests in
                // tests/p3_hardening.rs).
                if *first_fold {
                    write_fold(&mut self.sink, *count, sample)
                } else {
                    Ok(())
                }
            }
            // Block boundaries carry no content of their own -- the lines
            // inside arrive as `Emit` events -- so printing a marker here would
            // only add text to a transcript that has to stay copy-pasteable.
            Event::BlockStart(_) | Event::BlockEnd(_) => Ok(()),
            // An anomaly is opt-in (`--anomaly`) and carries no input text, so
            // it is marked as hushlog's own note. It never replaces a line.
            Event::Anomaly(anomaly) => self.sink.line(&format!("[hushlog] anomaly: {anomaly}")),
            Event::Summary(summary) => {
                self.sink.line("")?;
                self.sink.line(&summary.to_string())?;
                if let Some(note) = budget_note(summary) {
                    self.sink.line(&note)?;
                }
                Ok(())
            }
        }
    }
}
