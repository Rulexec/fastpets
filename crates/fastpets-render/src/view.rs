//! [`PetView`](pet_layout): the pure, windowing-free layout that turns a
//! [`PetSnapshot`] into draw lists — sprite cell + UV, pill panel, bubble
//! panel with wrapped/clamped text — given a [`TextMeasurer`].
//!
//! Everything here is logical points and pure math:
//!
//! - The window is `width = max(192 × scale, 320)`, `height = 140 + 208 ×
//!   scale`; the top 140 px are the **bubble band** (worst case: a
//!   160-char message wrapped at ~300 px ≈ 4 lines + the pill row), the
//!   sprite sits bottom-center at `192 × 208 × scale`.
//! - The sprite cell is `(row, col)` from the 03 frame math on
//!   `phase = now - sprite_started_at`; `reduced_motion` pins `col` to 0.
//! - The pill sits a stack gap above the sprite's INK top edge (not the
//!   cell's) and centers on the ink's alpha-weighted center — see
//!   [`fastpets_pet::InkMetrics`]; with a bubble showing, the bubble
//!   goes on top and the pill moves between bubble and sprite.
//! - The bubble is measured BEFORE it is sized (the plan-02 spike bug:
//!   text must be laid out with a real [`TextMeasurer`] first), wrapped at
//!   `panel_width - 2 × 12`, centered horizontally (on the same ink
//!   center), and clamped to the band — lines that do not fit are
//!   dropped and the last visible line is ellipsized.
//!
//! Tests inject a monospace fake measurer so wrap math, band clamping,
//! pill placement, and UV mirroring are all pure unit tests (plan 06).

use fastpets_pet::Reaction;
use fastpets_pet::{
    AtlasLayout, FRAME_HEIGHT, FRAME_WIDTH, InkMetrics, frame_column, sprite_state_def,
};
use fastpets_protocol::UnreadKind;
use fastpets_state::PetSnapshot;

/// Vertical band reserved above the sprite for bubble + pill (logical px).
pub const BUBBLE_BAND: f32 = 140.0;
/// Bubble panel corner radius + padding (logical px).
pub const BUBBLE_RADIUS: f32 = 12.0;
/// Bubble inner padding on every side; text wraps at `width - 2 × 12`.
pub const BUBBLE_PADDING: f32 = 12.0;
/// Horizontal margin between the bubble panel and the window edges.
pub const BUBBLE_SIDE_MARGIN: f32 = 8.0;
/// Pill panel corner radius (logical px).
pub const PILL_RADIUS: f32 = 9.0;
/// Pill horizontal / vertical padding (logical px).
pub const PILL_PADDING_X: f32 = 8.0;
pub const PILL_PADDING_Y: f32 = 4.0;
/// Gap between sprite top / pill / bubble in the vertical stack.
pub const STACK_GAP: f32 = 6.0;
/// Pill font size (logical px); the pill is single-line.
pub const PILL_FONT_PX: f32 = 13.0;
/// The unread-log dot inside the pill (plan 12): diameter, the gap
/// between the label and the dot, and the ring width (logical px).
pub const PILL_DOT_DIAMETER: f32 = 8.0;
pub const PILL_DOT_GAP: f32 = 6.0;
pub const PILL_DOT_RING: f32 = 1.0;
/// The label of the pill an idle pet shows while a service has an
/// unseen warning or error (plan 12).
pub const UNREAD_PILL_LABEL: &str = "You have unread logs";
/// Bubble font size (logical px).
pub const BUBBLE_FONT_PX: f32 = 14.0;
/// Line-height multiplier applied to the font size by real measurers.
pub const LINE_HEIGHT_FACTOR: f32 = 1.35;
/// Ellipsis appended to a truncated bubble line.
pub const ELLIPSIS: &str = "…";
/// Effectively-unlimited width for single-line measurement.
pub const UNLIMITED_WIDTH: f32 = 10_000.0;

/// A rectangle in logical points (top-left origin).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    /// The rectangle's right edge.
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    /// The rectangle's bottom edge.
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    /// Whether the rectangle fully contains the vertical span `[0, max_h]`.
    pub fn fits_within_vertical(self, max_h: f32) -> bool {
        self.y >= 0.0 && self.bottom() <= max_h
    }
}

/// A sub-rectangle of a texture in UV space: `[u0, v0]`..=`[u1, v1]`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct UvRect {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

impl UvRect {
    /// Mirror the U axis (flip_x): the quad samples the cell right-to-left.
    pub fn mirrored_u(mut self) -> Self {
        std::mem::swap(&mut self.u0, &mut self.u1);
        self
    }
}

/// A straight-alpha RGBA color (the crate-wide color type).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Color32(pub [u8; 4]);

impl Color32 {
    /// Opaque white.
    pub const WHITE: Color32 = Color32([255, 255, 255, 255]);
}

/// How a snapshot lays out into the window.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewOpts {
    pub scale: f32,
    pub flip_x: bool,
    pub window_w: f32,
    pub window_h: f32,
    pub reduced_motion: bool,
    /// The worst unseen service log kind that needs attention (plan 12).
    /// `Some` puts a dot in the pill; with no pet pill it adds the white
    /// [`UNREAD_PILL_LABEL`] pill. Plain unseen logs never appear here.
    pub unread_logs: Option<UnreadKind>,
}

/// The result of measuring text: wrapped lines plus geometry, in logical
/// points. `max_line_width` is the widest wrapped line (needed to size
/// panels AFTER measuring — the plan-02 spike bug).
pub struct TextLayout {
    /// Total height of the wrapped block.
    pub height: f32,
    pub line_count: u32,
    /// The wrapped lines, in order (already clamped to `max_width`).
    pub wrapped_lines: Vec<String>,
    /// Width of the widest wrapped line.
    pub max_line_width: f32,
}

/// Text measurement abstraction (plan 06): eframe would implement this
/// with an egui layouter; fastpets-render implements it with cosmic-text
/// (logical metrics, scaled at raster time). Tests inject a monospace
/// fake so all wrap/clamp math stays pure.
pub trait TextMeasurer {
    /// Wrap `text` at `max_width` (logical px) and report the layout.
    /// `max_width >= `[`UNLIMITED_WIDTH`] means "one line, no wrapping".
    fn measure(&self, text: &str, max_width: f32) -> TextLayout;
}

/// The measurers [`pet_layout`] uses: the pill and the bubble carry
/// different font sizes, so each panel type gets its own measurer.
pub struct Measurers<'a> {
    pub pill: &'a dyn TextMeasurer,
    pub bubble: &'a dyn TextMeasurer,
}

/// The sprite draw: destination rect, atlas cell, UV sub-rect, mirroring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpriteDraw {
    pub rect: Rect,
    pub cell_row: u32,
    pub cell_col: u32,
    pub uv: UvRect,
    pub flip_x: bool,
}

