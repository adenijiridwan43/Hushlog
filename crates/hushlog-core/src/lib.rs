//! Pure pipeline core for **hushlog**.
//!
//! This crate holds the contracts every other crate is built against. It
//! performs no I/O, spawns no processes, reads no clock and no environment.
//! It takes data and returns data. See `AGENTS.md` section 3.1.
//!
//! # Pipeline
//!
//! ```text
//! [1] Ingest -> [2] Normalize -> [3] Classify -> [4] Group -> [5] Render
//! ```
//!
//! Stages 1-4 live in this crate and communicate only through the traits
//! [`Classifier`], [`Collapser`] and [`Renderer`]. Stage 5 and all process
//! handling live elsewhere.

#![forbid(unsafe_code)]

mod anonymize;
mod block;
mod collapse;
mod format;
mod ingest;
mod normalize;

pub use anonymize::Anonymizer;
pub use block::BlockDetector;
pub use collapse::FoldingCollapser;
pub use format::FormatDetector;
pub use ingest::Ingest;
pub use normalize::Normalizer;

/// Which of a child process's output streams a line came from.
///
/// Wrap mode captures stdout and stderr separately so that interleaving stays
/// interpretable; see the pipeline note in `AGENTS.md` section 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// One line of input, after framing but before classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// The line exactly as it arrived, with ANSI escapes intact.
    ///
    /// This is what gets rendered and what `--tee` writes. Never mutate it.
    pub raw: String,
    /// `raw` with ANSI escapes stripped, used for matching only.
    pub plain: String,
    /// Origin stream in wrap mode; `Stdout` in pipe mode.
    pub stream: Stream,
    /// 1-based line number from the start of the stream.
    pub no: u64,
}

impl Line {
    /// Convenience constructor used by tests and the ingest stage.
    #[must_use]
    pub fn new(raw: impl Into<String>, plain: impl Into<String>, stream: Stream, no: u64) -> Self {
        Self {
            raw: raw.into(),
            plain: plain.into(),
            stream,
            no,
        }
    }
}

/// Severity of a line, assigned by the classifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Level {
    /// A real failure. Never collapsed without an explicit opt-in.
    Error,
    Warning,
    Info,
    Progress,
    Trace,
}

