# Plan 12 — Service Logs (Ingestion, Files, Viewer Window, Unread Dots)

> Other services send log lines to fastpets through a new API method
> `logs.append`. fastpets stores each service in its own file under a data
> directory. A new status-menu item **Open logs** shows a native macOS
> window: a sidebar of service ids with unread dots, and the log lines of
> the selected service on the right. Unread `warn` / `error` logs also put a
> yellow or red dot into the pet's status pill. Crates: `fastpets-protocol`
> (wire types), new `fastpets-logs` (file store), `fastpets-server`
> (dispatch + rate bucket), `fastpets-render` (pill dot, AppKit window,
> menu item), `fastpets` bin (wiring, config).

## Problem

The user runs several services on the machine and has no single place that
shows when one of them breaks. fastpets already has a local TCP API, a token,
a status-bar menu, and a pet that shows the state of a provider. The user
wants to use fastpets as the log sink:

- A menu item **Open logs**.
- A window with a left sidebar of service ids. A service with unseen logs
  has a dot: white when no unseen log is an error, red when an unseen log is
  an error, yellow when an unseen log is a warning.
- Selecting a service clears its dot and shows its log lines on the right.
- When a service has unseen `warn` or `error` logs, the pet's **Working**
  (or **Blocked**) pill shows a yellow or red dot. When the pet is idle and
  has no pill, a white pill with the text **You have unread logs** and a dot
  appears. Plain unseen logs (`trace` / `debug` / `info`) never change the
  pet.
- A **Clear** button in the window deletes the logs of the selected service.
- Log files live in a data directory, one file per service.

Constraints in the code that shape the solution:

- The API is one request per connection, NDJSON, with a 4096-byte line cap
  and one shared token (`plans/04-tcp-api-plan.md`).
- The per-IP rate limit is 60 requests per 60 s and is shared by all
  methods. A service that sends logs more than once a second would use the
  budget that agterm needs for `pet.react` / `sessions.report`.
- `fastpets-render` draws the pet with winit + wgpu and a CPU rasterizer.
  It has no list, no scroll view, and no text selection.
- The frame loop has a strict rule: the timer `Wake` is the only
  animation-driven redraw source, and input events do not repaint.
- Pure crates never read config and never touch the file system of the
  user. The bin translates config into constructor arguments.

## Decisions (user, 2026-12-06)

1. **Transport**: a new method on the existing `fastpets-remote` v1 API.
   Same port, same token, same framing. No second listener.
2. **Viewer**: a native AppKit window built with `objc2` inside
   `fastpets-render`, in the `status_item.rs` pattern. macOS only. On other
   systems the module is a no-op shim and the crate still compiles.
3. **Storage directory**: the platform data directory,
   `dirs::data_local_dir()/fastpets/service-logs`. This is
   `~/Library/Application Support/fastpets/service-logs` on macOS and
   `~/.local/share/fastpets/service-logs` on Linux. A config key overrides it.
4. **Unread state persists**: a sidecar file in the logs directory stores the
   last-read position of each service. Dots come back after a restart of
   fastpets.
5. **Retention**: unbounded. A file shrinks only when the user presses
   **Clear**. The reader therefore reads only the tail of a file.

## Decisions (architect, 2026-12-06) — confirm or change at approval

- **Dot priority**: red wins over yellow, yellow wins over white. A service
  with an unseen error and an unseen warning shows a red dot.
- **Levels**: `trace | debug | info | warn | error`, lowercase on the wire.
- **Batching**: one request carries 1..=64 entries. This keeps a service
  inside the rate limit.
- **Separate rate bucket**: `logs.append` has its own budget of 600 requests
  per 60 s per IP. The budget of all other methods stays 60 per 60 s. Log
  traffic can then never starve the pet methods.
- **File format**: plain text, one entry per line,
  `YYYY-MM-DDTHH:MM:SS.mmmZ LEVEL message`. `LEVEL` is padded to 5
  characters (`TRACE`, `DEBUG`, `INFO `, `WARN `, `ERROR`). Time is UTC.
  The file stays readable with `tail -f`.
- **Multi-line messages**: `message` permits `\n` and `\t` (a stack trace is
  one message). Every other control character is rejected. A line that does
  not start with a time stamp is a continuation line of the entry above it.
- **Clear removes the service**: **Clear** deletes the file and the read
  position of the service. The service leaves the sidebar until it sends a
  log again.
- **Sidebar order**: alphabetical by service id.
- **Time in the window**: local time, format `MM-dd HH:mm:ss`. The file
  stays UTC.
