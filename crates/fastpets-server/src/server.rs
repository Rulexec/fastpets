//! Server internals: accept loop, connection handler, request processing
//! pipeline, dispatch. All policy (timeouts, concurrency cap, rate limits)
//! lives in [`ServerConfig`] / [`crate::ratelimit`] with time injected, so
//! tests never sleep to exercise timeouts or window slides.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use fastpets_protocol as protocol;
use fastpets_protocol::{Call, ErrorCode, MAX_LINE_BYTES, Response, StatusInfo, SubscribeParams};
use serde_json::Value;

use crate::PetBackend;
use crate::auth;
use crate::events::EventReader;
use crate::ratelimit::RateLimiter;
use crate::semaphore::Semaphore;

/// In-flight connection cap; over cap → immediate close (plan 04).
pub const MAX_CONCURRENT_CONNECTIONS: usize = 16;

/// Injected clock: milliseconds since the Unix epoch.
pub type ClockFn = Box<dyn Fn() -> u64 + Send + Sync>;

/// The ONLY real-clock read in the crate (the adapter `start` installs).
fn real_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Server tuning. `token` is the single shared API token from config.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub token: String,
    /// Idle read timeout while waiting for the request line (default 3 s).
    pub read_timeout_ms: u64,
    /// Absolute per-connection deadline (default 10 s). Governs the
    /// REQUEST phase only — an `events.subscribe` stream owns its own
    /// cadence once the ack is written.
    pub deadline_ms: u64,
    /// The event-stream liveness cadence (plan 11, default 30 s): the
    /// stream loop wakes this often and silently peeks the read side —
    /// a closed peer ends the stream, a live peer costs nothing.
    /// Configurable only so socket tests run in milliseconds.
    pub stream_probe_ms: u64,
    /// The separate budget of `logs.append` (plan 12, default 600
    /// requests per 60 s per peer IP). Log traffic must never starve the
    /// pet methods of the plan-04 budget. Test-only knob otherwise.
    pub log_rate_max: usize,
    /// The window of the log budget in ms (plan 12, default 60_000).
    pub log_rate_window_ms: u64,
}

/// The one method with its own rate bucket (plan 12).
pub const LOG_METHOD: &str = "logs.append";
/// Default `log_rate_max`.
pub const LOG_MAX_REQUESTS: usize = 600;
/// Default `log_rate_window_ms`.
pub const LOG_WINDOW_MS: u64 = 60_000;

impl ServerConfig {
    /// Config with the plan defaults (3 s read timeout, 10 s deadline,
    /// 30 s stream probe, 600 log requests per 60 s).
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            read_timeout_ms: 3_000,
            deadline_ms: 10_000,
            stream_probe_ms: 30_000,
            log_rate_max: LOG_MAX_REQUESTS,
            log_rate_window_ms: LOG_WINDOW_MS,
        }
    }
}

/// Everything a handler thread needs.
struct Shared {
    backend: Arc<dyn PetBackend>,
    config: ServerConfig,
    limiter: RateLimiter,
    /// The plan-12 log bucket: same peer map rules, its own budget.
    log_limiter: RateLimiter,
    clock: ClockFn,
    semaphore: Semaphore,
}

/// Releases the concurrency permit when the handler finishes (or panics).
struct PermitGuard(Arc<Shared>);

impl Drop for PermitGuard {
    fn drop(&mut self) {
        self.0.semaphore.release();
    }
}

