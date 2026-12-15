# Platform gotchas — macOS, winit/wgpu, cosmic-text, testing, measurement

Purpose: the hard-won, non-obvious behaviors that cost debugging time in
Nov 2026 and WILL bite again. Read before touching window/render code, socket
tests, or perf measurement. Each entry: symptom → cause → fix/pattern.

## winit 0.30 on macOS

- **Activation policy is forced to `Regular` for non-bundled binaries** at
  `applicationDidFinishLaunching` — an early `objc2-app-kit`
  `setActivationPolicy(Accessory)` call gets overridden. Fix: build the event
  loop with `EventLoopBuilderExtMacOS::with_activation_policy(Accessory)`
  (spike B / `window.rs` pattern). Verify with `lsappinfo info -only
  ApplicationType <pid>` → `UIElement` (also proves no Dock icon).
- Window flags that work for the pet: `.with_transparent(true)
  .with_decorations(false).with_window_level(AlwaysOnTop).with_active(false)
  .with_resizable(false)`; position via logical points; `drag_window()` on
  primary press; anchor semantics = sprite bottom-center (config `window.x/y`),
  clamped into the containing-or-nearest monitor with a 25 px margin (winit has
  no menu-bar/dock insets — approximation, documented).

## wgpu 30 on macOS

- **Surface alpha modes: only `[Opaque, PostMultiplied]` are offered** (no
  PreMultiplied on this machine's Metal surface). Use PostMultiplied + a
  transparent clear + straight-alpha RGBA textures with standard
  `SrcAlpha, OneMinusSrcAlpha` blending. Do NOT premultiply unless
  PreMultiplied ever gets negotiated.
- API notes vs older docs: `Instance::new` takes a descriptor by value;
  `get_current_texture()` returns a **`CurrentSurfaceTexture` enum** (match
  `Success`/`Suboptimal`, error otherwise); present is **`Queue::present`**;
  no `push_constant_ranges` — use a uniform buffer with slots padded to
  `min_uniform_buffer_offset_alignment` (256 on Metal; a 48-byte stride fails
  validation).
- WGSL: struct members are comma-separated (`;` between members = a shader
  parse error that aborts at app launch inside app_did_finish_launching —
  confusing stack; check the shader first when startup dies with no window).

## cosmic-text (0.19)

- The spike's bug class: pre-scaling `Metrics` by the device factor AND
  passing the factor to `LayoutGlyph::physical` double-scales glyphs
  (symptom: oversized text; rounded panel visible only as two circles at the
  text ends). Correct: layout entirely in **logical px** (`Metrics::new(px,
  px×1.35)`, no `.scale()`), apply the factor exactly once via
  `glyph.physical(offset, scale)`. Always **measure before sizing panels**.
- `PhysicalGlyph.x/y` is the truncated pen position; add
  `image.placement.left` / subtract `placement.top` when blitting (that part
  is NOT included in physical()).
- Emoji glyphs come back PREMULTIPLIED (`SwashContent::Color`) — unpremultiply
  if your texture is straight-alpha.

## AppKit via objc2 0.6 (plans 08–09)

`fastpets-render` reaches past winit through `platform.rs` (plan 08)
and `status_item.rs` (plan 09). Facts that cost debugging/compile
iterations:

- **Global `NSEvent` mouse monitors need no TCC permission**
  (keystroke monitors do). For GLOBAL monitors the event's own
  window/coords belong to whichever app received it — read
  `NSEvent::mouseLocation` instead (unambiguous global position).
- **macOS does not per-pixel hit-test non-opaque windows** — there is
  no native "click only where drawn"; hence the monitor +
  `setIgnoresMouseEvents`-on-transition design (plan 08).
- `EventLoopProxy<T>` is `Send` but **not `Sync`** → a
  `static OnceLock<EventLoopProxy<…>>` won't compile. Pattern:
  `Mutex<Option<EventLoopProxy<…>>>` static, clone under the lock
  (`status_item.rs::PROXY`).
- `define_class!`: `ThreadKind` defaults to the SUPERCLASS's
  (`NSObject` = AnyThread) — declare `#[thread_kind = MainThreadOnly]`
  to unlock `alloc(mtm)`. And `msg_send![super(x), init]` requires a
  `PartialInit` receiver (i.e. after `.set_ivars(...)`); with no ivars
  a normal send `msg_send![this, init]` is the way (same NSObject init
  when the class doesn't override it).
- `Retained::cast` is deprecated; **`Retained::cast_unchecked`** is the
  sanctioned upcast to `AnyObject` (always valid — every ObjC object
  is one).
- **`NSMenuItem` does NOT retain its `target`** — keep the action
  object's `Retained` alive in the controller for the process lifetime
  (`StatusMenu { _item, toggle, _target }`).
- objc2-app-kit features are per-class and **not transitive**:
  `NSStatusItem::button()` cfg-gates on FIVE features (`NSButton`,
  `NSControl`, `NSResponder`, `NSStatusBarButton`, `NSView`) that
  enabling NSStatusItem/NSStatusBarButton does NOT pull in. And even
  though app-kit features enable `objc2-foundation/*` transitively,
  NAMING `NSString` in your own crate requires a direct
  `objc2-foundation` dep (`default-features = false`, version pinned
  to app-kit's `0.3.2`).
- Binding signatures are inconsistent about `Option`: `NSButton::setTitle`
  takes `&NSString`, `NSStatusItem::setTitle` takes `Option<&NSString>`.
  Always check the generated source in the registry, never
  pattern-match from a neighboring class.

### The first class with ivars and protocols (plan 12, `logs_window.rs`)

`status_item.rs` only needed a target with action methods. A class with
state that is also a data source / delegate adds these rules:

- **Ivars**: `#[ivars = Ivars]` on the class, then
  `Self::alloc(mtm).set_ivars(Ivars { .. })`, then
  `msg_send![super(this), init]` (the receiver is a `PartialInit` here).
  `self.ivars()` hands out only `&Ivars` — mutable state needs a
  `RefCell`, and **no borrow may be held across an AppKit call** (a
  re-entrant delegate method would panic).
- **A method that returns `Retained` needs `#[unsafe(method_id(..))]`**,
  not `method`. It converts only the tail expression: an early `return`
  or `?` inside fails with a confusing "expected `RetainedReturnValue`".
  Write the body as one `map`/`match` expression.
- **Protocol supertraits must be implemented too**: `unsafe impl
  NSTableViewDelegate for T {}` does not compile without `unsafe impl
  NSControlTextEditingDelegate for T {}` as well, even with no methods.
- **`AnyThread` classes need their trait in scope**: for
  `NSMutableAttributedString`, `NSDateFormatter`, … `alloc()` (no `mtm`)
  comes from `objc2::AnyThread`. Without the import the error talks about
  `MainThreadOnly` bounds and points the wrong way.
- **`objc2-foundation` has no `NSNumber` feature** (it lives under
  `NSValue`); naming a feature that does not exist fails version
  resolution with a message that looks like a version conflict.
- Attributed strings: use the typed constants
  (`objc2_app_kit::NSFontAttributeName`, `NSForegroundColorAttributeName`,
  `NSStrokeWidthAttributeName` — a negative width fills AND strokes, which
  is how the sidebar's white dot gets its outline). `addAttribute_value_range`
  is `unsafe`; `initWithString` is not.
- A reusable window = `setReleasedWhenClosed(false)` (Rust owns it) +
  `setFrameAutosaveName(..)`, which returns `false` when no frame was
  stored yet → call `center()`. An Accessory app must
  `activateIgnoringOtherApps(true)` or the new window opens behind the
  active app. `NSTableView` holds its data source and delegate weakly —
  the `Retained` controller must outlive it (the `NSMenuItem` target
  rule again).

### Verifying AppKit code without a screen (plan 12 recipe)

A wrong selector or ivar layout **compiles and fails only at launch**, so
unit tests cannot clear it. What worked, all permission-free:

- Run the real binary against a temp config and a non-default port
  (`--config <tmp>/config.toml --port 18499`) so the user's live instance
  (18421) and data stay untouched.
- Trigger the UI path with a **temporary env hook** that sends the
  `RenderEvent` through the proxy ~1.5 s after launch; save a pristine
  copy of the file first and `cmp` after the revert.
- Prove the pill content from the log: `[log] level = "debug"` +
  `FASTPETS_PAINT_LOG=1` → lines `UI layer rasterized pill=(label, class,
  Some(Color32([..])))`. The COUNT of those lines is also the
  "no needless re-raster" measurement.
- Prove a window is on screen: a short Swift script over
  `CGWindowListCopyWindowInfo` prints owner PID, bounds, layer,
  on-screen flag (names need Screen Recording; bounds do not).
- Stop with `kill -INT <pid>` — the graceful path.

## Time and phase math

- A fresh `PetCore` anchors at `t = 0`; with an epoch clock (~1.8e12 ms) a
  **saturating** u32 phase pins at `u32::MAX` → frozen sprite + ~69 ms
  repaint storm. Compute phase **wrapping-mod-2³²** (bit-identical for any
  real anchor < 49.7 days) AND anchor at construction
  (`PetHandle::with_wake_at(now, …)` — added 2026-11-02).

## Socket tests on macOS loopback

- Flake signature: an accepted connection's client bytes never arrive →
  handler idle-times-out → client reads an empty response (or its write RSTs).
  Random tests, ~1-in-10 suite runs, never single-test. Kernel TIME_WAIT/port
  churn artifact, NOT a server bug. Fix that shipped: serialize the suite
  (static mutex guard) + clients **half-close the write side after sending**
  (one-request-per-connection makes this free). 0 failures in 30 runs after.
- Server-side pattern worth keeping: after writing a response, `shutdown(Write)`
  and drain remaining request bytes — a plain `close()` with unread data sends
  RST and can eat the response.
- **Still flaky, pre-existing (not plans 10–12)**:
  `twenty_concurrent_connections_sixteen_served_four_dropped` fails when
  the server drops connection 17..20 over the 16-connection cap and the
  client's own `write` gets `BrokenPipe` (EPIPE) before the tolerant
  classification loop runs. Measured 2/20 at one point, ~1/12
  later — standalone as well as in the suite. On a red gate, rerun the
  suite once; a real fix would treat a write error on connections
  17..20 as "dropped".

## Idle cost traps

- A polling accept loop (`set_nonblocking` + `sleep(5ms)`) costs a permanent
  **~200 context switches/s** — invisible to CPU%, glaring in csw. Pattern:
  blocking `accept()` + `shutdown()` opens a dummy loopback connection to wake
  it (guard: check the shutdown flag right after accept; `connect_timeout`
  250 ms so shutdown can't hang). Floor went 201 → 20 csw/s.
- egui (recorded for history; we chose wgpu): `request_repaint_after(d)` is
  silently shortened by `predicted_dt` (over-request by ~1 frame);
  `Area::fade_in(false)` or it animates at vsync for ~250 ms; any input event
  over the window repaints (bad for a pet under the cursor path).

## Measurement methodology on this machine

- `powermetrics` needs root (no passwordless sudo) → wakeups measured as
  **`top` csw deltas** (context-switch proxy; overcounts vs true wakeups —
  always labeled as csw). Per-process: `top -l 57 -stats pid,cpu,csw,mem -pid
  <pid>`; parse cumulative csw by deltas; CPU%/footprint from the same run.
- **RSS**: use `ps -o rss` (plateau 112 MB). `top`'s MEM / Activity Monitor
  footprint ≈ 260 MB because it includes the GPU IOSurface pool — bounded and
  stable, NOT a leak (verified 3-min probe; it even shrinks when idle).
- `screencapture` is permission-blocked in agent sessions (Screen Recording);
  visual verification = user eyeball rounds. `lsappinfo` works without perms.
- `tracing` stderr lines contain ANSI escapes even in files; strip
  `\x1b\[[0-9;]*m` before regexing. BSD `date` has no `%N` — use python for
  ms timestamps.
- Ambient load (live user session, agent sessions at 70%+) makes total-CPU
  comparisons meaningless; per-process numbers remain valid. For scale, a
  reference Electron pet family runs ~5% + ~1.5% + ~0.9% CPU, ~1400 csw/s.

## Interop with third-party installed pets

- fastpets looks for pets installed by the other desktop-pet app at
  `~/Library/Application Support/openpets/pets/<id>/`, but that app
  actually installs them at `~/Library/Application Support/@open-pets/
  desktop/pets/<id>/` — NOT the path its docs (and plan 03's discovery
  order) assumed. fastpets' auto-discovery therefore misses installed
  pets; workaround in daily use: `pet.id` = full folder PATH. Candidate
  future fix: add `@open-pets/desktop/pets` to the bin's PetDirs
  construction.
- That app's remote listener holds **18420** — fastpets defaults to
  **18421** for side-by-side operation (v0.1.1).
- Ported-material provenance (atlas, state table, policies, badge labels):
  `THIRD_PARTY_NOTICES.md` lists the exact upstream files.