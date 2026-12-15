//! The status-bar menu (plan 09): a menu-bar extra with the show/hide
//! toggle and the GUI quit — the AppKit capability winit does not
//! expose, in the plan-08 `platform.rs` spirit (thin, main-thread-only,
//! cfg-gated, no-op elsewhere).
//!
//! Plan 10 adds the **Caffeinate While Working** checkbox directly under
//! the show/hide item: `setState:` carries the check mark, the action
//! flips it and pushes [`RenderEvent::SetCaffeinate`] through the proxy.
//!
//! Interaction model (ported in spirit from OpenPets' `tray.ts` /
//! `default-pet-controller.ts`): a menu with a disabled header naming
//! the pet, a **Hide Pet / Show Pet** item whose title flips with
//! visibility, and **Quit fastpets** (the only GUI quit path — the
//! borderless pet window has no close button).
//!
//! Menu actions NEVER touch the window directly. NSMenuItem is
//! target-action: the items target a tiny ObjC class defined here with
//! `define_class!` whose action methods push through the event-loop
//! proxy as [`RenderEvent::SetVisible`] / [`RenderEvent::SetCaffeinate`]
//! / [`RenderEvent::Quit`] — the same "AppKit callback → proxy →
//! main-thread handler" pattern as the plan-08 global mouse monitor.
//! [`StatusMenu::update`] / [`StatusMenu::update_caffeinate`] are the
//! single writers for the titles/state and are called ONLY from the
//! loop's `SetVisible`/`SetCaffeinate` handlers, so they can never drift
//! from the actual state.
//!
//! Lifetime: `App` owns the [`StatusMenu`] (the `Retained<NSStatusItem>`
//! keeps the item in the bar; the `Retained` target keeps the action
//! receiver alive — NSMenuItem does NOT retain its target). Process
//! exit releases both; there is no teardown path.

use std::sync::atomic::AtomicBool;

/// The toggle item's title for the current visibility — OpenPets'
/// label-flipping pattern, pure for unit tests.
pub(crate) fn toggle_title(visible: bool) -> &'static str {
    if visible { "Hide Pet" } else { "Show Pet" }
}

/// The caffeinate checkbox's title (plan 10) — constant; the check mark
/// (`setState:`), not the title, carries the state.
pub(crate) const CAFFEINATE_TITLE: &str = "Caffeinate While Working";

/// The **Open logs** item's title (plan 12), under the caffeinate item
/// and above the separator.
pub(crate) const OPEN_LOGS_TITLE: &str = "Open logs";

/// The menu action target's view of current visibility. Written by
/// [`StatusMenu::update`] (main thread), read by the toggle action
/// (also main thread — AppKit delivers menu actions on main); atomic
/// only because an ObjC method cannot borrow Rust state.
static VISIBLE: AtomicBool = AtomicBool::new(true);