/// A running server: the bound local address plus a way to stop the
/// accept loop. Dropping the handle stops the loop too (without joining).
pub struct ServerHandle {
    local_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ServerHandle {
    /// The address actually bound (use port 0 in tests for an ephemeral
    /// port and read it back here).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Stop the accept loop and wait for it to exit. In-flight handler
    /// threads are left to finish on their own (they only hold `Arc`s).
    /// The join cannot hang: the wake below makes the parked `accept()`
    /// return, and if the accept thread already exited the connect is
    /// refused and the join returns immediately.
    pub fn shutdown(mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    /// Request shutdown, then wake the accept thread. The loop parks in a
    /// blocking `accept()`, so the flag alone would leave it asleep until
    /// the next real connection; a short-lived loopback connect to our
    /// own listener makes `accept()` return, and the loop exits on the
    /// flag without serving the dummy stream. Best-effort by design: a
    /// connect failure means the listener is already gone (accept thread
    /// exited or panicked) and there is nothing to wake. The timeout only
    /// bounds pathological cases — against a live loopback listener the
    /// connect completes in well under a millisecond.
    fn stop(&self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.local_addr, Duration::from_millis(250));
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start the server with the real clock.
pub fn start(
    bind: SocketAddr,
    backend: Arc<dyn PetBackend>,
    config: ServerConfig,
) -> io::Result<ServerHandle> {
    start_with_clock(bind, backend, config, Box::new(real_now_ms))
}

/// Start the server with an injected clock (tests).
pub fn start_with_clock(
    bind: SocketAddr,
    backend: Arc<dyn PetBackend>,
    config: ServerConfig,
    clock: ClockFn,
) -> io::Result<ServerHandle> {
    let listener = TcpListener::bind(bind)?;
    let local_addr = listener.local_addr()?;
    // The plan-12 log bucket from the config, before the config moves
    // into `Shared`.
    let log_limiter = RateLimiter::with_budget(config.log_rate_max, config.log_rate_window_ms);
    // The listener stays BLOCKING: the accept thread parks in accept()
    // (zero idle wakeups) and shutdown() wakes it with a dummy connect.
    let shutdown = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(Shared {
        backend,
        config,
        limiter: RateLimiter::new(),
        log_limiter,
        clock,
        semaphore: Semaphore::new(MAX_CONCURRENT_CONNECTIONS),
    });
    let accept_shared = shared.clone();
    let accept_shutdown = shutdown.clone();
    let thread = thread::Builder::new()
        .name("fastpets-accept".to_owned())
        .spawn(move || accept_loop(listener, accept_shared, accept_shutdown))?;
    Ok(ServerHandle {
        local_addr,
        shutdown,
        thread: Some(thread),
    })
}

/// Block in `accept()` until a connection arrives — no polling (the old
/// 5 ms non-blocking poll cost ~200 context switches/s at idle, defeating
/// the near-zero idle floor). On cap, the accepted stream is dropped
/// immediately (→ close). Shutdown is the flag plus a dummy loopback
/// connect from [`ServerHandle::stop`]: `accept()` returns, the flag
/// check right below drops the dummy stream WITHOUT spawning a handler,
/// and the loop exits.
fn accept_loop(listener: TcpListener, shared: Arc<Shared>, shutdown: Arc<AtomicBool>) {
    while !shutdown.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, peer)) => {
                if shutdown.load(Ordering::Acquire) {
                    // Shutdown raced with this accept — usually the dummy
                    // wake-up connection. Drop the stream, no handler.
                    drop(stream);
                    break;
                }
                if !shared.semaphore.try_acquire() {
                    drop(stream); // immediate close: concurrency cap
                    tracing::debug!(peer = %peer, "connection closed: concurrency cap");
                    continue;
                }
                let guard = PermitGuard(shared.clone());
                let spawn_shared = shared.clone();
                let spawned = thread::Builder::new()
                    .name("fastpets-conn".to_owned())
                    .spawn(move || {
                        // The guard travels with the thread and releases
                        // the permit on exit (or panic).
                        let _guard = guard;
                        handle_connection(stream, peer, spawn_shared);
                    });
                if spawned.is_err() {
                    // Guard not moved: dropped here → permit released.
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "accept failed");
                // Rare genuine errors (EMFILE, ECONNABORTED, …): back off
                // so a persistent error cannot busy-spin the core. The
                // top-of-loop check observes shutdown between retries.
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// One request per connection: read until `\n` (cap 4096), process, write
/// exactly one response line, close. The single deliberate exception
/// (plan 11): a successful `events.subscribe` keeps the connection open
/// after its ack line and enters [`run_event_stream`].
fn handle_connection(mut stream: TcpStream, peer: SocketAddr, shared: Arc<Shared>) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(shared.config.read_timeout_ms)));
    let started_ms = (shared.clock)();
    let deadline_at = started_ms.saturating_add(shared.config.deadline_ms);

