//! The service log store (plan 12): one append-only file per service,
//! plus a sidecar that remembers where the user stopped reading.
//!
//! Directory layout:
//!
//! ```text
//! <root>/agterm.log            one file per service (see [`crate::format`])
//! <root>/deploy.log
//! <root>/_read_offsets.json    {"agterm": 1234, "deploy": 98765}
//! ```
//!
//! The store is the single writer of the files and of the sidecar. One
//! mutex covers every operation; each one is short (an append, a tail
//! read of at most [`VIEW_TAIL_BYTES`], or a sidecar rewrite), so server
//! handler threads and the main thread can share it without contention
//! that matters.
//!
//! Unread model: a service has unseen logs when its file is longer than
//! its read offset. The worst unseen kind is kept in memory — computed
//! from the file once at [`ServiceLogStore::open`], then maintained from
//! the levels of appended entries (no scan on the ingest path).
//!
//! Change notification: every real change sets an atomic flag and calls
//! the `on_change` callback outside the lock. The render loop uses the
//! callback to repaint the pet pill and the flag to refresh the logs
//! window once per burst.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use fastpets_protocol::{LogAppendOutcome, LogsAppendParams, UnreadKind, service_shape_ok};

use crate::format::{LogLine, encode_line, parse_entries, worst_kind};

/// How much of a file [`ServiceLogStore::lines`] reads: the newest tail.
/// Files are unbounded by decision, so a big file must stay cheap.
pub const VIEW_TAIL_BYTES: u64 = 256 * 1024;
/// How much of the unread region [`ServiceLogStore::open`] scans per
/// service to find the worst unseen kind.
pub const UNREAD_SCAN_CAP_BYTES: u64 = 1024 * 1024;
/// The sidecar file name inside the root.
pub const SIDECAR_FILE: &str = "_read_offsets.json";
/// The log file extension.
const LOG_EXT: &str = "log";

/// One service as the sidebar shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogService {
    pub id: String,
    /// `None` when the service is fully read.
    pub unread: Option<UnreadKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ServiceState {
    /// File length (in bytes) at the time the user last read the service.
    read_offset: u64,
    /// The worst kind among the bytes after `read_offset`.
    worst: Option<UnreadKind>,
}

/// The lock-free answer for the pet pill, as one atomic byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Attention {
    None = 0,
    Warn = 1,
    Error = 2,
}

impl Attention {
    fn encode(kind: Option<UnreadKind>) -> u8 {
        match kind {
            None => Self::None as u8,
            Some(UnreadKind::Plain) => Self::None as u8,
            Some(UnreadKind::Warn) => Self::Warn as u8,
            Some(UnreadKind::Error) => Self::Error as u8,
        }
    }

    fn decode(byte: u8) -> Option<UnreadKind> {
        match byte {
            1 => Some(UnreadKind::Warn),
            2 => Some(UnreadKind::Error),
            _ => None,
        }
    }
}

/// The shared, thread-safe store. Cheap to clone via an `Arc`; the bin
/// owns one and shares it with the server backend and the renderer.
pub struct ServiceLogStore {
    root: PathBuf,
    state: Mutex<HashMap<String, ServiceState>>,
    /// The worst `Warn` / `Error` kind over all services (plain unseen
    /// logs do not count) — read on every paint, so never behind the lock.
    attention: AtomicU8,
    /// Set on every real change; the logs window takes it once per burst.
    changed: AtomicBool,
    on_change: Box<dyn Fn() + Send + Sync>,
}