- **Headless parity**: `fastpets run --headless` also accepts `logs.append`
  and writes the files. The dots appear at the next windowed start.

## Design

### 1. Wire — `fastpets-protocol`

Request and answer:

```json
{"id":"l1","protocol":"fastpets-remote","version":1,"token":"…","method":"logs.append","params":{"service":"agterm","entries":[{"level":"error","message":"boom\n    at main.rs:42"},{"level":"info","message":"started","ts":1765015872345}]}}
{"id":"l1","ok":true,"result":{"stored":2}}
```

Params rules. Every violation is `invalid_params`.

- `params` has exactly the keys `service` and `entries`.
- `service`: 1..=64 characters. The first character is ASCII alphanumeric.
  Every character is in `[A-Za-z0-9._-]`. The id becomes a file name
  `<service>.log`, so `/` and a leading dot are impossible.
- `entries`: an array of 1..=64 objects. Each object has exactly `level`
  and `message`, plus the optional key `ts`.
- `level`: one of the five levels.
- `message`: 1..=2048 characters. Permitted control characters: `\n`,
  `\t`. All other characters below 0x20 and 0x7f are rejected.
- `ts`: optional integer, milliseconds since the Unix epoch,
  0..=253_402_300_799_999 (the end of year 9999). When absent, fastpets
  uses the time of receipt.

New public items:

```rust
pub enum LogLevel { Trace, Debug, Info, Warn, Error }   // as_str, FromStr, ALL
pub enum UnreadKind { Plain, Warn, Error }              // worse(), attention()
pub struct LogEntryWire { pub level: LogLevel, pub message: String, pub ts: Option<u64> }
pub struct LogsAppendParams { pub service: String, pub entries: Vec<LogEntryWire> }
pub struct LogAppendOutcome { pub stored: u16 }
pub const MAX_LOG_SERVICE_CHARS: usize = 64;
pub const MAX_LOG_ENTRIES: usize = 64;
pub const MAX_LOG_MESSAGE_CHARS: usize = 2048;
pub const MAX_LOG_TS_MS: u64 = 253_402_300_799_999;
pub fn service_shape_ok(service: &str) -> bool;
pub fn log_message_shape_ok(message: &str) -> bool;
pub enum Call { /* … */ LogsAppend(LogsAppendParams) }
```

`UnreadKind` drives every dot. `LogLevel::unread_kind()` maps
`trace|debug|info` to `Plain`, `warn` to `Warn`, `error` to `Error`.
`UnreadKind::worse(self, other)` returns the more severe kind.
`UnreadKind::attention(self)` returns `None` for `Plain` and `Some(kind)`
for `Warn` and `Error`. Only these two kinds reach the pet.

The 4096-byte line cap bounds the whole request. A batch that is too large
is cut by the client into more requests.

### 2. File store — new crate `fastpets-logs`

Dependencies: `fastpets-protocol`, `serde`, `serde_json`, `tracing`;
`tempfile` for tests. The crate does no windowing and no network. It reads
the clock only as a parameter (`now_ms`), so its tests are deterministic.

Layout of the directory:

```
<root>/agterm.log            one file per service, append-only
<root>/deploy.log
<root>/_read_offsets.json    sidecar: {"agterm": 1234, "deploy": 98765}
```

Module layout: `format.rs` (pure: time conversion, line encoder and
parser) and `store.rs` (`ServiceLogStore`).

**Line grammar.** An entry is `<time> SPACE <LEVEL> SPACE <message> LF`. A
continuation line is any line that does not start with
`YYYY-MM-DDTHH:MM:SS.mmmZ ` followed by a valid `LEVEL` token. The parser
attaches a continuation line to the entry above it. Lines before the first
entry in a read are ignored. A last line without `LF` is ignored (the
writer was interrupted). Before an append, the store writes one `LF` when
the file does not end with `LF`.

**Time conversion.** `format_utc(ms: u64) -> String` and
`parse_utc(&str) -> Option<u64>` use the days-from-civil and
civil-from-days algorithms. No time crate is added (the project keeps its
dependency list short).

**Public API.**

