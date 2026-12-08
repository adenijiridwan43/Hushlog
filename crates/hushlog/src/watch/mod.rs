//! Watch mode: follow live sources through the same pipeline. **Owner: WP6.**
//!
//! `tail -f app.log | hushlog` already works. This mode exists for what a shell
//! cannot give: rotation-safe following, glob discovery, several inputs merged
//! into one pipeline, one framer per source, and an exact summary when the run
//! stops.
//!
//! The pipeline is unchanged. Sources produce byte chunks; the driver writes
//! each chunk to its tee file *upstream* of `Ingest` (AGENTS.md section 1.0),
//! then hands it to that source's framer. Folding, the collapse policy,
//! `--query`, `--anonymize` and `--explain` behave exactly as in pipe mode,
//! because they are the same code.
//!
//! # Shutdown
//!
//! `SIGINT` (Ctrl-C, and the console close on Windows) and `SIGTERM` stop the
//! sources, drain what they were holding, flush every partial line and render
//! the summary before the process exits 130 or 143. The tee files are written
//! unbuffered, so even a hard kill leaves every byte that arrived on disk.

mod file;
mod journald;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};

use crate::args::{Config, WatchConfig};
use crate::explain::Explainer;
use crate::pipeline::Pipeline;
use crate::sink::SharedOut;
use crate::tee::Tee;

use self::file::{FileSource, GlobSource};
use self::journald::JournaldSource;

/// One source's identity: a followed file, or the journal.
///
/// It doubles as the tee file's name and the key its framer is registered
/// under, so it must stay stable for the whole run.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum SourceKey {
    File(PathBuf),
    /// The journal only exists on Linux; elsewhere the variant is real but
    /// cannot be produced, so the dead-code lint would otherwise fire.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Journald,
}

impl SourceKey {
    /// The name a person sees in the shutdown report.
    fn label(&self) -> String {
        match self {
            Self::File(path) => path.display().to_string(),
            Self::Journald => "journald".to_string(),
        }
    }
}

/// Bytes read from one source, ready for that source's framer.
pub(crate) struct Chunk {
    pub(crate) key: SourceKey,
    pub(crate) bytes: Vec<u8>,
}

/// A spawned source: its thread, plus how to unblock it if it is parked.
pub(crate) struct Handle {
    join: thread::JoinHandle<()>,
    /// Sources that can block in a read (only the journal) need a way to be
    /// woken. Polled file followers just notice the stop flag.
    stopper: Option<Box<dyn Fn() + Send + Sync>>,
}

/// The source shapes a watch run can be built from.
enum Source {
    File(FileSource),
    Glob(GlobSource),
    Journald(JournaldSource),
}

impl Source {
    fn spawn(self, tx: Sender<Chunk>, stop: Arc<AtomicBool>) -> std::io::Result<Handle> {
        match self {
            Self::File(s) => Ok(s.spawn(tx, stop)),
            Self::Glob(s) => Ok(s.spawn(tx, stop)),
            Self::Journald(s) => s.spawn(tx, stop),
        }
    }
}