impl ServiceLogStore {
    /// Open (create if missing) the directory, load the sidecar, and
    /// discover every `<service>.log` whose name is a valid service id.
    /// For each service the unread region (bounded to the newest
    /// [`UNREAD_SCAN_CAP_BYTES`]) is scanned once for its worst kind —
    /// this is what brings the dots back after a restart.
    pub fn open(root: PathBuf, on_change: Box<dyn Fn() + Send + Sync>) -> io::Result<Self> {
        fs::create_dir_all(&root)?;
        let offsets = load_offsets(&root);
        let mut state = HashMap::new();
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_file() {
                continue;
            }
            let Some(id) = service_id_from_path(&path) else {
                continue;
            };
            let read_offset = offsets.get(&id).copied().unwrap_or(0);
            let worst = unread_worst(&path, read_offset);
            state.insert(id, ServiceState { read_offset, worst });
        }
        let store = Self {
            root,
            state: Mutex::new(state),
            attention: AtomicU8::new(0),
            changed: AtomicBool::new(false),
            on_change,
        };
        store.recompute_attention();
        Ok(store)
    }

    /// Append already validated entries (the protocol stage guarantees
    /// the shapes). Entries without `ts` get `now_ms`. A write error
    /// answers `Err` and leaves the unread state as it was.
    pub fn append(&self, params: &LogsAppendParams, now_ms: u64) -> io::Result<LogAppendOutcome> {
        debug_assert!(
            service_shape_ok(&params.service),
            "validated by the protocol"
        );
        let mut body = String::new();
        for entry in &params.entries {
            let ts = entry.ts.unwrap_or(now_ms);
            body.push_str(&encode_line(ts, entry.level, &entry.message));
        }
        let kind = params
            .entries
            .iter()
            .map(|entry| entry.level.unread_kind())
            .reduce(|a, b| a.worse(b))
            .unwrap_or(UnreadKind::Plain);

        let mut state = self.state.lock().expect("service log store mutex");
        let path = self.path_for(&params.service);
        // `len_before` = file length before this append (0 for a new file).
        let len_before = append_bytes(&path, body.as_bytes())?;
        let service = state.entry(params.service.clone()).or_insert(ServiceState {
            read_offset: 0,
            worst: None,
        });
        // Fully read before → the new entries are the only unseen ones;
        // otherwise the worst kind can only go up.
        service.worst = Some(if service.read_offset >= len_before {
            kind
        } else {
            service.worst.unwrap_or(kind).worse(kind)
        });
        self.recompute_attention_locked(&state);
        drop(state);
        self.notify();
        Ok(LogAppendOutcome {
            stored: u16::try_from(params.entries.len()).unwrap_or(u16::MAX),
        })
    }

    /// Every known service, alphabetical by id.
    pub fn services(&self) -> Vec<LogService> {
        let state = self.state.lock().expect("service log store mutex");
        let sorted: BTreeMap<&String, &ServiceState> = state.iter().collect();
        sorted
            .into_iter()
            .map(|(id, service)| LogService {
                id: id.clone(),
                unread: service.worst,
            })
            .collect()
    }

    /// The newest entries of one service, oldest first (at most the last
    /// [`VIEW_TAIL_BYTES`] of the file). A read error logs one warning
    /// and answers empty.
    pub fn lines(&self, service: &str) -> Vec<LogLine> {
        let _state = self.state.lock().expect("service log store mutex");
        let path = self.path_for(service);
        match read_tail(&path, VIEW_TAIL_BYTES) {
            Ok(bytes) => parse_entries(&bytes),
            Err(err) => {
                tracing::warn!(service, error = %err, "cannot read service log file");
                Vec::new()
            }
        }
    }

    /// Mark a service read: the read offset moves to the end of the file
    /// and the sidecar is rewritten. A service that is already fully
    /// read is a no-op — no changed flag, no callback (this stops a
    /// refresh loop between the logs window and the render loop).
    pub fn mark_read(&self, service: &str) {
        let mut state = self.state.lock().expect("service log store mutex");
        let Some(service_state) = state.get_mut(service) else {
            return;
        };
        let len = file_len(&self.path_for(service));
        if service_state.read_offset >= len && service_state.worst.is_none() {
            return;
        }
        service_state.read_offset = len;
        service_state.worst = None;
        self.persist_offsets(&state);
        self.recompute_attention_locked(&state);
        drop(state);
        self.notify();
    }

    /// Delete the file and the read state of a service. The service
    /// leaves the list until it logs again.
    pub fn clear(&self, service: &str) -> io::Result<()> {
        let mut state = self.state.lock().expect("service log store mutex");
        let previous = state.remove(service);
        let path = self.path_for(service);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                // Put the state back: nothing changed.
                if let Some(previous) = previous {
                    state.insert(service.to_owned(), previous);
                }
                return Err(err);
            }
        }
        self.persist_offsets(&state);
        self.recompute_attention_locked(&state);
        drop(state);
        self.notify();
        Ok(())
    }

    /// The worst `Warn` / `Error` kind over all services; `None` when no
    /// service has an unseen warning or error. Lock-free: the render
    /// loop calls it on every paint.
    pub fn worst_attention(&self) -> Option<UnreadKind> {
        Attention::decode(self.attention.load(Ordering::Relaxed))
    }

    /// `true` once per change since the last call. The logs window calls
    /// it on every wake and refreshes at most once per burst.
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::Relaxed)
    }

    /// The directory the files live in.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path_for(&self, service: &str) -> PathBuf {
        self.root.join(format!("{service}.{LOG_EXT}"))
    }

    fn sidecar_path(&self) -> PathBuf {
        self.root.join(SIDECAR_FILE)
    }

    /// Fold every service's worst kind into the atomic byte. Called under
    /// the state lock.
    fn recompute_attention_locked(&self, state: &HashMap<String, ServiceState>) {
        let worst = state
            .values()
            .filter_map(|service| service.worst)
            .filter_map(|kind| kind.attention())
            .reduce(|a, b| a.worse(b));
        self.attention
            .store(Attention::encode(worst), Ordering::Relaxed);
    }

    fn recompute_attention(&self) {
        let state = self.state.lock().expect("service log store mutex");
        self.recompute_attention_locked(&state);
    }

    /// Rewrite the sidecar atomically (`<file>.tmp`, then rename). A
    /// failure is a warning only: the in-memory state is already right,
    /// and a restart then shows a dot that one click clears.
    fn persist_offsets(&self, state: &HashMap<String, ServiceState>) {
        let offsets: BTreeMap<&str, u64> = state
            .iter()
            .map(|(id, service)| (id.as_str(), service.read_offset))
            .collect();
        let path = self.sidecar_path();
        let tmp = path.with_extension("json.tmp");
        let write = || -> io::Result<()> {
            let body = serde_json::to_vec_pretty(&offsets)?;
            fs::write(&tmp, body)?;
            fs::rename(&tmp, &path)
        };
        if let Err(err) = write() {
            tracing::warn!(error = %err, "cannot save the service log read offsets");
        }
    }

    fn notify(&self) {
        self.changed.store(true, Ordering::Relaxed);
        (self.on_change)();
    }
}

