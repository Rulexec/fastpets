//! `fastpets run` (windowed, plans 06–07): the TCP API plus the pet
//! window. The [`PetHandle`] is shared between the server handler
//! threads and the render loop; its wake callback bridges TCP applies to
//! the render event loop via a [`WakeSlot`] — a `pet.say` shows up on
//! screen within one frame budget.
//!
//! Plan 07 wiring: config-driven logging (file + stderr mirror, see
//! [`crate::logging`]), full pet resolution (config id → own dir →
//! openpets dir → builtin fallback, see [`crate::pet`]), a startup log
//! line, and graceful shutdown — window close persists the final anchor,
//! Ctrl-C persists the last drag-set anchor; both exit 0.
//!
//! QA: the render crate's `FASTPETS_DEBUG_SPRITE_RECT=1` env flag
//! overlays a magenta border around the sprite rect (default OFF — set
//! only when investigating placement; it also defeats UI-layer
//! elision, so never leave it on for perf runs).

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use fastpets_logs::ServiceLogStore;
use fastpets_protocol::{
    EventKind, EventsAck, LogAppendOutcome, LogsAppendParams, PetInfo, ReactOutcome, Reaction,
    SayOutcome, SessionCounts, SessionsOutcome, SessionsParams, StateInfo, StatusInfo,
};
use fastpets_render::{WakeSlot, WindowOpts, run_window};
use fastpets_server::validate_bind;
use fastpets_server::{EventLog, EventReader, PetBackend, ServerConfig, start};
use fastpets_state::{
    PetCommand, PetHandle, SessionReport, pet_reaction, pet_session_status, protocol_reaction,
};

use crate::config::Scale;