/// The status pill draw.
#[derive(Debug, Clone, PartialEq)]
pub struct PillDraw {
    pub rect: Rect,
    pub label: String,
    pub class: PillClass,
    /// The unread-log dot (plan 12): its color, when one shows.
    pub dot: Option<Color32>,
}

/// The say-bubble draw (already wrapped and band-clamped).
#[derive(Debug, Clone, PartialEq)]
pub struct BubbleDraw {
    pub rect: Rect,
    /// Lines that actually fit (possibly truncated + ellipsized).
    pub lines: Vec<String>,
    /// True when the original wrapped text did not fully fit.
    pub truncated: bool,
}

/// The complete layout for one repaint.
#[derive(Debug, Clone, PartialEq)]
pub struct PetLayout {
    pub sprite: SpriteDraw,
    pub pill: Option<PillDraw>,
    pub bubble: Option<BubbleDraw>,
}

/// Pill color class by reaction (openpets bubble classes): busy = blue,
/// waiting = amber, success/celebrating = green, error = red, waving =
/// neutral. Idle shows no pill at all — except the plan-12 `Unread` pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PillClass {
    /// thinking / working / editing / running / testing
    Busy,
    /// waiting (and testing's waiting row keeps the busy class in
    /// openpets; fastpets classes testing as busy, see [`PillClass::for_reaction`]).
    Waiting,
    /// success / celebrating
    Success,
    /// error
    Error,
    /// waving / hi
    Neutral,
    /// The white "You have unread logs" pill of an idle pet (plan 12).
    /// Never comes from a reaction.
    Unread,
}

impl PillClass {
    /// The class for a reaction (never called with `Idle` — no pill).
    pub fn for_reaction(reaction: Reaction) -> Self {
        match reaction {
            Reaction::Thinking
            | Reaction::Working
            | Reaction::Editing
            | Reaction::Running
            | Reaction::Testing => PillClass::Busy,
            Reaction::Waiting => PillClass::Waiting,
            Reaction::Success | Reaction::Celebrating => PillClass::Success,
            Reaction::Error => PillClass::Error,
            Reaction::Waving => PillClass::Neutral,
            Reaction::Idle => PillClass::Neutral,
        }
    }

    /// (background, text) colors, straight alpha. The five reaction
    /// classes keep white text; the white `Unread` pill uses dark text.
    pub fn colors(self) -> (Color32, Color32) {
        let bg = match self {
            PillClass::Busy => Color32([37, 99, 235, 232]),
            PillClass::Waiting => Color32([217, 119, 6, 232]),
            PillClass::Success => Color32([22, 163, 74, 232]),
            PillClass::Error => Color32([220, 38, 38, 232]),
            PillClass::Neutral => Color32([82, 82, 91, 225]),
            PillClass::Unread => Color32([255, 255, 255, 232]),
        };
        let text = match self {
            PillClass::Unread => UNREAD_PILL_TEXT,
            _ => Color32::WHITE,
        };
        (bg, text)
    }
}

/// Text color of the white `Unread` pill (the bubble's dark text).
pub const UNREAD_PILL_TEXT: Color32 = Color32([24, 24, 28, 255]);

/// The dot color for an unread kind that needs attention (plan 12):
/// yellow for a warning, red for an error.
pub fn dot_color(kind: UnreadKind) -> Color32 {
    match kind {
        UnreadKind::Warn => Color32([250, 204, 21, 255]),
        UnreadKind::Error => Color32([239, 68, 68, 255]),
        UnreadKind::Plain => Color32::WHITE,
    }
}

/// Bubble panel colors: white ~96% opaque fill, 1 px neutral border, dark
/// text (plan 06).
pub const BUBBLE_FILL: Color32 = Color32([255, 255, 255, 245]);
pub const BUBBLE_BORDER: Color32 = Color32([24, 24, 28, 30]);
pub const BUBBLE_TEXT: Color32 = Color32([24, 24, 28, 255]);

/// The window size (logical px) for a sprite scale:
/// `w = max(192 × scale, 320)`, `h = BUBBLE_BAND + 208 × scale`.
pub fn window_size(scale: f32) -> (f32, f32) {
    let w = (FRAME_WIDTH as f32 * scale).max(320.0);
    let h = BUBBLE_BAND + FRAME_HEIGHT as f32 * scale;
    (w, h)
}

/// The sprite's destination rect: bottom-center, `192 × 208 × scale`.
pub fn sprite_rect(scale: f32, window_w: f32, window_h: f32) -> Rect {
    let w = FRAME_WIDTH as f32 * scale;
    let h = FRAME_HEIGHT as f32 * scale;
    Rect {
        x: (window_w - w) / 2.0,
        y: window_h - h,
        w,
        h,
    }
}

/// The UV sub-rect of cell `(row, col)` within the atlas grid.
pub fn cell_uv(atlas: AtlasLayout, row: u32, col: u32) -> UvRect {
    let atlas_w = atlas.width() as f32;
    let atlas_h = atlas.height() as f32;
    UvRect {
        u0: (col * FRAME_WIDTH) as f32 / atlas_w,
        v0: (row * FRAME_HEIGHT) as f32 / atlas_h,
        u1: ((col + 1) * FRAME_WIDTH) as f32 / atlas_w,
        v1: ((row + 1) * FRAME_HEIGHT) as f32 / atlas_h,
    }
}