```rust
pub struct LogService { pub id: String, pub unread: Option<UnreadKind> }
pub struct LogLine { pub ts_ms: u64, pub level: LogLevel, pub text: String }

pub struct ServiceLogStore { /* Mutex<HashMap<String, ServiceState>>, atomics */ }

impl ServiceLogStore {
    pub fn open(root: PathBuf, on_change: Box<dyn Fn() + Send + Sync>) -> io::Result<Self>;
    pub fn append(&self, params: &LogsAppendParams, now_ms: u64) -> io::Result<LogAppendOutcome>;
    pub fn services(&self) -> Vec<LogService>;          // alphabetical by id
    pub fn lines(&self, service: &str) -> Vec<LogLine>; // newest tail, oldest first
    pub fn mark_read(&self, service: &str);
    pub fn clear(&self, service: &str) -> io::Result<()>;
    pub fn worst_attention(&self) -> Option<UnreadKind>; // lock-free read for the pill
    pub fn take_changed(&self) -> bool;                  // true once per change
    pub fn root(&self) -> &Path;
}
```

Rules:

- `open` creates the directory, reads the sidecar, and finds every `*.log`
  file whose name is a valid service id. For each service it reads the
  unread region (the bytes after the read position) and computes the worst
  unread kind. The read covers at most the last 1 MB of the file
  (`UNREAD_SCAN_CAP_BYTES`). A missing or damaged sidecar is an empty
  sidecar; a damaged sidecar also logs one `warn!`.
- `append` takes already validated params. It assigns `now_ms` to entries
  without `ts`, encodes the lines, and appends them under the lock. A write
  error returns `Err` and does not change the unread state.
- An appended entry is unread when the read position is before the end of
  the file. Then the worst unread kind of the service is updated in memory
  from the levels of the appended entries. No scan occurs.
- `services` returns the in-memory list.
- `lines` reads at most the last 256 KB of the file (`VIEW_TAIL_BYTES`) and
  parses the entries. A large file has no cost.
- `mark_read` sets the read position to the file length, clears the worst
  kind, and writes the sidecar. When the service is already fully read, the
  call is a no-op: it does not set the changed flag and it does not call
  `on_change`. This no-op rule stops a refresh loop between the window and
  the render loop.
- `clear` deletes the file and the sidecar entry of the service.
- Every real change sets an atomic flag and calls `on_change` outside the
  lock.
- `worst_attention` reads one atomic byte that holds the worst `Warn` /
  `Error` kind over all services. The render loop calls it on every paint,
  so it must not lock.

```mermaid
flowchart LR
    S[service process] -->|logs.append request| V[protocol validation]
    V -->|invalid params| E[invalid_params answer]
    V -->|validated params| D[PetBackend logs_append]
    D --> A[ServiceLogStore append]
    A --> F[service file on disk]
    A --> U[update worst unread in memory]
    U --> W[on_change callback]
    W --> R[RenderEvent Wake]
    R --> P[one pet repaint if visible]
```

### 3. Server — `fastpets-server`

- `PetBackend` gains one method:

  ```rust
  fn logs_append(&self, params: LogsAppendParams)
      -> Result<LogAppendOutcome, std::io::Error>;
  ```

- `RateLimiter` gains `with_budget(max_requests, window_ms)`. `new()` keeps
  the 60 / 60 s budget. `ServerConfig` gains `log_rate_max` (default 600)
  and `log_rate_window_ms` (default 60_000). `Shared` holds a second
  limiter. In `process`, the rate-limit step uses the log limiter when the
  method name is `logs.append`, and the standard limiter for all other
  methods. The order of the pipeline does not change.
- `dispatch`: `Call::LogsAppend(params)` calls the backend. `Ok` → the
  normal answer. `Err` → `internal`, plus one `tracing::error!` line with
  the service id, the entry count, and the error. On success, one
  `tracing::info!` line reports the service id, the entry count, and the
  number of `warn` and `error` entries.
- Log discipline: fastpets never writes a log message text into its own log.
- The doc comment of `ErrorCode::UnknownMethod` names the full method list.

### 4. Config and bin wiring

- New section `[service_logs]` with one optional key `dir`. The section is
  omitted from a saved config while `dir` is not set.
  `config::default_service_logs_dir()` returns
  `dirs::data_local_dir()/fastpets/service-logs`. The known-key lists get
  `service_logs` and `dir`. An old config loads with the default and does
  not warn.
- New module `crates/fastpets/src/service_logs.rs`:
  - `open_store(config) -> Result<Arc<ServiceLogStore>, String>`. A missing
    platform data directory with no configured `dir` is fatal (exit 1) with
    a message that names the key `service_logs.dir`.
  - `append(store, params, now_ms) -> Result<LogAppendOutcome, io::Error>`
    for both backends.
  - `impl fastpets_render::LogSource for ServiceLogStore`.
