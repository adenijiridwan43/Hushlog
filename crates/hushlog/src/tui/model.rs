//! The viewer's state: rows, selection and the counts shown in the header.
//! **Owner: WP6.**
//!
//! The model is deliberately separate from the terminal. Everything a reader
//! can do -- move, expand a fold group, jump to the next error -- is a method
//! here that changes state and nothing else, so it can be tested without a
//! terminal at all. [`super::render`] only turns the state into cells.
//!
//! A fold group is one row, not its members: the collapser keeps one sample per
//! fingerprint and is bounded by an LRU, so replaying every repeat would be
//! exactly the unbounded memory the pipeline is built to avoid. Expanding a
//! group shows its sample, its running count and where the exact repeats live;
//! the end-of-run [`Summary`] carries the exact total.

use std::collections::HashMap;

use hushlog_core::{Event, Level, Summary};

/// Rows kept in the view before the oldest are dropped.
///
/// The file on disk is the full log, so this bounds memory without making
/// anything unrecoverable; the header reports exactly how many rows left the
/// view. 200k rows at a few hundred bytes each stays inside the workspace's
/// 50 MB ceiling.
pub(crate) const MAX_ROWS: usize = 200_000;

/// One rendered line, detached from the pipeline.
#[derive(Debug, Clone)]
pub(crate) struct LineView {
    pub(crate) text: String,
    pub(crate) level: Level,
    pub(crate) line_no: u64,
}

/// One collapsed group: the first sample, and the running count of lines that
/// share its fingerprint.
#[derive(Debug, Clone)]
pub(crate) struct FoldView {
    pub(crate) sample: LineView,
    /// The group's running count, from the latest fold event. The exact final
    /// total is in the summary, not here.
    pub(crate) count: u64,
    pub(crate) expanded: bool,
}

/// A derived signal, with its message rendered once.
#[derive(Debug, Clone)]
pub(crate) struct AnomalyView {
    pub(crate) text: String,
}

/// One top-level row of the view.
#[derive(Debug, Clone)]
pub(crate) enum Row {
    Line(LineView),
    Fold(FoldView),
    Anomaly(AnomalyView),
}

impl Row {
    /// The level this row represents, if any. A fold group takes its sample's
    /// level: folding never mixes levels in one group.
    pub(crate) fn level(&self) -> Option<Level> {
        match self {
            Row::Line(line) => Some(line.level),
            Row::Fold(fold) => Some(fold.sample.level),
            Row::Anomaly(_) => None,
        }
    }

    /// Whether `n` / `N` should stop here.
    pub(crate) fn is_error(&self) -> bool {
        self.level() == Some(Level::Error)
    }

    /// The text this row stands for. Used by the model tests and available to
    /// any future search, but not by the renderer, which styles spans itself.
    #[cfg(test)]
    pub(crate) fn text(&self) -> &str {
        match self {
            Row::Line(line) => &line.text,
            Row::Fold(fold) => &fold.sample.text,
            Row::Anomaly(anomaly) => &anomaly.text,
        }
    }
}

/// Running counts, used only until the pipeline's exact [`Summary`] arrives.
#[derive(Debug, Default, Clone, Copy)]
struct Totals {
    lines: u64,
    errors: u64,
    folded: u64,
}

/// The numbers the header shows.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) lines_in: u64,
    pub(crate) lines_out: u64,
    pub(crate) errors: u64,
    pub(crate) groups: u64,
    pub(crate) lines_folded: u64,
    pub(crate) lines_suppressed: u64,
}

/// The whole viewer state.
#[derive(Debug, Default)]
pub(crate) struct Viewer {
    rows: Vec<Row>,
    /// Fingerprint to row index of the group's current fold row. A group that
    /// was evicted by the collapser's LRU and appears again starts a new row,
    /// so an old index is replaced on its `first_fold`.
    folds: HashMap<u64, usize>,
    selected: usize,
    /// Horizontal scroll, in characters.
    offset: u16,
    /// Rows that left the view because of [`MAX_ROWS`].
    hidden: u64,
    totals: Totals,
    summary: Option<Summary>,
}

