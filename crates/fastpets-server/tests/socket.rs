//! Integration tests over real sockets on an ephemeral port (plan 04,
//! task 3). Every test asserts the ≤4096-byte response-line cap via
//! [`parse_response`].

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use fastpets_protocol::{
    EventKind, LogAppendOutcome, LogsAppendParams, PetInfo, ReactOutcome, Reaction, SayOutcome,
    SessionCounts, SessionStatus, SessionsOutcome, SessionsParams, StateInfo, StatusInfo,
};
use fastpets_server::{EventLog, PetBackend, ServerConfig, ServerHandle, start, start_with_clock};
use serde_json::Value;

/// 43 chars of `[A-Za-z0-9]` — a valid configured token.
const TOKEN: &str = "token01234567890123456789012345678901234567";

/// Serialize the whole socket suite. Running hundreds of loopback
/// bind/connect/close cycles in parallel triggers macOS kernel-level
/// TIME_WAIT port collisions: an accepted connection never sees the
/// client's already-written bytes, the handler hits the idle-read
/// timeout, and the client reads an empty response (diagnosed with
/// server-side instrumentation, 2026-11-02). One-at-a-time is plenty
/// fast (~1 s total) and keeps the suite deterministic.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    match SERIAL.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

// ---------------------------------------------------------------- helpers

/// DummyBackend plus a shared [`EventLog`]: `events.subscribe` works, and
/// the test holds the same log to push events into.
struct DummyBackend {
    events: Arc<EventLog>,
    /// Every `logs.append` this backend received (plan-12 tests).
    appended: Mutex<Vec<LogsAppendParams>>,
}

impl DummyBackend {
    fn new() -> Self {
        Self {
            events: Arc::new(EventLog::new()),
            appended: Mutex::new(Vec::new()),
        }
    }
}

impl Default for DummyBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl PetBackend for DummyBackend {
    fn react(&self, reaction: Reaction) -> ReactOutcome {
        ReactOutcome {
            shown: true,
            reaction,
        }
    }

    fn say(&self, _message: &str, reaction: Option<Reaction>) -> SayOutcome {
        // Always stuffs a reaction to prove the server strips it when the
        // request did not supply one.
        SayOutcome {
            shown: true,
            reaction: reaction.or(Some(Reaction::Idle)),
        }
    }

    fn status(&self) -> StatusInfo {
        StatusInfo {
            pet: PetInfo {
                id: "dummy".to_owned(),
                display_name: "Dummy".to_owned(),
                builtin: false,
            },
            state: StateInfo {
                reaction: Reaction::Idle,
                label: Some("test".to_owned()),
            },
            visible: true,
            sessions: None,
        }
    }

    fn sessions(&self, params: SessionsParams) -> SessionsOutcome {
        SessionsOutcome {
            shown: true,
            reaction: Reaction::Idle,
            counts: SessionCounts {
                providers: 1,
                idle: u32::try_from(params.sessions.len()).unwrap_or(u32::MAX),
                ..SessionCounts::default()
            },
        }
    }

    fn events(
        &self,
        cursor: Option<u64>,
    ) -> (fastpets_protocol::EventsAck, fastpets_server::EventReader) {
        (
            fastpets_protocol::EventsAck {
                cursor: self.events.cursor(),
            },
            self.events.reader(cursor),
        )
    }

    fn logs_append(&self, params: LogsAppendParams) -> std::io::Result<LogAppendOutcome> {
        let stored = u16::try_from(params.entries.len()).unwrap_or(u16::MAX);
        self.appended.lock().unwrap().push(params);
        Ok(LogAppendOutcome { stored })
    }
}

fn spawn_server() -> (ServerHandle, u16) {
    let handle = start(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        Arc::new(DummyBackend::new()),
        ServerConfig::new(TOKEN.to_owned()),
    )
    .expect("server starts on an ephemeral port");
    let port = handle.local_addr().port();
    assert_ne!(port, 0, "ephemeral port expected");
    (handle, port)
}

fn request_line(id: &str, method: &str, params: &str) -> String {
    format!(
        r#"{{"id":"{id}","protocol":"fastpets-remote","version":1,"token":"{TOKEN}","method":"{method}","params":{params}}}"#
    )
}

/// Connect, send `payload` (newline appended), read until the response
/// line or EOF. Returns the raw bytes read (empty → closed without a
/// response). The client half-closes its write side after sending: the
/// protocol is one-request-per-connection, and the half-close keeps the
/// kernel from holding the client→server direction open (which, under
/// rapid suite churn on macOS loopback, produced lost-write flakes).
fn roundtrip(port: u16, payload: &str) -> String {
    let mut stream = connect(port);
    stream
        .write_all(payload.as_bytes())
        .and_then(|()| stream.write_all(b"\n"))
        .and_then(|()| stream.flush())
        .and_then(|()| stream.shutdown(std::net::Shutdown::Write))
        .expect("write request");
    read_all(&mut stream)
}

fn connect(port: u16) -> TcpStream {
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set read timeout");
    stream
}

fn read_all(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.contains(&b'\n') || buf.len() > 8192 {
                    break;
                }
            }
            // Reset/pipe errors after the response arrived are a normal
            // artifact of server-side close: keep whatever was read.
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
                ) =>
            {
                break;
            }
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                panic!("timed out waiting for the server to respond/close");
            }
            Err(err) => panic!("read error: {err}"),
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Assert the ≤4096-byte line cap and parse the first line as JSON.
fn parse_response(raw: &str) -> Value {
    let line = raw.split('\n').next().unwrap_or("");
    assert!(
        line.len() <= fastpets_protocol::MAX_LINE_BYTES,
        "response line exceeds the cap: {} bytes: {line}",
        line.len()
    );
    serde_json::from_str(line).unwrap_or_else(|err| panic!("response not JSON ({err}): {line}"))
}

fn expect_error(raw: &str, id: Value, code: &str) {
    let value = parse_response(raw);
    assert_eq!(value["id"], id, "id echo: {value}");
    assert_eq!(value["ok"], false, "expected error: {value}");
    assert_eq!(value["error"]["code"], code, "error code: {value}");
    assert!(
        !value["error"]["message"].as_str().unwrap().is_empty(),
        "error message present: {value}"
    );
}

