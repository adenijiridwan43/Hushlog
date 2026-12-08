//! Ship the filtered stream to a backend. **Owner: WP6.**
//!
//! `--loki`, `--otlp` and `--webhook` are additive. They push a second copy of
//! what was already rendered; the local output, the end-of-run summary and the
//! byte-exact `--tee` file do not change. A destination that is slow or down
//! therefore cannot hide a line -- it can only fail to receive a copy, and that
//! failure is counted in [`ForwardStats`] and reported in the summary.
//!
//! Network I/O is kept off the pipeline's thread. The renderer offers jobs to a
//! bounded queue; a worker batches them and POSTs. When the queue is full the
//! job is dropped **and counted**, never silently discarded (`AGENTS.md`
//! section 1).
//!
//! The clock lives here, in the binary, so `hushlog-core` stays pure.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use hushlog_core::{Anomaly, AnomalyKind, ForwardStats, Level, Stream};
use serde_json::{Value, json};

/// Job queue capacity. Large enough to ride out a slow endpoint for a while,
/// bounded so a dead endpoint cannot grow the process without limit.
const QUEUE: usize = 8_192;
/// Records per request. Loki and OTLP both accept arrays, so batching cuts the
/// number of round trips for a chatty stream.
const BATCH: usize = 256;
/// How long the worker waits for a batch to fill before sending what it has.
const LINGER: Duration = Duration::from_millis(250);
/// Attempts per request, including the first.
const ATTEMPTS: u32 = 3;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BACKOFF_MS: u64 = 800;
/// On shutdown, how long the worker may keep trying to deliver before it gives
/// up and reports the rest as failed. Without this, a dead endpoint plus a
/// webhook burst could hold Ctrl-C open for minutes; `--tee` still has every
/// byte, so giving up is a counted loss, not a silent one.
const DRAIN: Duration = Duration::from_secs(2);

/// Where a watched stream is sent, resolved from the flags.
#[derive(Debug, Clone, Default)]
pub(crate) struct ForwardConfig {
    /// Full Loki push URL, or an origin whose `/loki/api/v1/push` is appended.
    pub(crate) loki: Option<String>,
    /// Full OTLP/HTTP logs URL, or an origin whose `/v1/logs` is appended.
    pub(crate) otlp: Option<String>,
    /// Receives one JSON POST per anomaly.
    pub(crate) webhook: Option<String>,
    /// Extra request headers, typically authentication.
    pub(crate) headers: Vec<(String, String)>,
}

impl ForwardConfig {
    /// How many endpoints this configuration has.
    pub(crate) const fn destinations(&self) -> u32 {
        self.loki.is_some() as u32 + self.otlp.is_some() as u32 + self.webhook.is_some() as u32
    }

    /// Whether the line stream (as opposed to only alerts) goes anywhere. A
    /// webhook-only run has no use for per-line jobs, so it never queues them.
    pub(crate) const fn wants_lines(&self) -> bool {
        self.loki.is_some() || self.otlp.is_some()
    }
}

/// One rendered line, detached from the pipeline so the worker owns it.
#[derive(Debug, Clone)]
pub(crate) struct LineJob {
    pub(crate) text: String,
    pub(crate) level: Level,
    pub(crate) stream: Stream,
    pub(crate) rule: Option<String>,
    /// How many physical lines this record stands for. Greater than one for a
    /// folded group; the count travels with the record so the backend can tell
    /// a single line from a storm.
    pub(crate) fold_count: u64,
}

/// What the worker posts.
enum Job {
    Line(LineJob),
    Anomaly(Anomaly),
}

/// The pipeline's handle to the forwarding worker.
pub(crate) struct Forwarder {
    tx: Option<Sender<Job>>,
    worker: Option<thread::JoinHandle<(u64, u64)>>,
    queued: Arc<AtomicU64>,
    dropped: Arc<AtomicU64>,
    /// Set once, at shutdown, to bound how long a dead endpoint can delay exit.
    deadline: Arc<Mutex<Option<Instant>>>,
    destinations: u32,
    lines: bool,
}