    let processed = match read_request_line(&mut stream, deadline_at, &shared.clock) {
        ReadOutcome::Line(line) => {
            let (response, method, error, event_stream) = process(&line, peer.ip(), &shared);
            Some(Outcome {
                response,
                method,
                error,
                event_stream,
            })
        }
        // Line cap exceeded before the first newline: reject, echo nothing.
        ReadOutcome::OverCap => Some(Outcome::error(None, ErrorCode::InvalidRequest)),
        // Timeouts / peer hangup / I/O errors: close without a response.
        ReadOutcome::IdleTimeout | ReadOutcome::Deadline | ReadOutcome::Eof => None,
        ReadOutcome::Io(err) => {
            tracing::debug!(peer = %peer, error = %err, "read failed");
            None
        }
    };

    if let Some(mut outcome) = processed {
        let mut wrote = false;
        match stream
            .write_all(outcome.response.to_line().as_bytes())
            .and_then(|()| stream.flush())
        {
            Ok(()) => wrote = true,
            Err(err) => tracing::debug!(peer = %peer, error = %err, "write failed"),
        }
        if let Some(reader) = outcome.event_stream.take()
            && wrote
        {
            // The subscribe request itself is complete: the standard
            // request line logs NOW (its duration covers the request —
            // the stream has its own open/end lines below). The stream
            // loop owns the connection from here; no half-close+drain.
            log_request(&outcome, peer, started_ms, wrote, &shared);
            run_event_stream(&mut stream, peer, reader, shared.config.stream_probe_ms);
            return;
        }
        // Graceful close: half-close our side so the peer sees the
        // response + EOF promptly, then drain (discard) any remaining
        // request bytes until the peer closes. Draining prevents
        // close()-with-unread-data from sending an RST that could eat the
        // response on the client side (relevant for over-cap lines).
        // Bounded by the read timeout and the connection deadline.
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut scratch = [0u8; 4096];
        loop {
            if (shared.clock)() > deadline_at {
                break;
            }
            match stream.read(&mut scratch) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(_) => break, // idle timeout / reset / any error: done
            }
        }
        log_request(&outcome, peer, started_ms, wrote, &shared);
    }
}

/// One info line per request: method, ok-or-error-code, peer, duration.
/// NEVER the token or message text.
fn log_request(outcome: &Outcome, peer: SocketAddr, started_ms: u64, wrote: bool, shared: &Shared) {
    let elapsed_ms = (shared.clock)().saturating_sub(started_ms);
    tracing::info!(
        method = outcome.method.as_deref().unwrap_or("-"),
        outcome = outcome.error.map_or("ok", |code| code.as_str()),
        peer = %peer,
        duration_ms = elapsed_ms,
        responded = wrote,
        "request"
    );
}

/// What [`process`] produced for one request line.
struct Outcome {
    response: Response,
    method: Option<String>,
    error: Option<ErrorCode>,
    /// Set only for a successful `events.subscribe`: `response` is the
    /// ack line; the handler writes it, then drives this reader.
    event_stream: Option<EventReader>,
}

impl Outcome {
    fn error(id: Option<String>, code: ErrorCode) -> Self {
        Self {
            response: Response::error(id, code),
            method: None,
            error: Some(code),
            event_stream: None,
        }
    }
}

/// The `events.subscribe` stream loop (plan 11): one line per event as it
/// happens, a silent liveness peek every `probe_ms`, nothing else ever
/// crosses the wire. Ends on any write error (broken pipe, reset), a
/// closed peer (peek `Ok(0)` / hard read error), or process exit (this
/// is a normal handler thread and dies with the process).
fn run_event_stream(stream: &mut TcpStream, peer: SocketAddr, reader: EventReader, probe_ms: u64) {
    tracing::info!(peer = %peer, cursor = reader.cursor(), "event stream open");
    let probe = Duration::from_millis(probe_ms.max(1));
    loop {
        let events = reader.wait_next(probe);
        for event in &events {
            let mut line = serde_json::to_string(event).expect("PetEventWire always serializes");
            line.push('\n');
            if let Err(err) = stream
                .write_all(line.as_bytes())
                .and_then(|()| stream.flush())
            {
                tracing::info!(peer = %peer, error = %err, "event stream ended (write failed)");
                return;
            }
        }
        if !events.is_empty() {
            continue;
        }
        // Timeout with nothing due: silent liveness peek on the read
        // side. `Ok(0)` or a hard error = the peer is gone; would-block
        // = alive. Nothing is written and nothing is read (peek does not
        // consume — stray client bytes stay in the buffer, ignored).
        let mut probe_buf = [0u8; 1];
        match stream.peek(&mut probe_buf) {
            Ok(0) => {
                tracing::info!(peer = %peer, "event stream ended (peer closed)");
                return;
            }
            Ok(_) => {} // alive (and unexpectedly chatty — ignored)
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(err) => {
                tracing::info!(peer = %peer, error = %err, "event stream ended (read side)");
                return;
            }
        }
    }
}