// ------------------------------------------------------------ happy paths

#[test]
fn status_happy_path_shape_and_id_echo() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    let value = parse_response(&roundtrip(port, &request_line("abc-1", "status", "{}")));
    assert_eq!(value["id"], "abc-1");
    assert_eq!(value["ok"], true);
    assert!(value.get("error").is_none());
    let result = &value["result"];
    assert_eq!(result["appRunning"], true);
    assert_eq!(result["protocolVersion"], 1);
    assert_eq!(result["pet"]["id"], "dummy");
    assert_eq!(result["pet"]["displayName"], "Dummy");
    assert_eq!(result["pet"]["builtin"], false);
    assert_eq!(result["state"]["reaction"], "idle");
    assert_eq!(result["state"]["label"], "test");
    assert_eq!(result["visible"], true);
    // `params` absent is also fine.
    let value = parse_response(&roundtrip(
        port,
        &request_line("abc-2", "status", "{}").replace(r#","params":{}"#, ""),
    ));
    assert_eq!(value["id"], "abc-2");
    assert_eq!(value["ok"], true);
    handle.shutdown();
}

#[test]
fn react_happy_path() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    let value = parse_response(&roundtrip(
        port,
        &request_line("r-1", "pet.react", r#"{"reaction":"working"}"#),
    ));
    assert_eq!(value["id"], "r-1");
    assert_eq!(value["ok"], true);
    assert_eq!(value["result"]["shown"], true);
    assert_eq!(value["result"]["reaction"], "working");
    handle.shutdown();
}

#[test]
fn say_happy_path_with_and_without_reaction() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    // With a reaction → present in the result.
    let value = parse_response(&roundtrip(
        port,
        &request_line(
            "s-1",
            "pet.say",
            r#"{"message":"deploy finished!","reaction":"waiting"}"#,
        ),
    ));
    assert_eq!(value["id"], "s-1");
    assert_eq!(value["result"]["shown"], true);
    assert_eq!(value["result"]["reaction"], "waiting");
    // Without a reaction → field omitted entirely (server strips whatever
    // the backend stuffed in).
    let value = parse_response(&roundtrip(
        port,
        &request_line("s-2", "pet.say", r#"{"message":"plain words"}"#),
    ));
    assert_eq!(value["id"], "s-2");
    assert_eq!(value["result"]["shown"], true);
    assert!(
        value["result"].get("reaction").is_none(),
        "reaction must be omitted: {value}"
    );
    handle.shutdown();
}

// ------------------------------------------------------------- rejections

#[test]
fn garbage_line_is_invalid_request_with_null_id() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    for garbage in ["not json at all", "{", r#"{"id":"x""#, ""] {
        expect_error(&roundtrip(port, garbage), Value::Null, "invalid_request");
    }
    handle.shutdown();
}

#[test]
fn wrong_protocol_string_is_invalid_request_with_id_echo() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    let line = request_line("p-1", "status", "{}").replace("fastpets-remote", "openpets-ipc");
    expect_error(
        &roundtrip(port, &line),
        Value::from("p-1"),
        "invalid_request",
    );
    handle.shutdown();
}

#[test]
fn wrong_version_is_invalid_version() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    let line = request_line("v-1", "status", "{}").replace(r#""version":1"#, r#""version":2"#);
    expect_error(
        &roundtrip(port, &line),
        Value::from("v-1"),
        "invalid_version",
    );
    handle.shutdown();
}

#[test]
fn unknown_method_is_unknown_method() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    expect_error(
        &roundtrip(port, &request_line("m-1", "pet.dance", "{}")),
        Value::from("m-1"),
        "unknown_method",
    );
    handle.shutdown();
}

#[test]
fn bad_reaction_is_invalid_params() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    for params in [r#"{"reaction":"dance"}"#, r#"{"reaction":"Working"}"#] {
        expect_error(
            &roundtrip(port, &request_line("rr-1", "pet.react", params)),
            Value::from("rr-1"),
            "invalid_params",
        );
    }
    handle.shutdown();
}

#[test]
fn unknown_param_key_is_invalid_params() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    expect_error(
        &roundtrip(
            port,
            &request_line(
                "up-1",
                "pet.say",
                r#"{"message":"hi","reactoin":"working"}"#,
            ),
        ),
        Value::from("up-1"),
        "invalid_params",
    );
    expect_error(
        &roundtrip(port, &request_line("up-2", "status", r#"{"foo":1}"#)),
        Value::from("up-2"),
        "invalid_params",
    );
    handle.shutdown();
}

#[test]
fn message_control_chars_are_invalid_params() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    // JSON-escaped control chars: the line parses as JSON, the decoded
    // string contains a control character → invalid_params.
    for params in [
        r#"{"message":"a\u0000b"}"#,
        r#"{"message":"a\u001fb"}"#,
        r#"{"message":"a\u007fb"}"#,
        r#"{"message":"tab\there"}"#,
    ] {
        expect_error(
            &roundtrip(port, &request_line("cc-1", "pet.say", params)),
            Value::from("cc-1"),
            "invalid_params",
        );
    }
    handle.shutdown();
}

#[test]
fn message_char_vs_byte_length_boundaries() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    let emoji = "😀"; // 1 char, 4 UTF-8 bytes
    // 160 chars = 640 bytes: at both caps, allowed.
    let params = format!(r#"{{"message":"{}"}}"#, emoji.repeat(160));
    let value = parse_response(&roundtrip(port, &request_line("len-1", "pet.say", &params)));
    assert_eq!(value["ok"], true, "160×4-byte chars must pass: {value}");
    // 161 chars (644 bytes): rejected.
    let params = format!(r#"{{"message":"{}"}}"#, emoji.repeat(161));
    expect_error(
        &roundtrip(port, &request_line("len-2", "pet.say", &params)),
        Value::from("len-2"),
        "invalid_params",
    );
    handle.shutdown();
}

#[test]
fn oversized_line_is_invalid_request() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    let payload = "A".repeat(5000);
    expect_error(&roundtrip(port, &payload), Value::Null, "invalid_request");
    handle.shutdown();
}