impl Level {
    /// Recognise a severity token from the vocabularies real logs use.
    ///
    /// Ported from lnav's level table (`docs.lnav.org/en/latest/formats.html`):
    /// lnav recognises `trace`/`debug`/`info`/`notice`/`stats`/`warning`/
    /// `error`/`critical`/`fatal`, their common aliases, and single-letter
    /// abbreviations. Hushlog has five levels, so the extra names collapse onto
    /// the nearest one: `debug` and below become [`Level::Trace`], `notice` and
    /// `stats` become [`Level::Info`], and `critical`/`fatal` become
    /// [`Level::Error`].
    ///
    /// Matching is case-insensitive. It allocates one small `String` for the
    /// case-folded token; this is a normalization helper for pack authors, not
    /// the classify hot path.
    #[must_use]
    pub fn from_token(token: &str) -> Option<Self> {
        let token = token.trim();
        if token.is_empty() {
            return None;
        }
        let lower = token.to_ascii_lowercase();
        if lower.len() == 1 {
            return match lower.as_str() {
                "t" | "d" | "v" => Some(Self::Trace),
                "i" | "s" | "n" => Some(Self::Info),
                "w" => Some(Self::Warning),
                "e" | "c" | "f" => Some(Self::Error),
                _ => None,
            };
        }
        Some(match lower.as_str() {
            "trace" | "verbose" | "debug" | "debug2" | "debug3" | "debug4" | "debug5" => {
                Self::Trace
            }
            "info" | "system" | "notice" | "note" | "log" | "stats" => Self::Info,
            "warn" | "warning" | "deprecation" => Self::Warning,
            "err" | "error" | "fail" | "critical" | "severe" | "alert" | "fatal" | "emergency" => {
                Self::Error
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod level_token_tests {
    use super::Level;

    #[test]
    fn canonical_names_resolve() {
        assert_eq!(Level::from_token("error"), Some(Level::Error));
        assert_eq!(Level::from_token("warning"), Some(Level::Warning));
        assert_eq!(Level::from_token("info"), Some(Level::Info));
        assert_eq!(Level::from_token("trace"), Some(Level::Trace));
    }

    #[test]
    fn aliases_and_case_are_accepted() {
        assert_eq!(Level::from_token("ERROR"), Some(Level::Error));
        assert_eq!(Level::from_token("Warn"), Some(Level::Warning));
        assert_eq!(Level::from_token("deprecation"), Some(Level::Warning));
        assert_eq!(Level::from_token("err"), Some(Level::Error));
        assert_eq!(Level::from_token("fail"), Some(Level::Error));
        assert_eq!(Level::from_token("fatal"), Some(Level::Error));
        assert_eq!(Level::from_token("critical"), Some(Level::Error));
        assert_eq!(Level::from_token("notice"), Some(Level::Info));
        assert_eq!(Level::from_token("stats"), Some(Level::Info));
        assert_eq!(Level::from_token("debug"), Some(Level::Trace));
    }

    #[test]
    fn single_letter_abbreviations_resolve() {
        assert_eq!(Level::from_token("E"), Some(Level::Error));
        assert_eq!(Level::from_token("W"), Some(Level::Warning));
        assert_eq!(Level::from_token("I"), Some(Level::Info));
        assert_eq!(Level::from_token("T"), Some(Level::Trace));
    }

    #[test]
    fn unknown_tokens_are_none() {
        assert_eq!(Level::from_token(""), None);
        assert_eq!(Level::from_token("   "), None);
        assert_eq!(Level::from_token("verbose-ish"), None);
        assert_eq!(Level::from_token("2"), None);
    }
}

/// Opaque handle to the rule that classified a line.
///
/// This is an index into the owning [`Classifier`]'s rule set, not the rule's
/// name, so that classification stays allocation-free on the hot path.
/// Resolve it to a string through the rule set in `hushlog-rules`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RuleId(pub u16);

/// A [`Line`] together with the classifier's verdict on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classified {
    pub line: Line,
    pub level: Level,
    /// The rule that fired, if any. Built-in heuristics may leave this `None`.
    pub rule_id: Option<RuleId>,
    /// Whether the renderer should draw attention to this line.
    pub highlight: bool,
    /// Operation id extracted from a rule's named capture group, if the rule
    /// declared one. Part of the fold group key: lines with different opids
    /// never merge into one fold group, even when their masked text matches.
    /// `None` when no opid rule fired.
    pub opid: Option<String>,
}

/// Assigns a [`Level`] to each line.
pub trait Classifier {
    fn classify(&mut self, line: Line) -> Classified;
}

/// What kind of deviation an [`Anomaly`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnomalyKind {
    /// The error count in a completed window was above the baseline.
    ErrorRate,
    /// No complete line arrived for longer than the configured threshold.
    Silence,
    /// A line arrived after a silence that had already been reported.
    Resume,
}

/// A derived signal about the stream, not a line from it.
///
/// An anomaly is additive information: it never replaces, hides or reorders an
/// input line, and it does not take part in the line accounting in
/// [`Summary`]. The detector that produces one lives in the binary, because
/// `hushlog-core` has no clock (`AGENTS.md` section 3.1); this type only carries
/// the result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anomaly {
    /// Which kind of deviation this is.
    pub kind: AnomalyKind,
    /// The counting window that was evaluated, in seconds.
    pub window_secs: f64,
    /// Errors counted in that window. Zero for silence and resume signals.
    pub count: u64,
    /// Mean error count of the baseline windows.
    pub baseline_mean: f64,
    /// Standard deviation of the baseline windows, floored by the detector.
    pub baseline_stddev: f64,
    /// How many standard deviations above the mean `count` was. Zero for
    /// silence and resume signals.
    pub sigma: f64,
    /// How long the stream had been silent, in seconds. Zero for an error-rate
    /// signal.
    pub gap_secs: f64,
}

impl std::fmt::Display for Anomaly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            AnomalyKind::ErrorRate => write!(
                f,
                "{} errors in a {:.1}s window: {:.1} sigma above the baseline \
                 (mean {:.1}, stddev {:.1})",
                self.count, self.window_secs, self.sigma, self.baseline_mean, self.baseline_stddev,
            ),
            AnomalyKind::Silence => write!(f, "no lines for {:.1}s", self.gap_secs),
            AnomalyKind::Resume => {
                write!(f, "activity resumed after {:.1}s of silence", self.gap_secs)
            }
        }
    }
}