/// `agterm.log` → `agterm`; anything else (other extension, invalid id
/// shape, non-UTF-8) → `None`.
fn service_id_from_path(path: &Path) -> Option<String> {
    if path.extension()?.to_str()? != LOG_EXT {
        return None;
    }
    let id = path.file_stem()?.to_str()?;
    service_shape_ok(id).then(|| id.to_owned())
}

/// Read the sidecar. Missing → empty. Damaged → empty plus one warning.
fn load_offsets(root: &Path) -> BTreeMap<String, u64> {
    let path = root.join(SIDECAR_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(err) => {
            tracing::warn!(error = %err, "cannot read the service log read offsets");
            return BTreeMap::new();
        }
    };
    match serde_json::from_str(&text) {
        Ok(offsets) => offsets,
        Err(err) => {
            tracing::warn!(error = %err, "service log read offsets damaged: every log counts as unread");
            BTreeMap::new()
        }
    }
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |meta| meta.len())
}

/// Append `bytes` to `path`, healing an interrupted last line first.
/// Returns the file length BEFORE the append.
fn append_bytes(path: &Path, bytes: &[u8]) -> io::Result<u64> {
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    let len = file.metadata()?.len();
    if len > 0 {
        // A crash mid-write leaves a line without `\n`: finish it so the
        // next entry starts on its own line (the reader ignores the
        // partial line until then).
        let mut last = [0u8; 1];
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            file.write_all(b"\n")?;
        }
    }
    file.write_all(bytes)?;
    file.flush()?;
    Ok(len)
}

/// Read `[start, end)` of a file.
fn read_range(path: &Path, start: u64, end: u64) -> io::Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(end - start).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The newest `cap` bytes of a file.
fn read_tail(path: &Path, cap: u64) -> io::Result<Vec<u8>> {
    let len = fs::File::open(path)?.metadata()?.len();
    let start = len.saturating_sub(cap);
    read_range(path, start, len)
}

