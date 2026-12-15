//! The logs window (plan 12): a native macOS window with a sidebar of
//! service ids (unread dots) and the log lines of the selected service
//! on the right, plus a **Clear** button. Built with AppKit through
//! `objc2` in the `status_item.rs` pattern (thin, main-thread-only,
//! cfg-gated, no-op elsewhere) — the pet's own winit + wgpu renderer
//! has no list, no scroll view, and no text selection.
//!
//! One ObjC class does everything: [`imp::Controller`] (NSObject with
//! Rust ivars) is the table's data source and delegate, and the target
//! of the Clear button. The pure rules live in [`crate::logs_model`].
//!
//! Discipline (the status-menu rule): AppKit callbacks never touch the
//! store on the callback stack. A row click and the Clear button push
//! [`RenderEvent::LogsSelection`] / [`RenderEvent::LogsClear`] through
//! the event-loop proxy; the loop handler calls back into this
//! controller on the main thread, outside AppKit's event tracking.
//!
//! Lifetime: the render loop's `App` owns the [`LogsWindow`] (a
//! `Retained` controller). `NSWindow` is created with
//! `releasedWhenClosed = NO`, so the close button only hides it and
//! **Open logs** shows it again with its frame autosaved.

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{OnceCell, RefCell};
    use std::sync::{Arc, Mutex};

    use fastpets_logs::{LogLine, LogService};
    use fastpets_protocol::{LogLevel, UnreadKind};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{
        AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
        sel,
    };
    use objc2_app_kit::{
        NSAutoresizingMaskOptions, NSBackingStoreType, NSBorderType, NSButton, NSColor,
        NSControlTextEditingDelegate, NSFont, NSFontAttributeName, NSForegroundColorAttributeName,
        NSScrollView, NSSplitView, NSSplitViewDividerStyle, NSStrokeColorAttributeName,
        NSStrokeWidthAttributeName, NSTableCellView, NSTableColumn, NSTableColumnResizingOptions,
        NSTableView, NSTableViewDataSource, NSTableViewDelegate,
        NSTableViewSelectionHighlightStyle, NSTableViewStyle, NSTextField, NSTextView, NSView,
        NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{
        NSDate, NSDateFormatter, NSIndexSet, NSInteger, NSMutableAttributedString, NSNotification,
        NSNumber, NSPoint, NSRange, NSRect, NSSize, NSString,
    };
    use winit::event_loop::EventLoopProxy;

    use crate::RenderEvent;
    use crate::logs_model::{
        LogSource, LogViewModel, NO_SELECTION_TEXT, SidebarRefresh, pane_rows,
    };

    /// The window title.
    pub(super) const WINDOW_TITLE: &str = "fastpets logs";
    /// The Clear button's title.
    pub(super) const CLEAR_TITLE: &str = "Clear";
    /// The frame-autosave name (size and position survive close/open
    /// and restarts of fastpets).
    const FRAME_AUTOSAVE_NAME: &str = "fastpets-logs";
    /// Default content size, and the minimum.
    const DEFAULT_W: f64 = 820.0;
    const DEFAULT_H: f64 = 480.0;
    const MIN_W: f64 = 560.0;
    const MIN_H: f64 = 320.0;
    /// Sidebar width and the row height.
    const SIDEBAR_W: f64 = 200.0;
    const ROW_H: f64 = 24.0;
    /// The bottom bar height (Clear button row).
    const BAR_H: f64 = 36.0;
    /// Local-time format of the pane's time stamps.
    const PANE_TIME_FORMAT: &str = "MM-dd HH:mm:ss";
    /// The dot glyph of an unread service.
    const DOT_GLYPH: &str = "\u{25cf}"; // ●
    /// `NSFontWeightRegular` (the system font's regular weight).
    const FONT_WEIGHT_REGULAR: objc2_app_kit::NSFontWeight = 0.0;
    const PANE_FONT_SIZE: f64 = 11.0;
    const ROW_FONT_SIZE: f64 = 13.0;

    /// Everything the controller owns. Rust state plus the AppKit
    /// objects it keeps alive (the table never retains its data source
    /// or delegate — the `Retained` controller does, held by the App).
    struct Ivars {
        /// The event-loop proxy, installed once at construction.
        proxy: Mutex<Option<EventLoopProxy<RenderEvent>>>,
        source: Arc<dyn LogSource>,
        /// `ivars()` only hands out a shared reference, so the model
        /// needs interior mutability. No borrow is held across an AppKit
        /// call.
        model: RefCell<LogViewModel>,
        window: OnceCell<Retained<NSWindow>>,
        table: OnceCell<Retained<NSTableView>>,
        text_view: OnceCell<Retained<NSTextView>>,
        clear_button: OnceCell<Retained<NSButton>>,
        formatter: OnceCell<Retained<NSDateFormatter>>,
    }

    define_class!(
        // SAFETY: the superclass NSObject has no subclassing
        // requirements. The ivars are plain Rust state; every access is
        // on the main thread (AppKit callbacks and the loop handler).
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "FastPetsLogsController"]
        #[ivars = Ivars]
        struct Controller;

        // SAFETY: `NSObjectProtocol` has no safety requirements.
        unsafe impl NSObjectProtocol for Controller {}

        // SAFETY: a supertrait of `NSTableViewDelegate` with no safety
        // requirements; none of its methods are implemented.
        unsafe impl NSControlTextEditingDelegate for Controller {}

        // SAFETY: the data source method is implemented correctly — the
        // row count comes straight from the model, and no method mutates
        // the table.
        unsafe impl NSTableViewDataSource for Controller {
            #[unsafe(method(numberOfRowsInTableView:))]
            fn number_of_rows(&self, _table_view: &NSTableView) -> NSInteger {
                self.ivars().model.borrow().services().len() as NSInteger
            }
        }

        // SAFETY: the delegate methods are implemented correctly: the
        // view-for-row method returns a fresh cell configured from the
        // model, and the other only forwards an event.
        unsafe impl NSTableViewDelegate for Controller {
            /// A label cell per row: a colored dot for unread services,
            /// then the service id.
            #[unsafe(method_id(tableView:viewForTableColumn:row:))]
            fn view_for_row(
                &self,
                _table_view: &NSTableView,
                _table_column: Option<&NSTableColumn>,
                row: NSInteger,
            ) -> Option<Retained<NSView>> {
                // (`method_id` converts only the tail expression, so the
                // row lookup is a `map` here, not an early return.)
                let service = usize::try_from(row)
                    .ok()
                    .and_then(|index| self.ivars().model.borrow().services().get(index).cloned());
                service.map(|service| {
                    let mtm = self.mtm();
                    let label = NSTextField::labelWithString(
                        &NSString::from_str(&row_title(&service)),
                        mtm,
                    );
                    label.setAttributedStringValue(&row_attributed_title(&service));
                    label.setFrame(NSRect::new(
                        NSPoint::new(6.0, 0.0),
                        NSSize::new(SIDEBAR_W - 12.0, ROW_H),
                    ));
                    label.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
                    // The class does not override `initWithFrame:`; the
                    // frame is plain geometry.
                    let cell = NSTableCellView::initWithFrame(
                        NSTableCellView::alloc(mtm),
                        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(SIDEBAR_W, ROW_H)),
                    );
                    // SAFETY: plain view hierarchy; the label outlives the
                    // cell through the cell's subview list and its outlet.
                    unsafe {
                        cell.addSubview(&label);
                        cell.setTextField(Some(&label));
                    }
                    // SAFETY: an NSTableCellView is an NSView; the upcast is
                    // always valid.
                    unsafe { Retained::cast_unchecked::<NSView>(cell) }
                })
            }

            /// The user clicked a row: forward through the proxy (the
            /// loop handler follows the selection, outside AppKit's
            /// event tracking).
            #[unsafe(method(tableViewSelectionDidChange:))]
            fn selection_did_change(&self, _notification: &NSNotification) {
                self.send(RenderEvent::LogsSelection);
            }
        }

        impl Controller {
            /// `fastpetsClearLogs:` — the Clear button's action: forward
            /// through the proxy (the loop handler deletes the logs).
            #[unsafe(method(fastpetsClearLogs:))]
            fn clear_logs_action(&self, _sender: Option<&AnyObject>) {
                self.send(RenderEvent::LogsClear);
            }
        }
    );

    /// The visible window over one [`LogSource`].
    pub struct LogsWindow(Retained<Controller>);

    impl LogsWindow {
        /// Create the window objects (not shown). Main thread, after the
        /// event loop exists.
        pub fn new(proxy: EventLoopProxy<RenderEvent>, source: Arc<dyn LogSource>) -> Self {
            let mtm = MainThreadMarker::new().expect("LogsWindow::new must run on the main thread");
            let this = Controller::allocate(mtm, proxy, source);
            this.build(mtm);
            Self(this)
        }

        /// Whether the window is on screen.
        pub fn is_visible(&self) -> bool {
            self.0.is_visible()
        }

        /// Show the window (first time or again): read the full state,
        /// then order it front. A visible window marks the selected
        /// service read.
        pub fn show(&self) {
            self.0.show();
        }

        /// A store change arrived while the window is visible: refresh
        /// the sidebar dots and the pane of the selected service (which
        /// marks it read as its logs arrive).
        pub fn on_change(&self) {
            self.0.on_change();
        }

        /// The table selection changed (from the proxy event).
        pub fn selection_changed(&self) {
            self.0.selection_changed();
        }

        /// The Clear button was pressed (from the proxy event).
        pub fn clear_selected(&self) {
            self.0.clear_selected();
        }
    }

    impl Controller {
        fn allocate(
            mtm: MainThreadMarker,
            proxy: EventLoopProxy<RenderEvent>,
            source: Arc<dyn LogSource>,
        ) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(Ivars {
                proxy: Mutex::new(Some(proxy)),
                source,
                model: RefCell::new(LogViewModel::default()),
                window: OnceCell::new(),
                table: OnceCell::new(),
                text_view: OnceCell::new(),
                clear_button: OnceCell::new(),
                formatter: OnceCell::new(),
            });
            // SAFETY: the class does not override `init`, so this is
            // NSObject's plain initializer.
            unsafe { msg_send![super(this), init] }
        }

        /// Build the AppKit hierarchy once. Called right after
        /// allocation, before any AppKit callback can run.
        fn build(&self, mtm: MainThreadMarker) {
            let ivars = self.ivars();
            // SAFETY: every ObjC object is an `AnyObject`; the upcast is
            // always valid.
            let target = unsafe { Retained::cast_unchecked::<AnyObject>(self.retain()) };

            // --- window ---
            // SAFETY: plain creation with standard parameters.
            let window = unsafe {
                NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm),
                    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(DEFAULT_W, DEFAULT_H)),
                    NSWindowStyleMask::Titled
                        | NSWindowStyleMask::Closable
                        | NSWindowStyleMask::Miniaturizable
                        | NSWindowStyleMask::Resizable,
                    NSBackingStoreType::Buffered,
                    false,
                )
            };
            // SAFETY: Rust owns the window through the ivar; AppKit must
            // not release it when the user closes it.
            unsafe { window.setReleasedWhenClosed(false) };
            window.setTitle(&NSString::from_str(WINDOW_TITLE));
            window.setContentMinSize(NSSize::new(MIN_W, MIN_H));
            // Restore the last frame; center only when there is none.
            if !window.setFrameAutosaveName(&NSString::from_str(FRAME_AUTOSAVE_NAME)) {
                window.center();
            }

            // --- sidebar: a scroll view over a one-column table ---
            let sidebar = NSScrollView::initWithFrame(
                NSScrollView::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(SIDEBAR_W, DEFAULT_H)),
            );
            sidebar.setHasVerticalScroller(true);
            sidebar.setAutohidesScrollers(true);
            sidebar.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
            let table = NSTableView::initWithFrame(
                NSTableView::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(SIDEBAR_W, DEFAULT_H)),
            );
            let column = NSTableColumn::initWithIdentifier(
                NSTableColumn::alloc(mtm),
                &NSString::from_str("service"),
            );
            column.setWidth(SIDEBAR_W);
            column.setResizingMask(NSTableColumnResizingOptions::AutoresizingMask);
            table.addTableColumn(&column);
            table.setHeaderView(None);
            table.setStyle(NSTableViewStyle::SourceList);
            table.setSelectionHighlightStyle(NSTableViewSelectionHighlightStyle::Regular);
            table.setRowHeight(ROW_H);
            table.setAllowsEmptySelection(true);
            // The table keeps weak references: the `Retained` controller
            // (held by the App) is what keeps the source and the
            // delegate alive.
            // SAFETY: `self` is this controller; it implements both
            // protocols correctly.
            unsafe {
                table.setDataSource(Some(ProtocolObject::from_ref(self)));
                table.setDelegate(Some(ProtocolObject::from_ref(self)));
            }
            sidebar.setDocumentView(Some(&table));

            // --- right pane: a text pane over a bottom bar ---
            let pane_w = DEFAULT_W - SIDEBAR_W;
            let bar = NSView::initWithFrame(
                NSView::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(pane_w, BAR_H)),
            );
            bar.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
            // SAFETY: plain factory call with a valid title.
            let button = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str(CLEAR_TITLE),
                    None,
                    None,
                    mtm,
                )
            };
            // SAFETY: the target is this controller (an ObjC object) and
            // it implements the selector; the button does not retain its
            // target — the controller lives for the process lifetime.
            unsafe {
                button.setTarget(Some(&target));
                button.setAction(Some(sel!(fastpetsClearLogs:)));
            }
            button.setEnabled(false);
            button.setFrame(NSRect::new(
                NSPoint::new(10.0, 6.0),
                NSSize::new(80.0, BAR_H - 12.0),
            ));
            bar.addSubview(&button);

            // `scrollableTextView` builds the scroll view + text view +
            // text container in one go (spares the manual plumbing).
            let text_scroll = NSTextView::scrollableTextView(mtm);
            text_scroll.setHasVerticalScroller(true);
            text_scroll.setAutohidesScrollers(true);
            text_scroll.setBorderType(NSBorderType::NoBorder);
            // Above the bar; grows with the pane while the bar keeps its
            // height at the bottom.
            text_scroll.setFrame(NSRect::new(
                NSPoint::new(0.0, BAR_H),
                NSSize::new(pane_w, DEFAULT_H - BAR_H),
            ));
            text_scroll.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            let text_view = text_scroll
                .documentView()
                .and_then(|view| view.downcast::<NSTextView>().ok())
                .expect("scrollableTextView's document view is an NSTextView");
            text_view.setEditable(false);
            text_view.setSelectable(true);
            text_view.setRichText(false);
            text_view.setImportsGraphics(false);
            text_view.setAllowsUndo(false);
            text_view.setContinuousSpellCheckingEnabled(false);
            text_view.setAutomaticQuoteSubstitutionEnabled(false);
            text_view.setTextContainerInset(NSSize::new(6.0, 6.0));
            text_view.setFont(Some(&pane_font()));
            let pane = NSView::initWithFrame(
                NSView::alloc(mtm),
                NSRect::new(NSPoint::new(SIDEBAR_W, 0.0), NSSize::new(pane_w, DEFAULT_H)),
            );
            pane.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            pane.addSubview(&text_scroll);
            pane.addSubview(&bar);

            // --- split view: the sidebar's width stays, the pane's
            // follows the window ---
            let split = NSSplitView::initWithFrame(
                NSSplitView::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(DEFAULT_W, DEFAULT_H)),
            );
            split.setVertical(true);
            split.setDividerStyle(NSSplitViewDividerStyle::Thin);
            split.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            split.addSubview(&sidebar);
            split.addSubview(&pane);
            if let Some(content) = window.contentView() {
                content.addSubview(&split);
            }

            // --- time stamps in local time ---
            let formatter = NSDateFormatter::new();
            formatter.setDateFormat(Some(&NSString::from_str(PANE_TIME_FORMAT)));

            let _ = ivars.window.set(window);
            let _ = ivars.table.set(table);
            let _ = ivars.text_view.set(text_view);
            let _ = ivars.clear_button.set(button);
            let _ = ivars.formatter.set(formatter);
        }

        /// Push an event to the loop (a failure means the loop is gone:
        /// the process is exiting).
        fn send(&self, event: RenderEvent) {
            let proxy = self
                .ivars()
                .proxy
                .lock()
                .ok()
                .and_then(|guard| guard.clone());
            if let Some(proxy) = proxy {
                let _ = proxy.send_event(event);
            }
        }

        fn is_visible(&self) -> bool {
            self.ivars()
                .window
                .get()
                .is_some_and(|window| window.isVisible())
        }

        fn show(&self) {
            // Order front FIRST: `reload_pane` marks the selected
            // service read only while the window is visible.
            if let Some(window) = self.ivars().window.get() {
                window.makeKeyAndOrderFront(None);
                // An accessory app must ask for activation, or the new
                // window appears behind the active app's windows.
                #[allow(deprecated)]
                objc2_app_kit::NSApplication::sharedApplication(self.mtm())
                    .activateIgnoringOtherApps(true);
            }
            self.on_change();
        }

        fn on_change(&self) {
            self.reload_sidebar();
            self.reload_pane();
        }

        /// The table's selection changed: follow it into the model and
        /// show that service. A reload that restored the same row sends
        /// the same event back; the equality check stops that loop.
        fn selection_changed(&self) {
            let Some(table) = self.ivars().table.get() else {
                return;
            };
            let id = usize::try_from(table.selectedRow())
                .ok()
                .and_then(|index| self.ivars().model.borrow().id_at(index).map(str::to_owned));
            if id.as_deref() == self.ivars().model.borrow().selected() {
                return;
            }
            self.ivars().model.borrow_mut().select(id.as_deref());
            self.reload_pane();
        }

        fn clear_selected(&self) {
            let Some(id) = self.ivars().model.borrow().selected().map(str::to_owned) else {
                return;
            };
            match self.ivars().source.clear(&id) {
                Ok(()) => tracing::info!(service = %id, "service logs cleared (window)"),
                Err(err) => {
                    tracing::warn!(service = %id, error = %err, "cannot clear service logs");
                    return;
                }
            }
            // The service left the list: drop the selection, refresh.
            self.ivars().model.borrow_mut().select(None);
            self.reload_sidebar();
            self.reload_pane();
        }

        /// Read the service list; reload the table only when it changed,
        /// and keep the selected row selected.
        fn reload_sidebar(&self) {
            let services = self.ivars().source.services();
            if self.ivars().model.borrow_mut().apply_services(services) == SidebarRefresh::Unchanged
            {
                return;
            }
            let Some(table) = self.ivars().table.get() else {
                return;
            };
            let selected = self.ivars().model.borrow().selected_index();
            table.reloadData();
            if let Some(index) = selected {
                table.selectRowIndexes_byExtendingSelection(
                    &NSIndexSet::indexSetWithIndex(index),
                    false,
                );
            }
        }

        /// Show the selected service's lines (or the empty state), and
        /// mark it read while the window is visible.
        fn reload_pane(&self) {
            let visible = self.is_visible();
            let selected = self.ivars().model.borrow().selected().map(str::to_owned);
            let Some(text_view) = self.ivars().text_view.get() else {
                return;
            };
            // The pane's text, and whether it is real content (which
            // scrolls to its end) or an empty state.
            let (text, is_content) = match &selected {
                None => (empty_pane(NO_SELECTION_TEXT), false),
                Some(id) => match self.ivars().source.lines(id) {
                    lines if lines.is_empty() => {
                        (empty_pane(self.ivars().model.borrow().empty_text()), false)
                    }
                    lines => (self.pane_text(&lines), true),
                },
            };
            self.set_pane(text_view, &text, is_content);
            if let Some(button) = self.ivars().clear_button.get() {
                button.setEnabled(self.ivars().model.borrow().clear_enabled());
            }
            if let Some(id) = self
                .ivars()
                .model
                .borrow()
                .needs_mark_read(visible)
                .map(str::to_owned)
            {
                self.ivars().source.mark_read(&id);
            }
        }

        /// Put text in the pane. Content scrolls to its end (the newest
        /// line), so a growing log stays pinned to the bottom.
        fn set_pane(
            &self,
            text_view: &NSTextView,
            text: &NSMutableAttributedString,
            is_content: bool,
        ) {
            // SAFETY: plain accessor.
            if let Some(storage) = unsafe { text_view.textStorage() } {
                storage.setAttributedString(text);
            }
            if is_content {
                let end = text.length();
                text_view.scrollRangeToVisible(NSRange::new(end.saturating_sub(1), 1));
            }
        }

        /// The pane's content: one row per entry, colored by level,
        /// continuation lines included. The time stamps are local time.
        fn pane_text(&self, lines: &[LogLine]) -> Retained<NSMutableAttributedString> {
            let formatter = self
                .ivars()
                .formatter
                .get()
                .expect("the formatter is built with the window");
            let font = pane_font();
            let text = NSMutableAttributedString::initWithString(
                NSMutableAttributedString::alloc(),
                &NSString::from_str(""),
            );
            for row in pane_rows(lines, |ts_ms| {
                let date = NSDate::dateWithTimeIntervalSince1970(ts_ms as f64 / 1000.0);
                formatter.stringFromDate(&date).to_string()
            }) {
                let piece = NSMutableAttributedString::initWithString(
                    NSMutableAttributedString::alloc(),
                    &NSString::from_str(&row.text),
                );
                let whole = NSRange::new(0, piece.length());
                // SAFETY: plain attribute setters with valid values.
                unsafe {
                    piece.addAttribute_value_range(NSFontAttributeName, &font, whole);
                    piece.addAttribute_value_range(
                        NSForegroundColorAttributeName,
                        &level_color(row.level),
                        whole,
                    );
                }
                text.appendAttributedString(&piece);
            }
            text
        }
    }

    fn pane_font() -> Retained<NSFont> {
        NSFont::monospacedSystemFontOfSize_weight(PANE_FONT_SIZE, FONT_WEIGHT_REGULAR)
    }

    /// The plain text of a row: the dot glyph (or a space) + the id.
    pub(super) fn row_title(service: &LogService) -> String {
        let dot = if service.unread.is_some() {
            DOT_GLYPH
        } else {
            " "
        };
        format!("{dot}  {}", service.id)
    }

    /// The row's title with the dot colored: red for an unseen error,
    /// yellow for an unseen warning, white with a thin separator-colored
    /// outline for plain unread logs (the outline keeps a white dot
    /// visible on a light row). The id itself gets no color attribute, so
    /// the cell's own label color applies and a selected row inverts
    /// normally.
    fn row_attributed_title(service: &LogService) -> Retained<NSMutableAttributedString> {
        let title = NSMutableAttributedString::initWithString(
            NSMutableAttributedString::alloc(),
            &NSString::from_str(&row_title(service)),
        );
        let whole = NSRange::new(0, title.length());
        let font = NSFont::systemFontOfSize(ROW_FONT_SIZE);
        // SAFETY: plain attribute setters with valid values.
        unsafe {
            title.addAttribute_value_range(NSFontAttributeName, &font, whole);
            if let Some(kind) = service.unread {
                let dot = NSRange::new(0, 1);
                title.addAttribute_value_range(
                    NSForegroundColorAttributeName,
                    &dot_color(kind),
                    dot,
                );
                if kind == UnreadKind::Plain {
                    // A negative stroke width fills AND strokes.
                    title.addAttribute_value_range(
                        NSStrokeColorAttributeName,
                        &NSColor::separatorColor(),
                        dot,
                    );
                    title.addAttribute_value_range(
                        NSStrokeWidthAttributeName,
                        &NSNumber::numberWithFloat(-2.0),
                        dot,
                    );
                }
            }
        }
        title
    }

    /// Sidebar dot colors.
    fn dot_color(kind: UnreadKind) -> Retained<NSColor> {
        match kind {
            UnreadKind::Error => NSColor::systemRedColor(),
            UnreadKind::Warn => NSColor::systemYellowColor(),
            UnreadKind::Plain => NSColor::whiteColor(),
        }
    }

    /// Pane colors by level.
    fn level_color(level: LogLevel) -> Retained<NSColor> {
        match level {
            LogLevel::Error => NSColor::systemRedColor(),
            LogLevel::Warn => NSColor::systemOrangeColor(),
            LogLevel::Info => NSColor::textColor(),
            LogLevel::Debug | LogLevel::Trace => NSColor::secondaryLabelColor(),
        }
    }

    /// The pane's empty state: one gray system-font line.
    fn empty_pane(text: &str) -> Retained<NSMutableAttributedString> {
        plain_text(
            &NSString::from_str(text),
            &NSColor::secondaryLabelColor(),
            &NSFont::systemFontOfSize(ROW_FONT_SIZE),
        )
    }

    /// A single-color attributed string (the empty states).
    fn plain_text(
        text: &NSString,
        color: &NSColor,
        font: &NSFont,
    ) -> Retained<NSMutableAttributedString> {
        let title =
            NSMutableAttributedString::initWithString(NSMutableAttributedString::alloc(), text);
        let whole = NSRange::new(0, title.length());
        // SAFETY: plain attribute setters with valid values.
        unsafe {
            title.addAttribute_value_range(NSForegroundColorAttributeName, color, whole);
            title.addAttribute_value_range(NSFontAttributeName, font, whole);
        }
        title
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn service(unread: Option<UnreadKind>) -> LogService {
            LogService {
                id: "agterm".to_owned(),
                unread,
            }
        }

        #[test]
        fn window_titles_are_the_plan_labels() {
            assert_eq!(WINDOW_TITLE, "fastpets logs");
            assert_eq!(CLEAR_TITLE, "Clear");
            assert_eq!(PANE_TIME_FORMAT, "MM-dd HH:mm:ss");
        }

        #[test]
        fn row_title_carries_a_dot_only_for_unread_services() {
            assert_eq!(
                row_title(&service(Some(UnreadKind::Warn))),
                "\u{25cf}  agterm"
            );
            assert_eq!(
                row_title(&service(Some(UnreadKind::Plain))),
                "\u{25cf}  agterm"
            );
            // A read service lines up with the others: one space where
            // the dot was.
            assert_eq!(row_title(&service(None)), "   agterm");
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::sync::Arc;

    use winit::event_loop::EventLoopProxy;

    use crate::RenderEvent;
    use crate::logs_model::LogSource;

    /// No-op: the logs window is macOS-only (fastpets is macOS-first;
    /// the crate must still compile elsewhere, the status-menu shim
    /// pattern).
    pub struct LogsWindow;

    impl LogsWindow {
        pub fn new(_proxy: EventLoopProxy<RenderEvent>, _source: Arc<dyn LogSource>) -> Self {
            Self
        }

        pub fn is_visible(&self) -> bool {
            false
        }

        pub fn show(&self) {}

        pub fn on_change(&self) {}

        pub fn selection_changed(&self) {}

        pub fn clear_selected(&self) {}
    }
}

pub(crate) use imp::LogsWindow;