#[test]
fn malformed_id_echoed_verbatim_or_null() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    // 5000-char id: echoed verbatim, but the response must stay ≤4096 →
    // echo dropped to null by the response builder.
    let giant = "x".repeat(5000);
    let line = format!(
        r#"{{"id":"{giant}","protocol":"fastpets-remote","version":1,"token":"x","method":"status"}}"#
    );
    let raw = roundtrip(port, &line);
    let value = parse_response(&raw);
    assert_eq!(value["error"]["code"], "invalid_request");
    assert_eq!(value["id"], Value::Null, "giant echo dropped: {raw:.80}");
    // Non-string id → invalid_request with null echo.
    let line = request_line("n-1", "status", "{}").replace(r#""id":"n-1""#, r#""id":42"#);
    expect_error(&roundtrip(port, &line), Value::Null, "invalid_request");
    handle.shutdown();
}

// ---------------------------------------------------------- auth + budget

#[test]
fn wrong_token_is_unauthorized_and_burns_rate_budget() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    let bad = "X".repeat(43); // valid shape, wrong value
    let line = |id: &str, token: &str| {
        format!(
            r#"{{"id":"{id}","protocol":"fastpets-remote","version":1,"token":"{token}","method":"status","params":{{}}}}"#
        )
    };
    // Exhaust the 60-request budget with bad tokens (each unauthorized,
    // each consuming budget).
    for i in 0..60 {
        expect_error(
            &roundtrip(port, &line(&format!("bad-{i}"), &bad)),
            Value::from(format!("bad-{i}")),
            "unauthorized",
        );
    }
    // Budget is spent: even the GOOD token is now rate-limited.
    expect_error(
        &roundtrip(port, &line("good-1", TOKEN)),
        Value::from("good-1"),
        "rate_limited",
    );
    handle.shutdown();
}

// ------------------------------------------------------------ rate limits

#[test]
fn sixty_one_rapid_requests_then_window_recovery_with_injected_clock() {
    let _serial = serial();
    let now = Arc::new(AtomicU64::new(1_000_000));
    let clock = {
        let now = now.clone();
        Arc::new(move || now.load(Ordering::SeqCst))
    };
    let handle = start_with_clock(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        Arc::new(DummyBackend::new()),
        ServerConfig::new(TOKEN.to_owned()),
        Box::new(move || clock()),
    )
    .unwrap();
    let port = handle.local_addr().port();

    for i in 0..60 {
        let value = parse_response(&roundtrip(
            port,
            &request_line(&format!("q-{i}"), "status", "{}"),
        ));
        assert_eq!(value["ok"], true, "request {i} should pass: {value}");
    }
    // 61st inside the window → rate_limited (id still echoed).
    expect_error(
        &roundtrip(port, &request_line("q-61", "status", "{}")),
        Value::from("q-61"),
        "rate_limited",
    );
    // Slide the window 61 s forward: budget restored.
    now.fetch_add(61_000, Ordering::SeqCst);
    let value = parse_response(&roundtrip(port, &request_line("q-62", "status", "{}")));
    assert_eq!(value["ok"], true, "window must recover: {value}");
    handle.shutdown();
}

// --------------------------------------------------------- service logs

/// A `logs.append` request line with the given params.
fn logs_line(id: &str, params: &str) -> String {
    request_line(id, "logs.append", params)
}

#[test]
fn logs_append_happy_path_stores_the_batch() {
    let _serial = serial();
    let dummy = Arc::new(DummyBackend::new());
    let backend: Arc<dyn PetBackend> = dummy.clone();
    let handle = start(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        backend,
        ServerConfig::new(TOKEN.to_owned()),
    )
    .unwrap();
    let port = handle.local_addr().port();
    let value = parse_response(&roundtrip(
        port,
        &logs_line(
            "l-1",
            r#"{"service":"agterm","entries":[{"level":"error","message":"boom\n    at main.rs:42"},{"level":"info","message":"started","ts":1765015872345}]}"#,
        ),
    ));
    assert_eq!(value["id"], "l-1");
    assert_eq!(value["ok"], true);
    assert_eq!(value["result"]["stored"], 2);
    // The backend received the parsed batch: the multi-line message is
    // one entry, the second entry keeps its ts.
    let appended = dummy.appended.lock().unwrap();
    assert_eq!(appended.len(), 1);
    assert_eq!(appended[0].service, "agterm");
    assert_eq!(appended[0].entries[0].message, "boom\n    at main.rs:42");
    assert_eq!(appended[0].entries[1].ts, Some(1_765_015_872_345));
    handle.shutdown();
}