impl Viewer {
    /// Feed one pipeline event into the view.
    pub(crate) fn push(&mut self, event: Event) {
        match event {
            Event::Emit(classified) => {
                self.totals.lines = self.totals.lines.saturating_add(1);
                if classified.level == Level::Error {
                    self.totals.errors = self.totals.errors.saturating_add(1);
                }
                self.push_row(Row::Line(LineView {
                    text: classified.line.plain,
                    level: classified.level,
                    line_no: classified.line.no,
                }));
            }
            Event::Folded {
                fp,
                count,
                sample,
                first_fold,
            } => {
                self.totals.folded = self.totals.folded.saturating_add(1);
                if sample.level == Level::Error {
                    self.totals.errors = self.totals.errors.saturating_add(1);
                }
                let existing = if first_fold {
                    None
                } else {
                    self.folds.get(&fp).copied()
                };
                if let Some(index) = existing {
                    if let Some(Row::Fold(fold)) = self.rows.get_mut(index) {
                        // The event's count is the group's running total, so
                        // the last one wins; nothing is accumulated twice.
                        fold.count = count;
                        return;
                    }
                }
                let index = self.rows.len();
                self.push_row(Row::Fold(FoldView {
                    sample: LineView {
                        text: sample.line.plain,
                        level: sample.level,
                        line_no: sample.line.no,
                    },
                    count,
                    expanded: false,
                }));
                if index < self.rows.len() {
                    self.folds.insert(fp, index);
                }
            }
            Event::Anomaly(anomaly) => {
                self.push_row(Row::Anomaly(AnomalyView {
                    text: anomaly.to_string(),
                }));
            }
            Event::Summary(summary) => self.summary = Some(summary),
            // Block markers are structure, not content: the lines they frame
            // are already rows of their own.
            Event::BlockStart(_) | Event::BlockEnd(_) => {}
        }
    }

    /// Feed a whole batch, in order.
    pub(crate) fn extend(&mut self, events: Vec<Event>) {
        for event in events {
            self.push(event);
        }
    }

    /// Append a row, enforcing [`MAX_ROWS`] by dropping the oldest.
    fn push_row(&mut self, row: Row) {
        self.rows.push(row);
        if self.rows.len() > MAX_ROWS {
            let excess = self.rows.len() - MAX_ROWS;
            self.rows.drain(..excess);
            self.hidden = self.hidden.saturating_add(excess as u64);
            // Fold indices are absolute positions: shift them, and forget the
            // groups that left the view. A later fold event for a forgotten
            // group starts a fresh row carrying its running count, so the count
            // is still right even though the row it belonged to is gone.
            self.folds.retain(|_, index| {
                if *index < excess {
                    false
                } else {
                    *index -= excess;
                    true
                }
            });
            self.selected = self.selected.saturating_sub(excess);
        }
    }

    /// The rows in the view, oldest first.
    pub(crate) fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The selected row's index.
    pub(crate) fn selected(&self) -> usize {
        self.selected
    }

    /// The horizontal scroll, in characters.
    pub(crate) fn offset(&self) -> u16 {
        self.offset
    }

    /// Rows that left the view because it is bounded.
    pub(crate) fn hidden(&self) -> u64 {
        self.hidden
    }

    /// The pipeline's exact accounting, once the run has finished.
    pub(crate) fn summary(&self) -> Option<&Summary> {
        self.summary.as_ref()
    }

    /// The counts the header shows. The summary is exact, so it wins whenever
    /// it exists; the running totals are only a stand-in while loading.
    pub(crate) fn counts(&self) -> Counts {
        self.summary.as_ref().map_or(
            Counts {
                lines_in: self.totals.lines,
                lines_out: u64::try_from(self.rows.len()).unwrap_or(u64::MAX),
                errors: self.totals.errors,
                groups: u64::try_from(self.folds.len()).unwrap_or(u64::MAX),
                lines_folded: self.totals.folded,
                lines_suppressed: 0,
            },
            |summary| Counts {
                lines_in: summary.lines_in,
                lines_out: summary.lines_out,
                errors: summary.errors,
                groups: summary.groups,
                lines_folded: summary.lines_folded,
                lines_suppressed: summary.lines_suppressed,
            },
        )
    }

