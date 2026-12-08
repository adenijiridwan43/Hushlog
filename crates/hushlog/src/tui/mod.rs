//! `hushlog --tui`: explore a log in the terminal. **Owner: WP6.**
//!
//! The viewer is the same pipeline as every other mode -- ingest, classify,
//! fold -- with a capture tap instead of a renderer. The events it captures are
//! turned into rows by [`model`] and drawn by [`render`]; this module owns the
//! terminal, the key loop and reading the input.
//!
//! Interactive does not mean lossy. The input is read through the same
//! [`Pipeline`] as a batch run (so `--query`, `--max-tokens`, `--anonymize`,
//! `--collapse-errors` and `--rules` behave identically), the view is bounded
//! with an exact count of what left it, and the end-of-run [`Summary`] -- with
//! the `--tee` path when one is configured -- is printed after the terminal is
//! restored.
//!
//! ```text
//! hushlog --tui app.log other.log     open files
//! cat app.log | hushlog --tui         read a pipe first, then interact
//! ```
//!
//! Keys: `q`/Esc quit, `j`/`k` move, `e` expand, `n`/`N` next/previous error,
//! `g`/`G` top/bottom, `h`/`l` scroll, PgUp/PgDn page.

mod model;
mod render;

use std::io::{self, IsTerminal as _};
use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use hushlog_core::Stream;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    self, Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use ratatui::crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::crossterm::{
    cursor::{Hide, Show},
    execute,
};

use crate::args::Config;
use crate::decompress::Decompressor;
use crate::pipeline::Pipeline;
use crate::sink::SharedOut;

use self::model::Viewer;

/// Enter the viewer. Files come from the positional arguments; with none, a
/// piped stdin is read to the end first.
pub(crate) fn run(config: &Config) -> Result<i32> {
    // The viewer draws on the terminal; a redirected stdout would be painted
    // over with escape codes and nobody would see it.
    if !io::stdout().is_terminal() {
        bail!("--tui draws on the terminal, but stdout is not one");
    }
    let paths: Vec<PathBuf> = config.command.iter().map(PathBuf::from).collect();
    let sources = sources_label(&paths);
    let mut viewer = load(config, &paths)?;

    let mut terminal = TerminalGuard::init()?;
    let outcome = event_loop(&mut terminal, &mut viewer, &sources);
    // Restore the terminal before anything is printed over it.
    drop(terminal);

    if config.summary {
        if let Some(summary) = viewer.summary() {
            eprintln!("hushlog: {summary}");
        }
    }
    outcome?;
    Ok(0)
}

/// What the header calls this run.
fn sources_label(paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        return "stdin".to_string();
    }
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Run the real pipeline over every input and collect what it would have
/// rendered. The renderer's bytes go to an in-memory sink that is dropped: the
/// viewer shows the events, not their text rendering.
fn load(config: &Config, paths: &[PathBuf]) -> Result<Viewer> {
    let (out, _discard) = SharedOut::buffer();
    let mut pipeline = Pipeline::new(config, out, None, None).context("preparing the pipeline")?;
    pipeline.enable_capture();
    let mut viewer = Viewer::default();

    if paths.is_empty() {
        if io::stdin().is_terminal() {
            bail!("--tui needs a file to open, or piped input: hushlog --tui app.log");
        }
        let stdin = io::stdin();
        feed(&mut pipeline, &mut viewer, stdin.lock()).context("reading stdin")?;
    } else {
        for path in paths {
            let file =
                std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
            feed(&mut pipeline, &mut viewer, file)
                .with_context(|| format!("reading {}", path.display()))?;
        }
    }

    pipeline.finish().context("finishing the pipeline")?;
    viewer.extend(pipeline.take_captured());
    Ok(viewer)
}

