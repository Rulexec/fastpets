# Plan 09 — Status Bar Show/Hide Toggle

> Add a macOS status-bar item (menu-bar extra) to the running windowed
> fastpets: a paw icon whose menu carries a **Hide Pet / Show Pet**
> toggle and **Quit fastpets**. Hiding no longer requires killing the
> process — the TCP server keeps listening and the state machine keeps
> advancing invisibly. Crate `fastpets-render` (AppKit glue + loop
> changes) + one `WindowOpts` field in the bin.

## Problem

The windowed pet has exactly two states: on screen, or process dead.
Hiding the pet (screen sharing, presentations, focus) currently means
stopping fastpets entirely, which also kills the `fastpets-remote v1`
listener — agterm loses its backend. There is also no GUI quit path at
all: the borderless window has no close button, leaving Ctrl-C/kill —
which matters under the LaunchAgent autostart setup (README).

Meanwhile the seams already exist and are unused: `PetHandle::set_visible`
/ snapshot `visible` / `status.visible` / react-say `shown` all read a
flag that `windowed.rs:112` hardcodes to `true`. Making visibility real
makes the wire API truthful for free — no server or state changes.

## Decisions (user, 2026-11-05)

1. **Menu, not a bare button**: disabled `fastpets` header, the toggle
   item, separator, `Quit fastpets` (the bonus GUI quit path).