/// `fastpets run` (windowed): config + overrides → logging → pet
/// resolution → pet handle (wake → render) → TCP server → window loop;
/// on close or Ctrl-C, persist the anchor, log the shutdown, exit 0.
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

    // Overrides (CLI wins over config; scale already validated by the CLI).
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
    // this run. Resolution never fails — a broken pet falls back to the
    // bundled builtin with a warn! naming the reason.
    let configured = pet_id.as_deref().unwrap_or(&config.pet.id);
    let pet = crate::pet::resolve(configured);
    let pet_info = crate::pet::info(&pet);
    // Ink metrics (pill/bubble placement guide), computed once — the
    // atlas is moved into the window opts right below.
    let ink_metrics = fastpets_pet::InkMetrics::compute(&pet.atlas, pet.metadata.layout());

    // Wake bridge: TCP apply → render loop repaint (one frame of latency).
    let wake_slot = WakeSlot::new();
    let handle = Arc::new(PetHandle::with_wake_at(
        crate::now_ms(),
        WakeSlot::wake_fn(&wake_slot),
    ));
    handle.set_visible(crate::now_ms(), true);

    // Plan 11: the pet event log — the double-click callback pushes, the
    // `events.subscribe` streams read. One log for the whole process.
    let event_log = Arc::new(EventLog::new());

    // Plan 12: the service log store — `logs.append` writes, the logs
    // window and the pill dot read. A second wake slot: every store
    // change repaints the pet (a new dot) and refreshes a visible logs
    // window, on the same `Wake` path as TCP applies.
    let logs_wake = WakeSlot::new();
    let logs = match crate::service_logs::open_store(&config, WakeSlot::wake_fn(&logs_wake)) {
        Ok(logs) => logs,
        Err(err) => {
            eprintln!("fastpets run: {err}");
            return ExitCode::from(1);
        }
    };

    // TCP server over the shared handle.
    let backend = Arc::new(WindowedBackend {
        pet: Arc::clone(&handle),
        info: pet_info,
        events: Arc::clone(&event_log),
        logs: Arc::clone(&logs),
    });
    let server = match start(addr, backend, ServerConfig::new(token)) {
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
    tracing::info!("service logs stored in {}", logs.root().display());
    crate::log_startup(
        "windowed",
        &pet,
        server.local_addr(),
        &config,
        config.caffeinate.enabled,
    );

    // Anchor persistence: remember the last anchor (for the Ctrl-C
    // path), update + save config atomically — the render crate
    // debounce-drag calls this after drags settle and at close. The
    // seed is the config's saved anchor: the render loop only reports
    // anchors on drag/close, so without a seed a restored-position run
    // would have nothing to log at Ctrl-C (a fresh config stays `None`
    // — its default placement is recomputed every launch, and the
    // window-close path persists the placed anchor anyway).
    let shared_config = Arc::new(Mutex::new(config.clone()));
    let save_path = Arc::new(config_path);
    let last_anchor: Arc<Mutex<Option<(f32, f32)>>> =
        Arc::new(Mutex::new(match (config.window.x, config.window.y) {
            (Some(x), Some(y)) => Some((x, y)),
            _ => None,
        }));
    let persist_anchor: Arc<dyn Fn(f32, f32) + Send + Sync> = {
        let shared_config = Arc::clone(&shared_config);
        let save_path = Arc::clone(&save_path);
        let last_anchor = Arc::clone(&last_anchor);
        Arc::new(move |x: f32, y: f32| {
            if let Ok(mut last) = last_anchor.try_lock() {
                *last = Some((x, y));
            }
            let mut config = shared_config
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            config.window.x = Some(x);
            config.window.y = Some(y);
            match crate::config::save(&save_path, &config) {
                Ok(()) => tracing::info!("position saved ({x:.1}, {y:.1})"),
                Err(err) => tracing::warn!("cannot save window position: {err}"),
            }
        })
    };

    // Ctrl-C (plan 07): persist the last anchor, log, exit 0. The
    // blocking log appender means the line is on disk before exit.
    // Only one handler can exist per process; an Err here means one is
    // already installed — keep the first, never fatal.
    {
        let last_anchor = Arc::clone(&last_anchor);
        let persist = Arc::clone(&persist_anchor);
        if let Err(err) = ctrlc::set_handler(move || {
            tracing::info!("shutting down (ctrl-c)");
            let last = *last_anchor
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((x, y)) = last {
                persist(x, y);
            }
            std::process::exit(0);
        }) {
            tracing::debug!("ctrl-c handler not installed: {err}");
        }
    }

    // The window gets its own boxed persist; the original stays callable
    // for the final persist below (both share the same config mutex +
    // atomic save, so writes never interleave badly).
    let boxed_anchor = {
        let persist = Arc::clone(&persist_anchor);
        Box::new(move |x: f32, y: f32| persist(x, y))
    };
    // Plan 10: the caffeinate toggle's persist callback — update the
    // shared config and save atomically (the on_anchor pattern). The
    // render loop's SetCaffeinate handler is the only caller.
    let boxed_caffeinate = {
        let shared_config = Arc::clone(&shared_config);
        let save_path = Arc::clone(&save_path);
        Box::new(move |on: bool| {
            let mut config = shared_config
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            config.caffeinate.enabled = on;
            match crate::config::save(&save_path, &config) {
                Ok(()) => tracing::info!("caffeinate enabled={on} (config saved)"),
                Err(err) => tracing::warn!("cannot save caffeinate config: {err}"),
            }
        })
    };
    // Plan 11: the double-click callback — read the state (reaction +
    // counts at click time), push one `pet.double_click` event into the
    // log (waking every subscriber's stream), and log one info line.
    // The mood, the bubble, and the state do NOT change (fastpets takes
    // no action on the click), and no repaint happens.
    let boxed_double_click = {
        let event_log = Arc::clone(&event_log);
        let pet = Arc::clone(&handle);
        Box::new(move || {
            let reaction = protocol_reaction(pet.persistent_reaction());
            let counts = pet.session_tally().map(|tally| SessionCounts {
                providers: tally.providers,
                running: tally.running,
                blocked: tally.blocked,
                completed: tally.completed,
                idle: tally.idle,
            });
            event_log.push(EventKind::PetDoubleClick, reaction, counts);
            let counts_text = match counts {
                Some(counts) => format!(
                    "providers={},running={},blocked={},completed={},idle={}",
                    counts.providers, counts.running, counts.blocked, counts.completed, counts.idle
                ),
                None => "legacy".to_owned(),
            };
            tracing::info!("pet double-click (reaction={reaction}, counts={counts_text})");
        })
    };
    let outcome = run_window(
        WindowOpts {
            scale: config.pet.scale.get(),
            flip_x: config.pet.flip_x,
            anchor: match (config.window.x, config.window.y) {
                (Some(x), Some(y)) => Some((x, y)),
                _ => None,
            },
            reduced_motion: config.pet.reduced_motion,
            on_anchor: boxed_anchor,
            caffeinate_enabled: config.caffeinate.enabled,
            on_caffeinate: boxed_caffeinate,
            on_double_click: boxed_double_click,
            atlas: pet.atlas,
            layout: pet.metadata.layout(),
            ink_metrics,
            click_through: config.window.click_through,
            pet_label: pet.metadata.id.clone(),
            wake_slot,
            // Plan 12: the same store the backend writes to, seen as the
            // window's data source; the dot read is one atomic load.
            logs: crate::service_logs::view(&logs),
            unread_logs: {
                let logs = Arc::clone(&logs);
                Box::new(move || logs.worst_attention())
            },
            logs_wake,
        },
        handle,
    );

    // Graceful exit: persist the final anchor, log the shutdown, stop
    // the server.
    persist_anchor(outcome.anchor.0, outcome.anchor.1);
    tracing::info!("shutting down (window-closed)");
    server.shutdown();
    ExitCode::SUCCESS
}

/// The [`PetBackend`] adapter over the shared [`PetHandle`] — the
/// headless pattern with `shown/visible` live (the window exists) and
/// the resolved pet's info for `status`. The plan-11 event log rides
/// along: `events` hands out readers over the same log the
/// double-click callback pushes into.
struct WindowedBackend {
    pet: Arc<PetHandle>,
    info: PetInfo,
    events: Arc<EventLog>,
    /// Plan 12: where `logs.append` stores its batches.
    logs: Arc<ServiceLogStore>,
}

impl PetBackend for WindowedBackend {
    fn react(&self, reaction: Reaction) -> ReactOutcome {
        self.pet.apply(
            crate::now_ms(),
            PetCommand::React {
                reaction: pet_reaction(reaction),
            },
        );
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

/// The shared outcome-reaction rule (plan 10): in legacy mode the
/// requested reaction is echoed (identical to the pre-plan-10 behavior
/// — in legacy mode the applied reaction always equals the request); in
/// sessions mode the CURRENT (session-derived) reaction is reported so
/// the wire stays truthful about the ignored looping react.
impl WindowedBackend {
    fn reported_reaction(&self, requested: Reaction) -> Reaction {
        if self.pet.load_snapshot().sessions_mode {
            protocol_reaction(self.pet.persistent_reaction())
        } else {
            requested
        }
    }

    /// The `status`/`sessions.report` counts over ALL providers; `None`
    /// in legacy mode (the field is absent on the wire).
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

/// Smoke test: crate identity is stable.
#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "fastpets");
    }
}