/// The menu action target's view of the caffeinate toggle (plan 10) —
/// the `CAFFEINATE`-pattern twin of [`VISIBLE`]: written by
/// [`StatusMenu::update_caffeinate`] (main thread), read by the
/// checkbox action.
static CAFFEINATE: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
mod imp {
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, Sel};
    use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::{
        NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
    };
    use objc2_foundation::NSString;
    use winit::event_loop::EventLoopProxy;

    use super::{CAFFEINATE, CAFFEINATE_TITLE, OPEN_LOGS_TITLE, VISIBLE, toggle_title};
    use crate::RenderEvent;

    /// The event-loop proxy, installed once at [`StatusMenu::new`].
    /// `Mutex` (not `OnceLock`) because `EventLoopProxy` is `Send` but
    /// not `Sync`; menu actions clone it out under the lock — the
    /// installed-once pattern of plan 08's monitor token.
    static PROXY: Mutex<Option<EventLoopProxy<RenderEvent>>> = Mutex::new(None);

    fn event_proxy() -> Option<EventLoopProxy<RenderEvent>> {
        PROXY.lock().ok().and_then(|guard| guard.clone())
    }

    define_class!(
        // SAFETY: the superclass NSObject has no subclassing
        // requirements; the class adds no ivars and no protocols beyond
        // NSObject's own.
        #[unsafe(super(NSObject))]
        // Menu actions are delivered on the main thread only.
        #[thread_kind = MainThreadOnly]
        #[name = "FastPetsMenuActions"]
        struct FastPetsMenuActions;

        unsafe impl NSObjectProtocol for FastPetsMenuActions {}

        impl FastPetsMenuActions {
            /// `fastpetsToggle:` — flip the visibility the menu last
            /// knew about (the loop's handler is idempotent, so a stale
            /// read can at worst send a no-op).
            #[unsafe(method(fastpetsToggle:))]
            fn fastpets_toggle(&self, _sender: Option<&AnyObject>) {
                if let Some(proxy) = event_proxy() {
                    let visible = VISIBLE.load(Ordering::Relaxed);
                    let _ = proxy.send_event(RenderEvent::SetVisible(!visible));
                }
            }

            /// `fastpetsCaffeinate:` — flip the caffeinate toggle the
            /// menu last knew about (plan 10; same staleness tolerance
            /// as the visibility toggle).
            #[unsafe(method(fastpetsCaffeinate:))]
            fn fastpets_caffeinate(&self, _sender: Option<&AnyObject>) {
                if let Some(proxy) = event_proxy() {
                    let on = CAFFEINATE.load(Ordering::Relaxed);
                    let _ = proxy.send_event(RenderEvent::SetCaffeinate(!on));
                }
            }

            /// `fastpetsQuit:` — the same exit path as closing the window.
            #[unsafe(method(fastpetsQuit:))]
            fn fastpets_quit(&self, _sender: Option<&AnyObject>) {
                if let Some(proxy) = event_proxy() {
                    let _ = proxy.send_event(RenderEvent::Quit);
                }
            }

            /// `fastpetsOpenLogs:` — show the logs window (plan 12). The
            /// loop handler creates it at the first call.
            #[unsafe(method(fastpetsOpenLogs:))]
            fn fastpets_open_logs(&self, _sender: Option<&AnyObject>) {
                if let Some(proxy) = event_proxy() {
                    let _ = proxy.send_event(RenderEvent::OpenLogs);
                }
            }
        }
    );

    impl FastPetsMenuActions {
        fn new() -> Retained<Self> {
            // The class is main-thread-only (menu actions arrive on
            // main); alloc accordingly.
            let mtm = MainThreadMarker::new()
                .expect("FastPetsMenuActions::new must run on the main thread");
            let this = Self::alloc(mtm);
            // SAFETY: the class does not override `init`, so this is
            // NSObject's plain initializer; `init` on an `Allocated`
            // receiver returns the +1-retained initialized object.
            unsafe { msg_send![this, init] }
        }
    }

    /// The status-bar menu. Owning it keeps the item (and the action
    /// target, which NSMenuItem holds unretained) alive.
    pub struct StatusMenu {
        /// Never read — dropping releases the item (removing it from
        /// the menu bar); kept alive for the process lifetime.
        _item: Retained<NSStatusItem>,
        toggle: Retained<NSMenuItem>,
        caffeinate: Retained<NSMenuItem>,
        /// The **Open logs** item (plan 12); kept for the process
        /// lifetime with the others.
        _open_logs: Retained<NSMenuItem>,
        _target: Retained<FastPetsMenuActions>,
    }

    impl StatusMenu {
        /// Create the menu-bar item. Main thread, after the event loop
        /// exists (NSApplication must be up); `run_window`'s `run()`
        /// guarantees both. `caffeinate_on` sets the plan-10 checkbox's
        /// initial state (from config `[caffeinate] enabled`).
        pub fn new(
            proxy: EventLoopProxy<RenderEvent>,
            pet_label: &str,
            caffeinate_on: bool,
        ) -> Self {
            let mtm = MainThreadMarker::new().expect("StatusMenu::new must run on the main thread");
            *PROXY.lock().expect("status menu proxy mutex") = Some(proxy);
            VISIBLE.store(true, Ordering::Relaxed);
            CAFFEINATE.store(caffeinate_on, Ordering::Relaxed);

            let item =
                NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);

            if let Some(button) = item.button(mtm) {
                // SF Symbol as a template image (tracks the menu bar's
                // light/dark appearance); paw emoji when the symbol
                // catalog can't answer. Tooltip always set.
                match NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    &NSString::from_str("pawprint.fill"),
                    Some(&NSString::from_str("fastpets")),
                ) {
                    Some(image) => {
                        image.setTemplate(true);
                        button.setImage(Some(&image));
                    }
                    None => button.setTitle(&NSString::from_str("🐾")),
                }
                button.setToolTip(Some(&NSString::from_str("fastpets")));
            }

            let menu = NSMenu::new(mtm);
            let target = FastPetsMenuActions::new();

            let header = menu_item(mtm, &format!("fastpets · {pet_label}"), None);
            header.setEnabled(false);
            menu.addItem(&header);

            // Launch is always visible (plan-09 decision: no
            // persistence) — the initial title is the hide action.
            let toggle = menu_item(mtm, toggle_title(true), Some(sel!(fastpetsToggle:)));
            // SAFETY: FastPetsMenuActions is an ObjC object, so the
            // upcast to AnyObject is always valid; it implements the
            // selector.
            unsafe {
                toggle.setTarget(Some(&Retained::cast_unchecked::<AnyObject>(target.clone())))
            };
            menu.addItem(&toggle);

            // Plan 10: the caffeinate checkbox directly under the
            // visibility toggle; the check mark carries the state.
            let caffeinate = menu_item(mtm, CAFFEINATE_TITLE, Some(sel!(fastpetsCaffeinate:)));
            // SAFETY: same upcast + implemented selector as above.
            unsafe {
                caffeinate.setTarget(Some(&Retained::cast_unchecked::<AnyObject>(target.clone())))
            };
            caffeinate.setState(caffeinate_state(caffeinate_on));
            menu.addItem(&caffeinate);

            // Plan 12: the logs window, directly under the caffeinate
            // checkbox and above the separator.
            let open_logs = menu_item(mtm, OPEN_LOGS_TITLE, Some(sel!(fastpetsOpenLogs:)));
            // SAFETY: same upcast + implemented selector as above.
            unsafe {
                open_logs.setTarget(Some(&Retained::cast_unchecked::<AnyObject>(target.clone())))
            };
            menu.addItem(&open_logs);

            menu.addItem(&NSMenuItem::separatorItem(mtm));

            let quit = menu_item(mtm, "Quit fastpets", Some(sel!(fastpetsQuit:)));
            // SAFETY: same upcast + implemented selector as above.
            unsafe { quit.setTarget(Some(&Retained::cast_unchecked::<AnyObject>(target.clone()))) };
            menu.addItem(&quit);

            item.setMenu(Some(&menu));

            Self {
                _item: item,
                toggle,
                caffeinate,
                _open_logs: open_logs,
                _target: target,
            }
        }

        /// Sync the toggle title with the loop's actual visibility.
        /// Called only from the `SetVisible` user-event handler (single
        /// writer, main thread).
        pub fn update(&self, visible: bool) {
            VISIBLE.store(visible, Ordering::Relaxed);
            self.toggle
                .setTitle(&NSString::from_str(toggle_title(visible)));
        }

        /// Sync the caffeinate checkbox with the supervisor's enabled
        /// state (plan 10). Called only from the `SetCaffeinate`
        /// user-event handler (single writer, main thread).
        pub fn update_caffeinate(&self, on: bool) {
            CAFFEINATE.store(on, Ordering::Relaxed);
            self.caffeinate.setState(caffeinate_state(on));
        }
    }

    /// `setState:` value for a checkbox's on/off mark.
    fn caffeinate_state(on: bool) -> isize {
        isize::from(on)
    }

    /// `initWithTitle:action:keyEquivalent:` — no key equivalent (an
    /// always-available hotkey would fight the "no keyboard focus"
    /// window contract).
    fn menu_item(mtm: MainThreadMarker, title: &str, action: Option<Sel>) -> Retained<NSMenuItem> {
        // SAFETY: the selectors come from this module's `sel!`s (or
        // None); the title/key-equivalent strings are plain NSStrings.
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                action,
                &NSString::from_str(""),
            )
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::RenderEvent;
    use winit::event_loop::EventLoopProxy;

    /// No-op: the status menu is macOS-only (fastpets is macOS-first;
    /// the crate must still compile elsewhere, the plan-08 shim
    /// pattern).
    #[derive(Clone, Copy)]
    pub struct StatusMenu;

    impl StatusMenu {
        pub fn new(
            _proxy: EventLoopProxy<RenderEvent>,
            _pet_label: &str,
            _caffeinate_on: bool,
        ) -> Self {
            Self
        }

        pub fn update(&self, _visible: bool) {}

        pub fn update_caffeinate(&self, _on: bool) {}
    }
}

pub(crate) use imp::StatusMenu;

#[cfg(test)]
mod tests {
    use super::{CAFFEINATE_TITLE, OPEN_LOGS_TITLE, toggle_title};

    #[test]
    fn toggle_title_flips_with_visibility() {
        // OpenPets' pattern: the item names the action it will perform.
        assert_eq!(toggle_title(true), "Hide Pet");
        assert_eq!(toggle_title(false), "Show Pet");
    }

    #[test]
    fn caffeinate_title_is_the_plan_label() {
        assert_eq!(CAFFEINATE_TITLE, "Caffeinate While Working");
    }

    #[test]
    fn open_logs_title_is_the_plan_label() {
        assert_eq!(OPEN_LOGS_TITLE, "Open logs");
    }
}