/// Read `reader` to the end through the pipeline, draining captured events
/// after every chunk so memory stays bounded by the chunk, not the log.
fn feed(pipeline: &mut Pipeline, viewer: &mut Viewer, mut reader: impl io::Read) -> Result<()> {
    let mut decompress = Decompressor::new();
    let mut buf = vec![0u8; crate::pipe::READ_CHUNK];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let bytes = decompress.push(&buf[..n]).context("decompressing")?;
                pipeline.push(&bytes, Stream::Stdout)?;
                viewer.extend(pipeline.take_captured());
            }
            // A signal interrupted the read. Falling through is the retry.
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e).context("reading"),
        }
    }
    let tail = decompress.finish().context("flushing the decompressor")?;
    if !tail.is_empty() {
        pipeline.push(&tail, Stream::Stdout)?;
    }
    viewer.extend(pipeline.take_captured());
    Ok(())
}

/// The terminal while the viewer owns it. `Drop` is the only exit path that
/// matters: an error mid-draw must not leave the user in raw mode on the
/// alternate screen.
struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
}

impl TerminalGuard {
    fn init() -> Result<Self> {
        terminal::enable_raw_mode().context("entering raw mode")?;
        if let Err(e) = execute!(io::stdout(), EnterAlternateScreen, Hide) {
            restore_terminal();
            return Err(e).context("entering the alternate screen");
        }
        match Terminal::new(CrosstermBackend::new(io::stdout())) {
            Ok(mut terminal) => match terminal.clear() {
                Ok(()) => Ok(Self { terminal }),
                Err(e) => {
                    restore_terminal();
                    Err(e).context("clearing the terminal")
                }
            },
            Err(e) => {
                restore_terminal();
                Err(e).context("opening the terminal")
            }
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen, Show);
    }
}

/// Put the terminal back the way it was found. Best effort: a failure here
/// cannot leave a worse state than already being in raw mode.
fn restore_terminal() {
    let _ = terminal::disable_raw_mode();
    let _ = execute!(io::stdout(), LeaveAlternateScreen, Show);
}

/// Draw, wait for a key, repeat until the viewer asks to quit.
fn event_loop(guard: &mut TerminalGuard, viewer: &mut Viewer, sources: &str) -> Result<()> {
    loop {
        // Two rows are not the list: the header and the key help.
        let page = guard
            .terminal
            .size()
            .map_or(20, |size| usize::from(size.height.saturating_sub(2)));
        guard
            .terminal
            .draw(|frame| render::draw(frame, viewer, sources))
            .context("drawing the view")?;
        let event = event::read().context("reading a key")?;
        let TermEvent::Key(key) = event else {
            // Resize, focus, mouse: only a redraw is needed, which the top of
            // the loop does anyway.
            continue;
        };
        if key.kind != KeyEventKind::Press {
            // Windows reports key releases too; acting on them would run
            // every binding twice.
            continue;
        }
        if handle_key(viewer, key, page) {
            return Ok(());
        }
    }
}

