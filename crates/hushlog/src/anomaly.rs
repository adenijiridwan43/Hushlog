//! Anomaly detection for live runs. **Owner: WP6.**
//!
//! `--anomaly` watches the stream for deviations from its own recent behaviour
//! and emits them as additive [`Event::Anomaly`] signals:
//!
//! - **error-rate spike**: errors are counted in fixed windows; a completed
//!   window is flagged when its count is at least [`AnomalyConfig::sigma`]
//!   standard deviations above the mean of the previous windows.
//! - **silence**: no complete line for longer than [`AnomalyConfig::silence`],
//!   announced once, followed by a resume signal when activity returns.
//!
//! The detector lives in the binary, not in `hushlog-core`, because it reads a
//! clock and the core is pure (`AGENTS.md` section 3.1). It never hides,
//! reorders or reclassifies a line: an anomaly event carries no input text and
//! takes no part in the summary's line accounting.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use hushlog_core::{Anomaly, AnomalyKind, Event, Level};

/// The thresholds an anomaly run is judged by.
#[derive(Debug, Clone)]
pub(crate) struct AnomalyConfig {
    /// How long one counting window lasts.
    pub(crate) window: Duration,
    /// How many standard deviations above the baseline mean a window must be
    /// before it is reported.
    pub(crate) sigma: f64,
    /// How many completed windows the baseline needs before anything is
    /// reported. Without it the first busy window would always look anomalous.
    pub(crate) warmup: usize,
    /// How many completed windows the baseline remembers.
    pub(crate) history: usize,
    /// How long the stream may be quiet before silence is reported.
    pub(crate) silence: Duration,
}

impl Default for AnomalyConfig {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(60),
            sigma: 2.0,
            warmup: 3,
            history: 30,
            silence: Duration::from_secs(120),
        }
    }
}

/// Counts errors per window, keeps a baseline of past windows, and notices
/// silence.
#[derive(Debug)]
pub(crate) struct AnomalyDetector {
    config: AnomalyConfig,
    /// When the window being counted started.
    window_start: Instant,
    /// Errors seen in the window being counted.
    window_errors: u64,
    /// Error counts of completed windows, oldest first.
    baseline: VecDeque<u64>,
    /// When a line last arrived.
    last_activity: Instant,
    /// True once silence has been reported and not yet resumed.
    silent: bool,
}

impl AnomalyDetector {
    /// A detector with explicit thresholds, counting from `now`.
    pub(crate) fn with_config(config: AnomalyConfig, now: Instant) -> Self {
        Self {
            config,
            window_start: now,
            window_errors: 0,
            baseline: VecDeque::new(),
            last_activity: now,
            silent: false,
        }
    }

    /// Feed one classified line. Returns the signals it completed, if any.
    pub(crate) fn on_line(&mut self, now: Instant, level: Level) -> Vec<Event> {
        let mut events = Vec::new();
        events.extend(self.advance(now));
        if self.silent {
            events.push(Event::Anomaly(Anomaly {
                kind: AnomalyKind::Resume,
                gap_secs: now
                    .saturating_duration_since(self.last_activity)
                    .as_secs_f64(),
                ..quiet(AnomalyKind::Resume)
            }));
            self.silent = false;
        }
        self.last_activity = now;
        if level == Level::Error {
            self.window_errors = self.window_errors.saturating_add(1);
        }
        events
    }

    /// Advance the clock when no input arrived. Returns the signals that
    /// became due, if any.
    pub(crate) fn on_tick(&mut self, now: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        events.extend(self.advance(now));
        if !self.silent {
            let gap = now.saturating_duration_since(self.last_activity);
            if gap >= self.config.silence {
                events.push(Event::Anomaly(Anomaly {
                    kind: AnomalyKind::Silence,
                    gap_secs: gap.as_secs_f64(),
                    ..quiet(AnomalyKind::Silence)
                }));
                self.silent = true;
            }
        }
        events
    }

    /// Close the current window if it has run its course, and judge it against
    /// the baseline that came before it.
    ///
    /// A long quiet stretch produces one window, not one per elapsed minute:
    /// after evaluating, the next window starts at `now`. Windows therefore
    /// stay exact while input flows and only stretch when nothing happens,
    /// which is exactly when the silence signal speaks instead.
    fn advance(&mut self, now: Instant) -> Option<Event> {
        if now.saturating_duration_since(self.window_start) < self.config.window {
            return None;
        }
        let count = self.window_errors;
        let mut signal = None;
        if self.baseline.len() >= self.config.warmup {
            let (mean, stddev) = self.baseline_stats();
            let sigma = (as_f64(count) - mean) / stddev;
            if count > 0 && sigma >= self.config.sigma {
                signal = Some(Event::Anomaly(Anomaly {
                    kind: AnomalyKind::ErrorRate,
                    window_secs: self.config.window.as_secs_f64(),
                    count,
                    baseline_mean: mean,
                    baseline_stddev: stddev,
                    sigma,
                    gap_secs: 0.0,
                }));
            }
        }
        self.baseline.push_back(count);
        if self.baseline.len() > self.config.history {
            self.baseline.pop_front();
        }
        self.window_start = now;
        self.window_errors = 0;
        signal
    }

    /// Mean and standard deviation of the baseline windows.
    ///
    /// The deviation is floored at one error. A perfectly steady baseline has
    /// a standard deviation of zero, and without the floor a single error
    /// would divide by zero and every one of them would look infinitely
    /// anomalous.
    fn baseline_stats(&self) -> (f64, f64) {
        let n = as_f64(u64::try_from(self.baseline.len()).unwrap_or(u64::MAX));
        let mean = self.baseline.iter().map(|&c| as_f64(c)).sum::<f64>() / n;
        let variance = self
            .baseline
            .iter()
            .map(|&c| {
                let delta = as_f64(c) - mean;
                delta * delta
            })
            .sum::<f64>()
            / n;
        (mean, variance.sqrt().max(1.0))
    }
}