2. **Hidden stays hidden**: TCP `pet.react`/`pet.say` while hidden
   update state (reactions persist — the product's core fix) but do NOT
   re-show the window; `shown: false` comes back over the wire. Nothing
   auto-shows the pet on agent activity — hiding while an agent is
   actively talking must stick.
3. **No persistence**: every launch starts visible. No config key, no
   save-on-toggle (declined).

## Design rules

- **Keep**: label-flipping single toggle item; eager label refresh in
  the same code path that flips visibility (never a polling/validation
  menu); Quit as a first-class menu item; visibility also reflected in
  the API (`shown`, `status.visible`).
- **Native, not Electron**: `NSStatusItem` via the objc2-app-kit glue
  pattern plan 08 established in `platform.rs` (main-thread-only,
  cfg-gated, no-op elsewhere). Showing without activation → winit
  `set_visible` on a window created `.with_active(false)` (already
  non-activating).
- **Skip**: pause-all-pets (our hidden state already suppresses
  display, and we keep updating state while hidden); persistence
  (decision 3); any other menu items (Control Center, plugins, voice…
  — fastpets is one pet + one API); auto-show on external events
  (decision 2).

## Design

### 1. New proxy events — `fastpets-render/src/lib.rs`

```rust
pub enum RenderEvent {
    // ...existing Wake / Persist / Stats / CursorMoved / ProbeCursor...
    /// Status menu: set visibility (window + state). Idempotent.
    SetVisible(bool),
    /// Status menu: quit — identical to window close.
    Quit,
}
```

Menu actions NEVER touch the window directly: they arrive through the
`EventLoopProxy` and mutate `App` in `user_event` — the plan-08 monitor
pattern (AppKit callbacks → proxy → main-thread handler).

### 2. Status item — new `fastpets-render/src/status_item.rs`

Mirrors `platform.rs`: `#[cfg(target_os = "macos")]` real impl, no-op
`StatusMenu` shim for other targets (crate compiles unchanged
elsewhere; fastpets is macOS-first).

```rust
pub struct StatusMenu { /* NSStatusItem + toggle NSMenuItem, macOS */ }

impl StatusMenu {
    /// Main thread, after the event loop exists (NSApplication ready).
    pub fn new(proxy: EventLoopProxy<RenderEvent>, pet_label: &str) -> Self;
    /// Flip the toggle title. Called ONLY from App's SetVisible
    /// handler (single writer → label can never drift from truth).
    pub fn update(&self, visible: bool);
}

/// Pure, unit-tested: the toggle item's title.
pub fn toggle_title(visible: bool) -> &'static str; // "Hide Pet" / "Show Pet"
```

macOS construction (all main-thread):

- `NSStatusBar::systemStatusBar().statusItemWithLength(Variable)`.
- Button image: SF Symbol **`pawprint.fill`** via
  `NSImage::systemSymbolWithIdentifier` as a template image (dark/light
  menu bar for free); fallback `button.title = "🐾"` when symbols are
  unavailable. Tooltip `fastpets`.
- Menu: disabled header `fastpets · <pet_label>` (the resolved pet id —
  naming the pet in the menu), the toggle item (initially
  `Hide Pet` — launch is always visible), separator, `Quit fastpets`.
- Actions: a tiny registered ObjC class (`FastPetsMenuActions`, NSObject
  subclass, `objc2::declare::ClassBuilder`; raw `msg_send!` is the
  fallback — syntax risk only, not design risk) whose two selector
  methods push through process-lifetime statics:
  `OnceLock<EventLoopProxy<RenderEvent>>` (send `SetVisible` / `Quit`)
  and an `AtomicBool` current-visibility (the toggle action reads it to
  compute `SetVisible(!current)`; `update` keeps it in sync). Same
  installed-once philosophy as platform.rs's `MONITOR`.

`App` owns the `StatusMenu`; dropped when `run()` returns, releasing the
`NSStatusItem` at process exit — no teardown path needed.

### 3. Loop changes — `App` in `window.rs`

New field `hidden: bool` (starts `false`). Handler:

```mermaid
flowchart TD
    M[menu toggle action] -->|SetVisible bool| P[EventLoopProxy]
    Q[menu quit action] -->|Quit| P
    P --> U[user_event handler in App]
    U -- hide --> H[orderOut + setIgnoresMouseEvents true + drop cursor + handle set_visible false + menu label Show Pet]
    U -- show --> S[orderFront + refresh frame + handle set_visible true + request_redraw + menu label Hide Pet]
    U -- quit --> X[closed true + persist anchor + event loop exit]
```

- `RenderEvent::SetVisible(want)` — idempotent guard
  (`want == !self.hidden` → return). Hide path:
  `window.set_visible(false)`, force click-through
  (`set_ignores_mouse_events(true)`, `self.interactive = false`,
  `self.last_cursor = None`, `self.pressed = false` — a shown-again
  window starts passive until the monitor/probe supplies a cursor),
  `self.handle.set_visible(now_ms(), false)`, `status_menu.update(false)`,
  `tracing::info!("pet hidden (menu)")`. Show path:
  `self.handle.set_visible(now_ms(), true)`,
  `window.set_visible(true)`, `platform::refresh_frame`,
  `window.request_redraw()` (first paint re-arms the schedule and
  rebuilds `last_hit`), `status_menu.update(true)`,
  `tracing::info!("pet shown (menu)")`.
- `RenderEvent::Quit` — CloseRequested's exact body: `closed = true`;
  final anchor from the live window if readable (a hidden window's
  `outer_position` may fail → the last `Moved` anchor, same fallback
  CloseRequested already has); `on_anchor`; `event_loop.exit()`. The
  bin then runs its existing exit path — persist, log
  `shutting down (window-closed)`… now distinguishable in logs —
  `server.shutdown()`, exit 0.
- `render()` — FIRST line `if self.hidden { return; }`. It returns
  BEFORE `set_next_wake`, so while hidden the timer never arms: **zero
  sprite-cadence wakes, zero paints, zero GPU work**. The schedule
  resumes at the first paint after show.
- `Wake` while hidden — unchanged (`request_redraw()` on a hidden
  window either never delivers or delivers one `RedrawRequested` that
  early-returns; either way no cost beyond one loop iteration).
- `ProbeCursor` / `CursorMoved` while hidden — early return (saves the
  ~1.3 wakes/s probe; nothing to hit-test against an invisible window).
- `resumed()` — untouched (always-visible launch; `.with_active(false)`
  already set).

### 4. Seams and wiring

- `WindowOpts` gains `pet_label: String`; the bin passes
  `pet.metadata.id.clone()`. No other bin change — `windowed.rs:112`'s
  `set_visible(now, true)` becomes genuinely correct (decision 3), and
  `WindowedBackend`'s `shown: snapshot.visible` / `status.visible`
  turn truthful with zero server/state edits.
- Root `Cargo.toml`: extend `objc2-app-kit` features with
  `NSStatusItem`, `NSStatusBar`, `NSMenu`, `NSMenuItem`, `NSButton`,
  `NSImage` (plan-08 precedent: features named per class; compile is
  the checklist). No new crates; bin gains no deps.
- Headless mode: untouched — no window, no status item.

## Invariants preserved (do not break)

- The ONLY animation-driven redraw source stays the timer `Wake`,
  armed exclusively by a successful non-hidden paint. Hidden = not
  armed. No new repaint source exists (menu events redraw only via the
  deliberate show paint).
- Input/menu events never redraw (`SetVisible(true)`'s redraw is the
  one sanctioned state-change paint, like CloseRequested's exit).
- All AppKit stays inside `fastpets-render` (the only crate allowed
  windowing deps); purity contracts elsewhere untouched.
- `fastpets-state` stays time-free and unmodified (`set_visible`
  already exists, test-pinned); server/protocol crates unmodified.
- Close / Ctrl-C / menu-Quit share one exit semantics: anchor persisted,
  exit 0, port released.
- Activation policy Accessory unchanged (status items are the norm for
  accessory apps — no Dock/menu-bar app identity appears).

## Perf expectations (re-measure, don't assume)

- **Visible floor unchanged** (~20 csw/s): a static `NSStatusItem` is
  event-driven; AppKit owns its drawing, we add no polls.
- **Hidden floor strictly lower**: timer wakes collapse to the 1 Hz
  stats tick (probe skipped, `next_wake` never armed) → expect ≈ a few
  csw/s; record via `top -l 57 … -pid` per SPIKES.md.
- Say→paint latency while visible untouched (~5.7 ms median); while
  hidden a `pet.say` costs one state apply + one empty loop iteration.

## Tasks

- [x] T1 `lib.rs`: `RenderEvent::SetVisible(bool)` + `Quit`;
      `WindowOpts.pet_label`; `status_item` module (pub `StatusMenu`
      shim + `toggle_title`) wired into `mod` list.
- [x] T2 `window.rs`: `App.hidden` + `StatusMenu` field; `render()`
      hidden early-return; `SetVisible` / `Quit` handlers per §3;
      probe/cursor skips; `StatusMenu::new` in `run()` after proxy
      creation (main thread).
- [x] T3 `status_item.rs` macOS: NSStatusItem + pawprint icon (emoji
      fallback) + menu + selector class + statics + `update`;
      unit tests for `toggle_title`.
- [x] T4 Root `Cargo.toml` objc2-app-kit features; `windowed.rs` passes
      `pet_label`.
- [ ] T5 Gates: `cargo xtask check` green (2026-11-05: fmt + clippy
      `-D warnings` + 234 tests, incl. `toggle_title`; smoke run on
      :18499 — 25 s uptime no panic, `status`→`visible:true`,
      `pet.say`→`shown:true`, SIGINT → graceful shutdown + position
      saved); **remaining: user manual QA below + idle-floor csw
      measurements**.
- [x] T6 Docs: README (status menu + GUI quit + `shown`/`visible` while
      hidden); `THIRD_PARTY_NOTICES.md` credits `tray.ts` /
      `default-pet-controller.ts`. Memory entry deferred to librarian
      after verification.

## Verification (definition of done)

1. All unit tests + fmt + clippy `-D warnings` green via
   `cargo xtask check`.
2. Manual eyeball rounds (screencapture is permission-blocked):
   - Paw item appears; menu = header + `Hide Pet` + `Quit fastpets`;
     `lsappinfo` still reports `UIElement` (no Dock icon).
   - Toggle hides the window completely (sprite + bubble + pill);
     label flips to `Show Pet`; toggle again returns the pet at the
     same anchor with animation resumed and label back to `Hide Pet`.
   - While hidden: `status` → `visible: false`; `pet.say hi` →
     `shown: false`, nothing on screen; `pet.react working` while
     hidden → after show, the Working pill renders (state persisted
     invisibly — the core product promise, now with an honest `shown`).
   - `FASTPETS_PAINT_LOG=1` while hidden → no `PAINT` lines; on show
     they resume.
   - `Quit fastpets` → process exits 0, shutdown line logged, anchor
     persisted (config.toml `window.x/y` unchanged if never dragged),
     port 18421 released.
   - Click-through interplay: hide while hovering the pet, show with
     cursor elsewhere → pet is click-through until the cursor re-enters
     (monitor/probe), then grabbable as before.
   - Restart after quit-while-hidden → pet starts visible (decision 3).
   - Hidden + working agterm session: pet stays hidden while reactions
     flow (decision 2 — THE motivating scenario).
3. Perf numbers recorded in the Outcome section (visible floor delta ≈
   0; hidden floor documented).

## Out of scope

- Pause-all-pets equivalent (hidden already suppresses display; state
  keeps advancing by design).
- Persisting visibility across restarts (declined); per-pet or
  multi-pet menus; a larger tray surface (Control Center,
  plugins, voice, updates).
- Linux/Windows tray equivalents (shim keeps the crate portable).
- LaunchAgent plist changes.

## Outcome

Implemented 2026-11-05 (code role, single session). What landed:

- `crates/fastpets-render/src/status_item.rs` (new, 230 LOC): macOS
  `NSStatusItem` with SF Symbol `pawprint.fill` template icon (paw-emoji
  title fallback), menu = disabled `fastpets · <pet>` header +
  Hide/Show Pet toggle + separator + Quit fastpets. Action target is a
  `define_class!` ObjC class (`#[thread_kind = MainThreadOnly]`) whose
  two selector methods push `RenderEvent::SetVisible(!VISIBLE)` /
  `Quit` through a `Mutex<Option<EventLoopProxy>>` static (proxy is
  `Send` but not `Sync` — the planned `OnceLock` would not compile).
  `StatusMenu` owns the item + toggle item + target (`_item`/`_target`
  keep-alive fields: NSMenuItem does NOT retain its target). Non-macOS:
  no-op shim.
- `window.rs`: `App.hidden` + `set_visible()` single-writer handler
  (state sync → window order → click-through reset on hide / frame
  refresh + one paint on show → menu label), `render()` hidden
  early-return BEFORE `set_next_wake` (hidden = zero repaint wakes),
  probe/cursor skips while hidden, `Quit` arm = CloseRequested's body,
  `Wake` no longer requests a redraw while hidden.
- `lib.rs`: `RenderEvent::SetVisible(bool)` + `Quit`; `WindowOpts.
  pet_label` (bin passes the resolved pet id — an installed pet resolves the
  display name via pet.json).
- Deps: objc2-app-kit features += NSStatusBar/NSStatusItem/
  NSStatusBarButton/NSButton/NSControl/NSResponder/NSMenu/NSMenuItem/
  NSImage; **objc2-foundation 0.3.2 added as a direct dep** (NSString
  titles + NSObject base — a plan omission; version-pinned to match
  objc2-app-kit's own requirement).

Deviations from the plan text (all implementation-level, design intact):
`define_class!` instead of `ClassBuilder` (the declarative API the plan
hedged about); `Retained::cast_unchecked::<AnyObject>` for the target
upcast (sanctioned; deprecated `cast` replacement); `Wake` gains a
`!hidden` guard instead of the plan's "unchanged (harmless)" — strictly
safer than relying on hidden-window redraw semantics, same observable
behavior; super-`init` unavailable without ivars (PartialInit-only
path) so the action object inits via a normal send — the class does not
override `init`.

Evidence: `cargo xtask check` green (fmt + clippy `-D warnings` + 234
tests incl. `toggle_title_flips_with_visibility`). Smoke run on :18499
(2026-11-05): 25 s uptime with status item + window, `status` →
`visible:true`, `pet.say` → `shown:true`, SIGINT → "shutting down
(ctrl-c)" + position saved, clean exit. **Still open (T5)**: user
manual QA (menu-click round-trip, hidden-stays-hidden under a live
agterm session, quit-from-menu, restart-starts-visible) and idle-floor
csw measurements (visible ≈ unchanged, hidden expected ≈ stats-tick
only); NSStatusItem gotchas → memory/platform-gotchas after that
(librarian).