#[test]
fn logs_append_rejections_answer_invalid_params() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    let good = r#"{"level":"info","message":"x"}"#;
    for (index, bad) in [
        // container + keys
        "{}",
        r#"{"service":"a"}"#,
        r#"{"service":"a","entries":[],"extra":1}"#,
        // service id shape
        r#"{"service":"a/b","entries":[{"level":"info","message":"x"}]}"#,
        r#"{"service":".hidden","entries":[{"level":"info","message":"x"}]}"#,
        // entries
        r#"{"service":"a","entries":[]}"#,
        r#"{"service":"a","entries":[{"level":"fatal","message":"x"}]}"#,
        r#"{"service":"a","entries":[{"level":"info","message":""}]}"#,
        r#"{"service":"a","entries":[{"level":"info","message":"a\u0001b"}]}"#,
        r#"{"service":"a","entries":[{"level":"info","message":"x","ts":-1}]}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("bad-{index}");
        expect_error(
            &roundtrip(port, &logs_line(&id, bad)),
            Value::from(id.as_str()),
            "invalid_params",
        );
    }
    // The backend stored nothing from the rejected requests.
    // (`\n` and `\t` in a message are legal — the control-char rejection
    // is about every other control character.)
    let value = parse_response(&roundtrip(
        port,
        &logs_line("l-ok", &format!(r#"{{"service":"a","entries":[{good}]}}"#)),
    ));
    assert_eq!(value["ok"], true, "a valid batch passes: {value}");
    handle.shutdown();
}

#[test]
fn logs_append_needs_the_token_and_burns_the_log_budget_only() {
    let _serial = serial();
    let now = Arc::new(AtomicU64::new(1_000_000));
    let clock = {
        let now = now.clone();
        Arc::new(move || now.load(Ordering::SeqCst))
    };
    let handle = start_with_clock(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        Arc::new(DummyBackend::new()),
        ServerConfig::new(TOKEN.to_owned()),
        Box::new(move || clock()),
    )
    .unwrap();
    let port = handle.local_addr().port();
    let batch = r#"{"service":"a","entries":[{"level":"info","message":"x"}]}"#;
    // A wrong token is rejected before dispatch.
    let wrong =
        logs_line("l-auth", batch).replace(TOKEN, "token01234567890123456789012345678901234568");
    expect_error(
        &roundtrip(port, &wrong),
        Value::from("l-auth"),
        "unauthorized",
    );
    // Well past the plan-04 budget of 60: the log bucket (600) allows all.
    for i in 0..70 {
        let value = parse_response(&roundtrip(port, &logs_line(&format!("l-{i}"), batch)));
        assert_eq!(value["ok"], true, "log request {i} should pass: {value}");
    }
    // The pet methods still have their own budget: the 70 log requests
    // did not touch it.
    let value = parse_response(&roundtrip(port, &request_line("q-1", "status", "{}")));
    assert_eq!(value["ok"], true, "the standard budget is intact: {value}");
    handle.shutdown();
}

#[test]
fn log_budget_limit_and_recovery_with_injected_clock() {
    let _serial = serial();
    let now = Arc::new(AtomicU64::new(1_000_000));
    let clock = {
        let now = now.clone();
        Arc::new(move || now.load(Ordering::SeqCst))
    };
    let mut config = ServerConfig::new(TOKEN.to_owned());
    config.log_rate_max = 3;
    config.log_rate_window_ms = 10_000;
    let handle = start_with_clock(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        Arc::new(DummyBackend::new()),
        config,
        Box::new(move || clock()),
    )
    .unwrap();
    let port = handle.local_addr().port();
    let batch = r#"{"service":"a","entries":[{"level":"info","message":"x"}]}"#;
    for i in 0..3 {
        let value = parse_response(&roundtrip(port, &logs_line(&format!("l-{i}"), batch)));
        assert_eq!(value["ok"], true, "log request {i}: {value}");
    }
    expect_error(
        &roundtrip(port, &logs_line("l-4", batch)),
        Value::from("l-4"),
        "rate_limited",
    );
    // Still limited inside the window.
    now.fetch_add(5_000, Ordering::SeqCst);
    expect_error(
        &roundtrip(port, &logs_line("l-5", batch)),
        Value::from("l-5"),
        "rate_limited",
    );
    // The standard bucket is untouched by the log burst.
    let value = parse_response(&roundtrip(port, &request_line("q-1", "status", "{}")));
    assert_eq!(value["ok"], true, "status must pass: {value}");
    // Past the log window: recovered.
    now.fetch_add(5_001, Ordering::SeqCst);
    let value = parse_response(&roundtrip(port, &logs_line("l-6", batch)));
    assert_eq!(value["ok"], true, "the log window must recover: {value}");
    handle.shutdown();
}

// ------------------------------------------------------------ concurrency

/// Backend whose `react` blocks until released (counting entries), to pin
/// 16 handlers in flight.
struct BlockingBackend {
    dummy: DummyBackend,
    entered: AtomicUsize,
    release: Mutex<bool>,
    released: Condvar,
}

impl PetBackend for BlockingBackend {
    fn react(&self, reaction: Reaction) -> ReactOutcome {
        self.entered.fetch_add(1, Ordering::SeqCst);
        let mut guard = self.release.lock().unwrap();
        while !*guard {
            guard = self.released.wait(guard).unwrap();
        }
        ReactOutcome {
            shown: true,
            reaction,
        }
    }

    fn say(&self, _message: &str, reaction: Option<Reaction>) -> SayOutcome {
        SayOutcome {
            shown: true,
            reaction,
        }
    }

    fn status(&self) -> StatusInfo {
        self.dummy.status()
    }

    fn sessions(&self, params: SessionsParams) -> SessionsOutcome {
        self.dummy.sessions(params)
    }

    fn events(
        &self,
        cursor: Option<u64>,
    ) -> (fastpets_protocol::EventsAck, fastpets_server::EventReader) {
        self.dummy.events(cursor)
    }

    fn logs_append(&self, params: LogsAppendParams) -> std::io::Result<LogAppendOutcome> {
        self.dummy.logs_append(params)
    }
}

#[test]
fn twenty_concurrent_connections_sixteen_served_four_dropped() {
    let backend = Arc::new(BlockingBackend {
        dummy: DummyBackend::new(),
        entered: AtomicUsize::new(0),
        release: Mutex::new(false),
        released: Condvar::new(),
    });
    let handle = start(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        backend.clone(),
        ServerConfig::new(TOKEN.to_owned()),
    )
    .unwrap();
    let port = handle.local_addr().port();

    // Open 20 connections and send a react request on each.
    let mut streams: Vec<TcpStream> = Vec::new();
    for i in 0..20 {
        let mut stream = connect(port);
        stream
            .write_all(
                request_line(&format!("c-{i}"), "pet.react", r#"{"reaction":"thinking"}"#)
                    .as_bytes(),
            )
            .and_then(|()| stream.write_all(b"\n"))
            .and_then(|()| stream.flush())
            .expect("write");
        streams.push(stream);
    }

    // Classify each connection: dropped (EOF, no response) vs blocked
    // (still waiting). Loop with a short client read timeout until all
    // are classified or the overall deadline hits.
    let started = Instant::now();
    let mut blocked: Vec<usize> = Vec::new();
    let mut dropped: Vec<usize> = Vec::new();
    while blocked.len() + dropped.len() < 20 && started.elapsed() < Duration::from_secs(5) {
        for (i, stream) in streams.iter_mut().enumerate() {
            if blocked.contains(&i) || dropped.contains(&i) {
                continue;
            }
            // After an RST, macOS set_readTimeout calls fail with EINVAL;
            // a dead socket is classified by the read itself.
            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
            let mut probe = [0u8; 1];
            match stream.read(&mut probe) {
                Ok(0) => dropped.push(i), // closed with no response → cap drop
                Ok(_) => panic!("unexpected early response"),
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
                    ) =>
                {
                    dropped.push(i) // reset without a response → cap drop
                }
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if backend.entered.load(Ordering::SeqCst) >= 16 {
                        blocked.push(i); // handler parked inside the backend
                    }
                }
                Err(err) => panic!("read error: {err}"),
            }
        }
    }
    assert_eq!(
        backend.entered.load(Ordering::SeqCst),
        16,
        "exactly 16 handlers should be in flight"
    );
    assert_eq!(dropped.len(), 4, "4 connections over the cap: {dropped:?}");
    assert_eq!(blocked.len(), 16);

    // Release the backend: the 16 blocked handlers respond.
    *backend.release.lock().unwrap() = true;
    backend.released.notify_all();
    let mut served = 0;
    for i in &blocked {
        let stream = &mut streams[*i];
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let raw = read_all(stream);
        let value = parse_response(&raw);
        assert_eq!(value["ok"], true, "blocked handler {i}: {value}");
        assert_eq!(value["result"]["reaction"], "thinking");
        served += 1;
    }
    assert_eq!(served, 16);
    handle.shutdown();
}