- `windowed.rs`: a second `WakeSlot` (`logs_wake`). Its `wake_fn` is the
  `on_change` callback of the store. `WindowOpts` gets three fields:
  `logs: Arc<dyn LogSource>`, `unread_logs: Box<dyn Fn() -> Option<UnreadKind>
  + Send + Sync>` (calls `worst_attention`), and `logs_wake`.
- `headless.rs`: the same store with a no-op `on_change`.
- One `tracing::info!` line at startup names the directory:
  `service logs stored in <dir>`.

### 5. Pet pill dot — `fastpets-render` `view.rs`, `ui.rs`, `window.rs`

`fastpets-render` gains dependencies on `fastpets-protocol` (`UnreadKind`,
`LogLevel`) and `fastpets-logs` (`LogService`, `LogLine`).

- `PillClass` gains `Unread`: white background `[255,255,255,232]`, dark
  text `[24,24,28,255]`. `colors()` returns the text color of each class.
  The five reaction classes keep white text.
- New constants: `PILL_DOT_DIAMETER = 8.0`, `PILL_DOT_GAP = 6.0`,
  `PILL_DOT_RING = 1.0` (logical px), and `UNREAD_PILL_LABEL =
  "You have unread logs"`.
- `pub fn dot_color(kind: UnreadKind) -> Color32`: `Warn` →
  `[250,204,21,255]`, `Error` → `[239,68,68,255]`.
- `ViewOpts` gains `unread_logs: Option<UnreadKind>`. `PillDraw` gains
  `dot: Option<Color32>`.
- Pill rule in `pet_layout`:

  | Pet state | `unread_logs` | Result |
  |---|---|---|
  | has a pill | `Some(kind)` | the pill and a dot of `dot_color(kind)` |
  | has a pill | `None` | the pill, no change |
  | idle, no pill | `Some(kind)` | a white pill, text `You have unread logs`, class `Unread`, a dot |
  | idle, no pill | `None` | no pill |

- Geometry: a dot makes the pill wider by `PILL_DOT_DIAMETER + PILL_DOT_GAP`.
  The text moves left by half of that width. The dot center is
  `PILL_PADDING_X + PILL_DOT_DIAMETER / 2` from the right edge of the pill,
  at the vertical center. The bubble stacks above the pill as today, also
  above the synthetic pill.
- `ui.rs` draws the dot after the panel and before the text: a circle with
  radius `PILL_DOT_DIAMETER / 2 + PILL_DOT_RING` in the text color of the
  class (the ring), then a circle with radius `PILL_DOT_DIAMETER / 2` in the
  dot color. The ring keeps a red dot visible on the red **Oops** pill.
- `UiKey.pill` becomes `(String, PillClass, Option<Color32>)`. A new dot
  re-rasterizes the UI layer one time. More logs of the same kind do not
  change the key and do not re-rasterize.
- `window.rs`: `view_opts()` reads `unread_logs` through the callback.
  `run()` installs the proxy into `logs_wake`. A log event then follows the
  existing `Wake` path: one repaint when the pet is visible, none when the
  pet is hidden.
- `HitLayout` needs no change. The pill rect includes the dot, so the dot
  is grabbable.

### 6. Logs window — `fastpets-render` `logs_model.rs`, `logs_window.rs`

**Seam.** `fastpets-render` defines the trait. The bin implements it.

```rust
pub trait LogSource: Send + Sync {
    fn services(&self) -> Vec<LogService>;
    fn lines(&self, service: &str) -> Vec<LogLine>;
    fn mark_read(&self, service: &str);
    fn clear(&self, service: &str) -> io::Result<()>;
    fn take_changed(&self) -> bool;
}
```

**Pure model** (`logs_model.rs`, unit-tested with a fake source):

- State: `services: Vec<LogService>`, `selected: Option<String>`.
- `apply_services(new)` returns `Reload` when the ids or the dots changed,
  and `Unchanged` otherwise. The selection stays on the same id. A selected
  id that left the list becomes `None`.
- `select(index)` sets the selected id.
- `needs_mark_read(visible)` is true when a service is selected and the
  window is visible.
- `clear_enabled()` is true when a service is selected.

**AppKit window** (`logs_window.rs`; `#[cfg(target_os = "macos")]` real
code, no-op shim elsewhere — the `status_item.rs` pattern):

- `NSWindow`, title `fastpets logs`, style `Titled | Closable | Resizable |
  Miniaturizable`, default size 820 × 480, minimum 560 × 320,
  `setReleasedWhenClosed(false)`, `setFrameAutosaveName("fastpets-logs")`.
  The close button hides the window. `show()` calls `makeKeyAndOrderFront`.