/// What the pipeline decided to do with a line or group of lines.
#[derive(Debug, Clone)]
pub enum Event {
    /// Show this line as-is.
    Emit(Classified),
    /// A repeat occurrence was folded into the earlier one.
    Folded {
        /// Fingerprint shared with every occurrence in this group.
        fp: u64,
        /// Total occurrences seen, including the first.
        count: u64,
        /// The first occurrence, kept verbatim so the group is never lossy.
        sample: Classified,
        /// Whether this is the first time this group has folded.
        ///
        /// A human-facing renderer announces a group **once**, on its first
        /// fold, rather than once per repeat: a 400-line storm of one shape
        /// otherwise renders as 400 identical notices, which is the opposite of
        /// the product's job. The count keeps rising on later events, which a
        /// TTY renderer uses to update its one live counter line in place, and
        /// which the end-of-run [`Summary`] reports exactly -- so a run that
        /// never ends still shows the group as soon as it appears, and a run
        /// that does end has the true total (`AGENTS.md` section 1).
        first_fold: bool,
    },
    /// A multi-line block (stack trace, warning paragraph) opened.
    BlockStart(u64),
    /// ...and closed.
    BlockEnd(u64),
    /// A derived signal about the stream: a deviation from the baseline, or a
    /// silence. It carries no input text, so it cannot hide or replace a line.
    Anomaly(Anomaly),
    /// End-of-run accounting.
    Summary(Summary),
}

/// Collapses repeated lines and blocks, and is the only stage permitted to
/// decide that output is shorter than input.
pub trait Collapser {
    /// Feed one classified line; returns whatever should happen now.
    fn push(&mut self, c: Classified) -> Vec<Event>;
    /// Flush any group still open at end of input.
    fn finish(&mut self) -> Vec<Event>;
}

/// Writes events to a destination.
pub trait Renderer {
    /// Write one event.
    ///
    /// # Errors
    ///
    /// Returns an error if the destination rejects the write. Renderers must
    /// not swallow I/O failures: dropping a write would violate the lossless
    /// principle in `AGENTS.md` section 1.
    fn render(&mut self, e: &Event) -> std::io::Result<()>;
}

/// What happened to the optional `--loki` / `--otlp` / `--webhook` forwarding.
///
/// Forwarding is additive: the local output, the summary and `--tee` are
/// unaffected by a destination that is slow or down. These counts exist so a
/// lost copy is never silent -- `AGENTS.md` section 1 applies to every copy of
/// a line, not just the one on stdout.
///
/// A record is `delivered` only when every destination configured for it
/// accepted it. `failed` means it reached the forwarder but no attempt
/// succeeded; `dropped` means the bounded queue was full and it never left the
/// process. `queued == delivered + failed` when the worker completed normally;
/// `queued + dropped` is everything offered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForwardStats {
    /// How many endpoints the run was forwarding to.
    pub destinations: u32,
    /// Records accepted by the forwarder's queue.
    pub queued: u64,
    /// Records every configured destination accepted.
    pub delivered: u64,
    /// Records no destination accepted after the retries ran out.
    pub failed: u64,
    /// Records dropped because the bounded queue was full.
    pub dropped: u64,
}

