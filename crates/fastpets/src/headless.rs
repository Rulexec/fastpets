//! `fastpets run --headless` (plans 04–07): the TCP API backed by the
//! REAL state machine — a [`PetHandle`] shared between the server
//! handler threads and a 250 ms ticker thread that advances the clock
//! (dropping expired one-shot overlays and bubbles, LOGGING each
//! expiry). The persistent reaction NEVER expires; state changes only
//! when a client says so. No window: `shown`/`visible` report `false`.
//! Ctrl-C exits 0 (plan 07).

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use fastpets_logs::ServiceLogStore;
use fastpets_protocol::{
    EventsAck, LogAppendOutcome, LogsAppendParams, PetInfo, ReactOutcome, Reaction, SayOutcome,
    SessionCounts, SessionsOutcome, SessionsParams, StateInfo, StatusInfo,
};
use fastpets_server::{EventLog, EventReader, PetBackend, ServerConfig, validate_bind};
use fastpets_state::{
    PetCommand, PetHandle, SessionReport, Transition, pet_reaction, pet_session_status,
    protocol_reaction,
};

use crate::config::Scale;

/// Run headless: load config, init logging, resolve the pet (for
/// `status`), validate the bind address, start the server, block
/// forever (Ctrl-C exits 0). Returns an [`ExitCode`] only on startup
/// errors.
pub fn run(
    config_path: Option<PathBuf>,
    port: Option<u16>,
    bind: Option<String>,
    pet_id: Option<String>,
    scale: Option<Scale>,
) -> ExitCode {
    let Some(config_path) = config_path.or_else(crate::config::default_path) else {
        eprintln!(
            "fastpets run: cannot locate the platform config directory; \
             pass --config <PATH>"
        );
        return ExitCode::from(1);
    };
    let loaded = match crate::config::load(&config_path) {
        Ok(loaded) => loaded,
        Err(err) => {
            eprintln!("fastpets run: {err}");
            return ExitCode::from(1);
        }
    };
    // Logging first (plan 07): everything below emits through it — the
    // stderr mirror AND the daily file under ~/Library/Logs/fastpets/.
    crate::logging::init(loaded.config.log.level);
    for warning in &loaded.warnings {
        tracing::warn!("config: {warning}");
    }
    let mut config = loaded.config;
    if loaded.created {
        eprintln!(
            "created config at {}; API token: run `fastpets token`",
            config_path.display()
        );
    }

    let Some(token) = config.token.clone().filter(|t| !t.is_empty()) else {
        eprintln!("fastpets run: no token configured — run `fastpets token --generate`");
        return ExitCode::from(1);
    };

    // Overrides (CLI wins over config; scale only feeds the startup line
    // here — headless has no renderer).
    if let Some(scale) = scale {
        config.pet.scale = scale;
    }

    // Bind: `--bind` overrides the config; only loopback/private IPv4.
    let bind_ip: IpAddr = match bind.as_deref() {
        Some(text) => match text.parse() {
            Ok(ip) => ip,
            Err(_) => {
                eprintln!("fastpets run: invalid --bind value {text:?}: expected an IPv4 literal");
                return ExitCode::from(1);
            }
        },
        None => config.bind,
    };
    if let Err(err) = validate_bind(bind_ip) {
        eprintln!("fastpets run: {err}");
        return ExitCode::from(1);
    }
    let addr = SocketAddr::new(bind_ip, port.unwrap_or(config.port));

    // The pet: config `pet.id` with the `--pet` CLI override winning for
    // this run — the resolved pet is what `status` reports (the atlas is
    // unused here, but resolving validates the configured pet and
    // surfaces fallback warnings in the log, exactly like the windowed
    // path).
    let configured = pet_id.as_deref().unwrap_or(&config.pet.id);
    let pet = crate::pet::resolve(configured);
    let pet_info = crate::pet::info(&pet);

    // The real state machine, phase-anchored at a real clock reading
    // (plan 07): no-op wake (no renderer), 250 ms ticker until exit.
    let handle = Arc::new(PetHandle::with_wake_at(crate::now_ms(), Box::new(|| {})));
    spawn_ticker(Arc::clone(&handle));

    // Plan 12: the same service log store as the windowed run, with a
    // no-op change callback (no renderer to wake).
    let logs = match crate::service_logs::open_store(&config, Box::new(|| {})) {
        Ok(logs) => logs,
        Err(err) => {
            eprintln!("fastpets run: {err}");
            return ExitCode::from(1);
        }
    };
    tracing::info!("service logs stored in {}", logs.root().display());

    // Plan 11: the uniform event-log adapter. Headless has no window and
    // no click callback, so the log stays empty and every stream stays
    // silent — the API is the same as the windowed backend's.
    let backend = Arc::new(HeadlessBackend {
        pet: handle,
        info: pet_info,
        events: Arc::new(EventLog::new()),
        logs,
    });
    let server = match fastpets_server::start(addr, backend, ServerConfig::new(token)) {
        Ok(handle) => handle,
        Err(err) => {
            crate::log_bind_failure(addr, &err);
            return ExitCode::from(1);
        }
    };
    tracing::info!(
        "fastpets-remote v1 API listening on {}",
        server.local_addr()
    );
    crate::log_startup("headless", &pet, server.local_addr(), &config, false);

    // Ctrl-C (plan 07): log + exit 0 — nothing to persist in headless
    // (state is in-memory by design; the OS frees the port). Only one
    // handler per process; an Err means one is already installed.
    if let Err(err) = ctrlc::set_handler(|| {
        tracing::info!("shutting down (ctrl-c)");
        std::process::exit(0);
    }) {
        tracing::debug!("ctrl-c handler not installed: {err}");
    }

    loop {
        std::thread::park();
    }
}