    /// Move the selection down one row.
    pub(crate) fn down(&mut self) {
        if self.selected + 1 < self.rows.len() {
            self.selected += 1;
        }
    }

    /// Move the selection up one row.
    pub(crate) fn up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// Jump to the first row.
    pub(crate) fn home(&mut self) {
        self.selected = 0;
    }

    /// Jump to the last row.
    pub(crate) fn end(&mut self) {
        self.selected = self.rows.len().saturating_sub(1);
    }

    /// Move down by a page.
    pub(crate) fn page_down(&mut self, height: usize) {
        self.selected = self
            .selected
            .saturating_add(height)
            .min(self.rows.len().saturating_sub(1));
    }

    /// Move up by a page.
    pub(crate) fn page_up(&mut self, height: usize) {
        self.selected = self.selected.saturating_sub(height);
    }

    /// Expand or collapse the selected fold group. A plain line has nothing to
    /// expand and is left alone.
    pub(crate) fn toggle(&mut self) {
        if let Some(Row::Fold(fold)) = self.rows.get_mut(self.selected) {
            fold.expanded = !fold.expanded;
        }
    }

    /// Select the next error, wrapping. Returns whether one was found.
    pub(crate) fn next_error(&mut self) -> bool {
        self.seek_error(true)
    }

    /// Select the previous error, wrapping. Returns whether one was found.
    pub(crate) fn prev_error(&mut self) -> bool {
        self.seek_error(false)
    }

    fn seek_error(&mut self, forward: bool) -> bool {
        let len = self.rows.len();
        if len == 0 {
            return false;
        }
        for step in 1..=len {
            let index = if forward {
                (self.selected + step) % len
            } else {
                (self.selected + len - step % len) % len
            };
            if self.rows[index].is_error() {
                self.selected = index;
                return true;
            }
        }
        false
    }

    /// Scroll the text left by one character.
    pub(crate) fn scroll_left(&mut self) {
        self.offset = self.offset.saturating_sub(1);
    }

    /// Scroll the text right by one character.
    pub(crate) fn scroll_right(&mut self) {
        // A display is finite; the cap keeps `u16` from wrapping on a log line
        // that is megabytes long.
        self.offset = self.offset.saturating_add(1).min(4096);
    }
}

#[cfg(test)]
mod tests {
    use hushlog_core::{Classified, Line, Stream};

    use super::*;

    fn classified(text: &str, level: Level) -> Classified {
        Classified {
            line: Line::new(text.to_string(), text.to_string(), Stream::Stdout, 1),
            level,
            rule_id: None,
            opid: None,
            highlight: false,
        }
    }

    fn folded(fp: u64, count: u64, text: &str, first_fold: bool) -> Event {
        Event::Folded {
            fp,
            count,
            sample: classified(text, Level::Warning),
            first_fold,
        }
    }

    #[test]
    fn a_fold_group_updates_in_place_and_keeps_its_running_count() {
        let mut viewer = Viewer::default();
        viewer.push(folded(7, 1, "retrying request", true));
        viewer.push(folded(7, 2, "retrying request", false));
        viewer.push(folded(7, 3, "retrying request", false));
        assert_eq!(viewer.rows().len(), 1, "one row per group, not per repeat");
        let Row::Fold(fold) = &viewer.rows()[0] else {
            panic!("expected a fold row");
        };
        assert_eq!(fold.count, 3, "the last event's running count wins");
    }

    #[test]
    fn a_reappearing_fingerprint_after_eviction_starts_a_new_group() {
        // The collapser's LRU may evict a group; a later repeat then reports
        // `first_fold` with a count that restarts. Merging them would make the
        // count go backwards.
        let mut viewer = Viewer::default();
        viewer.push(folded(7, 4, "slow", true));
        viewer.push(folded(7, 1, "slow", true));
        assert_eq!(viewer.rows().len(), 2);
        let Row::Fold(second) = &viewer.rows()[1] else {
            panic!("expected a second fold row");
        };
        assert_eq!(second.count, 1);
    }