// ------------------------------------------------------------- framing

#[test]
fn bytes_after_the_newline_are_ignored() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    let mut stream = connect(port);
    stream
        .write_all(request_line("x-1", "status", "{}").as_bytes())
        .and_then(|()| stream.write_all(b"\nGARBAGE-BYTES-NO-NEWLINE"))
        .and_then(|()| stream.flush())
        .unwrap();
    let value = parse_response(&read_all(&mut stream));
    assert_eq!(value["id"], "x-1");
    assert_eq!(value["ok"], true);
    handle.shutdown();
}

#[test]
fn two_lines_in_one_write_only_the_first_is_processed() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    let payload = format!(
        "{}\n{}\n",
        request_line("first-1", "status", "{}"),
        request_line("second-2", "status", "{}")
    );
    let mut stream = connect(port);
    stream
        .write_all(payload.as_bytes())
        .and_then(|()| stream.flush())
        .unwrap();
    let raw = read_all(&mut stream);
    // Exactly one response line, for the first request only, then close.
    let value = parse_response(&raw);
    assert_eq!(value["id"], "first-1");
    assert_eq!(value["ok"], true);
    assert_eq!(raw.matches('\n').count(), 1, "single response line: {raw}");
    handle.shutdown();
}

// ------------------------------------------------------------- timeouts

#[test]
fn slow_loris_partial_line_is_closed_at_short_read_timeout() {
    let _serial = serial();
    let handle = start(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        Arc::new(DummyBackend::new()),
        ServerConfig {
            read_timeout_ms: 200,
            ..ServerConfig::new(TOKEN.to_owned())
        },
    )
    .unwrap();
    let port = handle.local_addr().port();
    let mut stream = connect(port);
    stream
        .write_all(b"{\"id\":\"slow\"")
        .and_then(|()| stream.flush())
        .unwrap();
    let started = Instant::now();
    let raw = read_all(&mut stream);
    assert!(raw.is_empty(), "no response for a partial line: {raw}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "closed promptly, took {:?}",
        started.elapsed()
    );
    handle.shutdown();
}

#[test]
fn trickling_connection_is_closed_at_absolute_deadline() {
    let _serial = serial();
    // Reads keep succeeding well within the 5 s idle timeout, but the
    // 400 ms absolute deadline must still close the connection (no
    // response ever written).
    let handle = start(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        Arc::new(DummyBackend::new()),
        ServerConfig {
            read_timeout_ms: 5_000,
            deadline_ms: 400,
            ..ServerConfig::new(TOKEN.to_owned())
        },
    )
    .unwrap();
    let port = handle.local_addr().port();
    let mut stream = connect(port);
    let started = Instant::now();
    let mut closed = false;
    while started.elapsed() < Duration::from_secs(3) {
        // Trickle one more byte; a write error means the peer closed.
        if stream.write_all(b"x").is_err() {
            closed = true;
            break;
        }
        // (set_read_timeout may EINVAL on an already-reset socket on
        // macOS; the read error classifies it instead.)
        let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
        let mut probe = [0u8; 16];
        match stream.read(&mut probe) {
            Ok(0) => {
                closed = true;
                break;
            }
            Ok(n) => panic!(
                "unexpected response: {:?}",
                String::from_utf8_lossy(&probe[..n])
            ),
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(err) if matches!(err.kind(), ErrorKind::ConnectionReset) => {
                closed = true;
                break;
            }
            Err(err) => panic!("read error: {err}"),
        }
        thread::sleep(Duration::from_millis(50));
    }
    let elapsed = started.elapsed();
    assert!(closed, "server should close the trickling connection");
    assert!(
        elapsed < Duration::from_secs(2),
        "the 400 ms deadline should close long before the 5 s idle timeout, took {elapsed:?}"
    );
    handle.shutdown();
}

// ------------------------------------------------------------- lifecycle

#[test]
fn shutdown_stops_the_accept_loop_and_frees_the_port() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    // Sanity: the server answers.
    let value = parse_response(&roundtrip(port, &request_line("sd-1", "status", "{}")));
    assert_eq!(value["ok"], true);

    let addr = handle.local_addr();
    handle.shutdown();
    // Connection now refused…
    if TcpStream::connect(addr).is_ok() {
        panic!("accept loop should be stopped");
    }
    // …and the exact same address can be rebound immediately.
    let handle = start(
        addr,
        Arc::new(DummyBackend::new()),
        ServerConfig::new(TOKEN.to_owned()),
    )
    .expect("port should be free after shutdown");
    let value = parse_response(&roundtrip(
        handle.local_addr().port(),
        &request_line("sd-2", "status", "{}"),
    ));
    assert_eq!(value["ok"], true);
    handle.shutdown();
}