- Content: a vertical `NSSplitView`.
  - Left, 200 pt: an `NSScrollView` with an `NSTableView` (one column, no
    header, single selection). A row is a custom `NSTableCellView` subclass
    with a dot and a label.
  - Right: a vertical `NSStackView` with an `NSTextView` in an
    `NSScrollView`, and a bottom row with the **Clear** button.
- Sidebar dot colors: `systemRedColor` for `Error`, `systemYellowColor` for
  `Warn`, `whiteColor` with a thin `separatorColor` ring for `Plain` (the
  ring keeps a white dot visible on a light row). A fully read service has
  no dot.
- Text pane: monospaced system font 11 pt, not editable, selectable, no
    rich text, no quote substitution. One line per entry with the prefix
    `MM-dd HH:mm:ss LEVEL` in local time, then the message. Continuation
    lines keep the color of the entry. Level colors: `systemRedColor`
  (error), `systemOrangeColor` (warn), `textColor` (info),
  `secondaryLabelColor` (trace, debug). After a refresh the view scrolls to
  the end.
- Empty states: no selection → the text is `Select a service`. A selected
  service with no lines → `No logs`.
- Window actions never touch the store directly on the AppKit callback
  stack. The table-selection action and the **Clear** button push
  `RenderEvent::LogsSelection` and `RenderEvent::LogsClear` through the
  proxy, the same rule as the status menu. The table stores the clicked row
  index in a `Cell<Option<usize>>` before it sends the event.
- The ObjC classes carry no ivars where possible (statics hold the proxy
  and the controller, the `status_item.rs` pattern). The row cell class
  needs two ivars (the dot kind, the label). See the memory note about
  `set_ivars` and `PartialInit` in `platform-gotchas.md`.

**Controller rules** (all on the main thread, all in the loop handler):

- `OpenLogs`: create the window at the first call, then `show()`. One
  window per process.
- `show()`: `reload_sidebar()`, then `reload_pane()`, then order front.
- `reload_sidebar()`: read `services()`. `Unchanged` → no table reload.
  `Reload` → `reloadData` and restore the selection.
- `reload_pane()`: read `lines()` of the selected service, set the text,
  scroll to the end, then `mark_read`.
- `LogsSelection`: set the selection, `reload_pane()`.
- `LogsClear`: `clear()` the selected service, `reload_sidebar()`, clear
  the text. A failed clear logs one `warn!`.
- `Wake` with `take_changed() == true` and a visible window:
  `reload_sidebar()`, then `reload_pane()`. A hidden window does nothing.
  The next `show()` reads the full state. A service that the user looks at
  is therefore read as its logs arrive. A service in a hidden window stays
  unread.

```mermaid
flowchart TD
    M[menu item Open logs] -->|OpenLogs| H[loop handler]
    H --> C[LogsWindow show]
    C --> SB[reload sidebar]
    C --> PN[reload pane and mark read]
    T[sidebar row click] -->|LogsSelection| H2[loop handler]
    H2 --> PN
    B[Clear button] -->|LogsClear| H3[loop handler]
    H3 --> CL[store clear]
    CL --> SB
    L[log appended] --> W[store on_change]
    W --> K[RenderEvent Wake]
    K --> Q{window visible}
    Q -->|yes| SB
    Q -->|no| X[no work]
    PN --> MR[store mark read]
    MR --> K2[RenderEvent Wake]
    K2 --> N[no-op when fully read]
```

### 7. Menu item and loop events — `status_item.rs`, `lib.rs`, `window.rs`

- `status_item.rs`: the item `Open logs` (`OPEN_LOGS_TITLE`) after the
  caffeinate item and before the separator. Action `fastpetsOpenLogs:` sends
  `RenderEvent::OpenLogs`. No key equivalent (the window contract of the pet
  has no keyboard focus).
- `lib.rs`: `RenderEvent` gains `OpenLogs`, `LogsSelection`, `LogsClear`.
  All three are `Copy`. `WindowOpts` gains `logs`, `unread_logs`,
  `logs_wake`.
- `window.rs`: `App` gains `logs_window: Option<LogsWindow>` and
  `logs_source: Arc<dyn LogSource>`. The `Wake` handler gets the
  `take_changed` check after the caffeinate evaluation.

### 8. Dependencies — root `Cargo.toml`