    #[test]
    fn toggle_expands_only_a_fold_group() {
        let mut viewer = Viewer::default();
        viewer.push(Event::Emit(classified("plain", Level::Info)));
        viewer.push(folded(7, 2, "warn", true));
        viewer.toggle(); // on the plain line: nothing to do
        viewer.down();
        viewer.toggle();
        let Row::Fold(fold) = &viewer.rows()[1] else {
            panic!("expected a fold row");
        };
        assert!(fold.expanded);
        viewer.toggle();
        let Row::Fold(fold) = &viewer.rows()[1] else {
            panic!("expected a fold row");
        };
        assert!(!fold.expanded);
    }

    #[test]
    fn next_error_wraps_and_stops_on_a_folded_error_group() {
        let mut viewer = Viewer::default();
        viewer.push(Event::Emit(classified("info", Level::Info)));
        viewer.push(Event::Emit(classified("boom", Level::Error)));
        viewer.push(Event::Emit(classified("warn", Level::Warning)));
        viewer.push(Event::Folded {
            fp: 1,
            count: 2,
            sample: classified("boom again", Level::Error),
            first_fold: true,
        });
        viewer.push(Event::Emit(classified("tail", Level::Info)));

        assert!(viewer.next_error());
        assert_eq!(viewer.selected(), 1);
        assert!(viewer.next_error());
        assert_eq!(viewer.selected(), 3, "a fold group of errors is an error");
        assert!(viewer.next_error());
        assert_eq!(viewer.selected(), 1, "it wraps to the first error");
        assert!(viewer.prev_error());
        assert_eq!(viewer.selected(), 3, "and back");
    }

    #[test]
    fn next_error_reports_when_there_is_none() {
        let mut viewer = Viewer::default();
        viewer.push(Event::Emit(classified("info", Level::Info)));
        assert!(!viewer.next_error());
        assert_eq!(viewer.selected(), 0, "a failed search does not move");
    }

    #[test]
    fn navigation_is_clamped_to_the_rows_that_exist() {
        let mut viewer = Viewer::default();
        viewer.up();
        viewer.down();
        viewer.end();
        assert_eq!(viewer.selected(), 0, "an empty view has no selection");
        viewer.push(Event::Emit(classified("one", Level::Info)));
        viewer.push(Event::Emit(classified("two", Level::Info)));
        viewer.down();
        viewer.down();
        assert_eq!(viewer.selected(), 1, "down stops at the last row");
        viewer.page_down(50);
        assert_eq!(viewer.selected(), 1);
        viewer.page_up(50);
        assert_eq!(viewer.selected(), 0);
        viewer.end();
        assert_eq!(viewer.selected(), 1);
        viewer.home();
        assert_eq!(viewer.selected(), 0);
    }

    #[test]
    fn the_exact_summary_wins_over_running_totals() {
        let mut viewer = Viewer::default();
        viewer.push(Event::Emit(classified("boom", Level::Error)));
        let live = viewer.counts();
        assert_eq!(live.errors, 1);
        assert_eq!(live.lines_in, 1);

        viewer.push(Event::Summary(Summary {
            lines_in: 10,
            lines_out: 6,
            errors: 2,
            groups: 1,
            lines_folded: 3,
            lines_suppressed: 1,
            ..Summary::default()
        }));
        let exact = viewer.counts();
        assert_eq!(exact.lines_in, 10);
        assert_eq!(exact.errors, 2);
        assert_eq!(exact.lines_suppressed, 1);
    }

    #[test]
    fn the_view_is_bounded_and_says_how_much_it_hid() {
        let mut viewer = Viewer::default();
        for index in 0..(MAX_ROWS + 5) {
            viewer.push(Event::Emit(classified(
                &format!("line {index}"),
                Level::Info,
            )));
        }
        assert_eq!(viewer.rows().len(), MAX_ROWS);
        assert_eq!(viewer.hidden(), 5);
        // The oldest left, the newest stayed.
        assert!(viewer.rows()[0].text().contains("line 5"));
        assert!(
            viewer.rows()[MAX_ROWS - 1]
                .text()
                .contains(&format!("line {}", MAX_ROWS + 4))
        );
    }
}
