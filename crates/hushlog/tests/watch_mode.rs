//! Watch mode: following files, merging sources, and the tee guarantee.
//!
//! Every test here drives the real binary, like the rest of the integration
//! suite. The watcher runs until it is killed, so each test seeds a source,
//! waits for the filtered output to prove it was read, then reaps the child.
//! The wait has a deadline so a hung watcher fails the test instead of hanging
//! CI.

mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The longest any single assertion waits for a watcher to catch up.
const TIMEOUT: Duration = Duration::from_secs(15);

/// A fresh directory for one test. Removed by [`Guard`] on the way out.
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hushlog-watch-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory should be creatable");
    dir
}

/// Start `hushlog` with its filtered output going to a file.
///
/// A file rather than a pipe means the test can poll the result without a
/// reader thread and without any risk of the child blocking on a full pipe.
fn start(args: &[&str], dir: &Path) -> (Child, PathBuf) {
    let out = dir.join("hushlog-out.txt");
    let file = std::fs::File::create(&out).expect("the output file should be creatable");
    let child = Command::new(env!("CARGO_BIN_EXE_hushlog"))
        .args(args)
        .env("NO_COLOR", "1")
        .stdout(Stdio::from(file))
        .stderr(Stdio::null())
        .spawn()
        .expect("hushlog should start");
    (child, out)
}

/// Kills the watcher and removes its scratch directory, in that order.
struct Guard {
    child: Child,
    dir: PathBuf,
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Kill first: a child still holding a file in the directory would make
        // the removal fail on Windows.
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Wait until `needle` appears in the watcher's output, then return it all.
fn wait_for(path: &Path, needle: &str) -> String {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.contains(needle) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {needle:?} in the watch output:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Append bytes to a file, as a running program would.
fn append(path: &Path, bytes: &[u8]) {
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("the watched file should be appendable");
    file.write_all(bytes).expect("append");
    file.flush().expect("flush");
}

#[test]
fn watch_reads_an_existing_file_from_the_start() {
    let dir = scratch("existing");
    let log = dir.join("app.log");
    std::fs::write(&log, b"info: booting\nERROR: disk on fire\n").expect("seed the log");
    let log_arg = log.to_string_lossy().into_owned();

    let (child, out) = start(
        &[
            "--watch",
            &log_arg,
            "--from-start",
            "--no-summary",
            "--poll-interval",
            "50",
        ],
        &dir,
    );
    let _guard = Guard {
        child,
        dir: dir.clone(),
    };

    let text = wait_for(&out, "disk on fire");
    assert!(
        text.contains("ERROR: disk on fire"),
        "the error must survive filtering verbatim:\n{text}"
    );
}

#[test]
fn watch_picks_up_a_line_appended_after_start() {
    let dir = scratch("appended");
    let log = dir.join("app.log");
    std::fs::write(&log, b"info: ready\n").expect("seed the log");
    let log_arg = log.to_string_lossy().into_owned();

    let (child, out) = start(
        &[
            "--watch",
            &log_arg,
            "--from-start",
            "--no-summary",
            "--poll-interval",
            "50",
        ],
        &dir,
    );
    let _guard = Guard {
        child,
        dir: dir.clone(),
    };

    // Proving the seed was read first means the second wait is about the
    // append, not about startup.
    wait_for(&out, "ready");
    append(&log, b"error: late arrival\n");
    let text = wait_for(&out, "late arrival");
    assert!(text.contains("error: late arrival"), "{text}");
}

#[test]
fn tee_dir_keeps_one_byte_exact_log_per_source() {
    let dir = scratch("tee-dir");
    let first = dir.join("a.log");
    let second = dir.join("b.log");
    let first_bytes = b"info: from a\nerror: a failed\n".to_vec();
    let second_bytes = b"info: from b\nerror: b failed\n".to_vec();
    std::fs::write(&first, &first_bytes).expect("seed a");
    std::fs::write(&second, &second_bytes).expect("seed b");
    let tee_dir = dir.join("verbatim");
    let first_arg = first.to_string_lossy().into_owned();
    let second_arg = second.to_string_lossy().into_owned();
    let tee_arg = tee_dir.to_string_lossy().into_owned();

    let (child, out) = start(
        &[
            "--watch",
            &first_arg,
            "--watch",
            &second_arg,
            "--from-start",
            "--tee-dir",
            &tee_arg,
            "--no-summary",
            "--poll-interval",
            "50",
        ],
        &dir,
    );
    let _guard = Guard {
        child,
        dir: dir.clone(),
    };

    wait_for(&out, "a failed");
    wait_for(&out, "b failed");

    // Both chunks were processed, so both tee files have been created and
    // written. Each must be byte-identical to its source: AGENTS.md section
    // 1.0, the tee is upstream of Ingest.
    let mut contents: Vec<Vec<u8>> = std::fs::read_dir(&tee_dir)
        .expect("the tee directory should exist")
        .map(|entry| std::fs::read(entry.expect("entry").path()).expect("read a tee file"))
        .collect();
    contents.sort();
    let mut expected = vec![first_bytes, second_bytes];
    expected.sort();
    assert_eq!(
        contents, expected,
        "every source must have its own byte-exact tee log"
    );
}

#[test]
fn watch_rejects_a_token_budget() {
    let out = common::hushlog()
        .args(["--watch", "app.log", "--max-tokens", "100"])
        .output()
        .expect("hushlog runs");
    assert!(!out.status.success(), "the combination must be refused");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--max-tokens"), "{stderr}");
}

#[test]
fn watch_rejects_raw_passthrough() {
    let out = common::hushlog()
        .args(["--watch", "app.log", "--raw"])
        .output()
        .expect("hushlog runs");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--raw"), "{stderr}");
}

#[test]
fn one_tee_file_is_refused_for_several_sources() {
    let out = common::hushlog()
        .args([
            "--watch",
            "a.log",
            "--watch",
            "b.log",
            "--tee",
            "full.log",
            "--from-start",
        ])
        .output()
        .expect("hushlog runs");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--tee-dir"),
        "the message should name the flag that works:\n{stderr}"
    );
}

#[test]
fn watch_with_no_source_is_refused() {
    let out = common::hushlog()
        .args(["--from-start"])
        .output()
        .expect("hushlog runs");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--from-start"), "{stderr}");
}

#[cfg(not(target_os = "linux"))]
#[test]
fn journald_is_refused_off_linux() {
    let out = common::hushlog()
        .args(["--journald"])
        .output()
        .expect("hushlog runs");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("only available on Linux"), "{stderr}");
}