#[test]
fn shutdown_wakes_the_blocked_accept_loop_within_two_seconds() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    // One request first; afterwards the accept thread is parked in the
    // blocking accept() — with no poll loop, the shutdown flag alone
    // would never be seen until a connection arrives.
    let value = parse_response(&roundtrip(port, &request_line("wake-1", "status", "{}")));
    assert_eq!(value["ok"], true);

    // shutdown() joins the accept thread, so it returning promptly proves
    // the dummy-connect wake unblocked the parked accept and the thread
    // finished (no handler was spawned for the dummy connection, the
    // loop exits on the flag).
    let started = Instant::now();
    handle.shutdown();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown must wake the blocked accept and join promptly, took {elapsed:?}"
    );
    // The accept thread — and with it the listener — is gone, so the
    // port must be closed again.
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_err(),
        "listener must be closed after shutdown"
    );
}

// --------------------------------------------------------- sessions.report

/// A stateful backend exercising the plan-10 rules the server needs to
/// observe: per-provider replace, mood aggregation, counts over all
/// providers, and the additive `status.sessions` field. Rows are flat
/// (provider, id, status) so an emptied store counts zero providers —
/// the same shape the real state machine keeps.
struct SessionsBackend {
    pet: PetInfo,
    store: Mutex<SessionStore>,
    events: Arc<EventLog>,
}

struct SessionStore {
    /// False until the first report (legacy mode: `status` omits the
    /// sessions field).
    reported: bool,
    rows: Vec<(String, String, SessionStatus)>,
}

fn tally(rows: &[(String, String, SessionStatus)]) -> SessionCounts {
    let mut counts = SessionCounts::default();
    let mut providers: Vec<&str> = Vec::new();
    for (provider, _, status) in rows {
        if !providers.contains(&provider.as_str()) {
            providers.push(provider.as_str());
        }
        match status {
            SessionStatus::Running => counts.running += 1,
            SessionStatus::Blocked => counts.blocked += 1,
            SessionStatus::Completed => counts.completed += 1,
            SessionStatus::Idle => counts.idle += 1,
        }
    }
    counts.providers = u32::try_from(providers.len()).unwrap_or(u32::MAX);
    counts
}

fn mood(counts: &SessionCounts) -> Reaction {
    if counts.blocked > 0 {
        Reaction::Waiting
    } else if counts.running > 0 {
        Reaction::Working
    } else {
        Reaction::Idle
    }
}

impl SessionsBackend {
    fn new() -> Self {
        Self {
            pet: PetInfo {
                id: "dummy".to_owned(),
                display_name: "Dummy".to_owned(),
                builtin: false,
            },
            store: Mutex::new(SessionStore {
                reported: false,
                rows: Vec::new(),
            }),
            events: Arc::new(EventLog::new()),
        }
    }
}

impl PetBackend for SessionsBackend {
    fn react(&self, reaction: Reaction) -> ReactOutcome {
        ReactOutcome {
            shown: true,
            reaction,
        }
    }

    fn say(&self, _message: &str, reaction: Option<Reaction>) -> SayOutcome {
        SayOutcome {
            shown: true,
            reaction,
        }
    }

    fn sessions(&self, params: SessionsParams) -> SessionsOutcome {
        let mut store = self.store.lock().unwrap();
        store.reported = true;
        store
            .rows
            .retain(|(provider, _, _)| *provider != params.provider);
        store.rows.extend(
            params
                .sessions
                .iter()
                .map(|wire| (params.provider.clone(), wire.id.clone(), wire.status)),
        );
        let counts = tally(&store.rows);
        SessionsOutcome {
            shown: true,
            reaction: mood(&counts),
            counts,
        }
    }

    fn status(&self) -> StatusInfo {
        let store = self.store.lock().unwrap();
        let sessions = store.reported.then(|| tally(&store.rows));
        StatusInfo {
            pet: PetInfo {
                id: self.pet.id.clone(),
                display_name: self.pet.display_name.clone(),
                builtin: self.pet.builtin,
            },
            state: StateInfo {
                reaction: sessions.as_ref().map_or(Reaction::Idle, mood),
                label: None,
            },
            visible: true,
            sessions,
        }
    }

    fn events(
        &self,
        cursor: Option<u64>,
    ) -> (fastpets_protocol::EventsAck, fastpets_server::EventReader) {
        (
            fastpets_protocol::EventsAck {
                cursor: self.events.cursor(),
            },
            self.events.reader(cursor),
        )
    }

    fn logs_append(&self, params: LogsAppendParams) -> std::io::Result<LogAppendOutcome> {
        Ok(LogAppendOutcome {
            stored: u16::try_from(params.entries.len()).unwrap_or(u16::MAX),
        })
    }
}

fn spawn_sessions_server() -> (ServerHandle, u16) {
    let handle = start(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        Arc::new(SessionsBackend::new()),
        ServerConfig::new(TOKEN.to_owned()),
    )
    .expect("server starts on an ephemeral port");
    let port = handle.local_addr().port();
    (handle, port)
}