impl Forwarder {
    /// Start a worker for `config`. Panics only if the OS refuses a thread,
    /// which is not recoverable at this point in the run.
    pub(crate) fn start(config: &ForwardConfig) -> Self {
        let (tx, rx) = bounded::<Job>(QUEUE);
        let worker_config = config.clone();
        let deadline = Arc::new(Mutex::new(None));
        let worker_deadline = Arc::clone(&deadline);
        let worker = thread::Builder::new()
            .name("hushlog-forward".to_string())
            .spawn(move || run_worker(&worker_config, &rx, &worker_deadline))
            .expect("the forwarding worker thread should start");
        Self {
            tx: Some(tx),
            worker: Some(worker),
            queued: Arc::new(AtomicU64::new(0)),
            dropped: Arc::new(AtomicU64::new(0)),
            deadline,
            destinations: config.destinations(),
            lines: config.wants_lines(),
        }
    }

    /// Whether per-line records have anywhere to go.
    pub(crate) const fn wants_lines(&self) -> bool {
        self.lines
    }

    /// Offer one rendered line. Non-blocking: the pipeline never waits on the
    /// network.
    pub(crate) fn offer_line(&self, line: LineJob) {
        self.offer(Job::Line(line));
    }

    /// Offer one anomaly for every destination, including the webhook.
    pub(crate) fn offer_anomaly(&self, anomaly: Anomaly) {
        self.offer(Job::Anomaly(anomaly));
    }

    fn offer(&self, job: Job) {
        let accepted = self.tx.as_ref().is_some_and(|tx| tx.try_send(job).is_ok());
        if accepted {
            self.queued.fetch_add(1, Ordering::Relaxed);
        } else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Stop accepting jobs, drain the queue, and report exactly what happened.
    ///
    /// Consumes the forwarder so the worker is joined exactly once. The summary
    /// cannot be final until this returns: it is the only place the delivery
    /// counts exist. Draining is bounded by [`DRAIN`], so an unreachable
    /// endpoint costs a couple of seconds, not a hung shutdown; anything not
    /// delivered in time is counted as `failed`, never silently assumed sent.
    pub(crate) fn shutdown(mut self) -> ForwardStats {
        let queued = self.queued.load(Ordering::Relaxed);
        let dropped = self.dropped.load(Ordering::Relaxed);
        // Read and release the lock before joining: the worker takes the same
        // lock from `expired`, so holding it across the join would deadlock the
        // worker that is only trying to learn it is out of time.
        {
            let mut deadline = self
                .deadline
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *deadline = Some(Instant::now() + DRAIN);
        }
        // Closing the channel tells the worker to send its last batch and exit.
        drop(self.tx.take());
        let (delivered, failed) = self
            .worker
            .take()
            .map_or((0, 0), |worker| worker.join().unwrap_or((0, 0)));
        ForwardStats {
            destinations: self.destinations,
            queued,
            delivered,
            failed,
            dropped,
        }
    }
}

/// The worker loop: gather a batch, post it, repeat until the channel closes or
/// the shutdown deadline passes.
fn run_worker(
    config: &ForwardConfig,
    rx: &Receiver<Job>,
    deadline: &Mutex<Option<Instant>>,
) -> (u64, u64) {
    let endpoints = Endpoints::from_config(config);
    let mut delivered = 0_u64;
    let mut failed = 0_u64;
    while let Ok(first) = rx.recv() {
        let batch = if expired(deadline) {
            vec![first]
        } else {
            gather(first, rx)
        };
        let (d, f) = endpoints.send_batch(&batch, deadline);
        delivered = delivered.saturating_add(d);
        failed = failed.saturating_add(f);
        if expired(deadline) {
            // Time is up. Anything still queued will not be attempted, so it is
            // a counted failure, not a silent drop.
            while rx.try_recv().is_ok() {
                failed = failed.saturating_add(1);
            }
            break;
        }
    }
    (delivered, failed)
}

/// Whether the shutdown deadline has passed. An unset deadline never expires.
fn expired(deadline: &Mutex<Option<Instant>>) -> bool {
    let guard = deadline
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.is_some_and(|at| Instant::now() >= at)
}

/// Take the first job plus whatever else arrives within [`LINGER`], up to
/// [`BATCH`].
fn gather(first: Job, rx: &Receiver<Job>) -> Vec<Job> {
    let mut batch = vec![first];
    let deadline = Instant::now() + LINGER;
    while batch.len() < BATCH {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match rx.recv_timeout(deadline - now) {
            Ok(job) => batch.push(job),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
        }
    }
    batch
}

/// The configured destinations and the HTTP agent they share.
struct Endpoints {
    loki: Option<String>,
    otlp: Option<String>,
    webhook: Option<String>,
    headers: Vec<(String, String)>,
    agent: ureq::Agent,
}

impl Endpoints {
    fn from_config(config: &ForwardConfig) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build();
        Self {
            loki: config
                .loki
                .as_deref()
                .map(|url| resolve_endpoint(url, "/loki/api/v1/push")),
            otlp: config
                .otlp
                .as_deref()
                .map(|url| resolve_endpoint(url, "/v1/logs")),
            webhook: config.webhook.clone(),
            headers: config.headers.clone(),
            agent,
        }
    }