/// Why the read loop gave up.
#[derive(Debug)]
enum ReadOutcome {
    /// A full line (newline excluded).
    Line(String),
    /// 4096 bytes buffered without a newline.
    OverCap,
    /// Idle read timeout elapsed.
    IdleTimeout,
    /// Absolute connection deadline exceeded.
    Deadline,
    /// Peer closed before sending a full line.
    Eof,
    Io(io::Error),
}

fn read_request_line(stream: &mut TcpStream, deadline_at: u64, clock: &ClockFn) -> ReadOutcome {
    let mut buf: Vec<u8> = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(pos) = buf.iter().position(|b| *b == b'\n') {
            // Bytes after the first newline are deliberately ignored.
            return ReadOutcome::Line(String::from_utf8_lossy(&buf[..pos]).into_owned());
        }
        if buf.len() >= MAX_LINE_BYTES {
            return ReadOutcome::OverCap;
        }
        if clock() > deadline_at {
            return ReadOutcome::Deadline;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return ReadOutcome::Eof,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return ReadOutcome::IdleTimeout;
            }
            Err(err) => return ReadOutcome::Io(err),
        }
    }
}

/// The processing pipeline, in the plan's strict order:
/// parse → envelope → rate limit → auth → method/params → dispatch.
/// Returns the response plus log fields (method name, error code) and —
/// for a successful `events.subscribe` — the reader its stream loop
/// drives (the response IS the ack line).
fn process(
    line: &str,
    peer_ip: IpAddr,
    shared: &Shared,
) -> (
    Response,
    Option<String>,
    Option<ErrorCode>,
    Option<EventReader>,
) {
    let parsed = match protocol::parse_line(line) {
        Ok(parsed) => parsed,
        Err(err) => {
            return (
                Response::error(err.id, err.code),
                None,
                Some(err.code),
                None,
            );
        }
    };
    let envelope = match protocol::check_envelope(&parsed) {
        Ok(envelope) => envelope,
        Err(err) => {
            return (
                Response::error(err.id, err.code),
                None,
                Some(err.code),
                None,
            );
        }
    };
    let method = Some(envelope.method.clone());
    // Rate limit first (cheaper + brute-force protection); unauthenticated
    // traffic still burns the budget because the attempt is recorded here.
    // `logs.append` has its own bucket (plan 12) so a chatty service can
    // never use up the budget the pet methods need.
    let limiter = if envelope.method == LOG_METHOD {
        &shared.log_limiter
    } else {
        &shared.limiter
    };
    if !limiter.allow(peer_ip, (shared.clock)()) {
        return (
            Response::error(Some(envelope.id), ErrorCode::RateLimited),
            method,
            Some(ErrorCode::RateLimited),
            None,
        );
    }
    if !auth::verify_token(&envelope.token, &shared.config.token) {
        return (
            Response::error(Some(envelope.id), ErrorCode::Unauthorized),
            method,
            Some(ErrorCode::Unauthorized),
            None,
        );
    }
    let call = match protocol::parse_call(&envelope) {
        Ok(call) => call,
        Err(err) => {
            return (
                Response::error(Some(envelope.id), err.code),
                method,
                Some(err.code),
                None,
            );
        }
    };
    let outcome = dispatch(call, &envelope.id, &shared.backend);
    (
        outcome.response,
        method,
        outcome.error,
        outcome.event_stream,
    )
}

