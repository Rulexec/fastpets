//! Service logs (plan 12): the bridge between the bin and the
//! `fastpets-logs` store. The TCP API's `logs.append` writes through
//! [`append`]; the render crate's logs window and pill dot read through
//! the [`LogSource`] impl. One store for the whole process, shared by
//! the server handler threads and the render loop.

use std::io;
use std::sync::Arc;

use fastpets_logs::{LogLine, LogService, ServiceLogStore};
use fastpets_protocol::{LogAppendOutcome, LogsAppendParams};
use fastpets_render::LogSource;

use crate::config::Config;

/// Open the service log store of `config`: `[service_logs] dir`, else
/// the platform default ([`crate::config::default_service_logs_dir`]).
/// `on_change` runs after every store change (the windowed run binds
/// the render loop's wake slot; headless passes a no-op).
///
/// A missing platform data directory with no configured `dir` is fatal
/// for the run: the message names the config key that fixes it.
pub fn open_store(
    config: &Config,
    on_change: Box<dyn Fn() + Send + Sync>,
) -> Result<Arc<ServiceLogStore>, String> {
    let root = config
        .service_logs
        .dir
        .clone()
        .or_else(crate::config::default_service_logs_dir);
    let Some(root) = root else {
        return Err(
            "cannot locate the platform data directory for the service logs; \
             set `dir` under `[service_logs]` in the config"
                .to_owned(),
        );
    };
    ServiceLogStore::open(root, on_change)
        .map(Arc::new)
        .map_err(|err| format!("cannot open the service log directory: {err}"))
}

/// Store one validated `logs.append` batch (`now_ms` stamps the entries
/// that carry no `ts`). Both backends call this.
pub fn append(
    store: &ServiceLogStore,
    params: LogsAppendParams,
    now_ms: u64,
) -> Result<LogAppendOutcome, io::Error> {
    store.append(&params, now_ms)
}

/// The store as the logs window sees it. A newtype on purpose: the
/// orphan rule forbids `impl LogSource for ServiceLogStore` here (the
/// trait and the type are both from other crates), and neither crate may
/// depend on the other for it. Cheap by construction: one `Arc` clone,
/// and every method forwards.
pub struct LogView(Arc<ServiceLogStore>);

/// A [`LogSource`] over `store` for the render loop's `WindowOpts`.
pub fn view(store: &Arc<ServiceLogStore>) -> Arc<dyn LogSource> {
    Arc::new(LogView(Arc::clone(store)))
}

impl LogSource for LogView {
    fn services(&self) -> Vec<LogService> {
        self.0.services()
    }

    fn lines(&self, service: &str) -> Vec<LogLine> {
        self.0.lines(service)
    }

    fn mark_read(&self, service: &str) {
        self.0.mark_read(service);
    }

    fn clear(&self, service: &str) -> io::Result<()> {
        self.0.clear(service)
    }

    fn take_changed(&self) -> bool {
        self.0.take_changed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fastpets_protocol::{LogEntryWire, LogLevel, UnreadKind};
    use tempfile::TempDir;

    /// A configured `dir` wins over the platform default, and the
    /// store lands exactly there.
    #[test]
    fn open_store_uses_the_configured_directory() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("logs");
        let config = Config {
            service_logs: crate::config::ServiceLogsConfig {
                dir: Some(root.clone()),
            },
            ..Config::default()
        };
        let store = open_store(&config, Box::new(|| {})).unwrap();
        assert_eq!(store.root(), root);
        assert!(root.is_dir(), "the directory is created");
    }

    /// An unopenable directory (a FILE where the directory must go) is
    /// an error that names the path — never a panic.
    #[test]
    fn open_store_reports_an_unusable_directory() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("not-a-dir");
        std::fs::write(&file, b"x").unwrap();
        let config = Config {
            service_logs: crate::config::ServiceLogsConfig { dir: Some(file) },
            ..Config::default()
        };
        let err = match open_store(&config, Box::new(|| {})) {
            Ok(_) => panic!("a file is not a usable log directory"),
            Err(err) => err,
        };
        assert!(
            err.contains("service log directory"),
            "message must name the directory problem: {err}"
        );
    }

    /// The window's full round through the seam, over the store the API
    /// writes to: a batch puts the dot on the service, `mark_read` clears
    /// it and raises the changed flag exactly once, `lines` returns the
    /// stored entries (an absent `ts` became `now_ms`), the pet's own dot
    /// follows, and `clear` removes the service.
    #[test]
    fn log_source_round_trip_dot_read_and_clear() {
        let dir = TempDir::new().unwrap();
        let changes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&changes);
        let store = Arc::new(
            ServiceLogStore::open(
                dir.path().to_path_buf(),
                Box::new(move || {
                    counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }),
            )
            .unwrap(),
        );
        // The window's view of the SAME store the API writes to.
        let window = view(&store);
        let source: &dyn LogSource = window.as_ref();

        assert!(source.services().is_empty());
        assert!(!source.take_changed(), "nothing changed at open");

        let params = LogsAppendParams {
            service: "agterm".to_owned(),
            entries: vec![
                LogEntryWire {
                    level: LogLevel::Error,
                    message: "boom".to_owned(),
                    ts: Some(1_000),
                },
                LogEntryWire {
                    level: LogLevel::Info,
                    message: "and then this".to_owned(),
                    ts: None, // stamped by the server's clock
                },
            ],
        };
        assert_eq!(append(&store, params, 2_000).unwrap().stored, 2);
        assert_eq!(changes.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(
            store.worst_attention(),
            Some(UnreadKind::Error),
            "the pet's pill dot follows the unseen error"
        );

        let services = source.services();
        assert_eq!(
            services,
            vec![LogService {
                id: "agterm".to_owned(),
                unread: Some(UnreadKind::Error),
            }]
        );
        let lines = source.lines("agterm");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].ts_ms, 1_000);
        assert_eq!(lines[0].level, LogLevel::Error);
        assert_eq!(lines[0].text, "boom");
        assert_eq!(lines[1].ts_ms, 2_000, "an absent `ts` became `now_ms`");
        assert_eq!(lines[1].text, "and then this");

        assert!(source.take_changed(), "the append raised the flag");
        assert!(!source.take_changed(), "taken once");

        source.mark_read("agterm");
        assert_eq!(source.services()[0].unread, None, "the dot is gone");
        assert_eq!(store.worst_attention(), None, "the pet's dot is gone too");
        assert!(source.take_changed(), "marking read is a change");
        // Already read: no-op — no new change (this stops a refresh loop).
        source.mark_read("agterm");
        assert!(
            !source.take_changed(),
            "a no-op mark_read must not raise the flag again"
        );

        source.clear("agterm").unwrap();
        assert!(source.services().is_empty(), "Clear removes the service");
        assert!(source.lines("agterm").is_empty());
    }
}