    /// Post one batch to every destination that accepts it.
    ///
    /// Returns `(delivered, failed)` per record. A record counts as delivered
    /// only when every destination that should have received it accepted it; a
    /// single failure marks it failed so a lost copy is never reported as a
    /// success. Once the shutdown deadline passes, no further endpoint is
    /// attempted and the batch is reported as failed: not being attempted is a
    /// loss that must be counted, not assumed away.
    fn send_batch(&self, batch: &[Job], deadline: &Mutex<Option<Instant>>) -> (u64, u64) {
        let mut failed = vec![false; batch.len()];
        let mut out_of_time = false;

        if let Some(url) = &self.loki {
            if expired(deadline) {
                out_of_time = true;
            } else if !self.post(url, &loki_body(batch), deadline) {
                failed.fill(true);
            }
        }
        if let Some(url) = &self.otlp {
            if expired(deadline) {
                out_of_time = true;
            } else if !self.post(url, &otlp_body(batch), deadline) {
                failed.fill(true);
            }
        }
        if let Some(url) = &self.webhook {
            for (index, job) in batch.iter().enumerate() {
                let Job::Anomaly(anomaly) = job else {
                    continue;
                };
                if expired(deadline) {
                    out_of_time = true;
                    break;
                }
                if !self.post(url, &webhook_body(anomaly), deadline) {
                    failed[index] = true;
                }
            }
        }
        if out_of_time {
            failed.fill(true);
        }

        let total = u64::try_from(batch.len()).unwrap_or(u64::MAX);
        let lost = u64::try_from(failed.iter().filter(|f| **f).count()).unwrap_or(u64::MAX);
        (total.saturating_sub(lost), lost)
    }

    /// POST `body` with retries. `true` means a 2xx response.
    ///
    /// A 4xx is permanent -- a bad token or a malformed body will not become
    /// valid on retry -- so it stops immediately. Transport errors and 5xx are
    /// retried a bounded number of times, but a shutdown deadline stops the
    /// retries: one in-flight request is all a stuck endpoint gets.
    fn post(&self, url: &str, body: &Value, deadline: &Mutex<Option<Instant>>) -> bool {
        for attempt in 0..ATTEMPTS {
            if attempt > 0 && expired(deadline) {
                return false;
            }
            let mut request = self.agent.post(url).set("content-type", "application/json");
            for (name, value) in &self.headers {
                request = request.set(name, value);
            }
            match request.send_json(body) {
                Ok(response) => {
                    if (200..300).contains(&response.status()) {
                        return true;
                    }
                }
                Err(ureq::Error::Status(code, _)) if (400..500).contains(&code) => {
                    return false;
                }
                Err(_) => {}
            }
            if attempt + 1 < ATTEMPTS {
                thread::sleep(backoff(attempt));
            }
        }
        false
    }
}

/// Exponential backoff for attempt `attempt` (zero-based), capped.
fn backoff(attempt: u32) -> Duration {
    let millis = 100_u64
        .saturating_mul(1_u64 << attempt.min(3))
        .min(MAX_BACKOFF_MS);
    Duration::from_millis(millis)
}