fn sessions_params(provider: &str, sessions: &[(&str, SessionStatus)]) -> String {
    let rows: Vec<String> = sessions
        .iter()
        .map(|(id, status)| format!(r#"{{"id":"{id}","status":"{}"}}"#, status.as_str()))
        .collect();
    format!(
        r#"{{"provider":"{provider}","sessions":[{}]}}"#,
        rows.join(",")
    )
}

#[test]
fn sessions_report_happy_path_and_status_extension() {
    let _serial = serial();
    let (handle, port) = spawn_sessions_server();

    // Before any report: `status` carries NO sessions field (legacy).
    let value = parse_response(&roundtrip(port, &request_line("sr-0", "status", "{}")));
    assert_eq!(value["ok"], true);
    assert!(
        value["result"].get("sessions").is_none(),
        "legacy status omits sessions: {value}"
    );

    // One running + one blocked → waiting, counts over the provider.
    let value = parse_response(&roundtrip(
        port,
        &request_line(
            "sr-1",
            "sessions.report",
            &sessions_params(
                "agterm",
                &[
                    ("s1", SessionStatus::Running),
                    ("s2", SessionStatus::Blocked),
                ],
            ),
        ),
    ));
    assert_eq!(value["id"], "sr-1");
    assert_eq!(value["ok"], true);
    assert_eq!(value["result"]["shown"], true);
    assert_eq!(value["result"]["reaction"], "waiting");
    assert_eq!(
        value["result"]["counts"],
        serde_json::json!({"providers":1,"running":1,"blocked":1,"completed":0,"idle":0})
    );

    // `status` now reports the sessions counts (additive field).
    let value = parse_response(&roundtrip(port, &request_line("sr-2", "status", "{}")));
    assert_eq!(
        value["result"]["sessions"],
        serde_json::json!({"providers":1,"running":1,"blocked":1,"completed":0,"idle":0})
    );
    assert_eq!(value["result"]["state"]["reaction"], "waiting");
    handle.shutdown();
}

#[test]
fn sessions_report_provider_isolation() {
    let _serial = serial();
    let (handle, port) = spawn_sessions_server();
    let report = |id: &str, provider: &str, sessions: &[(&str, SessionStatus)]| {
        parse_response(&roundtrip(
            port,
            &request_line(id, "sessions.report", &sessions_params(provider, sessions)),
        ))
    };

    report("pi-1", "agterm", &[("a1", SessionStatus::Running)]);
    report("pi-2", "manual", &[("m1", SessionStatus::Blocked)]);
    let value = report("pi-3", "agterm", &[]); // clear agterm
    // manual's blocked session survives the agterm clear.
    assert_eq!(value["result"]["reaction"], "waiting");
    assert_eq!(value["result"]["counts"]["providers"], 1);
    assert_eq!(value["result"]["counts"]["blocked"], 1);

    let value = report("pi-4", "manual", &[]); // clear manual too
    assert_eq!(value["result"]["reaction"], "idle");
    assert_eq!(value["result"]["counts"]["providers"], 0);

    // status spans ALL providers once both report again.
    report("pi-5", "agterm", &[("a1", SessionStatus::Running)]);
    report("pi-6", "manual", &[("m1", SessionStatus::Running)]);
    let value = parse_response(&roundtrip(port, &request_line("pi-7", "status", "{}")));
    assert_eq!(value["result"]["sessions"]["providers"], 2);
    assert_eq!(value["result"]["sessions"]["running"], 2);
    handle.shutdown();
}

#[test]
fn sessions_report_rejections_mirror_react() {
    let _serial = serial();
    let (handle, port) = spawn_sessions_server();
    for bad in [
        r#"{"provider":"","sessions":[]}"#,
        r#"{"provider":"agterm","sessions":[{"id":"s1","status":"running"},{"id":"s1","status":"idle"}]}"#,
        r#"{"provider":"agterm","sessions":[{"id":"s1","status":"active"}]}"#,
        r#"{"provider":"agterm","sessions":[{"id":"s1","status":"running","name":"secret"}]}"#,
        r#"{"provider":"agterm","sessions":"x"}"#,
        r#"{"provider":"agterm","sessions":[],"extra":1}"#,
    ] {
        expect_error(
            &roundtrip(port, &request_line("sx-1", "sessions.report", bad)),
            Value::from("sx-1"),
            "invalid_params",
        );
    }
    handle.shutdown();
}

// -------------------------------------------------- events.subscribe (plan 11)

/// How many streams fill the concurrency cap (see the permit test below).
const MAX_STREAMS: usize = 16;

/// A stream client over an open `events.subscribe` connection. The
/// client does NOT half-close its write side (a half-close reads as EOF
/// on the server's liveness peek and would end the stream); event lines
/// the ack read happened to pull in alongside the ack are buffered and
/// handed out first.
struct StreamReader {
    stream: TcpStream,
    buffered: std::collections::VecDeque<Value>,
}

impl StreamReader {
    /// The next event line as a parsed bare event object.
    fn next_event(&mut self) -> Value {
        if let Some(event) = self.buffered.pop_front() {
            return event;
        }
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            match self.stream.read(&mut byte) {
                Ok(0) => panic!("stream ended before a full event line"),
                Ok(_) => {
                    buf.push(byte[0]);
                    if byte[0] == b'\n' {
                        let line = String::from_utf8_lossy(&buf).into_owned();
                        return serde_json::from_str(line.trim_end())
                            .unwrap_or_else(|err| panic!("event line not JSON ({err}): {line}"));
                    }
                }
                Err(err) => panic!("read error waiting for an event line: {err}"),
            }
        }
    }

    /// Nothing may arrive within `ms` — the stream stays open and silent.
    fn assert_silent(&mut self, ms: u64) {
        let _ = self
            .stream
            .set_read_timeout(Some(Duration::from_millis(ms)));
        let mut probe = [0u8; 256];
        match self.stream.read(&mut probe) {
            Ok(0) => panic!("stream closed unexpectedly"),
            Ok(n) => panic!(
                "unexpected data: {:?}",
                String::from_utf8_lossy(&probe[..n])
            ),
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(err) => panic!("read error during the silence check: {err}"),
        }
    }
}

/// Open one `events.subscribe` stream: connect, send the request, read
/// the ack line (plus whatever event lines arrived in the same chunk).
fn subscribe_stream(port: u16, params: &str) -> (StreamReader, Value) {
    let mut stream = connect(port);
    stream
        .write_all(request_line("ev-1", "events.subscribe", params).as_bytes())
        .and_then(|()| stream.write_all(b"\n"))
        .and_then(|()| stream.flush())
        .expect("write subscribe");
    let raw = read_all(&mut stream);
    let ack = parse_response(&raw);
    let buffered = raw
        .split('\n')
        .skip(1)
        .filter(|line| !line.is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|err| panic!("buffered event line not JSON ({err}): {line}"))
        })
        .collect();
    (StreamReader { stream, buffered }, ack)
}