- Workspace member `fastpets-logs = { path = "crates/fastpets-logs" }`.
- `fastpets-render`: `fastpets-protocol`, `fastpets-logs`.
- `fastpets-server`: `fastpets-protocol` (present).
- `objc2-app-kit` features: `NSSplitView`, `NSScrollView`, `NSTextView`,
  `NSTableView`, `NSTableColumn`, `NSTableCellView`, `NSTextField`, `NSFont`,
  `NSColor`, `NSLayoutConstraint`, `NSStackView`.
- `objc2-foundation` features: `NSAttributedString`, `NSArray`,
  `NSIndexSet`, `NSRange`, `NSGeometry`, `NSDate`, `NSDateFormatter`.
- All versions stay in the root table. Compile is the checklist for the
  feature names (plan-09 precedent).

## Invariants preserved (do not break)

- The timer `Wake` stays the only animation-driven redraw source. Log
  events use the `Wake` path of TCP applies: one repaint, none when hidden.
  No timer is added. The idle floor does not change when no log arrives.
- Input events and menu events do not repaint. `OpenLogs`,
  `LogsSelection`, and `LogsClear` never call `request_redraw`. The store
  wake does the repaint of the pill dot.
- The logs window is AppKit-owned. It adds no wgpu work and no winit window.
- All AppKit code stays inside `fastpets-render`. `fastpets-logs` has no
  windowing and no network. `fastpets-state` stays time-free and unchanged.
- The processing order of a request does not change: parse → envelope →
  rate limit → auth → method/params → dispatch.
- No async runtime. Store calls are synchronous and short.
- The token is never logged. A log message text is never copied into the
  fastpets log.
- The pet window keeps its flags: transparent, borderless, non-activating.

## Tasks

- [x] T1 `fastpets-protocol`: `LogLevel`, `UnreadKind`, `LogEntryWire`,
      `LogsAppendParams`, `LogAppendOutcome`, the four constants,
      `service_shape_ok`, `log_message_shape_ok`, `logs_append_params`,
      `Call::LogsAppend`, the exports. Tests: level round trip, unread kind
      order and `attention`, params happy path and each rejection rule,
      multi-line message accepted, each other control character rejected.
- [x] T2 New crate `fastpets-logs`: root `Cargo.toml` entry; `format.rs`
      (`format_utc`, `parse_utc`, `encode_line`, `parse_entries`,
      `header_level`); `store.rs` (`ServiceLogStore`, sidecar, discovery,
      tail reads, no-op `mark_read`, atomic worst kind, changed flag).
      Tests with `TempDir`: time vectors (epoch, leap day, year end),
      encode/parse round trip with a multi-line message, partial last line
      ignored and healed, unread kinds and their priority, `mark_read`
      writes the sidecar, close and reopen keeps the dots, `clear` deletes
      the file and the state, tail read of a large file.
- [x] T3 `fastpets-server`: `PetBackend::logs_append`; `RateLimiter::
      with_budget`; `ServerConfig.log_rate_max` / `log_rate_window_ms`;
      the bucket selection in `process`; the dispatch arm with the info and
      error lines; the `ErrorCode` doc comment. Tests: `StubBackend`,
      dispatch `Ok` and `Err` mapping; socket tests for the happy path, the
      params rejections, the log budget limit, and the isolation of the two
      budgets.
- [x] T4 `fastpets` bin: `[service_logs] dir` config with known-key lists
      and `default_service_logs_dir`; `service_logs.rs` (`open_store`,
      `append`, `impl LogSource`); `windowed.rs` store + `logs_wake` +
      three `WindowOpts` fields; `headless.rs` store with a no-op wake; the
      startup line. Tests: config round trip, old config without a warning,
      unknown key warning.
- [x] T5 `fastpets-render` pill dot: `PillClass::Unread` and per-class text
      color; the dot constants and `dot_color`; `ViewOpts.unread_logs`;
      `PillDraw.dot`; the pill rule and geometry in `pet_layout`; the dot
      drawing in `ui.rs`; the `UiKey` change; `view_opts()` and the
      `logs_wake` install in `window.rs`. Tests: the four rows of the pill
      table, the width increase, the dot position, the bubble above the
      synthetic pill, `UiKey` changes only when the dot changes.
- [x] T6 `fastpets-render` logs window: `LogSource` trait; `logs_model.rs`
      with tests (reload rule, selection retention, clear enabled);
      `logs_window.rs` AppKit (window, split view, table with dot rows,
      text pane, Clear button, the proxy events) and the no-op shim; the
      root `Cargo.toml` features.
