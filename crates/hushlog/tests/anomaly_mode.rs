//! Anomaly detection in a live run. **Owner: WP6.**
//!
//! These drive the real binary in watch mode, because anomaly detection needs
//! the clock tick that only a live run has. The windows are shortened through
//! the flags so the tests finish in seconds, not minutes.
//!
//! The invariant under test is additive: an anomaly is a *new* record. The
//! lines that produced it must still be in the output, so `AGENTS.md` section 1
//! holds. The error-never-lost property test in `hushlog-core` covers the
//! filtering path; these cover the signal that sits beside it.

mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The longest any single assertion waits for a watcher to catch up.
const TIMEOUT: Duration = Duration::from_secs(30);

/// A fresh directory for one test. Removed by [`Guard`] on the way out.
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hushlog-anomaly-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory should be creatable");
    dir
}

/// Start `hushlog` with its filtered output going to a file.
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

/// The standard watch flags for a test: follow from the start, no summary, and
/// a fast poll so a short window closes promptly.
fn watch_flags(log: &str, silence_secs: u64) -> Vec<String> {
    vec![
        "--watch".to_string(),
        log.to_string(),
        "--from-start".to_string(),
        "--no-summary".to_string(),
        "--poll-interval".to_string(),
        "20".to_string(),
        "--anomaly".to_string(),
        "--anomaly-window".to_string(),
        "1".to_string(),
        "--anomaly-silence".to_string(),
        silence_secs.to_string(),
    ]
}

#[test]
fn a_silence_is_reported_once_and_then_resumed() {
    let dir = scratch("silence");
    let log = dir.join("app.log");
    std::fs::write(&log, b"info: ready\n").expect("seed the log");
    let log_arg = log.to_string_lossy().into_owned();

    let flags = watch_flags(&log_arg, 1);
    let args: Vec<&str> = flags.iter().map(String::as_str).collect();
    let (child, out) = start(&args, &dir);
    let _guard = Guard {
        child,
        dir: dir.clone(),
    };

    wait_for(&out, "ready");
    let text = wait_for(&out, "anomaly: no lines for");
    assert!(
        text.contains("info: ready"),
        "the input line must survive the signal:\n{text}"
    );

    // The stream comes back: the resume signal follows, and the new line is
    // still rendered. One silence, one resume, no repeats.
    append(&log, b"info: back\n");
    let text = wait_for(&out, "activity resumed");
    assert!(text.contains("info: back"), "{text}");
    assert_eq!(
        text.matches("anomaly: no lines for").count(),
        1,
        "silence is announced once:\n{text}"
    );
}

#[test]
fn an_error_rate_spike_is_reported_without_hiding_the_errors() {
    let dir = scratch("rate");
    let log = dir.join("app.log");
    std::fs::write(&log, b"info: start\n").expect("seed the log");
    let log_arg = log.to_string_lossy().into_owned();

    // Silence is kept well above the window here: this test is about the rate
    // signal, and a silence notice would only add noise to the output.
    let flags = watch_flags(&log_arg, 60);
    let args: Vec<&str> = flags.iter().map(String::as_str).collect();
    let (child, out) = start(&args, &dir);
    let _guard = Guard {
        child,
        dir: dir.clone(),
    };
    wait_for(&out, "start");

    // Three quiet windows build the baseline. A line arriving after each sleep
    // closes the window before it.
    for i in 0..4 {
        append(&log, format!("info: tick {i}\n").as_bytes());
        std::thread::sleep(Duration::from_millis(1200));
    }

    // One window full of errors is the spike.
    for i in 0..8 {
        append(&log, format!("[db:error] burst {i}\n").as_bytes());
    }
    std::thread::sleep(Duration::from_millis(1200));
    append(&log, b"info: after the burst\n");

    let text = wait_for(&out, "sigma above the baseline");
    assert!(
        text.contains("errors in a 1.0s window"),
        "the signal must explain itself:\n{text}"
    );
    // Additive, not a filter: every error line is still there.
    for i in 0..8 {
        assert!(
            text.contains(&format!("[db:error] burst {i}")),
            "error {i} was hidden by the anomaly signal:\n{text}"
        );
    }
}

#[test]
fn anomaly_records_are_v1_json() {
    let dir = scratch("json");
    let log = dir.join("app.log");
    std::fs::write(&log, b"info: ready\n").expect("seed the log");
    let log_arg = log.to_string_lossy().into_owned();

    let mut flags = watch_flags(&log_arg, 1);
    flags.push("--format".to_string());
    flags.push("json".to_string());
    let args: Vec<&str> = flags.iter().map(String::as_str).collect();
    let (child, out) = start(&args, &dir);
    let _guard = Guard {
        child,
        dir: dir.clone(),
    };

    wait_for(&out, "ready");
    let out_text = wait_for(&out, r#""type":"anomaly""#);
    let anomaly = out_text
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("NDJSON"))
        .find(|record| record["type"] == "anomaly")
        .expect("a silence anomaly record");
    assert_eq!(anomaly["schema_version"], "1");
    assert_eq!(anomaly["kind"], "silence");
    assert!(anomaly["sequence"].as_u64().is_some());
    assert!(anomaly["gap_secs"].as_f64().is_some_and(|g| g >= 1.0));
}

#[test]
fn anomaly_is_refused_outside_watch_mode() {
    let out = common::hushlog()
        .args(["--anomaly"])
        .output()
        .expect("hushlog runs");
    assert!(!out.status.success(), "the combination must be refused");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--anomaly"), "{stderr}");
}