/// Append the API path to a bare origin, but keep a URL that already has one.
fn resolve_endpoint(url: &str, path: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    let has_path = trimmed
        .split_once("://")
        .is_some_and(|(_, rest)| rest.contains('/'));
    if has_path {
        trimmed.to_string()
    } else {
        format!("{trimmed}{path}")
    }
}

/// One Loki push body for the batch, grouped into streams by label set.
fn loki_body(batch: &[Job]) -> Value {
    let now = now_nanos();
    let mut streams: std::collections::BTreeMap<(String, String, String), Vec<Value>> =
        std::collections::BTreeMap::new();
    for job in batch {
        let (level, source, rule, text) = match job {
            Job::Line(line) => (
                level_label(line.level).to_string(),
                stream_label(line.stream).to_string(),
                line.rule.clone().unwrap_or_default(),
                line_text(line),
            ),
            Job::Anomaly(anomaly) => (
                "warning".to_string(),
                "hushlog".to_string(),
                "anomaly".to_string(),
                anomaly.to_string(),
            ),
        };
        streams
            .entry((level, source, rule))
            .or_default()
            .push(json!([now, text]));
    }

    let streams: Vec<Value> = streams
        .into_iter()
        .map(|((level, source, rule), values)| {
            let mut labels = serde_json::Map::new();
            labels.insert("job".to_string(), json!("hushlog"));
            labels.insert("level".to_string(), json!(level));
            labels.insert("source".to_string(), json!(source));
            if !rule.is_empty() {
                labels.insert("rule".to_string(), json!(rule));
            }
            json!({ "stream": Value::Object(labels), "values": values })
        })
        .collect();
    json!({ "streams": streams })
}

/// One OTLP/HTTP JSON logs body for the batch.
fn otlp_body(batch: &[Job]) -> Value {
    let now = now_nanos();
    let records: Vec<Value> = batch
        .iter()
        .map(|job| match job {
            Job::Line(line) => otlp_line(line, &now),
            Job::Anomaly(anomaly) => otlp_anomaly(anomaly, &now),
        })
        .collect();
    json!({
        "resourceLogs": [{
            "resource": {
                "attributes": [{
                    "key": "service.name",
                    "value": { "stringValue": "hushlog" }
                }]
            },
            "scopeLogs": [{
                "scope": { "name": "hushlog" },
                "logRecords": records
            }]
        }]
    })
}

fn otlp_line(line: &LineJob, now: &str) -> Value {
    let (number, text) = otlp_severity(line.level);
    let mut attributes = vec![
        json!({ "key": "hushlog.level", "value": { "stringValue": level_label(line.level) } }),
        json!({ "key": "hushlog.stream", "value": { "stringValue": stream_label(line.stream) } }),
    ];
    if let Some(rule) = &line.rule {
        attributes.push(json!({ "key": "hushlog.rule", "value": { "stringValue": rule } }));
    }
    if line.fold_count > 1 {
        attributes.push(json!({
            "key": "hushlog.fold_count",
            "value": { "intValue": line.fold_count.to_string() }
        }));
    }
    json!({
        "timeUnixNano": now,
        "observedTimeUnixNano": now,
        "severityNumber": number,
        "severityText": text,
        "body": { "stringValue": line_text(line) },
        "attributes": attributes,
    })
}

fn otlp_anomaly(anomaly: &Anomaly, now: &str) -> Value {
    let attributes = vec![
        json!({ "key": "hushlog.anomaly.kind", "value": { "stringValue": anomaly_kind(anomaly.kind) } }),
        json!({ "key": "hushlog.anomaly.count", "value": { "intValue": anomaly.count.to_string() } }),
        json!({ "key": "hushlog.anomaly.window_secs", "value": { "doubleValue": anomaly.window_secs } }),
        json!({ "key": "hushlog.anomaly.baseline_mean", "value": { "doubleValue": anomaly.baseline_mean } }),
        json!({ "key": "hushlog.anomaly.baseline_stddev", "value": { "doubleValue": anomaly.baseline_stddev } }),
        json!({ "key": "hushlog.anomaly.sigma", "value": { "doubleValue": anomaly.sigma } }),
        json!({ "key": "hushlog.anomaly.gap_secs", "value": { "doubleValue": anomaly.gap_secs } }),
    ];
    json!({
        "timeUnixNano": now,
        "observedTimeUnixNano": now,
        "severityNumber": 13,
        "severityText": "WARN",
        "body": { "stringValue": anomaly.to_string() },
        "attributes": attributes,
    })
}