/// The worst kind among the bytes after `read_offset`, scanning at most
/// the newest [`UNREAD_SCAN_CAP_BYTES`] of that region.
fn unread_worst(path: &Path, read_offset: u64) -> Option<UnreadKind> {
    let Ok(file) = fs::File::open(path) else {
        return None;
    };
    let Ok(len) = file.metadata().map(|meta| meta.len()) else {
        return None;
    };
    if len <= read_offset {
        return None;
    }
    let start = read_offset.max(len.saturating_sub(UNREAD_SCAN_CAP_BYTES));
    match read_range(path, start, len) {
        Ok(bytes) => Some(worst_kind(&parse_entries(&bytes)).unwrap_or(UnreadKind::Plain)),
        Err(err) => {
            tracing::warn!(error = %err, "cannot scan a service log for unseen levels");
            Some(UnreadKind::Plain)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fastpets_protocol::{LogEntryWire, LogLevel};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    fn entry(level: LogLevel, message: &str) -> LogEntryWire {
        LogEntryWire {
            level,
            message: message.to_owned(),
            ts: None,
        }
    }

    fn params(service: &str, entries: Vec<LogEntryWire>) -> LogsAppendParams {
        LogsAppendParams {
            service: service.to_owned(),
            entries,
        }
    }

    fn ids(services: &[LogService]) -> Vec<(&str, Option<UnreadKind>)> {
        services
            .iter()
            .map(|service| (service.id.as_str(), service.unread))
            .collect()
    }

    /// A store in a fresh temp dir with a counting change callback.
    struct Fixture {
        dir: TempDir,
        store: ServiceLogStore,
        changes: Arc<AtomicUsize>,
    }

    fn fixture() -> Fixture {
        let dir = TempDir::new().unwrap();
        let changes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&changes);
        let store = ServiceLogStore::open(
            dir.path().join("service-logs"),
            Box::new(move || {
                counter.fetch_add(1, Ordering::Relaxed);
            }),
        )
        .unwrap();
        Fixture {
            dir,
            store,
            changes,
        }
    }

    impl Fixture {
        /// Drop this store and open a new one on the same directory (a
        /// restart of fastpets). The old temp dir guard moves into the
        /// new fixture so the directory stays alive.
        fn restart(self) -> Fixture {
            let root = self.store.root().to_path_buf();
            reopen(&root, self.dir)
        }

        fn changes(&self) -> usize {
            self.changes.load(Ordering::Relaxed)
        }
    }

    fn reopen(root: &Path, dir: TempDir) -> Fixture {
        let changes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&changes);
        let store = ServiceLogStore::open(
            root.to_path_buf(),
            Box::new(move || {
                counter.fetch_add(1, Ordering::Relaxed);
            }),
        )
        .unwrap();
        Fixture {
            dir,
            store,
            changes,
        }
    }

    #[test]
    fn a_fresh_store_has_no_services_and_no_attention() {
        let fx = fixture();
        assert!(fx.store.services().is_empty());
        assert_eq!(fx.store.worst_attention(), None);
        assert!(!fx.store.take_changed());
        assert!(fx.store.root().is_dir());
    }

    #[test]
    fn append_writes_the_file_and_marks_unread() {
        let fx = fixture();
        fx.store
            .append(
                &params("agterm", vec![entry(LogLevel::Info, "started")]),
                1_000,
            )
            .unwrap();
        let lines = fx.store.lines("agterm");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].ts_ms, 1_000, "an entry without ts gets now_ms");
        assert_eq!(lines[0].level, LogLevel::Info);
        assert_eq!(lines[0].text, "started");
        // The file on disk holds the exact line.
        let text = fs::read_to_string(fx.store.root().join("agterm.log")).unwrap();
        assert_eq!(text, "1970-01-01T00:00:01.000Z INFO  started\n");
        assert_eq!(
            ids(&fx.store.services()),
            vec![("agterm", Some(UnreadKind::Plain))]
        );
        // Plain unseen logs never reach the pet.
        assert_eq!(fx.store.worst_attention(), None);
        // One change notification per append.
        assert_eq!(fx.changes(), 1);
        assert!(fx.store.take_changed());
        assert!(!fx.store.take_changed(), "the flag is taken once");
    }

    #[test]
    fn unread_kinds_follow_levels_and_red_wins() {
        let fx = fixture();
        let store = &fx.store;
        store
            .append(&params("plain", vec![entry(LogLevel::Debug, "d")]), 0)
            .unwrap();
        store
            .append(&params("warn", vec![entry(LogLevel::Warn, "w")]), 0)
            .unwrap();
        store
            .append(&params("error", vec![entry(LogLevel::Error, "e")]), 0)
            .unwrap();
        assert_eq!(
            ids(&store.services()),
            vec![
                ("error", Some(UnreadKind::Error)),
                ("plain", Some(UnreadKind::Plain)),
                ("warn", Some(UnreadKind::Warn)),
            ]
        );
        // The worst attention over all services is the error.
        assert_eq!(store.worst_attention(), Some(UnreadKind::Error));
        // Reading the error service leaves the warning.
        store.mark_read("error");
        assert_eq!(store.worst_attention(), Some(UnreadKind::Warn));
        store.mark_read("warn");
        assert_eq!(store.worst_attention(), None, "plain never counts");
        // Error beats warn inside one batch, and across batches.
        store
            .append(
                &params(
                    "mixed",
                    vec![entry(LogLevel::Warn, "w"), entry(LogLevel::Error, "e")],
                ),
                0,
            )
            .unwrap();
        assert_eq!(
            store
                .services()
                .into_iter()
                .find(|service| service.id == "mixed")
                .unwrap()
                .unread,
            Some(UnreadKind::Error)
        );
        // An unread service can only get worse: plain → error.
        store
            .append(
                &params("plain", vec![entry(LogLevel::Error, "later error")]),
                0,
            )
            .unwrap();
        assert_eq!(
            store
                .services()
                .into_iter()
                .find(|service| service.id == "plain")
                .unwrap()
                .unread,
            Some(UnreadKind::Error)
        );
    }

    #[test]
    fn mark_read_persists_and_is_a_no_op_when_fully_read() {
        let fx = fixture();
        let store = &fx.store;
        store
            .append(&params("svc", vec![entry(LogLevel::Error, "e")]), 0)
            .unwrap();
        // Take the append's change first: the no-op below must not set it.
        assert!(store.take_changed());
        let before = fx.changes();
        store.mark_read("svc");
        assert_eq!(fx.changes(), before + 1, "a real change notifies");
        assert_eq!(ids(&store.services()), vec![("svc", None)]);
        // The sidecar holds the offset = the file length.
        let len = fs::metadata(store.root().join("svc.log")).unwrap().len();
        let sidecar = fs::read_to_string(store.root().join(SIDECAR_FILE)).unwrap();
        assert_eq!(sidecar, format!("{{\n  \"svc\": {len}\n}}"));
        // Take the real change's flag, then a second read is a pure no-op:
        // no callback, no flag.
        assert!(store.take_changed());
        store.mark_read("svc");
        assert_eq!(fx.changes(), before + 1, "a no-op does not notify");
        assert!(!store.take_changed());
        // An unknown service is a no-op too.
        store.mark_read("nope");
        assert_eq!(fx.changes(), before + 1);
        // New lines after a read are unread again (plain: no pet dot).
        store
            .append(&params("svc", vec![entry(LogLevel::Info, "more")]), 0)
            .unwrap();
        assert_eq!(
            ids(&store.services()),
            vec![("svc", Some(UnreadKind::Plain))]
        );
    }

    #[test]
    fn restart_keeps_the_dots() {
        let fx = fixture();
        fx.store
            .append(&params("broken", vec![entry(LogLevel::Error, "e")]), 0)
            .unwrap();
        fx.store
            .append(&params("fine", vec![entry(LogLevel::Info, "i")]), 0)
            .unwrap();
        fx.store
            .append(&params("loud", vec![entry(LogLevel::Warn, "w")]), 0)
            .unwrap();
        fx.store.mark_read("fine");
        // A restart: the unread dots come back from the files + sidecar.
        let fx = fx.restart();
        assert_eq!(
            ids(&fx.store.services()),
            vec![
                ("broken", Some(UnreadKind::Error)),
                ("fine", None),
                ("loud", Some(UnreadKind::Warn)),
            ]
        );
        assert_eq!(fx.store.worst_attention(), Some(UnreadKind::Error));
        // A second restart after reading everything: all clear.
        fx.store.mark_read("broken");
        fx.store.mark_read("loud");
        let fx = fx.restart();
        assert_eq!(
            ids(&fx.store.services()),
            vec![("broken", None), ("fine", None), ("loud", None)]
        );
        assert_eq!(fx.store.worst_attention(), None);
    }

    #[test]
    fn pre_existing_files_without_a_sidecar_count_as_unread() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("service-logs");
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("old.log"),
            "1970-01-01T00:00:00.000Z ERROR ancient\n  at somewhere\n",
        )
        .unwrap();
        // Files that are not services are ignored.
        fs::write(root.join("notes.txt"), "x").unwrap();
        fs::write(root.join(".hidden.log"), "x").unwrap();
        fs::write(root.join("bad id.log"), "x").unwrap();
        fs::create_dir_all(root.join("dir.log")).unwrap();
        let fx = reopen(&root, dir);
        assert_eq!(
            ids(&fx.store.services()),
            vec![("old", Some(UnreadKind::Error))]
        );
        assert_eq!(fx.store.lines("old")[0].text, "ancient\n  at somewhere");
    }

    #[test]
    fn clear_removes_the_file_and_the_state() {
        let fx = fixture();
        let store = &fx.store;
        store
            .append(&params("a", vec![entry(LogLevel::Error, "e")]), 0)
            .unwrap();
        store
            .append(&params("b", vec![entry(LogLevel::Warn, "w")]), 0)
            .unwrap();
        let before = fx.changes();
        store.clear("a").unwrap();
        assert_eq!(fx.changes(), before + 1);
        assert_eq!(ids(&store.services()), vec![("b", Some(UnreadKind::Warn))]);
        assert!(!store.root().join("a.log").exists());
        assert!(
            !fs::read_to_string(store.root().join(SIDECAR_FILE))
                .unwrap()
                .contains("\"a\"")
        );
        assert_eq!(store.worst_attention(), Some(UnreadKind::Warn));
        // The service returns with its next log.
        store
            .append(&params("a", vec![entry(LogLevel::Info, "back")]), 0)
            .unwrap();
        assert_eq!(store.lines("a").len(), 1);
        assert_eq!(
            ids(&store.services()),
            vec![
                ("a", Some(UnreadKind::Plain)),
                ("b", Some(UnreadKind::Warn))
            ]
        );
        // Clearing an unknown service succeeds and changes nothing.
        let before = fx.changes();
        store.clear("nope").unwrap();
        assert_eq!(fx.changes(), before + 1, "the sidecar was rewritten");
        assert_eq!(store.services().len(), 2);
    }

    #[test]
    fn multi_line_messages_read_back_as_one_entry() {
        let fx = fixture();
        fx.store
            .append(
                &params(
                    "svc",
                    vec![entry(
                        LogLevel::Error,
                        "boom\n    at main.rs:42\n    at lib.rs:7",
                    )],
                ),
                5_000,
            )
            .unwrap();
        let lines = fx.store.lines("svc");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "boom\n    at main.rs:42\n    at lib.rs:7");
        assert_eq!(lines[0].level, LogLevel::Error);
        // And across an app restart (the continuation lines are re-read
        // from disk, not from memory).
        let fx = fx.restart();
        assert_eq!(fx.store.lines("svc")[0].text, lines[0].text);
    }

    #[test]
    fn an_interrupted_last_line_is_ignored_then_healed() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("service-logs");
        fs::create_dir_all(&root).unwrap();
        // A crash left a partial line in the file.
        fs::write(
            root.join("svc.log"),
            "1970-01-01T00:00:00.000Z INFO  one\n1970-01-01T00:00:01.000Z INFO  inter",
        )
        .unwrap();
        let fx = reopen(&root, dir);
        assert_eq!(
            fx.store.lines("svc").len(),
            1,
            "the partial line is not shown"
        );
        // The next append finishes the broken line, then writes its own.
        fx.store
            .append(&params("svc", vec![entry(LogLevel::Error, "two")]), 2_000)
            .unwrap();
        let text = fs::read_to_string(root.join("svc.log")).unwrap();
        assert!(
            text.ends_with("INFO  inter\n1970-01-01T00:00:02.000Z ERROR two\n"),
            "file: {text:?}"
        );
        let lines = fx.store.lines("svc");
        assert_eq!(lines.len(), 3, "the healed line is a complete entry now");
        assert_eq!(lines[2].text, "two");
    }

    #[test]
    fn a_large_file_reads_only_its_tail() {
        let fx = fixture();
        let store = &fx.store;
        // ~1 MB: each line is 32 bytes, so 40_000 lines exceed the tail cap.
        for i in 0..400 {
            let entries: Vec<LogEntryWire> = (0..100)
                .map(|j| entry(LogLevel::Info, &format!("line {}-{}", i, j)))
                .collect();
            store.append(&params("big", entries), i).unwrap();
        }
        let len = fs::metadata(store.root().join("big.log")).unwrap().len();
        assert!(
            len > VIEW_TAIL_BYTES,
            "file must exceed the tail cap: {len}"
        );
        let lines = store.lines("big");
        let expected_max = VIEW_TAIL_BYTES as usize / 32 + 2;
        assert!(
            lines.len() <= expected_max,
            "tail read returned {} lines (cap ≈ {expected_max})",
            lines.len()
        );
        assert!(!lines.is_empty());
        // The newest entry is last.
        assert!(lines.last().unwrap().text.ends_with("line 399-99"));
        // The oldest shown entry is not the first one written.
        assert!(!lines[0].text.starts_with("line 0-"));
    }

    #[test]
    fn the_startup_scan_reads_at_most_the_cap() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("service-logs");
        fs::create_dir_all(&root).unwrap();
        // A 2 MB file whose only error sits far before the 1 MB tail: the
        // scan finds no warning → the service counts as plain unseen.
        let mut text = String::new();
        text.push_str(&encode_line(0, LogLevel::Error, "old error\n  at far away"));
        while text.len() < 2 * 1024 * 1024 {
            text.push_str("1970-01-01T00:00:00.000Z INFO  padding entry to fill the file\n");
        }
        fs::write(root.join("svc.log"), &text).unwrap();
        let fx = reopen(&root, dir);
        assert_eq!(
            ids(&fx.store.services()),
            vec![("svc", Some(UnreadKind::Plain))]
        );
        // A fresh unread error inside the tail is found.
        fx.store
            .append(&params("svc", vec![entry(LogLevel::Error, "recent")]), 0)
            .unwrap();
        assert_eq!(
            ids(&fx.store.services()),
            vec![("svc", Some(UnreadKind::Error))]
        );
    }

    #[test]
    fn a_damaged_sidecar_counts_everything_unread() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("service-logs");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("svc.log"), "1970-01-01T00:00:00.000Z WARN  w\n").unwrap();
        fs::write(root.join(SIDECAR_FILE), "{not json").unwrap();
        let fx = reopen(&root, dir);
        assert_eq!(
            ids(&fx.store.services()),
            vec![("svc", Some(UnreadKind::Warn))]
        );
    }

    #[test]
    fn service_ids_from_paths() {
        let id = |name: &str| service_id_from_path(Path::new(name));
        assert_eq!(id("agterm.log").as_deref(), Some("agterm"));
        assert_eq!(id("/x/y/ws.dev_1-x.log").as_deref(), Some("ws.dev_1-x"));
        assert_eq!(id("agterm.log.txt"), None);
        assert_eq!(id("_read_offsets.json"), None);
        assert_eq!(id(".hidden.log"), None);
        assert_eq!(id("a b.log"), None);
        assert_eq!(id("noext"), None);
    }

    #[test]
    fn attention_byte_round_trips() {
        for kind in [None, Some(UnreadKind::Plain)] {
            assert_eq!(Attention::decode(Attention::encode(kind)), None);
        }
        for kind in [UnreadKind::Warn, UnreadKind::Error] {
            assert_eq!(Attention::decode(Attention::encode(Some(kind))), Some(kind));
        }
    }
}