/// Run `--watch` / `--journald` until interrupted or until every source ends.
///
/// # Errors
///
/// Returns an error for hushlog's own failures only: a tee file that cannot be
/// created, a rule pack that will not compile, a write that fails. A source
/// that cannot be read is reported on stderr and retried, because a log that
/// is briefly missing is normal and giving up would be worse than waiting.
pub(crate) fn run(config: &Config, watch: &WatchConfig) -> Result<i32> {
    let sources = build_sources(watch);
    if sources.is_empty() {
        anyhow::bail!("nothing to watch: pass --watch PATH or --journald");
    }

    let stop = Arc::new(AtomicBool::new(false));
    let terminated = Arc::new(AtomicBool::new(false));
    install_signals(&stop, &terminated);

    let (tx, rx) = bounded::<Chunk>(1024);
    let handles: Vec<Handle> = sources
        .into_iter()
        .map(|source| source.spawn(tx.clone(), Arc::clone(&stop)))
        .collect::<std::io::Result<Vec<_>>>()
        .context("starting the watch sources")?;
    // The original sender must go, or the channel never reports a disconnect.
    drop(tx);

    let out = SharedOut::new();
    let explain = config.explain.then(Explainer::new);
    let mut pipeline = Pipeline::new(config, out, explain, single_tee_path(config, watch))?;
    let mut tees = Tees::new(config, watch).context("opening the watch tee logs")?;
    let mut indexes: HashMap<SourceKey, usize> = HashMap::new();

    if config.summary {
        // A watcher that prints nothing looks like a hang. This goes to stderr,
        // so stdout stays a clean filtered stream.
        eprintln!(
            "hushlog: watching {} source(s) every {} ms; Ctrl-C to stop",
            handles.len(),
            watch.poll.as_millis()
        );
    }

    while !stopping(&stop, &terminated) {
        match rx.recv_timeout(watch.poll) {
            Ok(chunk) => process(&chunk, &mut pipeline, &mut tees, &mut indexes)?,
            Err(RecvTimeoutError::Timeout) => {
                // No input, but time passed: the anomaly clock (and its
                // silence detection) still needs to see it.
                pipeline.tick().context("checking for anomalies")?;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    // Ask every source to stop, then take what is still in flight. A bounded
    // channel plus a deadline is what keeps shutdown from deadlocking on a
    // source that is mid-send.
    for handle in &handles {
        if let Some(stop_source) = &handle.stopper {
            stop_source();
        }
    }
    drain(&rx, &mut pipeline, &mut tees, &mut indexes)?;
    for handle in handles {
        // A panicking source thread is not worth failing the run over: every
        // byte it already sent is in the tee file and the pipeline.
        let _ = handle.join.join();
    }

    pipeline.finish().context("finishing the pipeline")?;
    tees.finish().context("flushing the watch tee logs")?;
    if config.summary {
        report(&tees);
    }

    Ok(if terminated.load(Ordering::Relaxed) {
        143
    } else if stop.load(Ordering::Relaxed) {
        130
    } else {
        0
    })
}

/// Whether a shutdown signal has arrived.
fn stopping(stop: &AtomicBool, terminated: &AtomicBool) -> bool {
    stop.load(Ordering::Relaxed) || terminated.load(Ordering::Relaxed)
}

/// Turn the flags into source shapes. Globs are recognised by their pattern
/// characters; everything else is a literal path.
fn build_sources(watch: &WatchConfig) -> Vec<Source> {
    let mut sources = Vec::new();
    for path in &watch.paths {
        if path.contains(['*', '?', '[']) {
            sources.push(Source::Glob(GlobSource::new(
                path.clone(),
                watch.from_start,
                watch.poll,
            )));
        } else {
            sources.push(Source::File(FileSource::new(
                PathBuf::from(path),
                watch.from_start,
                watch.poll,
            )));
        }
    }
    if watch.journald {
        sources.push(Source::Journald(JournaldSource::new(
            watch.journald_units.clone(),
            watch.from_start,
        )));
    }
    sources
}

/// The `--tee` path when the run has exactly one source.
fn single_tee_path(config: &Config, watch: &WatchConfig) -> Option<String> {
    match (&config.tee, &watch.tee_dir) {
        (Some(path), None) => Some(path.display().to_string()),
        _ => None,
    }
}

/// Write one chunk to its tee file and push it through the pipeline.
fn process(
    chunk: &Chunk,
    pipeline: &mut Pipeline,
    tees: &mut Tees,
    indexes: &mut HashMap<SourceKey, usize>,
) -> Result<()> {
    let next = indexes.len();
    let index = *indexes.entry(chunk.key.clone()).or_insert(next);
    tees.write(&chunk.key, &chunk.bytes)
        .context("writing a watch tee log")?;
    pipeline
        .push_source(index, &chunk.bytes)
        .context("filtering watched input")?;
    pipeline.flush().context("flushing the filtered output")
}

/// After a stop signal, keep taking chunks until every source has finished or
/// the deadline passes.
///
/// The deadline exists for a source that is stuck: losing the tail of a live
/// log is bad, but hanging forever on Ctrl-C is worse, and anything that did
/// arrive is already in the tee file.
fn drain(
    rx: &Receiver<Chunk>,
    pipeline: &mut Pipeline,
    tees: &mut Tees,
    indexes: &mut HashMap<SourceKey, usize>,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(chunk) => process(&chunk, pipeline, tees, indexes)?,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    return Ok(());
                }
            }
        }
    }
}

/// One verbatim log per source, for a run with several sources.
///
/// `--tee` cannot serve that run: one file cannot hold two interleaved inputs
/// without corrupting both. `--tee-dir` gives each source its own byte-exact
/// copy, and the shutdown report names every one.
struct Tees {
    single: Option<Tee>,
    dir: Option<PathBuf>,
    per_source: HashMap<SourceKey, Tee>,
    written: Vec<(SourceKey, PathBuf)>,
    used_names: HashSet<String>,
}

