//! Following files: growth, truncation, rotation and globs. **Owner: WP6.**
//!
//! A follower holds an open handle and a position. Every poll it asks the path
//! for its metadata and then reads to end-of-file, so new bytes are picked up
//! as they land.
//!
//! # Rotation and truncation
//!
//! A log is often not a file that grows: `logrotate` renames it and creates a
//! new one, and a sloppy writer truncates it in place. Both are handled by
//! comparing the file the handle was opened on with the file at the path:
//!
//! * a different identity (inode on Unix, creation time on Windows) means the
//!   path now names a different file;
//! * a length shorter than the position means the file was truncated.
//!
//! In either case the old handle is drained to its end first -- the bytes it
//! still holds are real output -- and then the path is reopened from the
//! beginning. Dropping the old tail is exactly the silent loss AGENTS.md
//! section 1 forbids.
//!
//! # Why polling
//!
//! A 250 ms stat-and-read is not the most efficient follow, but it is the one
//! that behaves the same on a local disk, on a network share, and inside a
//! container, with no platform-specific notification backend and no new
//! dependency. The interval is a flag.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crossbeam_channel::Sender;
use glob::glob;

use super::{Chunk, Handle, SourceKey};

/// Bytes read from a file per syscall. The same size pipe mode uses.
const READ_CHUNK: usize = 64 * 1024;

/// How long a sleeping follower sleeps before re-checking the stop flag.
const SLEEP_STEP: Duration = Duration::from_millis(50);

/// One followed path.
pub(crate) struct FileSource {
    path: PathBuf,
    from_start: bool,
    poll: Duration,
}

impl FileSource {
    pub(crate) fn new(path: PathBuf, from_start: bool, poll: Duration) -> Self {
        Self {
            path,
            from_start,
            poll,
        }
    }

    /// Follow the path on its own thread until `stop` is set.
    pub(crate) fn spawn(self, tx: Sender<Chunk>, stop: Arc<AtomicBool>) -> Handle {
        let join = thread::spawn(move || {
            let key = SourceKey::File(self.path.clone());
            let mut follower = Follower::new(self.path, self.from_start);
            while !stop.load(Ordering::Relaxed) {
                if let Err(err) = follower.poll(&tx, &key) {
                    follower.warn(&err);
                }
                sleep(self.poll, &stop);
            }
            // One last look at whatever arrived between the final poll and the
            // stop flag. The tee has it either way; this is what gets it
            // through the pipeline before the summary is written.
            let _ = follower.poll(&tx, &key);
        });
        Handle {
            join,
            stopper: None,
        }
    }
}

/// Follow a glob pattern, picking up files that appear after the run starts.
pub(crate) struct GlobSource {
    pattern: String,
    from_start: bool,
    poll: Duration,
}

impl GlobSource {
    pub(crate) fn new(pattern: String, from_start: bool, poll: Duration) -> Self {
        Self {
            pattern,
            from_start,
            poll,
        }
    }

    /// Rescan the pattern every poll and follow every match.
    ///
    /// A file that appears later is followed **from its beginning**: it is new
    /// content, and starting at its end would drop everything it was created
    /// with. That is the same rule `--from-start` applies at startup.
    pub(crate) fn spawn(self, tx: Sender<Chunk>, stop: Arc<AtomicBool>) -> Handle {
        let join = thread::spawn(move || {
            let mut followers: HashMap<PathBuf, Follower> = HashMap::new();
            let mut first_scan = true;
            let mut pattern_warned = false;
            loop {
                let stopping = stop.load(Ordering::Relaxed);
                match glob(&self.pattern) {
                    Ok(entries) => {
                        let mut seen = HashSet::new();
                        for path in entries.flatten() {
                            if !path.is_file() {
                                continue;
                            }
                            seen.insert(path.clone());
                            let initial = if first_scan { self.from_start } else { true };
                            followers
                                .entry(path.clone())
                                .or_insert_with(|| Follower::new(path.clone(), initial));
                        }
                        // A match that is gone has probably been rotated away.
                        // Drain what the handle still holds, then stop
                        // following it; a renamed file that still matches the
                        // pattern is simply picked up again under its new name.
                        followers.retain(|path, follower| {
                            if seen.contains(path) {
                                return true;
                            }
                            let _ = follower.poll(&tx, &SourceKey::File(path.clone()));
                            false
                        });
                        for (path, follower) in &mut followers {
                            let key = SourceKey::File(path.clone());
                            if let Err(err) = follower.poll(&tx, &key) {
                                follower.warn(&err);
                            }
                        }
                    }
                    Err(err) => {
                        if !pattern_warned {
                            eprintln!("hushlog: bad --watch pattern {}: {err}", self.pattern);
                            pattern_warned = true;
                        }
                    }
                }
                first_scan = false;
                if stopping {
                    break;
                }
                sleep(self.poll, &stop);
            }
            for (path, follower) in &mut followers {
                let _ = follower.poll(&tx, &SourceKey::File(path.clone()));
            }
        });
        Handle {
            join,
            stopper: None,
        }
    }
}