- [x] T7 `fastpets-render` menu and loop: `OPEN_LOGS_TITLE` item and the
      `fastpetsOpenLogs:` action; `RenderEvent::{OpenLogs, LogsSelection,
      LogsClear}`; the `App` handlers; the `take_changed` check in `Wake`.
      Test: the menu title constant.
- [x] T8 Docs: README — the method table row, a "Service logs
      (`logs.append`)" section (params, limits, file format, directory),
      the `[service_logs]` config key, the menu item, the pill dot. Record
      the Outcome section of this plan. The memory update is a task for the
      librarian after the QA.
- [ ] T9 Gates and QA: `cargo xtask check` green; the manual rounds below;
      record the numbers in the Outcome section.

## Verification (definition of done)

1. `cargo xtask check` is green (fmt, clippy `-D warnings`, all tests).
2. Wire round: with `nc` or a script, send `logs.append` with `info`,
   `warn`, and `error` entries for two services. Each answer is
   `{"ok":true,"result":{"stored":N}}`. A bad service id, an unknown key, a
   sixth level name, and a message with a `\u0001` each answer
   `invalid_params`. An old client that sends an unknown method still gets
   `unknown_method`.
3. Files: `<root>/<service>.log` holds the lines in the file format. A
   multi-line message is one entry with continuation lines. `tail -f` shows
   new lines.
4. Menu and window:
   - **Open logs** opens the window above the pet. The pet window does not
     move and does not get focus.
   - The sidebar lists the two services in alphabetical order with dots:
     white for a service with only `info` logs, yellow for `warn`, red for
     `error`. A service with both `warn` and `error` is red.
   - Selecting a service clears its dot and shows its lines, newest at the
     end, scrolled to the bottom. Text is selectable and copyable.
   - A new log for a non-selected service puts its dot back without a click.
     A new log for the selected service appears in the pane and the service
     stays read.
   - **Clear** deletes the service from the sidebar and the file from the
     directory. The button is disabled when no service is selected.
   - The close button hides the window. **Open logs** shows it again with
     the same size and position.
5. Pet pill:
   - Pet in Working, an unseen `error` log arrives → a red dot is in the
     Working pill within one frame. The dot clears when the user selects the
     service in the window.
   - Pet idle, an unseen `warn` log arrives → a white pill **You have
     unread logs** with a yellow dot. An unseen `info` log alone does
     nothing to the pet.
   - A red dot on the red **Oops** pill is visible because of its ring.
   - The pet is hidden while logs arrive → no paint. After **Show Pet**, the
     dot is there.
6. Restart: stop fastpets while a service has an unseen `error` log. Start
   fastpets. The sidebar dot and the pet dot are back. Select the service,
   stop and start fastpets: the dots stay clear.
7. Rate limits: 70 `logs.append` requests inside one minute all succeed,
   and a `status` request after them succeeds. With `log_rate_max = 5` in a
   test, the sixth log request is `rate_limited` and `status` still
   succeeds.
8. Idle cost: with no log traffic, `top -l 57 -stats pid,cpu,csw,mem -pid
   <pid>` shows the same floor as before (about 20 csw/s visible). With one
   `info` log per second for a selected service, the UI layer raster count
   in the debug log does not increase when the dot kind does not change.

## Out of scope

- Log rotation, size caps, and compression (the user selected unbounded
  files).
- Filter and search controls in the window, level thresholds per service,
   and a setting that hides `trace` / `debug` lines.
- A wire method that reads logs back, and an `events.subscribe` event for a
   new log.
- Deleting or exporting logs from the command line.
- Linux and Windows viewer windows (the shim keeps the crate portable; the
  API and the files work on all systems).
- Changes to agterm (a later task sends agterm logs through the new method).

## Open Questions

No open question blocks the implementation. The "Decisions (architect)"
section lists the choices that the user confirms or changes at approval.

## Outcome (2026-12-06)

Implemented 2026-12-06 (code role, one session). All changes are
uncommitted. What landed:

- **T1 `fastpets-protocol`**: `LogLevel`, `UnreadKind` (`rank`, `worse`,
  `attention`), `LogEntryWire`, `LogsAppendParams`, `LogAppendOutcome`,
  the four constants, `service_shape_ok`, `log_message_shape_ok`,
  `logs_append_params`, `Call::LogsAppend`. 56 tests.