fn dispatch(call: Call, id: &str, backend: &Arc<dyn PetBackend>) -> Outcome {
    match call {
        Call::Status => {
            let info = backend.status();
            Outcome {
                response: Response::ok(Some(id.to_owned()), status_result(&info)),
                method: None,
                error: None,
                event_stream: None,
            }
        }
        Call::React(reaction) => Outcome {
            response: Response::ok(Some(id.to_owned()), backend.react(reaction)),
            method: None,
            error: None,
            event_stream: None,
        },
        Call::Say { message, reaction } => {
            let mut outcome = backend.say(&message, reaction);
            // Wire rule: the say result carries `reaction` ONLY when the
            // request supplied one — enforced here regardless of backend.
            if reaction.is_none() {
                outcome.reaction = None;
            }
            Outcome {
                response: Response::ok(Some(id.to_owned()), outcome),
                method: None,
                error: None,
                event_stream: None,
            }
        }
        Call::Sessions(params) => {
            let provider = params.provider.clone();
            let outcome = backend.sessions(params);
            // Provider + counts only — never session ids (log discipline).
            tracing::info!(
                provider = %provider,
                providers = outcome.counts.providers,
                running = outcome.counts.running,
                blocked = outcome.counts.blocked,
                completed = outcome.counts.completed,
                idle = outcome.counts.idle,
                reaction = %outcome.reaction,
                "sessions report applied"
            );
            Outcome {
                response: Response::ok(Some(id.to_owned()), outcome),
                method: None,
                error: None,
                event_stream: None,
            }
        }
        // The stream method (plan 11): the ack line answers at once with
        // the current cursor; the handler then parks the reader in
        // [`run_event_stream`] instead of closing. The request burned
        // rate budget like any other method; the stream itself costs
        // that one request for its whole life.
        Call::EventsSubscribe(SubscribeParams { cursor }) => {
            let (ack, reader) = backend.events(cursor);
            Outcome {
                response: Response::ok(Some(id.to_owned()), ack),
                method: None,
                error: None,
                event_stream: Some(reader),
            }
        }
        // The log method (plan 12): the backend stores the entries; a
        // storage failure is `internal` (the client must not retry blind
        // — the write may have partly landed). Never the message text.
        Call::LogsAppend(params) => {
            let service = params.service.clone();
            let entries = params.entries.len();
            let warns = params
                .entries
                .iter()
                .filter(|entry| entry.level == fastpets_protocol::LogLevel::Warn)
                .count();
            let errors = params
                .entries
                .iter()
                .filter(|entry| entry.level == fastpets_protocol::LogLevel::Error)
                .count();
            match backend.logs_append(params.clone()) {
                Ok(outcome) => {
                    tracing::info!(
                        service = %service,
                        entries,
                        warns,
                        errors,
                        "service logs appended"
                    );
                    Outcome {
                        response: Response::ok(Some(id.to_owned()), outcome),
                        method: None,
                        error: None,
                        event_stream: None,
                    }
                }
                Err(err) => {
                    tracing::error!(
                        service = %service,
                        entries,
                        error = %err,
                        "service log append failed"
                    );
                    Outcome {
                        response: Response::error(Some(id.to_owned()), ErrorCode::Internal),
                        method: None,
                        error: Some(ErrorCode::Internal),
                        event_stream: None,
                    }
                }
            }
        }
    }
}