impl ForwardStats {
    /// Records that were offered to forwarding, whether or not they fit.
    #[must_use]
    pub const fn offered(&self) -> u64 {
        self.queued.saturating_add(self.dropped)
    }
}

/// End-of-run accounting shown to the user.
///
/// The counts here are the safety net for the lossless principle: whatever the
/// renderers did, these totals account for every line that came in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// Total lines read from input.
    pub lines_in: u64,
    /// Lines actually written to the output stream.
    pub lines_out: u64,
    /// Lines classified as errors. Always fully emitted.
    pub errors: u64,
    /// Distinct groups that were collapsed.
    pub groups: u64,
    /// Total lines absorbed into those groups.
    pub lines_folded: u64,
    /// Lines hidden by an opt-in `--max-tokens` budget. Zero without a budget.
    ///
    /// A budgeted run still obeys `lines_in == lines_out + lines_folded +
    /// lines_suppressed`, so a hidden line is always accounted for.
    pub lines_suppressed: u64,
    /// Estimated tokens for all rendered line text, before suppression.
    pub token_estimate: u64,
    /// Estimated tokens belonging to the lines suppressed by the budget.
    pub tokens_suppressed: u64,
    /// The cap that was in force. `None` means no budget was requested.
    pub max_tokens: Option<u64>,
    /// Where the verbatim log was written, if `--tee` was used.
    pub tee_path: Option<String>,
    /// Forwarding accounting, when `--loki`, `--otlp` or `--webhook` was used.
    pub forward: Option<ForwardStats>,
}

fn plural(n: u64, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "hushlog: {} {} -> {} shown | {} {} | {} {} ({} {} folded)",
            thousands(self.lines_in),
            plural(self.lines_in, "line", "lines"),
            thousands(self.lines_out),
            thousands(self.errors),
            plural(self.errors, "error", "errors"),
            thousands(self.groups),
            plural(self.groups, "group", "groups"),
            thousands(self.lines_folded),
            plural(self.lines_folded, "line", "lines"),
        )?;
        if self.lines_suppressed > 0 {
            write!(
                f,
                " | {} lines suppressed",
                thousands(self.lines_suppressed)
            )?;
        }
        if let Some(max) = self.max_tokens {
            write!(
                f,
                " | budget {}/{} tokens estimated",
                thousands(self.token_estimate),
                thousands(max),
            )?;
        }
        if let Some(p) = &self.tee_path {
            write!(f, " | full log: {p}")?;
        }
        if let Some(forward) = &self.forward {
            write!(
                f,
                " | forwarded {} of {} to {} destination(s)",
                thousands(forward.delivered),
                thousands(forward.offered()),
                forward.destinations,
            )?;
            if forward.dropped > 0 {
                write!(f, ", {} dropped", thousands(forward.dropped))?;
            }
            if forward.failed > 0 {
                write!(f, ", {} failed", thousands(forward.failed))?;
            }
        }
        Ok(())
    }
}

/// Insert thousands separators so large counts stay readable at a glance.
fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Controls what the [`Collapser`] is allowed to fold.
///
/// The `collapse_errors` field defaults to `false` and that default is the
/// product's core promise. Flipping it requires the user to pass an explicit
/// flag; nothing in the library may set it on their behalf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollapsePolicy {
    /// Allow `Level::Error` lines to be folded. **Off by default.**
    pub collapse_errors: bool,
    /// Upper bound on distinct fingerprints held in memory.
    ///
    /// Bounds memory regardless of input size; see the performance targets in
    /// `AGENTS.md` section 7.
    pub max_tracked: usize,
}

impl Default for CollapsePolicy {
    fn default() -> Self {
        Self {
            collapse_errors: false,
            max_tracked: 10_000,
        }
    }
}