/// Lay out one repaint: sprite cell + UV, pill, bubble — all in logical
/// points, derived from the CURRENT snapshot (`now_ms` advances the phase;
/// the caller already ran `advance_and_snapshot`). Text is measured
/// BEFORE panels are sized (the plan-02 spike bug).
///
/// Pill/bubble placement is guided by `ink`: horizontally they center on
/// the state's ink centroid instead of the cell midline, vertically they
/// hug the ink's top edge instead of the cell's (sprite rect, UVs, and
/// the `FASTPETS_DEBUG_SPRITE_RECT` border always show the full cell).
/// Pass [`InkMetrics::geometric`](fastpets_pet::InkMetrics::geometric)
/// for the old cell-geometry behavior.
pub fn pet_layout(
    snapshot: &PetSnapshot,
    now_ms: u64,
    opts: &ViewOpts,
    atlas: AtlasLayout,
    ink: &InkMetrics,
    measurers: &Measurers<'_>,
) -> PetLayout {
    // --- sprite ---
    let def = sprite_state_def(snapshot.sprite_state);
    let phase = phase_ms(now_ms, snapshot.sprite_started_at_ms);
    let cell_col = if opts.reduced_motion {
        0
    } else {
        frame_column(&def, phase)
    };
    let mut uv = cell_uv(atlas, def.row, cell_col);
    if opts.flip_x {
        uv = uv.mirrored_u();
    }
    let sprite = SpriteDraw {
        rect: sprite_rect(opts.scale, opts.window_w, opts.window_h),
        cell_row: def.row,
        cell_col,
        uv,
        flip_x: opts.flip_x,
    };

    // --- ink metrics for the current state ---
    // `dx` shifts pill/bubble horizontally onto the ink's centroid;
    // `ink_top` lowers them onto the ink's top edge (both cell-local,
    // scaled into logical points).
    let ink_m = ink.for_state(snapshot.sprite_state);
    let dx = (ink_m.center_x - 96.0) * opts.scale;
    let ink_top = ink_m.top_y * opts.scale;

    // --- pill (directly above the sprite's ink) ---
    // Plan 12: an unseen warning or error puts a dot in the pill. An
    // idle pet has no pill, so the dot gets its own white pill.
    let (label, class) = pill_spec(snapshot, opts.unread_logs);
    let dot = opts.unread_logs.map(dot_color);
    let pill = label.map(|label| {
        let text = measurers.pill.measure(label, UNLIMITED_WIDTH);
        // Extra room on the right of the label for the dot and its gap.
        let dot_extra = if dot.is_some() {
            PILL_DOT_DIAMETER + PILL_DOT_GAP
        } else {
            0.0
        };
        let w = text.max_line_width + dot_extra + 2.0 * PILL_PADDING_X;
        let h = text.height + 2.0 * PILL_PADDING_Y;
        // Center on the ink, clamped into the window with a small margin.
        let margin = 4.0_f32;
        let x = ((opts.window_w - w) / 2.0 + dx)
            .clamp(margin, (opts.window_w - w - margin).max(margin));
        PillDraw {
            rect: Rect {
                x,
                y: sprite.rect.y + ink_top - STACK_GAP - h,
                w,
                h,
            },
            label: label.to_owned(),
            class,
            dot,
        }
    });

    // --- bubble (on top of the pill when both show) ---
    let bubble = snapshot.bubble_message.as_deref().map(|message| {
        // The bubble's bottom edge target: above the pill when both show,
        // else above the sprite's ink — always one stack gap in between
        // (stack coherence: the bubble follows the pill down onto the
        // ink).
        let bubble_bottom = pill
            .as_ref()
            .map_or(sprite.rect.y + ink_top, |pill| pill.rect.y)
            - STACK_GAP;
        // Wrap first (measure BEFORE sizing), then size the panel to the
        // text, then clamp the panel into what fits above `bubble_bottom`.
        let max_panel_w = opts.window_w - 2.0 * BUBBLE_SIDE_MARGIN;
        let wrap_w = max_panel_w - 2.0 * BUBBLE_PADDING;
        let text = measurers.bubble.measure(message, wrap_w);
        let mut lines = text.wrapped_lines.clone();
        let line_h = if text.line_count > 0 {
            text.height / text.line_count as f32
        } else {
            text.height
        };
        let panel_w = text.max_line_width + 2.0 * BUBBLE_PADDING;
        let text_h = |n: u32| n as f32 * line_h + 2.0 * BUBBLE_PADDING;

        // Cap lines to what fits between the window top and the stack.
        let available = bubble_bottom.max(0.0);
        let mut shown = lines.len() as u32;
        while shown > 1 && text_h(shown) > available {
            shown -= 1;
        }
        let mut truncated = false;
        if (shown as usize) < lines.len() {
            truncated = true;
            lines.truncate(shown as usize);
            let last = lines.pop().unwrap_or_default();
            lines.push(ellipsize(&last, wrap_w - 2.0, measurers.bubble));
        }
        let h = text_h(lines.len() as u32).min(available);
        let w = panel_w.min(max_panel_w);
        // Center on the ink like the pill, clamped to the side margins
        // (the panel width already fits inside them, so `dx = 0` keeps
        // today's exact centered placement).
        let x = ((opts.window_w - w) / 2.0 + dx).clamp(
            BUBBLE_SIDE_MARGIN,
            (opts.window_w - w - BUBBLE_SIDE_MARGIN).max(BUBBLE_SIDE_MARGIN),
        );
        BubbleDraw {
            rect: Rect {
                x,
                y: bubble_bottom - h,
                w,
                h,
            },
            lines,
            truncated,
        }
    });

    PetLayout {
        sprite,
        pill,
        bubble,
    }
}

/// Which pill a snapshot shows (plan 12 rules):
///
/// | Pet state            | `unread`  | Pill                                    |
/// |----------------------|-----------|-----------------------------------------|
/// | has a pill           | any       | that pill (the caller adds the dot)     |
/// | idle, no pill        | `Some(_)` | the white [`UNREAD_PILL_LABEL`] pill    |
/// | idle, no pill        | `None`    | none                                    |
fn pill_spec(
    snapshot: &PetSnapshot,
    unread: Option<UnreadKind>,
) -> (Option<&'static str>, PillClass) {
    match (snapshot.pill_label, unread) {
        (Some(label), _) => (Some(label), PillClass::for_reaction(snapshot.reaction)),
        (None, Some(_)) => (Some(UNREAD_PILL_LABEL), PillClass::Unread),
        (None, None) => (None, PillClass::Neutral),
    }
}

/// The sprite phase in u32 ms, **modulo 2³²** (wrapping subtraction).
///
/// Why wrapping, not saturating: a fresh `PetCore` anchors its idle loop
/// at `t = 0`, so with an epoch-based clock (`now` ≈ 1.8e12 ms) the
/// saturating phase pins at `u32::MAX` forever — the idle column freezes
/// and the schedule degenerates into a constant ~69 ms repaint storm
/// (found in the plan-06 smoke). Wrapping keeps the phase live at the
/// correct 1:1 ms cadence. Anchors are always "recent" in practice (any
/// reaction re-anchors), so the only artifact is one glitched frame each
/// time the u32 phase wraps — every ~49.7 days of a never-re-anchored
/// loop.
fn phase_ms(now_ms: u64, started_at_ms: u64) -> u32 {
    now_ms.wrapping_sub(started_at_ms) as u32
}