/// The JSON body a webhook receives: the same anomaly record the local JSON
/// stream emits, minus its sequence number (which is local to the run).
fn webhook_body(anomaly: &Anomaly) -> Value {
    json!({
        "schema_version": "1",
        "type": "anomaly",
        "kind": anomaly_kind(anomaly.kind),
        "window_secs": anomaly.window_secs,
        "count": anomaly.count,
        "baseline_mean": anomaly.baseline_mean,
        "baseline_stddev": anomaly.baseline_stddev,
        "sigma": anomaly.sigma,
        "gap_secs": anomaly.gap_secs,
        "message": anomaly.to_string(),
    })
}

/// The line text sent to a backend. A folded group says how many lines it
/// stands for; a single line is sent untouched.
fn line_text(line: &LineJob) -> String {
    if line.fold_count > 1 {
        format!("{} [folded {} times]", line.text, line.fold_count)
    } else {
        line.text.clone()
    }
}

fn now_nanos() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos())
        .to_string()
}

const fn level_label(level: Level) -> &'static str {
    match level {
        Level::Error => "error",
        Level::Warning => "warning",
        Level::Info => "info",
        Level::Progress => "progress",
        Level::Trace => "trace",
    }
}

const fn stream_label(stream: Stream) -> &'static str {
    match stream {
        Stream::Stdout => "stdout",
        Stream::Stderr => "stderr",
    }
}

/// OTLP severity number and text for a hushlog level.
const fn otlp_severity(level: Level) -> (u8, &'static str) {
    match level {
        Level::Error => (17, "ERROR"),
        Level::Warning => (13, "WARN"),
        Level::Info | Level::Progress => (9, "INFO"),
        Level::Trace => (5, "DEBUG"),
    }
}

