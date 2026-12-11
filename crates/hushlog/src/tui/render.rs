//! Turning the viewer state into terminal cells. **Owner: WP6.**
//!
//! Rendering is a pure function of [`Viewer`] plus the frame, so the tests can
//! draw into ratatui's [`TestBackend`] and assert on the cells without a
//! terminal. Nothing here reads input or touches the model.

use hushlog_core::Level;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};

use super::model::{Row, Viewer};

/// Draw the whole view: a one-line header, the rows, a one-line key help.
pub(crate) fn draw(frame: &mut Frame, viewer: &Viewer, sources: &str) {
    let areas = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(frame.area());
    draw_header(frame, areas[0], viewer, sources);
    draw_rows(frame, areas[1], viewer);
    draw_footer(frame, areas[2]);
}

fn draw_header(frame: &mut Frame, area: Rect, viewer: &Viewer, sources: &str) {
    let counts = viewer.counts();
    let mut spans = vec![
        Span::styled(" hushlog tui ", Style::new().add_modifier(Modifier::BOLD)),
        Span::styled(format!("{sources} "), Style::new().fg(Color::Cyan)),
        Span::raw(format!("· {} lines · ", counts.lines_in)),
    ];
    if counts.errors > 0 {
        let noun = if counts.errors == 1 {
            "error"
        } else {
            "errors"
        };
        spans.push(Span::styled(
            format!("{} {noun} · ", counts.errors),
            Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        ));
    }
    let folded_noun = if counts.lines_folded == 1 {
        "line"
    } else {
        "lines"
    };
    let group_noun = if counts.groups == 1 {
        "group"
    } else {
        "groups"
    };
    spans.push(Span::raw(format!(
        "{} {folded_noun} folded in {} {group_noun} · {} shown",
        counts.lines_folded, counts.groups, counts.lines_out
    )));
    if counts.lines_suppressed > 0 {
        spans.push(Span::styled(
            format!(" · {} suppressed by budget", counts.lines_suppressed),
            Style::new().fg(Color::Yellow),
        ));
    }
    if viewer.hidden() > 0 {
        spans.push(Span::styled(
            format!(" · {} earlier rows hidden", viewer.hidden()),
            Style::new().fg(Color::DarkGray),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_rows(frame: &mut Frame, area: Rect, viewer: &Viewer) {
    let offset = viewer.offset();
    let items: Vec<ListItem<'static>> = viewer.rows().iter().map(|row| item(row, offset)).collect();
    let list = List::new(items)
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .highlight_symbol("› ");
    let mut state = ListState::default();
    if !viewer.rows().is_empty() {
        state.select(Some(viewer.selected()));
    }
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_footer(frame: &mut Frame, area: Rect) {
    let keys = " q quit · j/k move · e expand · n/N error · g/G top/bottom \
                · h/l scroll · PgUp/PgDn page ";
    frame.render_widget(
        Paragraph::new(Span::styled(keys, Style::new().fg(Color::DarkGray))),
        area,
    );
}

/// One top-level row as one list item. An expanded fold group is several
/// lines inside a single item, so the selection still tracks the group.
fn item(row: &Row, offset: u16) -> ListItem<'static> {
    match row {
        Row::Line(line) => ListItem::new(Line::from(Span::styled(
            view_text(&line.text, offset),
            level_style(line.level),
        ))),
        Row::Fold(fold) => {
            let marker = if fold.expanded { "▾ " } else { "▸ " };
            let mut lines = vec![Line::from(vec![
                Span::styled(marker, fold_style()),
                Span::styled(format!("[{} folded] ", fold.count), fold_style()),
                Span::styled(
                    view_text(&fold.sample.text, offset),
                    level_style(fold.sample.level),
                ),
            ])];
            if fold.expanded {
                lines.push(Line::from(Span::styled(
                    format!("    │ line {}", fold.sample.line_no),
                    Style::new().fg(Color::DarkGray),
                )));
                lines.push(Line::from(Span::styled(
                    format!(
                        "    │ {} lines share this shape; the exact repeats are in the \
                         source file (use --tee for a stream)",
                        fold.count
                    ),
                    Style::new().fg(Color::DarkGray),
                )));
            }
            ListItem::new(lines)
        }
        Row::Anomaly(anomaly) => ListItem::new(Line::from(vec![
            Span::styled(
                "⚠ anomaly: ",
                Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD),
            ),
            Span::raw(view_text(&anomaly.text, offset)),
        ])),
    }
}

fn level_style(level: Level) -> Style {
    match level {
        Level::Error => Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        Level::Warning => Style::new().fg(Color::Yellow),
        Level::Info => Style::new(),
        Level::Progress => Style::new().fg(Color::Cyan),
        Level::Trace => Style::new().fg(Color::DarkGray),
    }
}

fn fold_style() -> Style {
    Style::new().fg(Color::Magenta)
}

/// Text made safe for a terminal cell, then scrolled horizontally.
///
/// A log line is untrusted text: a tab would move the cursor and other control
/// characters could rewrite the screen. They are shown as visible stand-ins
/// rather than interpreted, so nothing in the file can paint over the view.
fn view_text(text: &str, offset: u16) -> String {
    let mut safe = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => safe.push_str("    "),
            c if c.is_control() => safe.push('·'),
            c => safe.push(c),
        }
    }
    if offset == 0 {
        safe
    } else {
        safe.chars().skip(usize::from(offset)).collect()
    }
}

#[cfg(test)]
mod tests {
    use hushlog_core::{Classified, Event, Line, Stream};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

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

    /// Draw the view into a `width` x `height` virtual terminal and return the
    /// text of every row.
    fn screen(viewer: &Viewer, width: u16, height: u16) -> Vec<String> {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("a test terminal");
        terminal
            .draw(|frame| draw(frame, viewer, "app.log"))
            .expect("drawing into a test backend cannot fail");
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer.cell((x, y)).map_or(" ", |cell| cell.symbol()))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn the_header_names_the_source_and_the_exact_counts() {
        let mut viewer = Viewer::default();
        viewer.push(Event::Emit(classified("info", Level::Info)));
        viewer.push(Event::Emit(classified("boom", Level::Error)));
        viewer.push(Event::Folded {
            fp: 1,
            count: 4,
            sample: classified("slow", Level::Warning),
            first_fold: true,
        });
        let rows = screen(&viewer, 120, 6);
        let header = &rows[0];
        assert!(header.contains("hushlog tui"), "{header}");
        assert!(header.contains("app.log"), "{header}");
        assert!(header.contains("2 lines"), "{header}");
        assert!(header.contains("1 error"), "{header}");
        assert!(header.contains("1 line folded in 1 group"), "{header}");
    }

    #[test]
    fn an_error_row_is_red_and_a_warning_is_yellow() {
        let mut viewer = Viewer::default();
        viewer.push(Event::Emit(classified("plain info", Level::Info)));
        viewer.push(Event::Emit(classified("boom", Level::Error)));
        viewer.push(Event::Emit(classified("careful", Level::Warning)));
        viewer.home();

        let backend = TestBackend::new(60, 6);
        let mut terminal = Terminal::new(backend).expect("a test terminal");
        terminal
            .draw(|frame| draw(frame, &viewer, "app.log"))
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();

        let row_color = |needle: &str| -> Option<Color> {
            for y in 0..6 {
                let text: String = (0..60)
                    .map(|x| buffer.cell((x, y)).map_or(" ", |cell| cell.symbol()))
                    .collect();
                if text.contains(needle) {
                    let x = u16::try_from(text.find(needle).unwrap_or(0)).unwrap_or(0);
                    return Some(buffer.cell((x, y)).expect("the cell exists").fg);
                }
            }
            None
        };
        assert_eq!(row_color("boom"), Some(Color::Red));
        assert_eq!(row_color("careful"), Some(Color::Yellow));
        assert_eq!(row_color("plain info"), Some(Color::Reset));
    }

    #[test]
    fn a_fold_group_shows_its_count_and_expands_into_its_sample() {
        let mut viewer = Viewer::default();
        viewer.push(Event::Folded {
            fp: 1,
            count: 12,
            sample: classified("retrying request", Level::Warning),
            first_fold: true,
        });
        let collapsed = screen(&viewer, 100, 6);
        assert!(collapsed[1].contains("▸ [12 folded]"), "{collapsed:?}");
        assert!(collapsed[1].contains("retrying request"), "{collapsed:?}");

        viewer.toggle();
        let expanded = screen(&viewer, 100, 6);
        assert!(expanded[1].contains("▾ [12 folded]"), "{expanded:?}");
        assert!(expanded[2].contains("line 1"), "{expanded:?}");
        assert!(
            expanded[3].contains("12 lines share this shape"),
            "{expanded:?}"
        );
        assert!(expanded[3].contains("--tee"), "{expanded:?}");
    }

    #[test]
    fn the_selected_row_is_reversed_and_moves_with_the_model() {
        let mut viewer = Viewer::default();
        viewer.push(Event::Emit(classified("first", Level::Info)));
        viewer.push(Event::Emit(classified("second", Level::Info)));
        viewer.down();

        let backend = TestBackend::new(60, 6);
        let mut terminal = Terminal::new(backend).expect("a test terminal");
        terminal
            .draw(|frame| draw(frame, &viewer, "app.log"))
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();

        let row_of = |needle: &str| -> u16 {
            (0..6)
                .find(|y| {
                    let text: String = (0..60)
                        .map(|x| buffer.cell((x, *y)).map_or(" ", |cell| cell.symbol()))
                        .collect();
                    text.contains(needle)
                })
                .expect("the row is on screen")
        };
        let second = row_of("second");
        let first = row_of("first");
        assert!(
            buffer
                .cell((3, second))
                .expect("the cell exists")
                .modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            !buffer
                .cell((3, first))
                .expect("the cell exists")
                .modifier
                .contains(Modifier::REVERSED)
        );
    }

    #[test]
    fn control_characters_cannot_repaint_the_screen() {
        let mut viewer = Viewer::default();
        viewer.push(Event::Emit(classified("a\tb\u{1b}c", Level::Info)));
        let rows = screen(&viewer, 60, 5);
        assert!(rows[1].contains("a    b·c"), "{rows:?}");
    }

    #[test]
    fn horizontal_scroll_moves_the_text() {
        let mut viewer = Viewer::default();
        viewer.push(Event::Emit(classified("0123456789", Level::Info)));
        for _ in 0..4 {
            viewer.scroll_right();
        }
        let rows = screen(&viewer, 60, 5);
        assert!(rows[1].contains("456789"), "{rows:?}");
        assert!(!rows[1].contains("0123"), "{rows:?}");
        viewer.scroll_left();
        let rows = screen(&viewer, 60, 5);
        assert!(rows[1].contains("3456789"), "{rows:?}");
    }
}