/// The `status` result: [`StatusInfo`] plus the server-added
/// `appRunning: true` and `protocolVersion: 1` fields.
fn status_result(info: &StatusInfo) -> Value {
    let mut value = serde_json::to_value(info).expect("StatusInfo always serializes");
    if let Value::Object(map) = &mut value {
        map.insert("appRunning".to_owned(), Value::Bool(true));
        map.insert(
            "protocolVersion".to_owned(),
            Value::from(protocol::PROTOCOL_VERSION),
        );
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventLog;
    use std::sync::Mutex;

    struct StubBackend {
        events: Arc<EventLog>,
        /// Every `logs.append` the stub received, in order.
        appended: Mutex<Vec<fastpets_protocol::LogsAppendParams>>,
        /// When true, `logs_append` fails (the `internal` path).
        fail_logs: bool,
    }

    impl StubBackend {
        fn new() -> Self {
            Self {
                events: Arc::new(EventLog::new()),
                appended: Mutex::new(Vec::new()),
                fail_logs: false,
            }
        }
    }

    impl PetBackend for StubBackend {
        fn react(&self, reaction: fastpets_protocol::Reaction) -> fastpets_protocol::ReactOutcome {
            fastpets_protocol::ReactOutcome {
                shown: true,
                reaction,
            }
        }

        fn say(
            &self,
            _message: &str,
            reaction: Option<fastpets_protocol::Reaction>,
        ) -> fastpets_protocol::SayOutcome {
            // Always sets a reaction to prove the server strips it when
            // the request did not supply one.
            fastpets_protocol::SayOutcome {
                shown: true,
                reaction: reaction.or(Some(fastpets_protocol::Reaction::Idle)),
            }
        }

        fn status(&self) -> StatusInfo {
            StatusInfo {
                pet: fastpets_protocol::PetInfo {
                    id: "stub".to_owned(),
                    display_name: "Stub".to_owned(),
                    builtin: false,
                },
                state: fastpets_protocol::StateInfo {
                    reaction: fastpets_protocol::Reaction::Idle,
                    label: None,
                },
                visible: true,
                sessions: None,
            }
        }

        fn sessions(
            &self,
            params: fastpets_protocol::SessionsParams,
        ) -> fastpets_protocol::SessionsOutcome {
            fastpets_protocol::SessionsOutcome {
                shown: true,
                reaction: fastpets_protocol::Reaction::Idle,
                counts: fastpets_protocol::SessionCounts {
                    providers: 1,
                    idle: u32::try_from(params.sessions.len()).unwrap_or(u32::MAX),
                    ..fastpets_protocol::SessionCounts::default()
                },
            }
        }

        fn events(
            &self,
            cursor: Option<u64>,
        ) -> (fastpets_protocol::EventsAck, crate::events::EventReader) {
            (
                fastpets_protocol::EventsAck {
                    cursor: self.events.cursor(),
                },
                self.events.reader(cursor),
            )
        }

        fn logs_append(
            &self,
            params: fastpets_protocol::LogsAppendParams,
        ) -> std::io::Result<fastpets_protocol::LogAppendOutcome> {
            if self.fail_logs {
                return Err(std::io::Error::other("stub storage failure"));
            }
            let stored = u16::try_from(params.entries.len()).unwrap_or(u16::MAX);
            self.appended.lock().unwrap().push(params);
            Ok(fastpets_protocol::LogAppendOutcome { stored })
        }
    }

    #[test]
    fn logs_append_dispatch_stores_and_answers_the_count() {
        let backend = Arc::new(StubBackend::new());
        let outcome = dispatch(
            Call::LogsAppend(fastpets_protocol::LogsAppendParams {
                service: "agterm".to_owned(),
                entries: vec![
                    fastpets_protocol::LogEntryWire {
                        level: fastpets_protocol::LogLevel::Error,
                        message: "boom".to_owned(),
                        ts: None,
                    },
                    fastpets_protocol::LogEntryWire {
                        level: fastpets_protocol::LogLevel::Info,
                        message: "ok".to_owned(),
                        ts: Some(5),
                    },
                ],
            }),
            "log-1",
            &(backend.clone() as Arc<dyn PetBackend>),
        );
        assert!(outcome.error.is_none());
        let value: Value = serde_json::from_str(outcome.response.to_line().trim_end()).unwrap();
        assert_eq!(value["id"], "log-1");
        assert_eq!(value["ok"], true);
        assert_eq!(value["result"]["stored"], 2);
        // The backend got the params as parsed.
        let appended = backend.appended.lock().unwrap();
        assert_eq!(appended.len(), 1);
        assert_eq!(appended[0].service, "agterm");
        assert_eq!(appended[0].entries.len(), 2);
        assert_eq!(appended[0].entries[1].ts, Some(5));
    }

    #[test]
    fn logs_append_dispatch_maps_a_storage_failure_to_internal() {
        let backend: Arc<dyn PetBackend> = Arc::new(StubBackend {
            fail_logs: true,
            ..StubBackend::new()
        });
        let outcome = dispatch(
            Call::LogsAppend(fastpets_protocol::LogsAppendParams {
                service: "agterm".to_owned(),
                entries: vec![fastpets_protocol::LogEntryWire {
                    level: fastpets_protocol::LogLevel::Warn,
                    message: "secret text".to_owned(),
                    ts: None,
                }],
            }),
            "log-2",
            &backend,
        );
        assert_eq!(outcome.error, Some(ErrorCode::Internal));
        let line = outcome.response.to_line();
        let value: Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(value["ok"], false);
        assert_eq!(value["error"]["code"], "internal");
        // The generic message only: never the entry text.
        assert_eq!(value["error"]["message"], "Internal error.");
        assert!(!line.contains("secret text"));
    }

    #[test]
    fn status_result_adds_app_running_and_protocol_version() {
        let value = status_result(&StubBackend::new().status());
        assert_eq!(value["appRunning"], true);
        assert_eq!(value["protocolVersion"], 1);
        assert_eq!(value["pet"]["id"], "stub");
        assert_eq!(value["state"]["reaction"], "idle");
        assert_eq!(value["visible"], true);
        assert!(
            value.get("sessions").is_none(),
            "legacy status carries no sessions field"
        );
    }

    #[test]
    fn sessions_result_carries_shown_reaction_counts() {
        let backend: Arc<dyn PetBackend> = Arc::new(StubBackend::new());
        let outcome = dispatch(
            Call::Sessions(fastpets_protocol::SessionsParams {
                provider: "agterm".to_owned(),
                sessions: vec![fastpets_protocol::SessionReportWire {
                    id: "s1".to_owned(),
                    status: fastpets_protocol::SessionStatus::Idle,
                }],
            }),
            "req-1",
            &backend,
        );
        let value: Value = serde_json::from_str(outcome.response.to_line().trim_end()).unwrap();
        assert_eq!(value["result"]["shown"], true);
        assert_eq!(value["result"]["reaction"], "idle");
        assert_eq!(value["result"]["counts"]["providers"], 1);
        assert_eq!(value["result"]["counts"]["idle"], 1);
        assert_eq!(value["result"]["counts"]["running"], 0);
    }

    #[test]
    fn events_subscribe_dispatch_answers_the_ack_and_hands_out_a_reader() {
        let backend = Arc::new(StubBackend::new());
        // Two pushes happened before the subscribe: the ack cursor is 2.
        backend.events.push(
            fastpets_protocol::EventKind::PetDoubleClick,
            fastpets_protocol::Reaction::Waiting,
            None,
        );
        backend.events.push(
            fastpets_protocol::EventKind::PetDoubleClick,
            fastpets_protocol::Reaction::Waiting,
            None,
        );
        let outcome = dispatch(
            Call::EventsSubscribe(SubscribeParams { cursor: Some(1) }),
            "req-1",
            &(backend.clone() as Arc<dyn PetBackend>),
        );
        let value: Value = serde_json::from_str(outcome.response.to_line().trim_end()).unwrap();
        assert_eq!(value["id"], "req-1");
        assert_eq!(value["ok"], true);
        assert_eq!(value["result"]["cursor"], 2);
        // The reader replays exactly the missed event (seq 2).
        let reader = outcome.event_stream.expect("subscribe hands out a reader");
        let due = reader.wait_next(Duration::ZERO);
        assert_eq!(
            due.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![2]
        );
    }

    #[test]
    fn say_result_strips_reaction_when_request_had_none() {
        let backend: Arc<dyn PetBackend> = Arc::new(StubBackend::new());
        let outcome = dispatch(
            Call::Say {
                message: "hi".to_owned(),
                reaction: None,
            },
            "req-1",
            &backend,
        );
        let value: Value = serde_json::from_str(outcome.response.to_line().trim_end()).unwrap();
        assert_eq!(value["result"]["shown"], true);
        assert!(
            value["result"].get("reaction").is_none(),
            "reaction must be omitted: {value}"
        );

        let outcome = dispatch(
            Call::Say {
                message: "hi".to_owned(),
                reaction: Some(fastpets_protocol::Reaction::Working),
            },
            "req-1",
            &backend,
        );
        let value: Value = serde_json::from_str(outcome.response.to_line().trim_end()).unwrap();
        assert_eq!(value["result"]["reaction"], "working");
    }
}
