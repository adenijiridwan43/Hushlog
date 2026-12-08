//! The five stages, wired together. **Owner: WP6.**
//!
//! Stages 1 to 4 are `hushlog-core`; stage 5 is `hushlog-render`. This module
//! owns nothing of its own except the order they run in and the rule that
//! `--tee` is fed from the read buffer *upstream* of stage 1 -- see
//! [`Tee`](crate::tee) and `AGENTS.md` section 1.0.
//!
//! ```text
//! bytes -> Ingest -> Normalize -> RuleClassifier -> FoldingCollapser -> Renderer
//!   |                                                                 |
//!   +------------------------- Tee ----------------------------------+
//! ```
//!
//! `Normalize` does not sit between `Ingest` and the classifier for matching
//! purposes: rules are written against the text a human sees, with ANSI
//! stripped, which is exactly `Line::plain` as `Ingest` leaves it. Masking is a
//! *grouping* concern, so it is applied to `plain` after classification, where
//! it can only make two lines look alike to the fingerprint and can never stop
//! an error rule from firing.

use std::io;
use std::time::Instant;

use anyhow::Context as _;
use hushlog_core::{
    Anonymizer, BlockDetector, Classifier, CollapsePolicy, Collapser, Event, FoldingCollapser,
    FormatDetector, Ingest, Level, Normalizer, Renderer, Stream, Summary,
};
use hushlog_render::RuleNames;
use hushlog_rules::RuleClassifier;

use crate::anomaly::AnomalyDetector;
use crate::args::{self, Config};
use crate::budget::Budget;
use crate::explain::Explainer;
use crate::forward::{Forwarder, LineJob};
use crate::query::Query;
use crate::sink::SharedOut;

/// Which of the child's two streams a batch of bytes came from, when wrap mode
/// interleaves them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    /// The child's stdout.
    ChildOut,
    /// The child's stderr.
    ChildErr,
}

impl From<Origin> for Stream {
    fn from(origin: Origin) -> Self {
        match origin {
            Origin::ChildOut => Stream::Stdout,
            Origin::ChildErr => Stream::Stderr,
        }
    }
}

/// The assembled pipeline. One instance per run.
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Pipeline {
    classifier: RuleClassifier,
    /// One framer per input. Pipe and wrap mode use two: stdout and stderr.
    /// Watch mode allocates one per source, so a partial line in one file can
    /// never be completed by a newline from another. Growth is bounded by the
    /// number of sources, and each source's line numbers stay its own.
    ingests: Vec<Ingest>,
    collapser: FoldingCollapser,
    /// The opt-in token gate, between collapse and render.
    budget: Budget,
    renderer: Box<dyn Renderer>,
    out: SharedOut,
    explain: Option<Explainer>,
    /// Kept so `--explain` can show why two lines were considered the same.
    normalizer: Normalizer,
    summary: bool,
    /// Running counts for the current query-mode run; `summary` (the bool)
    /// gates whether the final `Event::Summary` is rendered.
    stats: Summary,
    /// Where the verbatim log went, for the summary's "full log: PATH" tail.
    /// `hushlog-core` builds the `Summary` and knows nothing about `--tee`,
    /// so the CLI fills this in on the way out.
    tee_path: Option<String>,
    /// True once stdout is gone (`hushlog ... | head`), so we stop writing.
    stdout_closed: bool,
    /// Whether `--anonymize` is active: sensitive values in rendered output
    /// are replaced with consistent fake values. The tee file is never
    /// anonymized, so `--tee` plus `--anonymize` is safe.
    anonymize: bool,
    /// The anonymizer, only allocated when `--anonymize` is active.
    anonymizer: Option<Anonymizer>,
    /// The parsed `--query` predicate, if any. When set the pipeline skips the
    /// collapser and emits only matching lines as structured records.
    query: Option<Query>,
    /// Loaded packs, kept so the classifier can be rebuilt once a format is
    /// detected (the detected pack's rules are tried first).
    packs: Vec<hushlog_rules::RulePack>,
    /// Tries each pack's `detect` patterns against the first few lines,
    /// ported from lnav's format auto-detection. `None` when no pack declares
    /// detect patterns. Once detection is complete (a pack matched or the
    /// window expired), this is set to `None` so subsequent lines skip the
    /// detection pass entirely.
    format_detector: Option<FormatDetector>,
    /// True once detection has completed (either a pack matched or the window
    /// expired). After this, classification runs normally.
    detection_complete: bool,
    /// Stable rule names by `RuleId`, shared with the JSON renderer. Replaced
    /// when format detection reorders the rules.
    rule_names: RuleNames,
    /// The opt-in `--anomaly` detector. Watch-only, because it needs a clock
    /// tick even when no input arrives; `None` in every other mode.
    anomaly: Option<AnomalyDetector>,
    /// The opt-in `--loki` / `--otlp` / `--webhook` forwarder. Watch-only, and
    /// additive: it never changes what is rendered locally.
    forward: Option<Forwarder>,
    /// Every event that passed the budget, kept for `--tui`. `None` in every
    /// other mode; the viewer drains it after each chunk so a huge log never
    /// doubles the run's memory.
    capture: Option<Vec<Event>>,
}