impl Tees {
    fn new(config: &Config, watch: &WatchConfig) -> std::io::Result<Self> {
        if let Some(dir) = &watch.tee_dir {
            std::fs::create_dir_all(dir)?;
        }
        let single = match (&config.tee, &watch.tee_dir) {
            (Some(path), None) => Some(Tee::open(Some(path.as_path()))?),
            _ => None,
        };
        Ok(Self {
            single,
            dir: watch.tee_dir.clone(),
            per_source: HashMap::new(),
            written: Vec::new(),
            used_names: HashSet::new(),
        })
    }

    fn write(&mut self, key: &SourceKey, bytes: &[u8]) -> std::io::Result<()> {
        if let Some(tee) = self.single.as_mut() {
            return tee.write(bytes);
        }
        let Some(dir) = self.dir.clone() else {
            return Ok(());
        };
        if !self.per_source.contains_key(key) {
            let name = self.unique_name(key);
            let path = dir.join(&name);
            let tee = Tee::open(Some(path.as_path()))?;
            self.per_source.insert(key.clone(), tee);
            self.written.push((key.clone(), path));
        }
        if let Some(tee) = self.per_source.get_mut(key) {
            return tee.write(bytes);
        }
        Ok(())
    }

    /// A flat, filesystem-safe name for a source, unique within the run.
    fn unique_name(&mut self, key: &SourceKey) -> String {
        let raw = match key {
            SourceKey::File(path) => path.display().to_string(),
            SourceKey::Journald => "journald".to_string(),
        };
        let mut base: String = raw
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if base.is_empty() {
            base.push_str("source");
        }
        if base.len() > 80 {
            base.truncate(80);
        }
        let mut name = format!("{base}.log");
        let mut n = 2;
        while self.used_names.contains(&name) {
            name = format!("{base}-{n}.log");
            n += 1;
        }
        self.used_names.insert(name.clone());
        name
    }

    fn finish(&mut self) -> std::io::Result<()> {
        if let Some(tee) = self.single.as_mut() {
            tee.finish()?;
        }
        for tee in self.per_source.values_mut() {
            tee.finish()?;
        }
        Ok(())
    }
}

/// The shutdown report: how many sources were followed and where each verbatim
/// log is. This is the recovery path for a multi-source run, where the summary
/// cannot name one file.
fn report(tees: &Tees) {
    if tees.written.is_empty() {
        return;
    }
    eprintln!("hushlog: full logs, one per source:");
    for (key, path) in &tees.written {
        eprintln!("hushlog:   {}: {}", key.label(), path.display());
    }
}

/// Install the two shutdown signals.
///
/// Failure is reported and the run continues: losing the graceful exit costs
/// the summary, not the data, because every tee write is already unbuffered.
fn install_signals(stop: &Arc<AtomicBool>, terminated: &Arc<AtomicBool>) {
    if let Err(err) = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(stop)) {
        eprintln!(
            "hushlog: cannot catch Ctrl-C ({err}); kill stops the run and the summary is lost, but every tee file is complete"
        );
    }
    #[cfg(unix)]
    {
        let _ = signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(terminated));
    }
    // Windows has no SIGTERM; Ctrl-C is the only shutdown signal there.
    #[cfg(not(unix))]
    let _ = terminated;
    // Ctrl-Break is the other polite interrupt on Windows.
    #[cfg(windows)]
    {
        let _ = signal_hook::flag::register(signal_hook::consts::SIGBREAK, Arc::clone(stop));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_tees() -> Tees {
        Tees {
            single: None,
            dir: None,
            per_source: HashMap::new(),
            written: Vec::new(),
            used_names: HashSet::new(),
        }
    }

    fn key(path: &str) -> SourceKey {
        SourceKey::File(PathBuf::from(path))
    }

    #[test]
    fn tee_names_are_flat_safe_and_unique() {
        let mut tees = empty_tees();
        let first = tees.unique_name(&key(r"C:\logs\api.log"));
        assert_eq!(first, "C__logs_api.log.log");
        // A second path that flattens to the same name must not overwrite the
        // first: two sources writing one tee file would corrupt both.
        let second = tees.unique_name(&key("C:/logs/api.log"));
        assert_ne!(first, second);
        assert_eq!(second, "C__logs_api.log-2.log");
        assert!(!first.contains(['\\', '/', ':']));
    }

    #[test]
    fn the_journal_is_named_plainly() {
        let mut tees = empty_tees();
        assert_eq!(tees.unique_name(&SourceKey::Journald), "journald.log");
    }
}