/// Sleep for `total`, waking early if the run is stopping.
fn sleep(total: Duration, stop: &AtomicBool) {
    let mut left = total;
    while !left.is_zero() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let nap = left.min(SLEEP_STEP);
        thread::sleep(nap);
        left = left.saturating_sub(nap);
    }
}

/// The identity of a file, used to notice that a path now names a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Identity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(windows)]
    created: u64,
}

impl Identity {
    /// Which file this metadata describes.
    #[cfg(unix)]
    fn of(meta: &Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }

    /// Windows has no inode; the creation time of a newly created file is the
    /// portable stand-in, and it is exactly what changes on rotation.
    #[cfg(windows)]
    fn of(meta: &Metadata) -> Self {
        use std::os::windows::fs::MetadataExt as _;
        Self {
            created: meta.creation_time(),
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn of(_meta: &Metadata) -> Self {
        Self {}
    }
}

/// One path being followed.
struct Follower {
    path: PathBuf,
    from_start: bool,
    file: Option<File>,
    pos: u64,
    identity: Option<Identity>,
    /// Whether a poll has happened yet. Only the first poll of an existing
    /// file may start at its end; a file that appears afterwards is new and
    /// is read from its beginning.
    polled: bool,
    buf: Vec<u8>,
    /// The last read error already reported, so a file that is unreadable for
    /// a while does not print the same line every poll.
    warned: Option<String>,
}

impl Follower {
    fn new(path: PathBuf, from_start: bool) -> Self {
        Self {
            path,
            from_start,
            file: None,
            pos: 0,
            identity: None,
            polled: false,
            buf: vec![0u8; READ_CHUNK],
            warned: None,
        }
    }

    /// Read whatever is new, reopening or seeking when the file changed under
    /// us. See the module docs for the rotation rules.
    fn poll(&mut self, tx: &Sender<Chunk>, key: &SourceKey) -> io::Result<()> {
        let first_poll = !self.polled;
        self.polled = true;

        match fs::metadata(&self.path) {
            Ok(meta) => {
                let identity = Identity::of(&meta);
                let replaced = self.identity.is_some_and(|old| old != identity);
                let shrunk = self.pos > meta.len();
                if self.file.is_none() || replaced || shrunk {
                    self.drain(tx, key)?;
                    let from = if first_poll && !self.from_start {
                        SeekFrom::End(0)
                    } else {
                        SeekFrom::Start(0)
                    };
                    self.open(from)?;
                }
                self.drain(tx, key)
            }
            // The path is gone. Keep the bytes the handle still holds -- a
            // rotated-away file is drained before it is abandoned -- and wait
            // for the path to come back.
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                self.drain(tx, key)?;
                self.close();
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    /// Open the path and remember which file it is.
    fn open(&mut self, from: SeekFrom) -> io::Result<()> {
        let mut file = File::open(&self.path)?;
        let pos = file.seek(from)?;
        // Stat the handle, not the path: between the metadata call that
        // detected the change and this open, the path may have changed again.
        let meta = file.metadata()?;
        self.identity = Some(Identity::of(&meta));
        self.file = Some(file);
        self.pos = pos;
        self.warned = None;
        Ok(())
    }

    fn close(&mut self) {
        self.file = None;
        self.identity = None;
        self.pos = 0;
    }

    /// Read to end-of-file, handing every chunk to the driver.
    fn drain(&mut self, tx: &Sender<Chunk>, key: &SourceKey) -> io::Result<()> {
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        loop {
            match file.read(&mut self.buf) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    self.pos += n as u64;
                    // A dead channel means the run is over; stopping is the
                    // correct response, not an error.
                    if tx
                        .send(Chunk {
                            key: key.clone(),
                            bytes: self.buf[..n].to_vec(),
                        })
                        .is_err()
                    {
                        return Ok(());
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err),
            }
        }
    }

    /// Report a read error once, naming the file.
    fn warn(&mut self, err: &io::Error) {
        let message = format!("{}: {err}", self.path.display());
        if self.warned.as_deref() != Some(message.as_str()) {
            eprintln!("hushlog: cannot read {message}; still watching");
            self.warned = Some(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hushlog-watch-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch directory should be creatable");
        dir.join("app.log")
    }

    /// Poll once and return every byte the follower handed over.
    fn poll_bytes(follower: &mut Follower, key: &SourceKey) -> Vec<u8> {
        let (tx, rx) = crossbeam_channel::unbounded();
        follower.poll(&tx, key).expect("poll");
        drop(tx);
        let mut all = Vec::new();
        while let Ok(chunk) = rx.try_recv() {
            all.extend_from_slice(&chunk.bytes);
        }
        all
    }

    #[test]
    fn growth_is_read_from_where_the_last_poll_stopped() {
        let path = scratch("growth");
        std::fs::write(&path, b"first\n").expect("seed the file");
        let mut follower = Follower::new(path.clone(), true);
        let key = SourceKey::File(path.clone());

        assert_eq!(poll_bytes(&mut follower, &key), b"first\n");
        std::fs::write(&path, b"first\nsecond\n").expect("append");
        assert_eq!(poll_bytes(&mut follower, &key), b"second\n");
        assert_eq!(poll_bytes(&mut follower, &key), b"", "nothing new");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_seeded_file_is_read_whole_in_one_poll() {
        let path = scratch("whole");
        std::fs::write(&path, b"info: from a\nerror: a failed\n").expect("seed the file");
        let mut follower = Follower::new(path.clone(), true);
        let key = SourceKey::File(path.clone());

        assert_eq!(
            poll_bytes(&mut follower, &key),
            b"info: from a\nerror: a failed\n",
            "every line of the file, not just the first"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn following_from_the_end_skips_what_was_already_there() {
        let path = scratch("from-end");
        std::fs::write(&path, b"old\n").expect("seed the file");
        let mut follower = Follower::new(path.clone(), false);
        let key = SourceKey::File(path.clone());

        assert_eq!(poll_bytes(&mut follower, &key), b"");
        std::fs::write(&path, b"old\nnew\n").expect("append");
        assert_eq!(poll_bytes(&mut follower, &key), b"new\n");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn truncation_is_noticed_and_the_file_is_read_again() {
        let path = scratch("truncate");
        std::fs::write(&path, b"long first line\n").expect("seed the file");
        let mut follower = Follower::new(path.clone(), true);
        let key = SourceKey::File(path.clone());
        assert_eq!(poll_bytes(&mut follower, &key), b"long first line\n");

        std::fs::write(&path, b"short\n").expect("truncate");
        assert_eq!(poll_bytes(&mut follower, &key), b"short\n");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_file_that_appears_after_startup_is_read_from_its_beginning() {
        let path = scratch("appears");
        let _ = std::fs::remove_file(&path);
        let mut follower = Follower::new(path.clone(), false);
        let key = SourceKey::File(path.clone());
        assert_eq!(poll_bytes(&mut follower, &key), b"", "nothing yet");

        std::fs::write(&path, b"created with content\n").expect("create");
        assert_eq!(poll_bytes(&mut follower, &key), b"created with content\n");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_partial_line_is_not_read_twice_across_chunks() {
        let path = scratch("partial");
        std::fs::write(&path, b"no newline yet").expect("seed the file");
        let mut follower = Follower::new(path.clone(), true);
        let key = SourceKey::File(path.clone());

        assert_eq!(poll_bytes(&mut follower, &key), b"no newline yet");
        std::fs::write(&path, b"no newline yet, finished\n").expect("finish the line");
        assert_eq!(
            poll_bytes(&mut follower, &key),
            b", finished\n",
            "only the new bytes, never the part already sent"
        );
        let _ = std::fs::remove_file(&path);
    }
}
