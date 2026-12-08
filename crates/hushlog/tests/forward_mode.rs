//! Forwarding to a real HTTP endpoint, driven through the binary. **Owner: WP6.**
//!
//! The sink is a loopback `TcpListener` that speaks just enough HTTP/1.1 to
//! receive a POST and answer 204. Nothing leaves the machine, and the test can
//! inspect exactly what hushlog sent. The line forwarded is a real captured
//! warning from `tests/fixtures/`, not an invented string.
//!
//! The invariant under test is additive: the line must still reach the local
//! output, and the forwarder only adds a copy (`AGENTS.md` section 1).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// A real captured warning, ANSI escapes and all, exactly as a compiler prints
/// it. The plain phrase inside it is what the assertions look for.
const FIXTURE: &str = include_str!("../../../tests/fixtures/cargo-warnings.log");
const FORWARDED_PHRASE: &str = "use of deprecated function";

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hushlog-forward-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory should be creatable");
    dir
}

/// A minimal HTTP sink on loopback. Every raw request is kept for inspection.
struct Server {
    port: u16,
    requests: Arc<std::sync::Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener
            .set_nonblocking(true)
            .expect("the listener should be non-blocking");
        let port = listener.local_addr().expect("a bound address").port();
        let bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_bodies = Arc::clone(&bodies);
        let thread_stop = Arc::clone(&stop);
        let join = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let request = read_request(&mut stream);
                        thread_bodies
                            .lock()
                            .expect("the request list is not poisoned")
                            .push(request);
                        let _ = stream.write_all(
                            b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        let _ = stream.flush();
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            requests: bodies,
            stop,
            join: Some(join),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Wait until some request body contains `needle`.
    fn wait_for(&self, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let all = self
                .requests
                .lock()
                .expect("the request list is not poisoned")
                .clone();
            if let Some(found) = all.iter().find(|request| request.contains(needle)) {
                return found.clone();
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {needle:?}; received {} request(s): {all:?}",
                all.len()
            );
            thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Read one complete HTTP request and return it verbatim, headers included.
fn read_request(stream: &mut TcpStream) -> String {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 1024];
    let header_end = loop {
        let read = stream.read(&mut chunk).unwrap_or(0);
        if read == 0 {
            return String::from_utf8_lossy(&buffer).into_owned();
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find(&buffer, b"\r\n\r\n") {
            break position + 4;
        }
    };

    let headers = String::from_utf8_lossy(&buffer[..header_end]).to_ascii_lowercase();
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while buffer.len() < header_end + length {
        let read = stream.read(&mut chunk).unwrap_or(0);
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn start_watch(log: &Path, dir: &Path, extra: &[&str]) -> (Child, PathBuf) {
    let out = dir.join("hushlog-out.txt");
    let file = std::fs::File::create(&out).expect("the output file should be creatable");
    let mut args = vec![
        "--watch".to_string(),
        log.to_string_lossy().into_owned(),
        "--from-start".to_string(),
        "--no-summary".to_string(),
        "--poll-interval".to_string(),
        "20".to_string(),
    ];
    args.extend(extra.iter().map(ToString::to_string));
    let child = Command::new(env!("CARGO_BIN_EXE_hushlog"))
        .args(&args)
        .env("NO_COLOR", "1")
        .stdout(Stdio::from(file))
        .stderr(Stdio::null())
        .spawn()
        .expect("hushlog should start");
    (child, out)
}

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

fn append(path: &Path, bytes: &[u8]) {
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("the watched file should be appendable");
    file.write_all(bytes).expect("append");
    file.flush().expect("flush");
}

fn wait_for_file(path: &Path, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.contains(needle) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {needle:?} in the watch output:\n{text}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn loki_receives_the_filtered_stream_and_stdout_keeps_it() {
    let server = Server::start();
    let dir = scratch("loki");
    let log = dir.join("app.log");
    std::fs::write(&log, b"info: booting\n").expect("seed the log");

    let loki = server.url();
    let (child, out) = start_watch(&log, &dir, &["--loki", &loki]);
    let _guard = Guard {
        child,
        dir: dir.clone(),
    };
    wait_for_file(&out, "booting");

    // The second line of a real capture: a deprecated-API warning.
    let line = FIXTURE
        .lines()
        .nth(1)
        .expect("the fixture has a warning line");
    append(&log, format!("{line}\n").as_bytes());

    let body = server.wait_for(FORWARDED_PHRASE);
    assert!(body.contains("\"streams\""), "not a Loki push body: {body}");
    assert!(body.contains("\"job\":\"hushlog\""), "{body}");
    assert!(body.contains("\"level\":\"warning\""), "{body}");

    // Additive, not a redirect: the same line is still on stdout.
    wait_for_file(&out, FORWARDED_PHRASE);
}

#[test]
fn an_anomaly_is_posted_to_the_webhook() {
    let server = Server::start();
    let dir = scratch("webhook");
    let log = dir.join("app.log");
    std::fs::write(&log, b"info: ready\n").expect("seed the log");

    let webhook = server.url();
    let (child, out) = start_watch(
        &log,
        &dir,
        &[
            "--anomaly",
            "--anomaly-window",
            "1",
            "--anomaly-silence",
            "1",
            "--webhook",
            &webhook,
        ],
    );
    let _guard = Guard {
        child,
        dir: dir.clone(),
    };
    wait_for_file(&out, "ready");

    let body = server.wait_for("\"kind\":\"silence\"");
    assert!(body.contains("\"type\":\"anomaly\""), "{body}");
    assert!(body.contains("\"schema_version\":\"1\""), "{body}");
    assert!(body.contains("\"message\""), "{body}");
}

#[test]
fn a_header_secret_is_read_from_the_environment() {
    let server = Server::start();
    let dir = scratch("header");
    let log = dir.join("app.log");
    std::fs::write(&log, b"info: ready\n").expect("seed the log");

    // The variable is set on the child only, so the test process never mutates
    // its own environment (which is unsafe once other threads exist).
    let out = dir.join("hushlog-out.txt");
    let file = std::fs::File::create(&out).expect("the output file should be creatable");
    let child = Command::new(env!("CARGO_BIN_EXE_hushlog"))
        .args([
            "--watch",
            &log.to_string_lossy(),
            "--from-start",
            "--no-summary",
            "--poll-interval",
            "20",
            "--loki",
            &server.url(),
            "--forward-header",
            "Authorization: env:HUSHLOG_TEST_TOKEN",
        ])
        .env("NO_COLOR", "1")
        .env("HUSHLOG_TEST_TOKEN", "Bearer secret-value")
        .stdout(Stdio::from(file))
        .stderr(Stdio::null())
        .spawn()
        .expect("hushlog should start");
    let _guard = Guard {
        child,
        dir: dir.clone(),
    };
    wait_for_file(&out, "ready");
    append(&log, b"info: after\n");

    // The secret is read from the child's environment at startup and sent as a
    // normal header; it never appeared in the arguments.
    let request = server.wait_for("info: after");
    assert!(request.contains("\"streams\""), "{request}");
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer secret-value"),
        "the environment header must reach the request: {request}"
    );
}