const fn anomaly_kind(kind: AnomalyKind) -> &'static str {
    match kind {
        AnomalyKind::ErrorRate => "error_rate",
        AnomalyKind::Silence => "silence",
        AnomalyKind::Resume => "resume",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, level: Level) -> Job {
        Job::Line(LineJob {
            text: text.to_string(),
            level,
            stream: Stream::Stdout,
            rule: Some("cargo.error".to_string()),
            fold_count: 1,
        })
    }

    fn silence() -> Anomaly {
        Anomaly {
            kind: AnomalyKind::Silence,
            window_secs: 60.0,
            count: 0,
            baseline_mean: 1.0,
            baseline_stddev: 2.0,
            sigma: 0.0,
            gap_secs: 130.0,
        }
    }

    #[test]
    fn a_bare_origin_gets_the_push_path() {
        assert_eq!(
            resolve_endpoint("http://localhost:3100", "/loki/api/v1/push"),
            "http://localhost:3100/loki/api/v1/push"
        );
        assert_eq!(
            resolve_endpoint("http://localhost:3100/", "/loki/api/v1/push"),
            "http://localhost:3100/loki/api/v1/push"
        );
    }

    #[test]
    fn a_full_endpoint_is_left_alone() {
        assert_eq!(
            resolve_endpoint("https://loki.example/loki/api/v1/push", "/loki/api/v1/push"),
            "https://loki.example/loki/api/v1/push"
        );
    }

    #[test]
    fn shutdown_is_bounded_and_counts_undelivered_records() {
        // Loopback port 1 refuses immediately. The point is that shutdown
        // returns instead of deadlocking on the deadline lock it shares with the
        // worker, and that a record which never reached its destination is
        // counted as failed rather than quietly assumed sent.
        let config = ForwardConfig {
            loki: Some("http://127.0.0.1:1".to_string()),
            ..ForwardConfig::default()
        };
        let forwarder = Forwarder::start(&config);
        for index in 0..3 {
            forwarder.offer_line(LineJob {
                text: format!("error {index}"),
                level: Level::Error,
                stream: Stream::Stdout,
                rule: None,
                fold_count: 1,
            });
        }

        let started = Instant::now();
        // Run shutdown on another thread and bound the wait: a reintroduced
        // deadlock between shutdown and the worker must fail this test, not
        // hang the suite forever.
        let (done, finished) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            let _ = done.send(forwarder.shutdown());
        });
        let stats = finished
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("shutdown did not return; the deadline lock is deadlocked"));
        handle.join().expect("the shutdown thread should not panic");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "shutdown took {:?}",
            started.elapsed()
        );
        assert_eq!(stats.queued, 3);
        assert_eq!(stats.delivered, 0);
        assert_eq!(stats.failed, 3);
        assert_eq!(stats.dropped, 0);
    }

    #[test]
    fn the_shutdown_deadline_only_expires_after_it_is_set() {
        let probe = Mutex::new(None);
        assert!(!expired(&probe), "an unset deadline never expires");
        *probe.lock().expect("the fresh lock is not poisoned") =
            Some(Instant::now() + Duration::from_secs(60));
        assert!(!expired(&probe), "a future deadline has not passed");
        *probe.lock().expect("the lock is not poisoned") = Some(Instant::now());
        assert!(expired(&probe), "a deadline at or before now has passed");
    }

    #[test]
    fn loki_groups_by_level_and_carries_the_line() {
        let body = loki_body(&[
            line("[db:error] boom", Level::Error),
            line("hi", Level::Info),
        ]);
        let streams = body["streams"].as_array().expect("streams");
        assert_eq!(streams.len(), 2);
        let text = body.to_string();
        assert!(text.contains("[db:error] boom"), "{text}");
        assert!(text.contains("\"level\":\"error\""), "{text}");
        assert!(text.contains("\"job\":\"hushlog\""), "{text}");
    }

    #[test]
    fn a_fold_count_travels_with_the_line() {
        let mut folded = LineJob {
            text: "retrying request".to_string(),
            level: Level::Warning,
            stream: Stream::Stdout,
            rule: None,
            fold_count: 441,
        };
        let body = loki_body(&[Job::Line(folded.clone())]).to_string();
        assert!(
            body.contains("retrying request [folded 441 times]"),
            "{body}"
        );
        folded.fold_count = 1;
        assert!(
            !loki_body(&[Job::Line(folded)])
                .to_string()
                .contains("folded")
        );
    }

    #[test]
    fn otlp_declares_severity_and_attributes() {
        let body = otlp_body(&[line("fatal", Level::Error)]);
        let record = &body["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
        assert_eq!(record["severityNumber"], 17);
        assert_eq!(record["severityText"], "ERROR");
        assert_eq!(record["body"]["stringValue"], "fatal");
        let attributes = record["attributes"].to_string();
        assert!(attributes.contains("hushlog.rule"), "{attributes}");
        assert!(attributes.contains("cargo.error"), "{attributes}");
    }

    #[test]
    fn an_anomaly_reaches_loki_otlp_and_the_webhook() {
        let anomaly = silence();
        let loki = loki_body(&[Job::Anomaly(anomaly)]).to_string();
        assert!(loki.contains("anomaly"), "{loki}");
        assert!(
            loki.contains("no lines"),
            "the message must be carried: {loki}"
        );

        let otlp = otlp_body(&[Job::Anomaly(anomaly)]);
        let record = &otlp["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
        assert_eq!(record["severityText"], "WARN");
        assert!(
            record["attributes"].to_string().contains("silence"),
            "{record}"
        );

        let hook = webhook_body(&anomaly);
        assert_eq!(hook["type"], "anomaly");
        assert_eq!(hook["schema_version"], "1");
        assert_eq!(hook["kind"], "silence");
        assert_eq!(hook["gap_secs"], 130.0);
        assert!(hook["message"].as_str().is_some_and(|m| !m.is_empty()));
    }
}