/// An anomaly of `kind` with every measurement zeroed. Callers fill in the
/// fields that apply to the kind.
fn quiet(kind: AnomalyKind) -> Anomaly {
    Anomaly {
        kind,
        window_secs: 0.0,
        count: 0,
        baseline_mean: 0.0,
        baseline_stddev: 0.0,
        sigma: 0.0,
        gap_secs: 0.0,
    }
}

/// An exact count as a floating-point value for the statistics.
///
/// Counts above 2^53 would lose precision. That is far beyond anything a
/// 60-second window of a log stream can hold -- 2^53 errors in a minute -- and
/// the baseline is an estimate either way.
#[allow(clippy::cast_precision_loss)]
fn as_f64(count: u64) -> f64 {
    count as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Duration = Duration::from_secs(10);

    fn detector_at(base: Instant) -> AnomalyDetector {
        AnomalyDetector::with_config(
            AnomalyConfig {
                window: WINDOW,
                sigma: 2.0,
                warmup: 2,
                history: 10,
                silence: Duration::from_secs(30),
            },
            base,
        )
    }

    fn at(base: Instant, secs: u64) -> Instant {
        base + Duration::from_secs(secs)
    }

    fn error_rate(events: &[Event]) -> Option<&Anomaly> {
        events.iter().find_map(|event| match event {
            Event::Anomaly(a) if a.kind == AnomalyKind::ErrorRate => Some(a),
            _ => None,
        })
    }

    fn silent(events: &[Event]) -> Option<&Anomaly> {
        events.iter().find_map(|event| match event {
            Event::Anomaly(a) if a.kind == AnomalyKind::Silence => Some(a),
            _ => None,
        })
    }

    fn resumed(events: &[Event]) -> Option<&Anomaly> {
        events.iter().find_map(|event| match event {
            Event::Anomaly(a) if a.kind == AnomalyKind::Resume => Some(a),
            _ => None,
        })
    }

    #[test]
    fn a_steady_stream_never_signals() {
        let base = Instant::now();
        let mut detector = detector_at(base);
        for window in 0..6u64 {
            for second in 0..10 {
                let events = detector.on_line(at(base, window * 10 + second), Level::Error);
                assert!(
                    error_rate(&events).is_none(),
                    "steady errors are not a spike"
                );
            }
        }
    }

    #[test]
    fn a_burst_after_a_quiet_baseline_is_flagged() {
        let base = Instant::now();
        let mut detector = detector_at(base);
        // Two quiet windows build the baseline.
        for second in 0..20 {
            let _ = detector.on_line(at(base, second), Level::Info);
        }
        // Five errors inside the third window.
        for second in 20..25 {
            let _ = detector.on_line(at(base, second), Level::Error);
        }
        // The first line of the next window closes the busy one.
        let events = detector.on_line(at(base, 30), Level::Info);
        let signal = error_rate(&events).expect("five errors over an empty baseline is a spike");
        assert_eq!(signal.count, 5);
        assert_eq!(signal.baseline_mean, 0.0);
        assert_eq!(signal.baseline_stddev, 1.0, "the deviation is floored at 1");
        assert_eq!(signal.sigma, 5.0);
    }

    #[test]
    fn a_busy_window_is_not_judged_before_the_warmup() {
        let base = Instant::now();
        let mut detector = detector_at(base);
        // No completed window yet: the first window is baseline, not evidence.
        for second in 0..10 {
            let _ = detector.on_line(at(base, second), Level::Error);
        }
        let events = detector.on_line(at(base, 10), Level::Info);
        assert!(error_rate(&events).is_none(), "warmup: {events:?}");
    }

    #[test]
    fn silence_is_announced_once_and_resumed() {
        let base = Instant::now();
        let mut detector = detector_at(base);
        let _ = detector.on_line(at(base, 1), Level::Info);

        assert!(
            silent(&detector.on_tick(at(base, 30))).is_none(),
            "29s is not 30s"
        );
        let first = detector.on_tick(at(base, 31));
        let signal = silent(&first).expect("silence is due");
        assert_eq!(signal.gap_secs, 30.0);
        assert!(
            silent(&detector.on_tick(at(base, 45))).is_none(),
            "silence is announced once, not on every tick"
        );

        let resumed_events = detector.on_line(at(base, 50), Level::Info);
        let resume = resumed(&resumed_events).expect("activity resumes the stream");
        assert_eq!(resume.gap_secs, 49.0);
        assert!(
            resumed(&detector.on_line(at(base, 51), Level::Info)).is_none(),
            "a resume is announced once"
        );
    }

    #[test]
    fn a_long_gap_counts_as_one_window_and_restarts_the_baseline_window() {
        let base = Instant::now();
        let mut detector = detector_at(base);
        // A 100s gap spans ten 10s windows; only one is recorded, and the
        // counting window restarts at the moment input returns.
        let events = detector.on_line(at(base, 100), Level::Error);
        assert!(error_rate(&events).is_none(), "one window, no baseline yet");
        // The error belonged to the stretched window, not to the new one.
        let events = detector.on_line(at(base, 110), Level::Info);
        assert!(error_rate(&events).is_none());
        assert_eq!(detector.window_errors, 0, "the new window started empty");
    }
}