- **T2 new crate `fastpets-logs`**: `format.rs`, `store.rs`. 23 tests.
- **T3 `fastpets-server`**: `PetBackend::logs_append`,
  `RateLimiter::with_budget`, `ServerConfig::log_rate_max` /
  `log_rate_window_ms`, the separate bucket (600 requests / 60 s), the
  dispatch arm. 30 unit tests + 34 socket tests.
- **T4 bin**: `[service_logs] dir`, `default_service_logs_dir()`,
  `service_logs.rs`, the store in `windowed.rs` and `headless.rs`, the
  startup line `service logs stored in <dir>`. 30 tests.
- **T5 pill dot**, **T6 logs window**, **T7 menu and loop**: see the
  deviations below. 96 tests in `fastpets-render`.
- **T8 README**: method row, rate-limit sentence, the section
  "Service logs (`logs.append`)", the `[service_logs]` key, the menu
  item.

Gate: `cargo xtask check` exit 0 — fmt clean, clippy `-D warnings`
clean, **382 tests** passed.

### Deviations from the plan

- **`impl LogSource for ServiceLogStore` is not permitted in the bin.**
  The trait (`fastpets-render`) and the type (`fastpets-logs`) are both
  from other crates, and Rust's orphan rule rejects the impl. The bin now
  has a newtype `LogView` and `open_store` / `view(&store)`; every method
  forwards. No crate gained a dependency.
- **`pane_rows`** returns `PaneRow { text, level }` and every row ends
  with a line break. The first design returned plain strings and the
  view found the level by a text search; a message that contains a level
  name got the wrong color.
- **objc2 0.6.5**: a method that returns `Retained` needs
  `method_id` (and its body must end with the tail expression);
  `NSMutableAttributedString` is `AnyThread` (`AnyThread` must be in
  scope for `alloc()`); `NSTableViewDelegate` needs
  `NSControlTextEditingDelegate` as a second `unsafe impl`.
  `objc2-foundation` has no `NSNumber` feature (`NSValue` covers it).
- The sidebar row is an `NSTableCellView` with one `NSTextField` label
  whose attributed title is `●  <id>`; only the dot glyph has a color
  attribute. There is no custom cell class.
- `UiKey` derives `Debug` so that its test can print it.

### Verified in this session

- Wire (live, windowed build, port 18499, temp config): `status` ok; a
  bad service id, an unknown key, a sixth level name, and `\u0001` in a
  message each answer `invalid_params`; an unknown method answers
  `unknown_method`; two good batches answer `{"stored":2}` and
  `{"stored":1}`.
- Files: `agterm.log` and `zeta.log` in the planned format; the
  multi-line message is one entry with continuation lines.
- Pet, from the debug log (`FASTPETS_PAINT_LOG=1`): an `info` batch made
  no UI-layer raster; a `warn` batch made one raster with the pill
  `("You have unread logs", Unread, yellow)`; an `error` batch made one
  raster with the red dot. After that, 70 `info` requests and 5 more
  `warn` requests made **zero** rasters.
- Rate limit: 70 `logs.append` requests in one burst, 0 `rate_limited`,
  `status` ok after them. The `log_rate_max = 5` case is covered by a
  socket test.
- Logs window (opened by a temporary env hook, reverted after the run):
  the window server listed it on screen at 820x512 (820x480 content +
  title bar) at (59,470); the pet stayed at its placed position
  (1132,626); the process stayed alive through the reloads with three
  rows. The pet painted 105 times at its normal cadence.
- Restart: after a stop and a start, the first raster of the new process
  already had the `Unread` pill with the red dot.

### Open (needs a person at the screen)

- Step 4 of Verification: click a row (the dot clears, the lines show
  scrolled to the end, the text is selectable), **Clear** (file and row
  gone, the button disabled with no selection), close then **Open logs**
  (same frame), a new log for a non-selected service (the dot comes
  back).
- Step 5: the ring on the red **Oops** pill; the pet hidden while logs
  arrive (no paint), then **Show Pet**.
- Step 6, second half: read a service, restart, confirm that its dot
  stays clear.
- Step 8: the `top` idle-cost measurement.

### Found, not caused by this plan

`twenty_concurrent_connections_sixteen_served_four_dropped`
(`fastpets-server/tests/socket.rs`) fails at random: the client's
`write` gets `BrokenPipe` when the server drops connection 17..20 over
the 16-connection cap. Measured 1 failure in 12 runs on this tree and
**2 failures in 20 runs on commit 500cb0d** (a clean `git worktree`,
no plan-12 change). The gate is green on a rerun. A fix was not made
because the test is outside this plan.