/// Apply one key. Returns whether the viewer should close.
fn handle_key(viewer: &mut Viewer, key: KeyEvent, page: usize) -> bool {
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => return true,
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return true,
        KeyCode::Down | KeyCode::Char('j') => viewer.down(),
        KeyCode::Up | KeyCode::Char('k') => viewer.up(),
        KeyCode::Char('g') | KeyCode::Home => viewer.home(),
        KeyCode::Char('G') | KeyCode::End => viewer.end(),
        KeyCode::PageDown => viewer.page_down(page),
        KeyCode::PageUp => viewer.page_up(page),
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            viewer.page_down(page);
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            viewer.page_up(page);
        }
        KeyCode::Char('e' | ' ') | KeyCode::Enter => viewer.toggle(),
        KeyCode::Char('n' | ']') => {
            viewer.next_error();
        }
        KeyCode::Char('N' | '[') => {
            viewer.prev_error();
        }
        KeyCode::Left | KeyCode::Char('h') => viewer.scroll_left(),
        KeyCode::Right | KeyCode::Char('l') => viewer.scroll_right(),
        _ => {}
    }
    false
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use hushlog_core::{Classified, Event, Level, Line};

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

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn quit_keys_close_the_view_and_other_keys_do_not() {
        let mut viewer = Viewer::default();
        assert!(handle_key(&mut viewer, press(KeyCode::Char('q')), 10));
        assert!(handle_key(&mut viewer, press(KeyCode::Esc), 10));
        assert!(
            handle_key(
                &mut viewer,
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                10
            ),
            "Ctrl-C quits"
        );
        assert!(
            !handle_key(&mut viewer, press(KeyCode::Char('c')), 10),
            "a plain c is not Ctrl-C"
        );
    }

    #[test]
    fn n_jumps_to_the_next_error() {
        let mut viewer = Viewer::default();
        viewer.push(Event::Emit(classified("info", Level::Info)));
        viewer.push(Event::Emit(classified("boom", Level::Error)));
        viewer.push(Event::Emit(classified("tail", Level::Info)));
        handle_key(&mut viewer, press(KeyCode::Char('n')), 10);
        assert_eq!(viewer.selected(), 1);
        handle_key(&mut viewer, press(KeyCode::Char('n')), 10);
        assert_eq!(viewer.selected(), 1, "one error wraps to itself");
        handle_key(&mut viewer, press(KeyCode::Char('N')), 10);
        assert_eq!(viewer.selected(), 1);
    }

    #[test]
    fn paging_uses_the_visible_height() {
        let mut viewer = Viewer::default();
        for index in 0..30 {
            viewer.push(Event::Emit(classified(
                &format!("line {index}"),
                Level::Info,
            )));
        }
        handle_key(&mut viewer, press(KeyCode::PageDown), 10);
        assert_eq!(viewer.selected(), 10);
        handle_key(&mut viewer, press(KeyCode::PageUp), 10);
        assert_eq!(viewer.selected(), 0);
        handle_key(
            &mut viewer,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            10,
        );
        assert_eq!(viewer.selected(), 10);
    }

    #[test]
    fn e_expands_the_selected_group() {
        let mut viewer = Viewer::default();
        viewer.push(Event::Folded {
            fp: 1,
            count: 3,
            sample: classified("slow", Level::Warning),
            first_fold: true,
        });
        handle_key(&mut viewer, press(KeyCode::Char('e')), 10);
        let model::Row::Fold(fold) = &viewer.rows()[0] else {
            panic!("expected a fold row");
        };
        assert!(fold.expanded);
    }

    fn config_for(argv: &[&str]) -> Config {
        let mut full = vec!["hushlog"];
        full.extend(argv);
        crate::args::Cli::try_parse_from(full)
            .expect("the arguments parse")
            .config()
            .expect("the arguments resolve")
    }

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(name)
    }

    #[test]
    fn load_runs_the_real_pipeline_and_accounts_for_every_line() {
        // A real capture, mostly repeats with real failures in it.
        let path = fixture_path("synthetic-retry-storm.log");
        let config = config_for(&["--tui", &path.to_string_lossy()]);
        let viewer = load(&config, &[path]).expect("the fixture loads");
        assert!(!viewer.rows().is_empty());

        let summary = viewer.summary().expect("the run ends with a summary");
        assert_eq!(
            summary.lines_in,
            summary.lines_out + summary.lines_folded + summary.lines_suppressed,
            "every input line is shown, folded or suppressed: {summary:?}"
        );
        // Errors are never folded by default, so each one is its own row.
        let error_rows = viewer.rows().iter().filter(|row| row.is_error()).count();
        assert_eq!(
            u64::try_from(error_rows).unwrap(),
            summary.errors,
            "the viewer must show every error the pipeline classified"
        );
        assert!(
            viewer
                .rows()
                .iter()
                .any(|row| matches!(row, model::Row::Fold(_))),
            "the retry storm must produce at least one fold group"
        );
    }

    #[test]
    fn load_applies_a_budget_and_the_viewer_says_so() {
        let path = fixture_path("synthetic-retry-storm.log");
        let config = config_for(&["--tui", "--max-tokens", "40", &path.to_string_lossy()]);
        let viewer = load(&config, &[path]).expect("the fixture loads");
        let summary = viewer.summary().expect("the run ends with a summary");
        assert!(summary.lines_suppressed > 0, "{summary:?}");
        assert_eq!(
            summary.lines_in,
            summary.lines_out + summary.lines_folded + summary.lines_suppressed
        );
        assert_eq!(viewer.counts().lines_suppressed, summary.lines_suppressed);
    }
}