/// Spawn the headless ticker: every 250 ms, advance the pet (dropping
/// expired overlays/bubbles, logging each expiry) and publish the fresh
/// snapshot. Runs until process exit — the loop never finishes and the
/// OS reclaims the thread.
fn spawn_ticker(pet: Arc<PetHandle>) {
    let spawned = thread::Builder::new()
        .name("fastpets-ticker".to_owned())
        .spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(250));
                let (_, transitions) = pet.advance_and_snapshot(crate::now_ms());
                for transition in &transitions {
                    log_transition(transition);
                }
            }
        });
    if spawned.is_err() {
        eprintln!("fastpets run: cannot spawn the ticker thread");
        std::process::exit(1);
    }
}

/// One info line per state-change event from
/// [`PetHandle::advance_and_snapshot`] (plan 07). Never any bubble
/// message text — the events themselves carry none.
fn log_transition(transition: &Transition) {
    tracing::info!("{}", transition_line(transition));
}

/// The logged text for a transition (the plan-07 format the log greps
/// rely on).
fn transition_line(transition: &Transition) -> String {
    match transition {
        Transition::OverlayExpired { reaction } => {
            format!("state transition: overlay expired (reaction={reaction})")
        }
        Transition::BubbleExpired => "state transition: bubble expired".to_owned(),
    }
}

/// The [`PetBackend`] adapter over the shared [`PetHandle`].
struct HeadlessBackend {
    pet: Arc<PetHandle>,
    info: PetInfo,
    /// Plan 11: exists for API uniformity; no callback ever pushes into
    /// it, so `events.subscribe` streams open and stay silent.
    events: Arc<EventLog>,
    /// Plan 12: where `logs.append` stores its batches.
    logs: Arc<ServiceLogStore>,
}

impl PetBackend for HeadlessBackend {
    fn react(&self, reaction: Reaction) -> ReactOutcome {
        self.pet.apply(
            crate::now_ms(),
            PetCommand::React {
                reaction: pet_reaction(reaction),
            },
        );
        // Headless has no window, so nothing is ever "shown" — but the
        // state is still applied. Sessions mode reports the
        // session-derived reaction (the wire stays truthful).
        ReactOutcome {
            shown: self.pet.load_snapshot().visible,
            reaction: self.reported_reaction(reaction),
        }
    }

    fn say(&self, message: &str, reaction: Option<Reaction>) -> SayOutcome {
        self.pet.apply(
            crate::now_ms(),
            PetCommand::Say {
                message: message.to_owned(),
                reaction: reaction.map(pet_reaction),
            },
        );
        SayOutcome {
            shown: self.pet.load_snapshot().visible,
            reaction: reaction.map(|requested| self.reported_reaction(requested)),
        }
    }

    fn sessions(&self, params: SessionsParams) -> SessionsOutcome {
        // The same adapter as the windowed backend: the state machine
        // tracks sessions and `status` reports the counts — no toggle,
        // no process (the menu does not exist here).
        let provider = params.provider.clone();
        let rows: Vec<SessionReport> = params
            .sessions
            .iter()
            .map(|wire| SessionReport {
                provider: provider.clone(),
                id: wire.id.clone(),
                status: pet_session_status(wire.status),
            })
            .collect();
        self.pet.apply(
            crate::now_ms(),
            PetCommand::SetSessions {
                provider,
                sessions: rows,
            },
        );
        let snapshot = self.pet.load_snapshot();
        SessionsOutcome {
            shown: snapshot.visible,
            reaction: self.reported_reaction(protocol_reaction(snapshot.reaction)),
            counts: self.session_counts().unwrap_or_default(),
        }
    }

    fn status(&self) -> StatusInfo {
        let snapshot = self.pet.load_snapshot();
        StatusInfo {
            pet: self.info.clone(),
            state: StateInfo {
                reaction: protocol_reaction(snapshot.reaction),
                label: snapshot.pill_label.map(str::to_owned),
            },
            visible: snapshot.visible,
            sessions: self.session_counts(),
        }
    }

    fn events(&self, cursor: Option<u64>) -> (EventsAck, EventReader) {
        (
            EventsAck {
                cursor: self.events.cursor(),
            },
            self.events.reader(cursor),
        )
    }

    fn logs_append(&self, params: LogsAppendParams) -> Result<LogAppendOutcome, std::io::Error> {
        crate::service_logs::append(&self.logs, params, crate::now_ms())
    }
}

impl HeadlessBackend {
    /// See [`crate::windowed::WindowedBackend`]'s twin: echo the request
    /// in legacy mode, report the session-derived mood in sessions mode.
    fn reported_reaction(&self, requested: Reaction) -> Reaction {
        if self.pet.load_snapshot().sessions_mode {
            protocol_reaction(self.pet.persistent_reaction())
        } else {
            requested
        }
    }

    fn session_counts(&self) -> Option<SessionCounts> {
        self.pet.session_tally().map(|tally| SessionCounts {
            providers: tally.providers,
            running: tally.running,
            blocked: tally.blocked,
            completed: tally.completed,
            idle: tally.idle,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Transition lines name the overlay reaction / the bubble, exactly
    /// the strings the plan-07 verification greps for.
    #[test]
    fn transition_lines_match_the_plan_format() {
        assert_eq!(
            transition_line(&Transition::OverlayExpired {
                reaction: fastpets_pet::Reaction::Success
            }),
            "state transition: overlay expired (reaction=success)"
        );
        assert_eq!(
            transition_line(&Transition::BubbleExpired),
            "state transition: bubble expired"
        );
    }
}