/// Start a server with a millisecond-scale stream probe and hand back
/// its event log for pushes.
fn spawn_events_server(probe_ms: u64) -> (ServerHandle, u16, Arc<EventLog>) {
    let backend = Arc::new(DummyBackend::new());
    let log = Arc::clone(&backend.events);
    let handle = start(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        backend,
        ServerConfig {
            stream_probe_ms: probe_ms,
            ..ServerConfig::new(TOKEN.to_owned())
        },
    )
    .expect("server starts on an ephemeral port");
    let port = handle.local_addr().port();
    (handle, port, log)
}

#[test]
fn events_subscribe_ack_arrives_at_once_and_the_connection_stays_open() {
    let _serial = serial();
    let (handle, port, log) = spawn_events_server(200);
    // One event already happened: the ack reports the current cursor…
    log.push(
        EventKind::PetDoubleClick,
        Reaction::Idle,
        Some(SessionCounts::default()),
    );
    let (mut reader, ack) = subscribe_stream(port, "{}");
    assert_eq!(ack["id"], "ev-1");
    assert_eq!(ack["ok"], true);
    assert_eq!(ack["result"]["cursor"], 1);
    // …but a from-now subscriber receives NONE of it, and the stream
    // stays open (no second line, no close) well past the probe cadence.
    reader.assert_silent(400);
    handle.shutdown();
}

#[test]
fn events_stream_pushes_one_bare_line_per_event_to_every_subscriber() {
    let _serial = serial();
    let (handle, port, log) = spawn_events_server(200);
    let (mut first, ack_a) = subscribe_stream(port, "{}");
    let (mut second, ack_b) = subscribe_stream(port, r#"{"cursor":0}"#);
    assert_eq!(ack_a["ok"], true);
    assert_eq!(ack_b["ok"], true);
    assert_eq!(ack_b["result"]["cursor"], 0);

    // One push → both subscribers receive the SAME bare event line.
    log.push(
        EventKind::PetDoubleClick,
        Reaction::Waiting,
        Some(SessionCounts {
            providers: 1,
            running: 1,
            blocked: 1,
            completed: 0,
            idle: 0,
        }),
    );
    let event = first.next_event();
    assert_eq!(event["seq"], 1);
    assert_eq!(event["kind"], "pet.double_click");
    assert_eq!(event["reaction"], "waiting");
    assert_eq!(event["sessions"]["blocked"], 1);
    // The stream line is the bare event object — no envelope keys.
    assert!(event.get("id").is_none(), "no id on a stream line: {event}");
    assert!(event.get("ok").is_none(), "no ok on a stream line: {event}");
    assert_eq!(second.next_event(), event, "broadcast: identical event");

    // Legacy mode: an event without counts omits `sessions` entirely.
    log.push(EventKind::PetDoubleClick, Reaction::Working, None);
    let event = first.next_event();
    assert_eq!(event["seq"], 2);
    assert!(event.get("sessions").is_none(), "legacy event: {event}");
    assert_eq!(second.next_event()["seq"], 2);

    // And then silence again — the stream is still live.
    first.assert_silent(150);
    handle.shutdown();
}

#[test]
fn events_stream_replays_missed_events_for_a_cursor_then_continues_live() {
    let _serial = serial();
    let (handle, port, log) = spawn_events_server(200);
    for reaction in [Reaction::Idle, Reaction::Working] {
        log.push(EventKind::PetDoubleClick, reaction, None);
    }
    // Reconnect with cursor 1 → the ack reports cursor 2 and the missed
    // event (seq 2) replays first…
    let (mut reader, ack) = subscribe_stream(port, r#"{"cursor":1}"#);
    assert_eq!(ack["result"]["cursor"], 2);
    let event = reader.next_event();
    assert_eq!(event["seq"], 2);
    // …then the stream continues live.
    log.push(EventKind::PetDoubleClick, Reaction::Waiting, None);
    assert_eq!(reader.next_event()["seq"], 3);

    // A cursor far ahead of the server (a fastpets restart): ack only,
    // no replay, and the next live event still arrives (seq resync).
    let (mut fresh, ack) = subscribe_stream(port, r#"{"cursor":999999}"#);
    assert_eq!(ack["result"]["cursor"], 3);
    fresh.assert_silent(150);
    log.push(EventKind::PetDoubleClick, Reaction::Idle, None);
    assert_eq!(fresh.next_event()["seq"], 4);
    handle.shutdown();
}

#[test]
fn events_subscribe_params_rejections_answer_invalid_params_and_close() {
    let _serial = serial();
    let (handle, port) = spawn_server();
    for bad in [
        r#"{"cursor":41.5}"#,
        r#"{"cursor":-1}"#,
        r#"{"cursor":"41"}"#,
        r#"{"cursor":true}"#,
        r#"{"cursor":41,"extra":1}"#,
        r#"{"cursr":41}"#,
    ] {
        expect_error(
            &roundtrip(port, &request_line("ev-x", "events.subscribe", bad)),
            Value::from("ev-x"),
            "invalid_params",
        );
    }
    handle.shutdown();
}

#[test]
fn events_stream_ends_on_peer_close_and_frees_the_permit() {
    let _serial = serial();
    let (handle, port, _log) = spawn_events_server(100);

    // Park 16 streams — every concurrency permit is now held by a
    // stream thread.
    let mut streams: Vec<StreamReader> = Vec::new();
    for _ in 0..MAX_STREAMS {
        let (reader, ack) = subscribe_stream(port, "{}");
        assert_eq!(ack["ok"], true);
        streams.push(reader);
    }
    // The 17th connection exceeds the cap: immediate close, no response.
    let mut extra = connect(port);
    assert!(
        read_all(&mut extra).is_empty(),
        "over-cap connection is dropped"
    );

    // Kill one subscriber: the server's liveness peek observes the closed
    // peer within one probe cadence and ends the stream — the permit
    // frees and a fresh connection is served again.
    streams.truncate(MAX_STREAMS - 1);
    thread::sleep(Duration::from_millis(600));
    let (revived, ack) = subscribe_stream(port, "{}");
    drop(revived);
    assert_eq!(ack["ok"], true, "the freed permit serves a new stream");
    handle.shutdown();
}