impl Pipeline {
    /// Build the pipeline from the parsed configuration.
    ///
    /// # Errors
    ///
    /// Returns an error if a rule pack fails to compile. The message names the
    /// file and line, because a pack that does not load is the user's bug to
    /// fix and "some error occurred" is not a bug report they can act on.
    pub(crate) fn new(
        config: &Config,
        out: SharedOut,
        mut explain: Option<Explainer>,
        tee_path: Option<String>,
    ) -> anyhow::Result<Self> {
        let packs = args::load_packs(&config.rules)?;
        let classifier = RuleClassifier::new(&packs)
            .map_err(|e| anyhow::Error::msg(e.to_string()))
            .context("compiling the rule set")?;

        let policy = CollapsePolicy {
            collapse_errors: config.policy.collapse_errors,
            max_tracked: config.policy.max_tracked,
        };
        let detector = block_detector_or_warn(&classifier);
        let collapser = FoldingCollapser::with_policy_and_detector(policy, detector);

        let rule_names = RuleNames::from_names(classifier.rules().iter().map(|r| r.id.clone()));
        let renderer =
            hushlog_render::renderer_with_names(config.format, out.clone(), rule_names.clone());

        // Format detection: collect each pack's `detect` patterns. When no pack
        // declares any, detection is skipped and the run uses all packs as
        // before.
        let candidates: Vec<(String, Vec<String>)> = if config.detect_format {
            packs
                .iter()
                .filter_map(|p| {
                    p.detect.as_ref().map(|d| {
                        (
                            p.name.clone().unwrap_or_else(|| p.location().to_string()),
                            d.patterns.iter().map(|pat| pat.0.clone()).collect(),
                        )
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        let format_detector = if candidates.is_empty() {
            None
        } else {
            Some(
                FormatDetector::new(candidates)
                    .map_err(|e| anyhow::anyhow!("building format detector: {e}"))?,
            )
        };

        if let Some(explain) = explain.as_mut() {
            // The banner states the policy the whole run is governed by, so a
            // `--explain` transcript can be read without the command line.
            explain.note(&format!(
                "policy: {} rules, collapse_errors={}, max_tracked={}, max_tokens={:?}, format={}, summary={}",
                classifier.rules().len(),
                policy.collapse_errors,
                policy.max_tracked,
                config.max_tokens,
                config.format,
                config.summary,
            ))?;
        }

        let query_mode = config.query.is_some();
        // Query mode classifies against all packs and must not let format
        // detection swap the classifier out from under a running predicate.
        let detection_complete = format_detector.is_none() || query_mode;
        let anonymize = config.anonymize;
        let query = config
            .query
            .as_deref()
            .map(Query::parse)
            .transpose()
            .map_err(|e| anyhow::anyhow!("invalid --query expression: {e}"))?;
        Ok(Self {
            classifier,
            ingests: vec![Ingest::new(Stream::Stdout), Ingest::new(Stream::Stderr)],
            collapser,
            budget: Budget::new(config.max_tokens),
            renderer,
            out,
            explain,
            normalizer: Normalizer::new(),
            summary: config.summary,
            stats: Summary::default(),
            tee_path,
            stdout_closed: false,
            anonymize,
            anonymizer: if anonymize {
                Some(Anonymizer::new())
            } else {
                None
            },
            packs,
            format_detector,
            detection_complete,
            rule_names,
            query,
            anomaly: config
                .watch
                .as_ref()
                .and_then(|watch| watch.anomaly.as_ref())
                .map(|cfg| AnomalyDetector::with_config(cfg.clone(), Instant::now())),
            forward: config
                .watch
                .as_ref()
                .and_then(|watch| watch.forward.as_ref())
                .map(Forwarder::start),
            capture: None,
        })
    }

    /// Keep a copy of every event that reaches the renderer, for `hushlog --tui`.
    ///
    /// The viewer drains it with [`Pipeline::take_captured`] after each chunk,
    /// so the copy is bounded by the input chunk, not by the whole log.
    pub(crate) fn enable_capture(&mut self) {
        self.capture = Some(Vec::new());
    }

    /// Take the events captured since the last call.
    pub(crate) fn take_captured(&mut self) -> Vec<Event> {
        match self.capture.take() {
            Some(captured) => {
                // Re-arm: the viewer keeps draining chunk by chunk.
                self.capture = Some(Vec::new());
                captured
            }
            None => Vec::new(),
        }
    }

    /// Feed one chunk of input bytes through every stage.
    ///
    /// `stream` is [`Stream::Stdout`] in pipe mode. Wrap mode uses one
    /// [`Ingest`] per stream so that line numbers stay per-stream and a
    /// half-finished line on one stream is not completed by a newline from the
    /// other.
    ///
    /// # Errors
    ///
    /// Returns the renderer's error. A closed stdout (`hushlog | head`) is not
    /// an error: it is recorded and the rest of the input is read past, so the
    /// run summary still accounts for every line.
    pub(crate) fn push(&mut self, bytes: &[u8], stream: Stream) -> io::Result<()> {
        let idx = Self::index_of(stream);
        self.ensure_ingest(idx, stream);
        let lines = self.ingests[idx].push(bytes);
        self.handle(lines)
    }

    /// Feed one chunk from watch source `source`, which has its own framer.
    ///
    /// Line numbers restart at 1 per source, exactly as they do per stream in
    /// wrap mode. The source's bytes reach the same stages as everything else,
    /// so folding, folding policy, `--query` and the budget behave identically.
    ///
    /// # Errors
    ///
    /// As [`Pipeline::push`].
    pub(crate) fn push_source(&mut self, source: usize, bytes: &[u8]) -> io::Result<()> {
        self.ensure_ingest(source, Stream::Stdout);
        let lines = self.ingests[source].push(bytes);
        self.handle(lines)
    }

    /// Push everything already rendered towards the terminal, and emit any
    /// block the collapser is holding open.
    ///
    /// Watch mode calls this after every batch: a live follow that only
    /// flushed at the end of the run would show nothing until the buffer
    /// filled, and a line that opened a block (`"error: "` is a start marker)
    /// would stay invisible until the next line arrived. Batch modes keep
    /// flushing once, in [`Pipeline::finish`].
    ///
    /// # Errors
    ///
    /// Returns the renderer's first failure. A closed stdout is recorded, not
    /// raised, exactly as in [`Pipeline::push`].
    pub(crate) fn flush(&mut self) -> io::Result<()> {
        let events = self.collapser.flush();
        self.render_all(events)?;
        self.flush_out()
    }

    /// Let the anomaly clock advance when no input arrived.
    ///
    /// Watch mode calls this on every poll timeout, so silence is noticed even
    /// when the sources are quiet. A no-op without `--anomaly`.
    ///
    /// # Errors
    ///
    /// Returns the renderer's failure, if any.
    pub(crate) fn tick(&mut self) -> io::Result<()> {
        let Some(detector) = self.anomaly.as_mut() else {
            return Ok(());
        };
        let events = detector.on_tick(Instant::now());
        self.render_all(events)?;
        // A silence signal is the only output of a quiet run, so it has to
        // reach the destination now rather than wait for the next input line
        // that, by definition, may never come.
        self.flush_out()
    }

    /// Flush the buffered output, treating a closed reader as the end of the
    /// stream rather than an error (`hushlog | head`).
    fn flush_out(&mut self) -> io::Result<()> {
        match self.out.flush() {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                self.stdout_closed = true;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// Grow the framer table until `idx` exists.
    fn ensure_ingest(&mut self, idx: usize, stream: Stream) {
        while self.ingests.len() <= idx {
            self.ingests.push(Ingest::new(stream));
        }
    }

    /// Flush each stream's partial line, then close the collapser and render
    /// whatever it had buffered.
    ///
    /// # Errors
    ///
    /// As [`Pipeline::push`], plus any failure flushing the output.
    pub(crate) fn finish(&mut self) -> io::Result<()> {
        let mut tail = Vec::new();
        for ingest in &mut self.ingests {
            tail.extend(ingest.finish());
        }
        self.handle(tail)?;

        let mut events = if self.query.is_some() {
            // Query mode bypasses the collapser, so the summary is rendered here.
            vec![Event::Summary(self.stats.clone())]
        } else {
            self.collapser.finish()
        };
        // The summary must carry the forwarder's final counts, so it is held
        // back until the queue has drained. Every other event is rendered and
        // forwarded first.
        let summary = events
            .iter()
            .position(|event| matches!(event, Event::Summary(_)))
            .map(|index| events.remove(index));
        self.render_all(events)?;

        let stats = self.forward.take().map(Forwarder::shutdown);
        if let Some(mut event) = summary {
            if let (Some(stats), Event::Summary(summary)) = (stats, &mut event) {
                summary.forward = Some(stats);
            }
            self.render_all(vec![event])?;
        }
        if let Some(explain) = self.explain.as_mut() {
            explain.flush()?;
        }
        self.flush_out()
    }

    /// Classify, collapse and render a batch of freshly framed lines.
    ///
    /// While format detection is still open, each line is first probed against
    /// each pack's `detect` patterns (ported from lnav's format auto-detection).
    /// The first pack to match wins: the classifier is rebuilt with that pack's
    /// rules tried first, and detection is closed. If no pack matches within
    /// the window, detection closes and the run continues with all packs (the
    /// pre-detection behaviour).
    ///
    /// Lines are classified immediately as they arrive; detection does not
    /// buffer or delay output.
    fn handle(&mut self, lines: Vec<hushlog_core::Line>) -> io::Result<()> {
        if self.query.is_some() {
            return self.handle_query(lines);
        }
        for line in lines {
            // Run format detection before classification, while it is still
            // open. The detected pack's rules are tried first for subsequent
            // lines; lines already classified are unaffected. Detection does
            // not buffer or delay output -- every line is classified
            // immediately.
            if !self.detection_complete {
                let detected_name = self
                    .format_detector
                    .as_mut()
                    .and_then(|detector| detector.push(&line.plain).map(str::to_string));
                // Close detection when a pack matches or the window expires.
                let has_match = detected_name.is_some();
                let window_expired = self.format_detector.as_ref().is_none_or(|d| !d.is_open());
                if let Some(name) = detected_name {
                    self.rebuild_classifier_for(&name)
                        .map_err(io::Error::other)?;
                }
                if has_match || window_expired {
                    // A pack matched, or the window expired without a match:
                    // detection is done, fall back to all packs for subsequent
                    // lines.
                    self.detection_complete = true;
                    self.format_detector = None;
                }
            }

            // Masking is for grouping only. Applied here, after the rule engine
            // has had its look at the text a human would read, so masking can
            // never suppress an error rule.
            let mut classified = self.classifier.classify(line);
            classified.line.plain = self.normalizer.mask(&classified.line.plain).into_owned();
            // Anomaly detection observes the classified stream before it is
            // collapsed: a fold must not hide an error from the error count.
            self.observe(classified.level)?;
            // Anonymize the rendered text (what the user sees). The tee file
            // is written byte-exact upstream of ingestion and is never
            // anonymized, so `--tee` plus `--anonymize` is safe.
            //
            // Both rendered fields are anonymized: `raw` is what the display
            // formats print, and `plain` (aliased as `message` in the JSON
            // contract) is what a machine consumer reads. Anonymizing only one
            // would leak the value through the other.
            if self.anonymize {
                if let Some(anon) = self.anonymizer.as_mut() {
                    classified.line.raw = anon.anonymize(&classified.line.raw);
                    classified.line.plain = anon.anonymize(&classified.line.plain);
                }
            }
            let events = self.collapser.push(classified);
            self.render_all(events)?;
        }
        Ok(())
    }

    /// Query mode: classify and mask each line, then emit it as an [`Event::Emit`]
    /// only when the `--query` predicate matches. The collapser is bypassed, so
    /// nothing is folded and every matching line appears verbatim.
    fn handle_query(&mut self, lines: Vec<hushlog_core::Line>) -> io::Result<()> {
        for line in lines {
            // Masking is for grouping only; applied after classification so it
            // can never suppress an error rule.
            let mut classified = self.classifier.classify(line);
            classified.line.plain = self.normalizer.mask(&classified.line.plain).into_owned();
            self.observe(classified.level)?;
            if self.anonymize {
                if let Some(anon) = self.anonymizer.as_mut() {
                    classified.line.raw = anon.anonymize(&classified.line.raw);
                    classified.line.plain = anon.anonymize(&classified.line.plain);
                }
            }

            let matched = {
                let q = self.query.as_ref().expect("query mode is active");
                q.matches(&classified)
            };

            self.stats.lines_in += 1;
            if matched {
                if classified.level == Level::Error {
                    self.stats.errors += 1;
                }
                self.stats.lines_out += 1;
                self.render_all(vec![Event::Emit(classified)])?;
            }
        }
        Ok(())
    }

    /// Feed one classified line to the anomaly detector, if it is active, and
    /// render whatever it concluded.
    ///
    /// The signal is rendered immediately rather than held: a live run that
    /// only showed anomalies at shutdown would defeat the point.
    fn observe(&mut self, level: Level) -> io::Result<()> {
        let Some(detector) = self.anomaly.as_mut() else {
            return Ok(());
        };
        let events = detector.on_line(Instant::now(), level);
        self.render_all(events)
    }

    /// Offer one admitted event to the forwarder, if forwarding is running.
    ///
    /// Additive and best-effort: it never changes the local render and never
    /// blocks on the network. Forwarding is a record stream like `json`, so a
    /// folded group appears once per fold event, each naming its running count
    /// (`AGENTS.md` section 1.1.1). The exact total stays in the summary.
    ///
    /// The text sent is `plain` (ANSI stripped), because a backend stores text,
    /// not terminal escapes; the byte-exact copy remains `--tee`.
    fn forward_event(&self, event: &Event) {
        let Some(forward) = self.forward.as_ref() else {
            return;
        };
        match event {
            Event::Emit(classified) => {
                if forward.wants_lines() {
                    forward.offer_line(LineJob {
                        text: classified.line.plain.clone(),
                        level: classified.level,
                        stream: classified.line.stream,
                        rule: classified.rule_id.and_then(|id| self.rule_names.name(id)),
                        fold_count: 1,
                    });
                }
            }
            Event::Folded { count, sample, .. } => {
                if forward.wants_lines() {
                    forward.offer_line(LineJob {
                        text: sample.line.plain.clone(),
                        level: sample.level,
                        stream: sample.line.stream,
                        rule: sample.rule_id.and_then(|id| self.rule_names.name(id)),
                        fold_count: *count,
                    });
                }
            }
            Event::Anomaly(anomaly) => forward.offer_anomaly(*anomaly),
            Event::BlockStart(_) | Event::BlockEnd(_) | Event::Summary(_) => {}
        }
    }

    /// Hand a batch of events to the explainer and then the renderer.
    fn render_all(&mut self, events: Vec<Event>) -> io::Result<()> {
        for mut event in events {
            // `hushlog-core` builds the Summary and has no idea `--tee` exists.
            // Filling in the path here is what turns the counts into a recovery
            // path: a reader who wants a folded line is told where to find it.
            if let Event::Summary(summary) = &mut event {
                summary.tee_path.clone_from(&self.tee_path);
            }

            if !self.budget.admit(&event) {
                if let (Some(explain), Event::Emit(c)) = (self.explain.as_mut(), &event) {
                    explain.note(&format!(
                        "budget: line {} {:?} suppressed; the byte-exact copy is in --tee",
                        c.line.no, c.level
                    ))?;
                }
                continue;
            }
            if let Event::Summary(summary) = &mut event {
                self.budget.apply_to_summary(summary);
            }

            // The viewer keeps exactly what a normal run would have shown: the
            // capture sits after the budget gate, so a suppressed line is
            // suppressed here too and the summary still accounts for it.
            if let Some(capture) = self.capture.as_mut() {
                capture.push(event.clone());
            }

            // Forwarding ships exactly what was admitted, and it continues even
            // when stdout is gone: `hushlog ... | head` must not stop the
            // backend copy.
            self.forward_event(&event);

            // `--explain` and the summary are the two things that keep
            // `--no-summary` honest: a reader who turned the summary off must
            // still be able to see what was folded.
            if let Some(explain) = self.explain.as_mut() {
                explain.event(&event, &self.classifier, self.normalizer)?;
            }
            if self.stdout_closed {
                continue;
            }
            if matches!(event, Event::Summary(_)) && !self.summary {
                continue;
            }
            match self.renderer.render(&event) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                    self.stdout_closed = true;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Rebuild the classifier so the detected pack's rules are tried first,
    /// followed by every other pack's rules in their original order. Called
    /// once, when format detection locks on to a pack.
    ///
    /// The collapser is deliberately NOT rebuilt here. This used to replace it
    /// wholesale, which threw away the run's accounting, its fold groups, and
    /// any block that was open at the time. The lines that had already come in
    /// stopped being counted, and the contents of an open block never reached
    /// the output at all. `AGENTS.md` section 1 does not allow that.
    ///
    /// Nothing is lost by leaving the collapser alone. The block detector is
    /// built from the classifier's rules, and the detector's markers do not
    /// depend on the order of those rules: the literal markers are matched by
    /// one automaton over the whole set, and the pattern markers by "does any
    /// match". Reordering the rules therefore yields the same detector, and
    /// that detector already carries every pack's markers -- so the detected
    /// pack's markers were in effect from the first line either way.
    fn rebuild_classifier_for(&mut self, name: &str) -> anyhow::Result<()> {
        let mut ordered: Vec<hushlog_rules::RulePack> = self
            .packs
            .iter()
            .filter(|p| p.name.as_deref() == Some(name))
            .cloned()
            .collect();
        ordered.extend(
            self.packs
                .iter()
                .filter(|p| p.name.as_deref() != Some(name))
                .cloned(),
        );
        self.classifier = RuleClassifier::new(&ordered)
            .map_err(|e| anyhow::Error::msg(e.to_string()))
            .context(format!("rebuilding rule set for detected format {name}"))?;
        // `RuleId` is an index into this new order. Without this replace, the
        // JSON renderer would print the name of a different rule for every line
        // classified after detection.
        self.rule_names
            .replace(self.classifier.rules().iter().map(|r| r.id.clone()));

        if let Some(explain) = self.explain.as_mut() {
            explain.note(&format!("format detected: {name}"))?;
        }
        Ok(())
    }

    fn index_of(stream: Stream) -> usize {
        match stream {
            Stream::Stdout => 0,
            Stream::Stderr => 1,
        }
    }
}

/// Build the block detector from whatever markers the loaded packs declare.
///
/// `hushlog_rules::block_detector` returns an error for a rule that declares a
/// **regex** block marker, because block detection matches substrings and a
/// regex would never fire. Silently dropping the marker would mean a pack
/// author wrote something that looks right and does nothing, which `AGENTS.md`
/// section 1 rules out. So the error is reported, naming the rule and its file
/// and line, and the run continues with the built-in markers -- losing a block
/// grouping is recoverable through `--explain` and `--tee`; losing the error
/// lines inside it is not.
fn block_detector_or_warn(classifier: &RuleClassifier) -> BlockDetector {
    match hushlog_rules::block_detector(classifier.rules()) {
        Ok(detector) => detector,
        Err(err) => {
            eprintln!(
                "hushlog: {err}\n\
                 hushlog: falling back to the built-in block markers; no line is lost, \
                 only this rule's grouping changes."
            );
            BlockDetector::new()
        }
    }
}