/// Truncate `line` so that `line + …` fits `max_width`, dropping trailing
/// words (never returning an empty line — the ellipsis alone is kept).
/// Only called on truncation, so the result always ends in `…`.
fn ellipsize(line: &str, max_width: f32, measurer: &dyn TextMeasurer) -> String {
    let fits = |text: &str| measurer.measure(text, UNLIMITED_WIDTH).max_line_width <= max_width;
    // The whole line plus the ellipsis may already fit.
    let candidate = format!("{line}{ELLIPSIS}");
    if fits(&candidate) {
        return candidate;
    }
    let mut words: Vec<&str> = line.split_whitespace().collect();
    while words.len() > 1 {
        words.pop();
        let candidate = format!("{} {ELLIPSIS}", words.join(" "));
        if fits(&candidate) {
            return candidate;
        }
    }
    // Single overlong word: hard-trim characters off its tail.
    let word = words.first().copied().unwrap_or(line);
    let mut end = word.len();
    while end > 0 {
        let candidate = format!("{}{ELLIPSIS}", &word[..end]);
        if fits(&candidate) {
            return candidate;
        }
        end = word[..end]
            .char_indices()
            .next_back()
            .map_or(0, |(idx, _)| idx);
    }
    ELLIPSIS.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fastpets_pet::SpriteState;
    use fastpets_state::{PetCommand, PetHandle};

    /// Monospace fake: every char is `char_w` wide, lines are `line_h`
    /// tall; wraps on spaces (greedy) at `max_width`.
    struct FakeMeasurer {
        char_w: f32,
        line_h: f32,
    }

    impl FakeMeasurer {
        fn width_of(&self, text: &str) -> f32 {
            text.chars().count() as f32 * self.char_w
        }
    }

    impl TextMeasurer for FakeMeasurer {
        fn measure(&self, text: &str, max_width: f32) -> TextLayout {
            if max_width >= UNLIMITED_WIDTH || !text.contains(' ') {
                let width = self.width_of(text);
                return TextLayout {
                    height: self.line_h,
                    line_count: 1,
                    wrapped_lines: vec![text.to_owned()],
                    max_line_width: width,
                };
            }
            // Greedy word wrap at char granularity.
            let mut lines = Vec::new();
            let mut current = String::new();
            for word in text.split_whitespace() {
                let candidate_len = current.chars().count()
                    + word.chars().count()
                    + usize::from(!current.is_empty());
                if !current.is_empty() && candidate_len as f32 * self.char_w > max_width {
                    lines.push(std::mem::take(&mut current));
                }
                if !current.is_empty() {
                    current.push(' ');
                }
                current.push_str(word);
            }
            if !current.is_empty() || lines.is_empty() {
                lines.push(current);
            }
            let max_line_width = lines
                .iter()
                .map(|l| self.width_of(l))
                .fold(0.0_f32, f32::max);
            TextLayout {
                height: lines.len() as f32 * self.line_h,
                line_count: lines.len() as u32,
                wrapped_lines: lines,
                max_line_width,
            }
        }
    }

    /// 10 px per char, 20 px per line — trivially checkable math.
    fn fake() -> FakeMeasurer {
        FakeMeasurer {
            char_w: 10.0,
            line_h: 20.0,
        }
    }

    fn opts(scale: f32) -> ViewOpts {
        let (window_w, window_h) = window_size(scale);
        ViewOpts {
            scale,
            flip_x: false,
            window_w,
            window_h,
            reduced_motion: false,
            unread_logs: None,
        }
    }

    /// [`opts`] with an unread kind that needs attention (plan 12).
    fn opts_unread(scale: f32, kind: UnreadKind) -> ViewOpts {
        ViewOpts {
            unread_logs: Some(kind),
            ..opts(scale)
        }
    }

    fn snapshot_for(reaction: Reaction, message: Option<&str>) -> fastpets_state::PetSnapshot {
        let handle = PetHandle::new();
        // A fresh core is already Idle, so React(Idle) is a no-op — apply
        // Working first so the Idle phase anchor is real (t = 1_000).
        if reaction == Reaction::Idle {
            handle.apply(
                1_000,
                PetCommand::React {
                    reaction: Reaction::Working,
                },
            );
            handle.apply(
                1_000,
                PetCommand::React {
                    reaction: Reaction::Idle,
                },
            );
        }
        let cmd = match message {
            Some(message) => PetCommand::Say {
                message: message.to_owned(),
                reaction: Some(reaction),
            },
            None => PetCommand::React { reaction },
        };
        handle.apply(1_000, cmd);
        let mut snapshot = (*handle.load_snapshot()).clone();
        snapshot.visible = true;
        snapshot
    }

    fn layout_snapshot(
        snapshot: &fastpets_state::PetSnapshot,
        now_ms: u64,
        opts: &ViewOpts,
    ) -> PetLayout {
        layout_snapshot_ink(
            snapshot,
            now_ms,
            opts,
            &fastpets_pet::InkMetrics::geometric(),
        )
    }

    /// [`layout_snapshot`] with explicit ink metrics (`geometric()` gives
    /// today's cell-geometry behavior).
    fn layout_snapshot_ink(
        snapshot: &fastpets_state::PetSnapshot,
        now_ms: u64,
        opts: &ViewOpts,
        ink: &fastpets_pet::InkMetrics,
    ) -> PetLayout {
        let m = fake();
        let measurers = Measurers {
            pill: &m,
            bubble: &m,
        };
        pet_layout(snapshot, now_ms, opts, AtlasLayout::v2(), ink, &measurers)
    }

    /// Ink metrics computed from a blank V2 atlas with opaque blocks
    /// drawn into it. Each entry is `(row, col, x0, y0, x1, y1)`,
    /// cell-local.
    fn synthetic_ink(blocks: &[(u32, u32, u32, u32, u32, u32)]) -> fastpets_pet::InkMetrics {
        let mut atlas = fastpets_pet::image::RgbaImage::new(
            AtlasLayout::v2().width(),
            AtlasLayout::v2().height(),
        );
        for &(row, col, x0, y0, x1, y1) in blocks {
            for y in y0..y1 {
                for x in x0..x1 {
                    atlas.put_pixel(
                        col * FRAME_WIDTH + x,
                        row * FRAME_HEIGHT + y,
                        fastpets_pet::image::Rgba([255, 0, 0, 255]),
                    );
                }
            }
        }
        fastpets_pet::InkMetrics::compute(&atlas, AtlasLayout::v2())
    }

    /// The same opaque block in `cols` of `row`.
    fn uniform_ink(
        row: u32,
        cols: std::ops::Range<u32>,
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
    ) -> fastpets_pet::InkMetrics {
        let blocks: Vec<(u32, u32, u32, u32, u32, u32)> =
            cols.map(|col| (row, col, x0, y0, x1, y1)).collect();
        synthetic_ink(&blocks)
    }

    #[test]
    fn window_size_formula() {
        // scale 0.75: w = max(144, 320) = 320, h = 140 + 156 = 296.
        assert_eq!(window_size(0.75), (320.0, 296.0));
        // scale 1.0: w = max(192, 320) = 320, h = 348.
        assert_eq!(window_size(1.0), (320.0, 348.0));
        // scale 1.25: w = 240 < 320 → 320; h = 140 + 260 = 400.
        assert_eq!(window_size(1.25), (320.0, 400.0));
        // scale 2.0 (not a config value, math must hold): w = 384, h = 556.
        assert_eq!(window_size(2.0), (384.0, 556.0));
    }

    #[test]
    fn sprite_rect_bottom_center_and_uv_cell() {
        let opts = opts(1.0);
        let sprite = sprite_rect(opts.scale, opts.window_w, opts.window_h);
        // Bottom-center: x centered, y + h = window height.
        assert_eq!(sprite.x, (320.0 - 192.0) / 2.0);
        assert_eq!(sprite.bottom(), opts.window_h);
        assert_eq!((sprite.w, sprite.h), (192.0, 208.0));

        // Idle at phase 0: row 0, col 0 → UV starts at origin.
        let snapshot = snapshot_for(Reaction::Idle, None);
        let layout = layout_snapshot(&snapshot, 1_000, &opts);
        assert_eq!(layout.sprite.cell_row, 0);
        assert_eq!(layout.sprite.cell_col, 0);
        assert_eq!(layout.sprite.uv, cell_uv(AtlasLayout::v2(), 0, 0));
        assert!(!layout.sprite.flip_x);

        // Running at phase 500: row 7, col 500/136 = 3.
        let snapshot = snapshot_for(Reaction::Working, None);
        let layout = layout_snapshot(&snapshot, 1_500, &opts);
        assert_eq!(layout.sprite.cell_row, 7);
        assert_eq!(layout.sprite.cell_col, 3);
        let uv = cell_uv(AtlasLayout::v2(), 7, 3);
        assert!((layout.sprite.uv.u0 - uv.u0).abs() < f32::EPSILON);
        assert!((layout.sprite.uv.u1 - uv.u1).abs() < f32::EPSILON);
    }

    #[test]
    fn flip_x_mirrors_u_only() {
        let mut opts = opts(1.0);
        opts.flip_x = true;
        let snapshot = snapshot_for(Reaction::Working, None);
        let layout = layout_snapshot(&snapshot, 1_500, &opts);
        assert!(layout.sprite.flip_x);
        // col 3 of row 7: normal u spans [3/8, 4/8]; mirrored swaps them.
        let normal = cell_uv(AtlasLayout::v2(), 7, 3);
        assert!((layout.sprite.uv.u0 - normal.u1).abs() < f32::EPSILON);
        assert!((layout.sprite.uv.u1 - normal.u0).abs() < f32::EPSILON);
        // V untouched.
        assert_eq!(layout.sprite.uv.v0, normal.v0);
        assert_eq!(layout.sprite.uv.v1, normal.v1);
    }

    #[test]
    fn reduced_motion_pins_col_zero() {
        let opts = opts(1.0);
        let snapshot = snapshot_for(Reaction::Working, None);
        let mut reduced = opts.clone();
        reduced.reduced_motion = true;
        let layout = layout_snapshot(&snapshot, 1_500, &reduced);
        assert_eq!(layout.sprite.cell_col, 0, "column pinned to 0");
        // Without the flag the same snapshot shows column 3.
        let layout = layout_snapshot(&snapshot, 1_500, &opts);
        assert_eq!(layout.sprite.cell_col, 3);
    }

    #[test]
    fn pill_only_sits_directly_above_sprite() {
        let opts = opts(1.0);
        let snapshot = snapshot_for(Reaction::Working, None);
        let layout = layout_snapshot(&snapshot, 1_000, &opts);
        let pill = layout.pill.as_ref().expect("Working shows a pill");
        assert_eq!(pill.label, "Working");
        assert_eq!(pill.class, PillClass::Busy);
        // Text: 7 chars × 10 px + 2×8 padding = 86 wide, 20 + 2×4 = 28 tall.
        assert_eq!(pill.rect.w, 86.0);
        assert_eq!(pill.rect.h, 28.0);
        // Directly above the sprite with the stack gap.
        assert_eq!(pill.rect.bottom(), layout.sprite.rect.y - STACK_GAP);
        assert!(pill.rect.x >= 4.0);
        // No bubble.
        assert!(layout.bubble.is_none());
    }

    #[test]
    fn idle_with_unread_logs_shows_the_white_unread_pill() {
        // Without unread logs an idle pet has no pill (the pre-plan-12
        // behavior, pinned above too).
        let snapshot = snapshot_for(Reaction::Idle, None);
        assert!(layout_snapshot(&snapshot, 1_000, &opts(1.0)).pill.is_none());
        // A warning and an error each add the white pill with a dot.
        for kind in [UnreadKind::Warn, UnreadKind::Error] {
            let opts = opts_unread(1.0, kind);
            let layout = layout_snapshot(&snapshot, 1_000, &opts);
            let pill = layout.pill.as_ref().expect("unread logs add a pill");
            assert_eq!(pill.label, "You have unread logs");
            assert_eq!(pill.class, PillClass::Unread);
            assert_eq!(pill.dot, Some(dot_color(kind)));
            // Directly above the sprite like every pill.
            assert_eq!(pill.rect.bottom(), layout.sprite.rect.y - STACK_GAP);
            assert!(pill.rect.x >= 4.0);
            assert!(pill.rect.right() <= opts.window_w - 4.0);
            // No bubble.
            assert!(layout.bubble.is_none());
        }
    }

    #[test]
    fn the_pill_rule_table() {
        // The plan's four rows, each checked for both attention kinds.
        let idle = snapshot_for(Reaction::Idle, None);
        let working = snapshot_for(Reaction::Working, None);
        for kind in [UnreadKind::Warn, UnreadKind::Error] {
            // Has a pill, `Some(kind)`: the same pill plus a dot.
            let plain = layout_snapshot(&working, 1_000, &opts(1.0));
            let dotted = layout_snapshot(&working, 1_000, &opts_unread(1.0, kind));
            let plain = plain.pill.as_ref().expect("the Working pill");
            let pill = dotted.pill.as_ref().expect("the Working pill");
            assert_eq!(
                (pill.label.as_str(), pill.class),
                (plain.label.as_str(), plain.class)
            );
            assert_eq!(pill.dot, Some(dot_color(kind)));
            // Has a pill, `None`: the pill, no change (no dot).
            assert_eq!(plain.dot, None);
            // Idle, no pill, `Some(kind)`: the white `Unread` pill.
            let pill = layout_snapshot(&idle, 1_000, &opts_unread(1.0, kind))
                .pill
                .expect("unread logs add a pill");
            assert_eq!(pill.label, UNREAD_PILL_LABEL);
            assert_eq!(pill.class, PillClass::Unread);
            assert_eq!(pill.dot, Some(dot_color(kind)));
        }
        // Idle, no pill, `None`: no pill.
        assert!(layout_snapshot(&idle, 1_000, &opts(1.0)).pill.is_none());
    }

    #[test]
    fn unread_dot_widens_the_pill_and_sits_at_its_right_edge() {
        let snapshot = snapshot_for(Reaction::Working, None);
        let plain = layout_snapshot(&snapshot, 1_000, &opts(1.0))
            .pill
            .expect("Working pill");
        for kind in [UnreadKind::Warn, UnreadKind::Error] {
            let layout = layout_snapshot(&snapshot, 1_000, &opts_unread(1.0, kind));
            let pill = layout.pill.as_ref().expect("Working pill");
            // The pet's own pill keeps its label and class; only the dot
            // is new.
            assert_eq!(pill.label, "Working");
            assert_eq!(pill.class, PillClass::Busy);
            assert_eq!(pill.dot, Some(dot_color(kind)));
            // Wider by the dot and its gap, same height and bottom edge.
            assert_eq!(pill.rect.w, plain.rect.w + PILL_DOT_DIAMETER + PILL_DOT_GAP);
            assert_eq!(pill.rect.h, plain.rect.h);
            assert_eq!(pill.rect.bottom(), plain.rect.bottom());
            // The dot's center: one padding + one radius from the right
            // edge, at the vertical center.
            let cx = pill.rect.right() - PILL_PADDING_X - PILL_DOT_DIAMETER / 2.0;
            let cy = pill.rect.y + pill.rect.h / 2.0;
            assert!(
                cx + PILL_DOT_DIAMETER / 2.0 <= pill.rect.right() - PILL_PADDING_X + f32::EPSILON
            );
            assert!(cy > pill.rect.y && cy < pill.rect.bottom());
        }
    }

    #[test]
    fn bubble_stacks_above_the_unread_pill() {
        // An idle pet with a bubble and an unseen error: the white pill
        // sits on the sprite, the bubble above it — the normal stack.
        let snapshot = snapshot_for(Reaction::Idle, Some("hi"));
        let layout = layout_snapshot(&snapshot, 1_000, &opts_unread(1.0, UnreadKind::Error));
        let pill = layout.pill.as_ref().expect("unread pill");
        let bubble = layout.bubble.as_ref().expect("bubble");
        assert_eq!(pill.rect.bottom(), layout.sprite.rect.y - STACK_GAP);
        assert_eq!(bubble.rect.bottom(), pill.rect.y - STACK_GAP);
        assert!(pill.rect.y >= 0.0 && bubble.rect.y >= 0.0);
    }

    #[test]
    fn unread_pill_is_white_with_dark_text_and_distinct() {
        let (bg, text) = PillClass::Unread.colors();
        assert_eq!(bg, Color32([255, 255, 255, 232]));
        assert_eq!(text, UNREAD_PILL_TEXT);
        assert_ne!(text, Color32::WHITE, "dark text on the white pill");
        // The white background is unique among the classes.
        for class in [
            PillClass::Busy,
            PillClass::Waiting,
            PillClass::Success,
            PillClass::Error,
            PillClass::Neutral,
        ] {
            assert_ne!(class.colors().0, bg, "{class:?} must differ from Unread");
        }
    }

    #[test]
    fn dot_color_is_yellow_for_warn_and_red_for_error() {
        assert_eq!(dot_color(UnreadKind::Warn), Color32([250, 204, 21, 255]));
        assert_eq!(dot_color(UnreadKind::Error), Color32([239, 68, 68, 255]));
        assert_ne!(dot_color(UnreadKind::Warn), dot_color(UnreadKind::Error));
    }

    #[test]
    fn pill_class_covers_every_reaction() {
        let cases = [
            (Reaction::Thinking, PillClass::Busy),
            (Reaction::Working, PillClass::Busy),
            (Reaction::Editing, PillClass::Busy),
            (Reaction::Running, PillClass::Busy),
            (Reaction::Testing, PillClass::Busy),
            (Reaction::Waiting, PillClass::Waiting),
            (Reaction::Success, PillClass::Success),
            (Reaction::Celebrating, PillClass::Success),
            (Reaction::Error, PillClass::Error),
            (Reaction::Waving, PillClass::Neutral),
        ];
        for (reaction, class) in cases {
            let snapshot = snapshot_for(reaction, None);
            let layout = layout_snapshot(&snapshot, 1_000, &opts(1.0));
            let pill = layout.pill.as_ref().expect("non-idle shows a pill");
            assert_eq!(pill.class, class, "class for {reaction:?}");
            // Every class has distinct, opaque-ish colors defined.
            let (bg, text) = pill.class.colors();
            assert!(bg.0[3] > 0);
            assert_eq!(text, Color32::WHITE);
        }
        // Idle: no pill.
        let snapshot = snapshot_for(Reaction::Idle, None);
        let layout = layout_snapshot(&snapshot, 1_000, &opts(1.0));
        assert!(layout.pill.is_none());
    }

    #[test]
    fn pill_classes_have_five_distinct_color_pairs() {
        // openpets bubble classes → five visually distinct colors: every
        // class maps to a unique background, all near-opaque (the pet
        // must stay readable over any desktop), always white text.
        let classes = [
            PillClass::Busy,
            PillClass::Waiting,
            PillClass::Success,
            PillClass::Error,
            PillClass::Neutral,
        ];
        let mut seen = std::collections::HashSet::new();
        for class in classes {
            let (bg, text) = class.colors();
            assert!(seen.insert(bg), "{class:?} background must be unique");
            assert!(bg.0[3] >= 200, "{class:?} background must be near-opaque");
            assert_eq!(text, Color32::WHITE);
        }
    }

    #[test]
    fn bubble_only_short_message() {
        let opts = opts(1.0);
        let snapshot = snapshot_for(Reaction::Idle, Some("hi"));
        let layout = layout_snapshot(&snapshot, 1_000, &opts);
        assert!(layout.pill.is_none(), "idle: no pill");
        let bubble = layout.bubble.as_ref().expect("bubble present");
        assert_eq!(bubble.lines, vec!["hi".to_owned()]);
        assert!(!bubble.truncated);
        // Panel: 2 chars × 10 + 2×12 = 44 wide; 1 line × 20 + 24 = 44 tall.
        assert_eq!(bubble.rect.w, 44.0);
        assert_eq!(bubble.rect.h, 44.0);
        // Horizontally centered.
        assert_eq!(bubble.rect.x, (opts.window_w - bubble.rect.w) / 2.0);
        // Clamped to the band: bottom ≤ 140 (sprite top − gap).
        assert!(bubble.rect.bottom() <= BUBBLE_BAND - STACK_GAP + f32::EPSILON);
        assert!(bubble.rect.y >= 0.0);
    }

    #[test]
    fn bubble_wraps_to_four_lines_and_fits_band() {
        let opts = opts(1.0);
        // 4 words of exactly 28 chars: wrap width is 280 px = 28 chars,
        // so each word lands on its own line → 4 lines of 280 px.
        let word = "x".repeat(28);
        let message = format!("{word} {word} {word} {word}");
        let snapshot = snapshot_for(Reaction::Idle, Some(&message));
        let layout = layout_snapshot(&snapshot, 1_000, &opts);
        let bubble = layout.bubble.as_ref().expect("bubble");
        assert_eq!(bubble.lines.len(), 4, "wrapped to 4 lines");
        assert!(!bubble.truncated);
        // 4 lines × 20 + 24 padding = 104 tall, fits the band (bottom
        // target: sprite top − gap = 134).
        assert_eq!(bubble.rect.h, 104.0);
        assert_eq!(bubble.rect.bottom(), 134.0);
        assert!(bubble.rect.fits_within_vertical(BUBBLE_BAND));
        // Widest line: 28 chars × 10 = 280 → panel = 280 + 24 = 304.
        assert_eq!(bubble.rect.w, 304.0);
    }

    #[test]
    fn bubble_clamps_to_band_and_ellipsizes() {
        // Wrap width is always 280 px (the window is width-floored at
        // 320), so clamping comes from the vertical budget. Idle at any
        // scale: bubble bottom target = sprite top (140) − 6 = 134.
        let small = opts(0.35);
        let message = (0..10)
            .map(|i| format!("word{i:03}")) // 7 chars each
            .collect::<Vec<_>>()
            .join(" ");
        // 79 chars → lines of 23,23,23,7 chars (4 lines, 104 px ≤ 134).
        let snapshot = snapshot_for(Reaction::Idle, Some(&message));
        let layout = layout_snapshot(&snapshot, 1_000, &small);
        let bubble = layout.bubble.as_ref().expect("bubble");
        assert_eq!(bubble.lines.len(), 4);
        assert!(!bubble.truncated);
        assert!(bubble.rect.fits_within_vertical(BUBBLE_BAND));

        // With a Working pill at 0.35 the budget shrinks: pill top =
        // 140 − 6 − 28 = 106 → bubble bottom target 100 → 3 lines max.
        // 8 words of 12 chars wrap 2-per-line (12+1+12 = 25 ≤ 28) → 4
        // lines → the 4th is cut and the last kept line is ellipsized.
        let word = "y".repeat(12);
        let long = format!("{word} {word} {word} {word} {word} {word} {word} {word}");
        let snapshot = snapshot_for(Reaction::Working, Some(&long));
        let layout = layout_snapshot(&snapshot, 1_000, &small);
        let bubble = layout.bubble.as_ref().expect("bubble");
        assert!(bubble.truncated, "long bubble must truncate at 0.35");
        assert_eq!(bubble.lines.len(), 3, "three lines fit");
        assert!(bubble.lines[2].ends_with(ELLIPSIS));
        assert_eq!(bubble.rect.h, 84.0, "3 × 20 + 24 padding");
        let pill = layout.pill.as_ref().expect("Working pill");
        assert_eq!(bubble.rect.bottom(), pill.rect.y - STACK_GAP);
        assert!(bubble.rect.y >= 0.0);
    }

    #[test]
    fn bubble_and_pill_stack_sprite_pill_bubble() {
        let opts = opts(1.0);
        let snapshot = snapshot_for(Reaction::Working, Some("hi"));
        let layout = layout_snapshot(&snapshot, 1_000, &opts);
        let pill = layout.pill.as_ref().expect("pill");
        let bubble = layout.bubble.as_ref().expect("bubble");
        // Pill directly above sprite.
        assert_eq!(pill.rect.bottom(), layout.sprite.rect.y - STACK_GAP);
        // Bubble above the pill.
        assert_eq!(bubble.rect.bottom(), pill.rect.y - STACK_GAP);
        // All inside the band.
        assert!(pill.rect.y >= 0.0);
        assert!(bubble.rect.y >= 0.0);
    }

    #[test]
    fn ellipsize_drops_words_until_it_fits() {
        let m = fake();
        // 35 px budget = 3 chars + …. "aaaa bbbb": whole line + … does
        // not fit → drop "bbbb" → "aaaa …" (6 chars = 60) still too wide
        // → hard-trim the single word to "aa…" (30 ≤ 35… but 3 chars = 30
        // fits, 4 = 40 does not).
        let out = ellipsize("aaaa bbbb", 35.0, &m);
        assert!(m.measure(&out, UNLIMITED_WIDTH).max_line_width <= 35.0);
        assert!(out.ends_with(ELLIPSIS));
        // Already-fitting line still gets the ellipsis (truncation marker).
        assert_eq!(ellipsize("ab", 45.0, &m), "ab…");
        // Single long word → hard trim.
        let out = ellipsize("abcdefghij", 35.0, &m);
        assert_eq!(out, "ab…");
        // Pathological: everything degrades to the bare ellipsis.
        assert_eq!(ellipsize("", 5.0, &m), "…");
    }

    #[test]
    fn empty_bubble_message_still_lays_out() {
        // A bubble with an empty string (server validation prevents it,
        // but layout must not panic): one empty line.
        let opts = opts(1.0);
        let mut snapshot = snapshot_for(Reaction::Idle, None);
        snapshot.bubble_message = Some(String::new());
        let layout = layout_snapshot(&snapshot, 1_000, &opts);
        let bubble = layout.bubble.as_ref().expect("bubble");
        assert_eq!(bubble.lines, vec![String::new()]);
        assert_eq!(bubble.rect.h, 44.0);
    }

    #[test]
    fn fresh_core_with_epoch_clock_still_animates() {
        // Plan-06 smoke regression: a fresh core anchors idle at t = 0
        // while the render clock is epoch ms. With a saturating phase
        // the column froze forever; with the wrapping phase it advances
        // at the normal cadence. Anchor at exactly 2³² so phase = 0.
        let opts = opts(1.0);
        let mut snapshot = snapshot_for(Reaction::Idle, None);
        snapshot.sprite_started_at_ms = 0;
        let base = u64::from(u32::MAX) + 1; // 2³²: phase 0
        let l0 = layout_snapshot(&snapshot, base, &opts);
        assert_eq!(l0.sprite.cell_col, 0, "phase 0 → col 0");
        // One frame later (916 ms): col 1. Saturating math would still
        // be stuck on the u32::MAX column.
        let l1 = layout_snapshot(&snapshot, base + 916, &opts);
        assert_eq!(l1.sprite.cell_col, 1);
        // A full 6-frame cycle returns to col 0.
        let l6 = layout_snapshot(&snapshot, base + 6 * 916, &opts);
        assert_eq!(l6.sprite.cell_col, 0);
    }

    #[test]
    fn uv_mirroring_is_involutive() {
        let uv = cell_uv(AtlasLayout::v2(), 5, 2);
        assert_eq!(uv.mirrored_u().mirrored_u(), uv);
    }

    #[test]
    fn sprite_state_rows_come_from_the_table() {
        let opts = opts(1.0);
        let cases = [
            (Reaction::Idle, SpriteState::Idle, 0_u32),
            (Reaction::Thinking, SpriteState::Review, 8),
            (Reaction::Testing, SpriteState::Waiting, 6),
        ];
        for (reaction, sprite_state, row) in cases {
            let snapshot = snapshot_for(reaction, None);
            assert_eq!(snapshot.sprite_state, sprite_state);
            let layout = layout_snapshot(&snapshot, 1_000, &opts);
            assert_eq!(layout.sprite.cell_row, row, "row for {reaction:?}");
        }
    }

    // -------------------------------------------------------------------------
    // Ink-guided placement (plan-06 addendum)
    //
    // A Working snapshot animates the Running row (row 7, 6 frames), so
    // the synthetic atlases below draw row 7 unless noted.
    // -------------------------------------------------------------------------

    #[test]
    fn pill_follows_ink_center_and_stays_inside_window() {
        // Left-half ink in every running frame → centroid 47.5.
        let ink = uniform_ink(7, 0..6, 0, 50, 96, 150);
        let m = ink.for_state(SpriteState::Running);
        assert!(
            (m.center_x - 48.0).abs() <= 2.0,
            "sanity: left-half ink centers near 48, got {}",
            m.center_x
        );
        let opts = opts(1.0);
        let snapshot = snapshot_for(Reaction::Working, None);
        let layout = layout_snapshot_ink(&snapshot, 1_000, &opts, &ink);
        let pill = layout.pill.as_ref().expect("Working pill");
        // Pill: 7 chars × 10 + 2×8 = 86 wide → centered x = (320−86)/2 =
        // 117, shifted left by (96 − center) × scale.
        let dx = (m.center_x - 96.0) * opts.scale;
        assert!((pill.rect.x - (117.0 + dx)).abs() < 0.01);
        // The clamp keeps the panel fully inside the window margins.
        assert!(pill.rect.x >= 4.0);
        assert!(pill.rect.right() <= opts.window_w - 4.0);
    }

    #[test]
    fn huge_ink_lean_clamps_pill_at_the_margin() {
        // Ink hugging the cell's left edge (centroid 3.5): at scale 2.0
        // the wanted x = (384−86)/2 + (3.5−96)×2 = 149 − 185 < 0 — the
        // clamp pins the 4 px margin instead.
        let ink = uniform_ink(7, 0..6, 0, 50, 8, 150);
        let opts = opts(2.0);
        let snapshot = snapshot_for(Reaction::Working, None);
        let layout = layout_snapshot_ink(&snapshot, 1_000, &opts, &ink);
        let pill = layout.pill.as_ref().expect("pill");
        assert_eq!(pill.rect.x, 4.0, "huge lean clamps at the margin");
        assert!(pill.rect.right() <= opts.window_w - 4.0);
    }

    #[test]
    fn pill_hugs_the_ink_top_edge() {
        // Ink starting 40 px into the cell: the pill bottom lands one
        // stack gap above the INK top, not the cell top.
        let ink = uniform_ink(7, 0..6, 48, 40, 145, 140);
        assert_eq!(ink.for_state(SpriteState::Running).top_y, 40.0);
        for scale in [0.75, 1.0] {
            let opts = opts(scale);
            let snapshot = snapshot_for(Reaction::Working, None);
            let layout = layout_snapshot_ink(&snapshot, 1_000, &opts, &ink);
            let pill = layout.pill.as_ref().expect("pill");
            assert_eq!(
                pill.rect.bottom(),
                layout.sprite.rect.y + 40.0 * scale - STACK_GAP,
                "pill bottom hugs the ink top at scale {scale}"
            );
        }
    }

    #[test]
    fn mixed_frame_tops_never_overlap_the_pill() {
        // Frame 0's ink starts at y=20, frame 1's at y=60 → top_y = 20.
        let ink = synthetic_ink(&[(7, 0, 48, 20, 145, 30), (7, 1, 48, 60, 145, 70)]);
        assert_eq!(ink.for_state(SpriteState::Running).top_y, 20.0);
        let opts = opts(1.0);
        let snapshot = snapshot_for(Reaction::Working, None);
        let layout = layout_snapshot_ink(&snapshot, 1_000, &opts, &ink);
        let pill = layout.pill.as_ref().expect("pill");
        // The placement invariant, asserted directly: with one stack gap
        // of clearance the pill bottom stays above EVERY animated
        // frame's ink top — because top_y is the MIN over frames, no
        // frame's ink can ever collide with the pill.
        assert!(pill.rect.bottom() + STACK_GAP <= layout.sprite.rect.y + 20.0);
        assert!(pill.rect.bottom() + STACK_GAP <= layout.sprite.rect.y + 60.0);
    }

    #[test]
    fn bubble_follows_ink_dx_and_the_lowered_pill() {
        // Left-leaning (centroid 47.5), low-riding (top 40) running ink.
        let ink = uniform_ink(7, 0..6, 0, 40, 96, 140);
        let dx = ink.for_state(SpriteState::Running).center_x - 96.0;
        let opts = opts(1.0);
        let snapshot = snapshot_for(Reaction::Working, Some("hi"));
        let geometric = layout_snapshot(&snapshot, 1_000, &opts);
        let layout = layout_snapshot_ink(&snapshot, 1_000, &opts, &ink);
        let pill = layout.pill.as_ref().expect("pill");
        let bubble = layout.bubble.as_ref().expect("bubble");

        // Sprite rect / cell / UV untouched — the FASTPETS_DEBUG_SPRITE_RECT
        // border shows the GPU sprite rect and must not move.
        assert_eq!(layout.sprite, geometric.sprite);

        // Pill: lowered onto the ink top, shifted by dx (86-wide pill:
        // geometric centered x = 117).
        assert_eq!(pill.rect.bottom(), layout.sprite.rect.y + 40.0 - STACK_GAP);
        assert!(
            (pill.rect.x - (geometric.pill.as_ref().unwrap().rect.x + dx)).abs() < 0.01,
            "pill follows dx"
        );

        // Bubble: same dx ("hi" panel = 44 wide → centered 138) and the
        // stack follows the pill down (bottom = pill top − gap).
        assert_eq!(bubble.rect.bottom(), pill.rect.y - STACK_GAP);
        assert!(
            (bubble.rect.x - (138.0 + dx)).abs() < 0.01,
            "bubble follows dx"
        );
        assert!(bubble.rect.x >= BUBBLE_SIDE_MARGIN);
        assert!(bubble.rect.right() <= opts.window_w - BUBBLE_SIDE_MARGIN);
        // The geometric run kept the old cell-top placement.
        assert_eq!(
            geometric.pill.as_ref().unwrap().rect.bottom(),
            layout.sprite.rect.y - STACK_GAP
        );
    }

    #[test]
    fn bubble_without_pill_also_hugs_the_ink_top() {
        // Idle row ink starting at y=40 (no pill → the bubble anchors to
        // the sprite ink itself).
        let ink = uniform_ink(0, 0..6, 48, 40, 145, 140);
        let opts = opts(1.0);
        let snapshot = snapshot_for(Reaction::Idle, Some("hi"));
        let layout = layout_snapshot_ink(&snapshot, 1_000, &opts, &ink);
        assert!(layout.pill.is_none());
        let bubble = layout.bubble.as_ref().expect("bubble");
        assert_eq!(
            bubble.rect.bottom(),
            layout.sprite.rect.y + 40.0 - STACK_GAP
        );
    }
}
