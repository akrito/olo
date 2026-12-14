//! Drag-time placement guide and keyboard placement (Ben, 2026-12-10:
//! "please get rid of the auto-snap to hotspot stuff when dragging
//! windows. and, instead of showing hotspot regions all over the screen,
//! show a little box in the bottom right when dragging with a screen and
//! each region on it with a letter. the idea being you drag and press a
//! key to do that instead of hotspot snapping (and the thing in the
//! bottom right is just like a guide to remind you what key to press)").
//! History and design notes: docs/reports/window-snapping.md.
//!
//! While a resizable window is moved by its tab (by the pointer, or a
//! finger), the pointer chooses no place: no pads sit on the screen and
//! no edge, corner, or other window is hot. The window stays under the
//! pointer at its own size for the whole move, and let go it stays where
//! it was let go (or, for an auto-tiled tile, follows `auto_dropped` as
//! when the preference is off).
//!
//! A small non-interactive guide panel appears in the bottom right corner
//! of the tiling area of the display the pointer is on (clear of Deskbar
//! wherever Deskbar sits), moves to another display with the pointer, and
//! goes when the move ends. It shows a picture of the screen with the
//! nine places (`Q W E`, `A S D`, `Z X C`, key caps as keyboard hints
//! draw theirs) and, below it, up to `MAX_LINES` extra keys: `U` Unlock
//! (when dragging a locked auto-tiled window) and other windows on the
//! display to swap with (`J K L H U I O P …`, front window first, titles
//! ellipsized to fit). In Auto-Tiling mode the eight tile letters lock
//! the window into that slot and the guide shows the padlock header and
//! accent-blue slot picture. Pressing any listed letter places or swaps
//! the window immediately and ends the move; Escape puts everything back.
//!
//! Nothing runs unless a window is being moved: the guide is built when a
//! move begins (or crosses to another display), its pixmap is cached per
//! scale, theme, and contents, pointer motion on the same display makes
//! no pictures, and when no move is active zero elements are placed.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use olo_protocol::shortcuts::Tile;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            ImportMem, Renderer,
            element::{
                Kind,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            },
        },
    },
    output::Output,
    utils::{IsAlive as _, Logical, Physical, Point, Rectangle, Size, Transform},
};
use tiny_skia::Pixmap;

use super::{
    WindowElement,
    tiling::Part,
    wm::{PreZoom, ZoomedFrom},
};
use crate::{
    render::Exact,
    state::{AnvilState, Backend},
    theme,
};

type Rect = Rectangle<i32, Logical>;

/// A place a dragged window can be sent to by its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A half or a quarter of the display (in auto-tiling mode, locks the
    /// window into that slot while remaining unlocked windows tile around it).
    Tile(Tile),
    /// The whole of it (zoomed).
    Whole,
    /// Another window's (by its id): the two swap.
    Window(u64),
    /// In auto-tiling mode, unlock a currently locked window from `Tile` so it
    /// rejoins the auto-tiling layout.
    Unlock(Tile),
}

impl Place {
    /// What agents read of it.
    pub fn name(self) -> String {
        match self {
            Place::Tile(t) => format!("{t:?}"),
            Place::Whole => "Whole".into(),
            Place::Window(id) => format!("Window {id}"),
            Place::Unlock(_) => "Unlock".into(),
        }
    }
}

/// Maximum extra lines listed under the screen picture (Unlock + swap
/// windows). Six covers the right-hand home/top keys (`J K L H U I`, or
/// `U` Unlock plus `J K L H I` when locked) while keeping the guide
/// compact (~264–284 pt tall) on the smallest 1280 × 800 display.
pub const MAX_LINES: usize = 6;

// All logical dimensions stay on the 4-point grid where they affect
// cumulative edges, so panel size, screen size, padding, header, divider,
// and row pitch are exact integer device pixels at 1×, 1.25×, 1.5×,
// 1.75×, and 2×.
/// Margin in from the bottom right corner of the display's tiling area.
pub const GUIDE_MARGIN: i32 = 12;
/// Inner padding around the mini-screen and extra lines.
const PANEL_PAD: i32 = 12;
/// Sunken mini-screen well size (16:10 display proportion).
const SCREEN_W: i32 = 180;
const SCREEN_H: i32 = 112;
/// Total logical width of the guide panel (without its 1 pt drop shadow).
const PANEL_W: i32 = SCREEN_W + 2 * PANEL_PAD;
/// Auto-Tiling padlock header above the mini-screen (`14 + 6 = 20` pt).
const HEADER_H: i32 = 14;
const HEADER_GAP: i32 = 6;
/// Space between the mini-screen well and the first extra line (holds the
/// etched BeOS horizontal rule centered inside it).
const DIVIDER_BAND: i32 = 12;
/// Height of each extra line's key cap (matches `hints::BADGE_H`) and gap
/// between lines (`16 + 4 = 20` pt row pitch).
const ROW_H: i32 = 16;
const ROW_GAP: i32 = 4;
/// Logical size of a square key cap on the screen picture for IPC rects.
const CAP_SIZE: i32 = 16;
/// Drop shadow opacity (out of 255), 1 pt down and right of the panel.
const SHADOW: u8 = 76;
/// Font size (logical points) for the lock header and extra line labels.
const LABEL_FONT: f32 = 11.0;

/// The nine screen places in reading order (the 3 × 3 block at the left of
/// a QWERTY keyboard; key positions match `hints::letter` on every layout).
const PLACES: [(Place, char); 9] = [
    (Place::Tile(Tile::TopLeft), 'q'),
    (Place::Tile(Tile::Top), 'w'),
    (Place::Tile(Tile::TopRight), 'e'),
    (Place::Tile(Tile::Left), 'a'),
    (Place::Whole, 's'),
    (Place::Tile(Tile::Right), 'd'),
    (Place::Tile(Tile::BottomLeft), 'z'),
    (Place::Tile(Tile::Bottom), 'x'),
    (Place::Tile(Tile::BottomRight), 'c'),
];

/// Swap letters for other windows on the display: right hand's home row
/// first (`'u'` is skipped when a locked window uses `'u'` for Unlock).
const WINDOWS: &str = "jklhuiopynmbgtrfv";

/// One key entry shown on the drag guide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuideEntry {
    pub place: Place,
    pub letter: char,
    /// Words shown beside the key cap for lines below the screen picture
    /// (`"Unlock"` or a window's title); `None` for the nine screen places.
    pub label: Option<String>,
    /// Global logical rectangle on the guide panel: the key cap's rectangle
    /// on the screen picture, or the row's rectangle below it.
    pub rect: Rect,
}

/// Laid-out drag guide for one display's tiling area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuideLayout {
    /// Global logical rectangle of the guide panel (without its drop shadow).
    pub rect: Rect,
    /// Global logical rectangle of the sunken mini-screen well.
    pub screen: Rect,
    /// True in Auto-Tiling mode (lock header + accent-blue slot picture).
    pub auto: bool,
    /// Physical panel dimensions (without shadow) at the display's scale.
    pub physical_size: (i32, i32),
    /// The nine screen places (`Q W E A S D Z X C`) followed by any extra
    /// lines under the screen picture (`Unlock` first when locked, then
    /// other windows front-to-back, capped at `MAX_LINES` and room in `area`).
    pub entries: Vec<GuideEntry>,
}

impl GuideLayout {
    /// The place bound to key letter `c`, if listed on the guide.
    pub fn place_for(&self, c: char) -> Option<Place> {
        self.entries.iter().find(|e| e.letter == c).map(|e| e.place)
    }

    /// The extra lines shown below the mini-screen picture (Unlock and swap
    /// windows).
    pub fn lines(&self) -> &[GuideEntry] {
        &self.entries[PLACES.len()..]
    }

    /// Cache key for the rendered pixmap (excluding screen position, since
    /// the bitmap depends only on mode, lines, scale, and theme).
    fn cache_key(&self) -> GuideKey {
        let rows = self
            .lines()
            .iter()
            .map(|e| {
                let tag = match e.place {
                    Place::Unlock(_) => 2u8,
                    _ => 1u8,
                };
                (tag, e.letter, e.label.clone().unwrap_or_default())
            })
            .collect();
        (self.auto, rows)
    }
}

/// Pure layout of the drag guide inside a display's tiling area `area`
/// (already clear of Deskbar on whichever side Deskbar sits).
///
/// Places the panel in the bottom right corner of `area`, inset by
/// `GUIDE_MARGIN` (clamped inside `area` on very small displays). Caps
/// the lines under the screen picture at `MAX_LINES` and at what fits
/// vertically inside `area`. `scale` computes the exact device-pixel panel
/// dimensions.
pub fn guide_layout(area: Rect, others: &[(u64, String)], auto: bool, unlock: Option<Tile>, scale: f64) -> GuideLayout {
    let header_total = if auto { HEADER_H + HEADER_GAP } else { 0 };
    let base_h = 2 * PANEL_PAD + header_total + SCREEN_H;

    // How many extra lines fit vertically in `area` without clipping.
    let room_for_lines = if area.size.h >= base_h + 2 * GUIDE_MARGIN {
        area.size.h - 2 * GUIDE_MARGIN - base_h
    } else {
        (area.size.h - base_h).max(0)
    };
    let pitch = ROW_H + ROW_GAP;
    let fit_lines = if room_for_lines >= DIVIDER_BAND + ROW_H { 1 + ((room_for_lines - DIVIDER_BAND - ROW_H) / pitch) as usize } else { 0 };
    let line_cap = MAX_LINES.min(fit_lines);

    // Collect extra lines (Unlock always first when locked, then front-to-back
    // swap windows skipping `'u'` if Unlock claimed it).
    let mut extras: Vec<(Place, char, String)> = Vec::with_capacity(line_cap);
    let mut has_unlock = false;
    if let Some(tile) = unlock
        && extras.len() < line_cap
    {
        extras.push((Place::Unlock(tile), 'u', "Unlock".to_owned()));
        has_unlock = true;
    }
    let mut letters = WINDOWS.chars().filter(|&c| !(has_unlock && c == 'u'));
    for (id, title) in others {
        if extras.len() >= line_cap {
            break;
        }
        let Some(letter) = letters.next() else { break };
        extras.push((Place::Window(*id), letter, title.clone()));
    }

    let lines_h = if extras.is_empty() { 0 } else { DIVIDER_BAND + extras.len() as i32 * pitch - ROW_GAP };
    let panel_w = PANEL_W;
    let panel_h = base_h + lines_h;

    let x = (area.loc.x + area.size.w - GUIDE_MARGIN - panel_w).max(area.loc.x);
    let y = (area.loc.y + area.size.h - GUIDE_MARGIN - panel_h).max(area.loc.y);
    let rect = Rect::new((x, y).into(), (panel_w, panel_h).into());
    let screen = Rect::new((x + PANEL_PAD, y + PANEL_PAD + header_total).into(), (SCREEN_W, SCREEN_H).into());

    // Nine screen places on the 3 × 3 grid inside the sunken mini-screen.
    let col_x = [screen.loc.x + 22, screen.loc.x + SCREEN_W / 2, screen.loc.x + SCREEN_W - 22];
    let row_y = [screen.loc.y + 20, screen.loc.y + SCREEN_H / 2, screen.loc.y + SCREEN_H - 20];
    let mut entries = Vec::with_capacity(PLACES.len() + extras.len());
    for (idx, &(place, letter)) in PLACES.iter().enumerate() {
        let cx = col_x[idx % 3];
        let cy = row_y[idx / 3];
        let cap_rect = Rect::new((cx - CAP_SIZE / 2, cy - CAP_SIZE / 2).into(), (CAP_SIZE, CAP_SIZE).into());
        entries.push(GuideEntry { place, letter, label: None, rect: cap_rect });
    }

    // Extra lines directly beneath the screen picture and divider band.
    let first_y = screen.loc.y + screen.size.h + DIVIDER_BAND;
    for (i, (place, letter, label)) in extras.into_iter().enumerate() {
        let ry = first_y + i as i32 * pitch;
        let row_rect = Rect::new((x + PANEL_PAD, ry).into(), (SCREEN_W, ROW_H).into());
        entries.push(GuideEntry { place, letter, label: Some(label), rect: row_rect });
    }

    let s = scale.max(0.5);
    let physical_size = ((panel_w as f64 * s).round() as i32, (panel_h as f64 * s).round() as i32);

    GuideLayout { rect, screen, auto, physical_size, entries }
}

/// How a window is arranged: what Escape gives a moved one back, and
/// what a swap gives each of the two of the other's.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Arranged {
    frame: Rect,
    tile: Option<Tile>,
    /// The part its tile's edges were dragged to.
    part: Option<Part>,
    /// Zoomed, and where it unzooms to (a tile's frame; none: its own).
    zoomed: bool,
    zoomed_from: Option<Rect>,
}

/// A window being moved, and the drag guide shown for it.
#[derive(Debug)]
pub struct Snap {
    pub window: WindowElement,
    output: Output,
    guide: GuideLayout,
    /// Eligible other windows on `output`, as they were when the guide was
    /// built (used if a swap letter is pressed).
    others: Vec<(u64, Arranged)>,
    /// Place chosen by a key press (`snap_key`), applied as the grab ends.
    picked: Option<Place>,
    /// Its own size, which it keeps for the whole move.
    own: Size<i32, Logical>,
    /// How it was as the move began, and its own frame then (what Restore
    /// took it to).
    before: Arranged,
    pre: Option<Rect>,
    /// The display's scale and theme generation the guide was last drawn for.
    shown_for: (f64, u64),
    /// True when `output` is in Auto-Tiling mode for the dragged window.
    auto: bool,
}

/// A swapped-out window's brief 1-second fade glow so the person sees where
/// it moved.
const GLOW_FADE: std::time::Duration = std::time::Duration::from_secs(1);

/// How a move ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// Let go (or a key pressed).
    Dropped,
    /// Escape: as it was.
    Cancelled,
}

/// The guide as a display shows it: where (the display's device pixels),
/// its device-pixel size, and its buffer.
struct Shown {
    at: Point<i32, Physical>,
    size: (i32, i32),
    picture: MemoryRenderBuffer,
}

/// Per-output slot holding the single active guide panel (None at rest).
#[derive(Default)]
struct Slot(olo_sync::Mutex<Option<Shown>>);

fn slot(output: &Output) -> &Slot {
    output.user_data().insert_if_missing_threadsafe(Slot::default);
    output.user_data().get::<Slot>().unwrap()
}

/// Fast atomic gate so `elements()` does zero locking when no move is active.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Total guide pixmaps rasterized (for count-based verification).
static PICTURES_MADE: AtomicU64 = AtomicU64::new(0);
/// Total guide render elements placed into frames (for count-based verification).
static ELEMENTS_PLACED: AtomicU64 = AtomicU64::new(0);

/// Cache key for a rendered guide panel at the current scale and theme.
type GuideKey = (bool, Vec<(u8, char, String)>);

/// Cached guide pictures for the current `(scale_millis, theme_generation)`.
#[derive(Default)]
struct Drawn {
    key: (i64, u64),
    guides: HashMap<GuideKey, (MemoryRenderBuffer, (i32, i32))>,
}

static DRAWN: olo_sync::Mutex<Option<Drawn>> = olo_sync::Mutex::new(None);

/// Current `(pictures_made, elements_placed)` counts.
pub fn counts() -> (u64, u64) {
    (PICTURES_MADE.load(Ordering::Relaxed), ELEMENTS_PLACED.load(Ordering::Relaxed))
}

/// Rasterize the drag guide panel at scale `s` (device pixels per logical
/// point). Every line, bevel, quadrant pane, key cap, padlock, and row sits
/// on whole device pixels so nothing is resampled.
pub fn guide_pixmap(p: &olo_theme::Palette, guide: &GuideLayout, s: f64) -> Option<Pixmap> {
    let u = (s.floor() as i32).max(1);
    let px = |l: f64| (l * s).round() as i32;
    let rect = |pm: &mut Pixmap, x: i32, y: i32, w: i32, h: i32, c: [u8; 4], a: u8| {
        let Some(r) = tiny_skia::Rect::from_xywh(x as f32, y as f32, w.max(0) as f32, h.max(0) as f32) else { return };
        let mut paint = tiny_skia::Paint::default();
        paint.set_color_rgba8(c[0], c[1], c[2], a);
        paint.anti_alias = false;
        paint.blend_mode = tiny_skia::BlendMode::Source;
        pm.fill_rect(r, &paint, tiny_skia::Transform::identity(), None);
    };
    let bevel = |pm: &mut Pixmap, x: i32, y: i32, w: i32, h: i32, tl: [u8; 4], br: [u8; 4], a: u8| {
        rect(pm, x, y, w, u, tl, a);
        rect(pm, x, y + u, u, h - u, tl, a);
        rect(pm, x + u, y + h - u, w - u, u, br, a);
        rect(pm, x + w - u, y + u, u, h - 2 * u, br, a);
    };

    let (w, h) = (px(guide.rect.size.w as f64), px(guide.rect.size.h as f64));
    let mut pm = Pixmap::new((w + u).max(1) as u32, (h + u).max(1) as u32)?;

    let dark = p.mode == olo_theme::ThemeMode::Dark;
    let panel = if dark { olo_theme::tint(p.panel_background, 0.9) } else { p.panel_background };
    let lit = if dark { olo_theme::mix(panel, [255, 255, 255, 255], 0.22) } else { olo_theme::mix(panel, p.shine, 0.85) };
    let shaded = if dark { olo_theme::mix(panel, [0, 0, 0, 255], 0.45) } else { p.shade(panel, 1.2) };
    let accent_ink = if dark { olo_theme::mix(p.control_highlight, [255, 255, 255, 255], 0.38) } else { p.control_highlight };

    // Drop shadow, crisp BeOS outer frame, lifted panel ground, and raised bevel.
    rect(&mut pm, u, u, w, h, [0, 0, 0, 255], SHADOW);
    rect(&mut pm, 0, 0, w, h, p.frame_focused[0], 255);
    rect(&mut pm, u, u, w - 2 * u, h - 2 * u, panel, 255);
    bevel(&mut pm, u, u, w - 2 * u, h - 2 * u, lit, shaded, 255);

    let pad = px(PANEL_PAD as f64);
    let header_total = if guide.auto { px((HEADER_H + HEADER_GAP) as f64) } else { 0 };

    // Auto-Tiling lock header: crisp pixel-snapped closed padlock + "Lock to Slot".
    if guide.auto {
        let hh = px(HEADER_H as f64);
        let lock_w = px(7.0).max(5 * u);
        let lock_h = px(9.0).max(5 * u);
        let ly = pad + (hh - lock_h) / 2;
        super::deco::draw_lock_glyph(&mut pm, pad, ly, lock_w, lock_h, u, accent_ink, panel);
        let font = LABEL_FONT * s as f32;
        let ty = crate::text::top_for_centre(pad as f32 + hh as f32 / 2.0, font, true);
        crate::text::draw(&mut pm, "Lock to Slot", (pad + lock_w + px(6.0)) as f32, ty, font, true, p.panel_text);
    }

    // Sunken mini-screen well (matching Olo's BeOS wells in snap/osd).
    let (sx, sy, sw, sh) = (pad, pad + header_total, px(SCREEN_W as f64), px(SCREEN_H as f64));
    bevel(&mut pm, sx, sy, sw, sh, p.shade(panel, 1.147), lit, 255);
    bevel(&mut pm, sx + u, sy + u, sw - 2 * u, sh - 2 * u, p.shade(panel, 1.55), p.shade(panel, 1.06), 255);
    let (ix, iy, iw, ih) = (sx + 2 * u, sy + 2 * u, sw - 4 * u, sh - 4 * u);
    rect(&mut pm, ix, iy, iw, ih, p.document_background, 255);

    // Four screen quadrants inside the mini-screen: corner caps sit inside their
    // quadrants, side caps straddle two quadrants (halves), and S sits at the
    // four-way intersection (whole screen).
    let m = px(4.0);
    let g = px(4.0);
    let mid_x = ix + iw / 2;
    let mid_y = iy + ih / 2;
    let hg = g / 2;
    let (q_stroke, q_fill) = if guide.auto {
        let st = if dark { olo_theme::mix(p.control_highlight, [255, 255, 255, 255], 0.25) } else { p.control_highlight };
        (st, olo_theme::mix(p.document_background, st, if dark { 0.20 } else { 0.14 }))
    } else {
        let st = if dark { [104, 118, 136, 255] } else { [146, 158, 174, 255] };
        (st, olo_theme::mix(p.document_background, st, if dark { 0.16 } else { 0.11 }))
    };
    let quads = [
        (ix + m, iy + m, mid_x - hg, mid_y - hg),
        (mid_x + g - hg, iy + m, ix + iw - m, mid_y - hg),
        (ix + m, mid_y + g - hg, mid_x - hg, iy + ih - m),
        (mid_x + g - hg, mid_y + g - hg, ix + iw - m, iy + ih - m),
    ];
    for (x0, y0, x1, y1) in quads {
        let (qw, qh) = (x1 - x0, y1 - y0);
        if qw > 2 * u && qh > 2 * u {
            rect(&mut pm, x0, y0, qw, qh, q_stroke, 255);
            rect(&mut pm, x0 + u, y0 + u, qw - 2 * u, qh - 2 * u, q_fill, 255);
        }
    }

    // Nine key caps (Q W E, A S D, Z X C) drawn exactly as keyboard hints draw theirs.
    let col_cx = [ix + m + px(16.0), mid_x, ix + iw - m - px(16.0)];
    let row_cy = [iy + m + px(14.0), mid_y, iy + ih - m - px(14.0)];
    let paint = tiny_skia::PixmapPaint::default();
    let id_xf = tiny_skia::Transform::identity();
    for (idx, entry) in guide.entries.iter().take(PLACES.len()).enumerate() {
        let cap = crate::hints::key_cap(p, entry.letter, s, false);
        let (cw, ch) = (cap.width() as i32, cap.height() as i32);
        let cx = col_cx[idx % 3] - cw / 2;
        let cy = row_cy[idx / 3] - ch / 2;
        pm.draw_pixmap(cx, cy, cap.as_ref(), &paint, id_xf, None);
    }

    // Extra lines under the picture (Unlock and swap windows).
    let lines = guide.lines();
    if !lines.is_empty() {
        // Etched BeOS horizontal separator centered in the divider band.
        let band = px(DIVIDER_BAND as f64);
        let dy = sy + sh + (band - 2 * u) / 2;
        let div_dark = if dark { olo_theme::mix(panel, [0, 0, 0, 255], 0.45) } else { p.shade(panel, 1.25) };
        rect(&mut pm, pad, dy, sw, u, div_dark, 255);
        rect(&mut pm, pad, dy + u, sw, u, lit, 255);

        let caps: Vec<Pixmap> = lines.iter().map(|e| crate::hints::key_cap(p, e.letter, s, false)).collect();
        let rh = px(ROW_H as f64);
        let pitch = px((ROW_H + ROW_GAP) as f64);
        let cap_col_w = caps.iter().map(|c| c.width() as i32).max().unwrap_or(rh).max(rh);
        let text_x = pad + cap_col_w + px(8.0);
        let font = LABEL_FONT * s as f32;
        let first_y = sy + sh + band;

        for (i, (entry, cap)) in lines.iter().zip(caps.iter()).enumerate() {
            let ry = first_y + i as i32 * pitch;
            let (cw, ch) = (cap.width() as i32, cap.height() as i32);
            pm.draw_pixmap(pad + (cap_col_w - cw) / 2, ry + (rh - ch) / 2, cap.as_ref(), &paint, id_xf, None);

            let right_edge = if matches!(entry.place, Place::Unlock(_)) {
                let lock_w = px(7.0).max(5 * u);
                let lock_h = px(9.0).max(5 * u);
                let lx = w - pad - lock_w;
                let ly = ry + (rh - lock_h) / 2;
                super::deco::draw_open_lock_glyph(&mut pm, lx, ly, lock_w, lock_h, u, accent_ink, panel);
                lx - px(6.0)
            } else {
                w - pad
            };
            let label = entry.label.as_deref().unwrap_or_default();
            let room = (right_edge - text_x).max(0) as f32;
            let shown_label = crate::text::ellipsize(label, font, false, room);
            let ty = crate::text::top_for_centre(ry as f32 + rh as f32 / 2.0, font, false);
            crate::text::draw(&mut pm, &shown_label, text_x as f32, ty, font, false, p.panel_text);
        }
    }

    Some(pm)
}

/// Fetch or rasterize the cached render buffer for `guide` at `(scale, theme_gen)`.
fn cached_guide(palette: &olo_theme::Palette, guide: &GuideLayout, scale: f64, theme_gen: u64) -> Option<(MemoryRenderBuffer, (i32, i32))> {
    let key = ((scale * 1000.0).round() as i64, theme_gen);
    let guide_key = guide.cache_key();
    let mut drawn = DRAWN.lock().unwrap();
    let drawn = drawn.get_or_insert_with(Drawn::default);
    if drawn.key != key {
        *drawn = Drawn { key, ..Default::default() };
    }
    if let Some(hit) = drawn.guides.get(&guide_key) {
        return Some(hit.clone());
    }
    if drawn.guides.len() >= 16 {
        drawn.guides.clear();
    }
    let pm = guide_pixmap(palette, guide, scale)?;
    PICTURES_MADE.fetch_add(1, Ordering::Relaxed);
    let whole = (pm.width() as i32, pm.height() as i32);
    let buf = MemoryRenderBuffer::from_slice(pm.data(), Fourcc::Abgr8888, whole, 1, Transform::Normal, None);
    drawn.guides.insert(guide_key, (buf.clone(), whole));
    Some((buf, whole))
}

/// The drag guide on `output`, while a window is being moved there.
/// Returns empty with zero locking when no move is active.
pub fn elements<R>(renderer: &mut R, output: &Output) -> Vec<Exact<MemoryRenderBufferRenderElement<R>>>
where
    R: Renderer + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    if !ACTIVE.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let shown = slot(output).0.lock().unwrap();
    let Some(guide) = shown.as_ref() else { return Vec::new() };
    let mut out = Vec::with_capacity(1);
    if let Some(el) = crate::render::picture(renderer, guide.at.to_f64(), &guide.picture, guide.size, None, Kind::Unspecified) {
        ELEMENTS_PLACED.fetch_add(1, Ordering::Relaxed);
        out.push(el);
    }
    out
}

/// Result of laying out the drag guide on an output: the guide itself,
/// eligible swap windows with their pre-drag arrangements, and whether the
/// output is in Auto-Tiling mode for the dragged window.
type BuiltGuide = (GuideLayout, Vec<(u64, Arranged)>, bool);

impl<B: Backend + 'static> AnvilState<B> {
    /// Whether the drag guide and its keys are active for `window`: any
    /// resizable, non-floating-only window when Preferences ▸ Windows ▸
    /// Dragging a Window is enabled.
    fn snaps(&self, window: &WindowElement) -> bool {
        self.settings.tiling.snap && !Self::floats_always(window) && !window.meta().fullscreen.get() && !window.meta().pip.get() && super::tiling::resizable(window)
    }

    /// How `window` is arranged now (where it's going, if it's on its way).
    fn snap_arranged(&self, window: &WindowElement) -> Option<Arranged> {
        let goal = self.glide_goal(window);
        Some(Arranged {
            frame: goal.map_or_else(|| self.space.element_geometry(window), |(to, _)| Some(to))?,
            tile: Self::tiled(window),
            part: Self::custom_part(window),
            zoomed: self.is_zoomed(window) || goal.is_some_and(|(_, zoom)| zoom),
            zoomed_from: window.user_data().get::<ZoomedFrom>().and_then(|z| *z.0.borrow()),
        })
    }

    /// `window` arranged as `a` says, gliding there.
    fn snap_arrange(&mut self, window: &WindowElement, a: &Arranged) {
        Self::set_tiled(window, a.tile);
        Self::set_part(window, a.part);
        window.user_data().insert_if_missing(ZoomedFrom::default);
        *window.user_data().get::<ZoomedFrom>().unwrap().0.borrow_mut() = a.zoomed_from;
        self.snap_put(window, a.frame);
        if a.zoomed {
            self.glide_then_zoom(window);
        }
    }

    /// `window`'s own frame, which Restore takes it to, is `own` (none:
    /// where it is).
    fn set_own_frame(window: &WindowElement, own: Option<Rect>) {
        window.user_data().insert_if_missing(PreZoom::default);
        *window.user_data().get::<PreZoom>().unwrap().0.borrow_mut() = own;
    }

    /// Build the drag guide for `window` on `output`, returning the laid-out
    /// guide, the eligible swap windows with their pre-drag arrangements,
    /// and whether `output` is in Auto-Tiling mode for `window`.
    fn snap_guide(&self, window: &WindowElement, output: &Output, locked_tile: Option<Tile>) -> Option<BuiltGuide> {
        let area = self.tile_area(output)?;
        let auto = self.auto_on(output, self.showing(output)) && !self.floats(window);
        // Another window of the same app takes drops as tabs (`window_drop`),
        // not as a swap.
        let client = window.meta().owner.borrow().as_ref().map(|(_, c)| c.clone());
        let mut others: Vec<(u64, Arranged)> = Vec::new();
        let mut titles: Vec<(u64, String)> = Vec::new();
        for w in self.space.elements().rev() {
            if *w == *window
                || !w.alive()
                || w.meta().covered.get()
                || w.meta().fullscreen.get()
                || Self::floats_always(w)
                || (if auto { !self.auto_tiled(w) } else { self.auto_tiled(w) })
                || !super::tiling::resizable(w)
                || (client.is_some() && w.meta().owner.borrow().as_ref().map(|(_, c)| c.clone()) == client)
            {
                continue;
            }
            let Some(a) = self.snap_arranged(w) else { continue };
            if !a.frame.overlaps(area) {
                continue;
            }
            let id = w.id();
            let raw = w.window_label();
            let title = if !raw.trim().is_empty() {
                raw
            } else {
                let app = w.app_id();
                if !app.trim().is_empty() { app } else { format!("Window {id}") }
            };
            others.push((id, a));
            titles.push((id, title));
        }
        let unlock = if auto { locked_tile } else { None };
        let scale = output.current_scale().fractional_scale();
        let guide = guide_layout(area, &titles, auto, unlock, scale);
        Some((guide, others, auto))
    }

    /// Update each output's displayed guide panel (or clear all outputs when
    /// no move is active).
    fn snap_show(&mut self) {
        let palette = theme::palette();
        let theme_gen = theme::generation();
        let mut any = false;
        for output in self.space.outputs() {
            let mut shown = slot(output).0.lock().unwrap();
            *shown = None;
            let Some(snap) = self.snap.as_ref().filter(|s| s.output == *output) else { continue };
            let Some(geo) = self.space.output_geometry(output) else { continue };
            let scale = output.current_scale().fractional_scale();
            let Some((picture, whole)) = cached_guide(&palette, &snap.guide, scale, theme_gen) else { continue };
            let local = snap.guide.rect.loc - geo.loc;
            let at: Point<i32, Physical> = ((local.x as f64 * scale).round() as i32, (local.y as f64 * scale).round() as i32).into();
            *shown = Some(Shown { at, size: whole, picture });
            any = true;
        }
        ACTIVE.store(any, Ordering::Relaxed);
        if let Some(snap) = self.snap.as_mut() {
            snap.shown_for = (snap.output.current_scale().fractional_scale(), theme_gen);
        }
        self.backend_data.wake(None);
    }

    /// Before a frame: rebuild the guide if the display's scale or theme
    /// changed while it is up, and clear it if the window closed or nothing
    /// holds the move any longer.
    pub fn snap_tick(&mut self) {
        let Some(snap) = self.snap.as_ref() else { return };
        let held = self.pointer.is_grabbed() || self.seat.get_touch().is_some_and(|t| t.is_grabbed());
        if !snap.window.alive() || !held {
            let window = snap.window.clone();
            self.snap_end(&window, End::Cancelled);
            return;
        }
        let now = (snap.output.current_scale().fractional_scale(), theme::generation());
        if snap.shown_for != now {
            let (window, output) = (snap.window.clone(), snap.output.clone());
            let locked = self.locked_slot_of(&window);
            if let Some((guide, others, auto)) = self.snap_guide(&window, &output, locked)
                && let Some(s) = self.snap.as_mut()
            {
                (s.guide, s.others, s.auto) = (guide, others, auto);
            }
            self.snap_show();
        }
    }

    /// `window`'s move began (pressed at `pressed`, the pointer now at
    /// `pointer`, past a click's distance) with the window at `from`: the
    /// drag guide comes up in the bottom right of the pointer's display.
    /// Out of a tile or a zoom (in Standard mode) it restores its own size,
    /// keeping its tab under the pointer. Answers where the window would
    /// have been at the press at that size, or `None` if the guide is off
    /// or the window does not tile.
    pub fn snap_begin(&mut self, window: &WindowElement, from: Rect, pressed: Point<f64, Logical>, pointer: Point<f64, Logical>) -> Option<Point<i32, Logical>> {
        self.snap = None;
        if !self.snaps(window) {
            return None;
        }
        let output = self.space.output_under(pointer).next().cloned()?;
        let before = self.snap_arranged(window)?;
        let pre = window.user_data().get::<PreZoom>().and_then(|p| *p.0.borrow());
        let locked_tile = self.locked_slot_of(window);
        let (guide, others, auto) = self.snap_guide(window, &output, locked_tile)?;
        if auto {
            self.auto_moving(window);
        }
        // In auto-tiling mode keep the tile's dragged size intact; in standard
        // mode restore its own size when taken out of a tile or zoom.
        let own = if auto {
            from.size
        } else if before.tile.is_some() || before.zoomed {
            pre.map_or(from.size, |k| k.size)
        } else {
            from.size
        };
        let mut initial = from.loc;
        if own != from.size {
            // Keep its tab under the pointer as it returns to its own size.
            initial.x = if window.decorated() {
                let (title, content) = (window.window_label(), window.content_size());
                let mut deco = window.decoration();
                let tab = deco.tab_layout(&title, content);
                from.loc.x + tab.x - deco.tab_offset.clamp(0, (own.w - tab.width).max(0))
            } else {
                let along = ((pressed.x - from.loc.x as f64) / from.size.w.max(1) as f64).clamp(0.0, 1.0);
                (pressed.x - along * own.w as f64).round() as i32
            };
            self.snap_put(window, Rect::new(initial + (pointer - pressed).to_i32_round(), own));
        }
        self.snap = Some(Snap { window: window.clone(), output, guide, others, picked: None, own, before, pre, shown_for: (0.0, 0), auto });
        self.snap_show();
        Some(initial)
    }

    /// The frame `place` gives the window being moved (Standard mode).
    fn snap_frame(&self, snap: &Snap, place: Place) -> Option<Rect> {
        let area = self.tile_area(&snap.output)?;
        match place {
            Place::Tile(tile) => Some(self.given_way(&snap.window, super::tiling::part(area, tile.fraction(), self.tile_gap()), area)),
            Place::Whole => Some(area),
            Place::Window(id) => snap.others.iter().find(|(i, _)| *i == id).map(|(_, a)| a.frame),
            Place::Unlock(_) => None,
        }
    }

    /// The pointer moved to `pointer` while `window` is being moved. Pointer
    /// position never snaps or resizes the window; it only moves the guide
    /// when the pointer crosses onto another display.
    pub fn snap_motion(&mut self, window: &WindowElement, pointer: Point<f64, Logical>) {
        let Some(snap) = self.snap.as_ref().filter(|s| s.window == *window) else { return };
        let on = self.space.output_under(pointer).next().cloned();
        if let Some(output) = on
            && output != snap.output
        {
            let locked_tile = self.locked_slot_of(window);
            if let Some((guide, others, auto)) = self.snap_guide(window, &output, locked_tile) {
                let snap = self.snap.as_mut().unwrap();
                (snap.output, snap.guide, snap.others, snap.auto) = (output, guide, others, auto);
                self.snap_show();
            }
        }
    }

    /// The move ended. True if the guide placed the window (a key was
    /// pressed) or restored it (Escape); false if it was let go by the
    /// pointer/finger with no key pressed.
    pub fn snap_end(&mut self, window: &WindowElement, how: End) -> bool {
        let Some(snap) = self.snap.take_if(|s| s.window == *window) else { return false };
        self.snap_show();
        match (how, snap.picked) {
            (End::Cancelled, _) => {
                self.snap_arrange(window, &snap.before);
                Self::set_own_frame(window, snap.pre);
                self.auto_stop_moving(window);
                if snap.auto || self.auto_tiled(window) {
                    self.auto.changed();
                    self.auto_tick();
                }
                true
            }
            // Let go with no key pressed: stays where it was let go (in
            // Auto-Tiling mode, `grabs.rs` calls `auto_dropped`, matching
            // the preference switched off).
            (End::Dropped, None) => {
                if !snap.auto && (snap.before.tile.is_some() || snap.before.zoomed) {
                    self.forget_own_frame(window);
                }
                false
            }
            (End::Dropped, Some(place)) => {
                self.snap_keep(&snap, place);
                true
            }
        }
    }

    /// Apply `place` chosen by a key during a move: in Auto-Tiling mode,
    /// lock into the slot (or unlock / swap / zoom); in Standard mode, tile,
    /// zoom, or swap with the chosen window.
    fn snap_keep(&mut self, snap: &Snap, place: Place) {
        let (window, before) = (&snap.window, snap.before);
        if snap.auto {
            self.auto_stop_moving(window);
            tracing::info!(window = window.id(), place = %place.name(), "placed via drag guide in auto-tiling");
            match place {
                Place::Tile(tile) => {
                    self.lock_slot_on(window, &snap.output, tile);
                }
                Place::Unlock(_) => {
                    self.lock_slot(window, None);
                }
                Place::Whole => {
                    self.auto.changed();
                    self.auto_tick();
                    self.zoom_window(window);
                }
                Place::Window(id) => {
                    if let Some(other) = self.window_by_id(id) {
                        if !self.auto_swap_windows(window, &other) {
                            self.auto.changed();
                            self.auto_tick();
                        }
                    } else {
                        self.auto.changed();
                        self.auto_tick();
                    }
                }
            }
            return;
        }
        self.auto_stop_moving(window);
        tracing::info!(window = window.id(), place = %place.name(), "placed via drag guide");
        let arranged = before.tile.is_some() || before.zoomed;
        let own = if arranged { snap.pre.unwrap_or(Rect::new(before.frame.loc, snap.own)) } else { before.frame };
        let Some(frame) = self.snap_frame(snap, place) else { return };
        let free = Arranged { frame, tile: None, part: None, zoomed: false, zoomed_from: None };
        match place {
            Place::Tile(tile) => {
                self.snap_arrange(window, &Arranged { tile: Some(tile), ..free });
                Self::set_own_frame(window, Some(own));
            }
            Place::Whole => {
                self.snap_arrange(window, &Arranged { zoomed: true, ..free });
                Self::set_own_frame(window, Some(own));
            }
            Place::Unlock(_) => {}
            Place::Window(id) => {
                let Some(theirs) = snap.others.iter().find(|(i, _)| *i == id).map(|(_, a)| *a) else { return };
                let Some(other) = self.window_by_id(id) else { return };
                let their_own = other.user_data().get::<PreZoom>().and_then(|p| *p.0.borrow()).unwrap_or(theirs.frame);
                self.snap_arrange(&other, &before);
                other.meta().glow.set(Some((std::time::Instant::now(), GLOW_FADE)));
                Self::set_own_frame(&other, arranged.then_some(their_own));
                self.snap_arrange(window, &theirs);
                Self::set_own_frame(window, (theirs.tile.is_some() || theirs.zoomed).then_some(own));
            }
        }
    }

    /// `window`'s frame is to be `frame`, gliding there.
    fn snap_put(&mut self, window: &WindowElement, frame: Rect) {
        self.glided(|s| s.set_frame(window, frame, false));
    }

    /// A key while a window is moved: pressing any letter on the drag guide
    /// places/swaps/unlocks the window immediately and ends the move. True
    /// if the key was taken.
    pub fn snap_key(&mut self, key: u32, pressed: bool) -> bool {
        if !pressed {
            return self.snap_key_up.take_if(|k| *k == key).is_some();
        }
        let Some(snap) = self.snap.as_ref() else { return false };
        // With ⌃, ⌥ or ⌘ held it is a shortcut's key, not a guide key.
        if self.seat.get_keyboard().map(|k| k.modifier_state()).is_some_and(|m| m.ctrl || m.alt || m.logo) {
            return false;
        }
        let Some(place) = crate::hints::letter(key).and_then(|c| snap.guide.place_for(c)) else { return false };
        self.snap.as_mut().unwrap().picked = Some(place);
        // Swallow the key release so nothing is typed into the focused window.
        self.snap_key_up = Some(key);
        // End the move grab so `snap_end` applies `picked` cleanly.
        let pointer = self.pointer.clone();
        if pointer.is_grabbed() {
            pointer.unset_grab(self, smithay::utils::SERIAL_COUNTER.next_serial(), smithay::backend::input::InputTime::now());
        }
        if self.snap.is_some()
            && let Some(touch) = self.seat.get_touch()
        {
            touch.unset_grab(self);
        }
        true
    }

    /// What agents and tools read of the active drag guide (`Request::Snap`).
    pub fn snap_info(&self) -> olo_protocol::SnapInfo {
        let (pictures_made, elements_placed) = counts();
        let Some(snap) = &self.snap else {
            return olo_protocol::SnapInfo { pictures_made, elements_placed, ..Default::default() };
        };
        let g = snap.guide.rect;
        olo_protocol::SnapInfo {
            window: Some(snap.window.id()),
            output: Some(snap.output.name()),
            guide: Some(olo_protocol::Frame { x: g.loc.x, y: g.loc.y, width: g.size.w, height: g.size.h }),
            pads: snap
                .guide
                .entries
                .iter()
                .map(|e| olo_protocol::SnapPad {
                    letter: e.letter.to_ascii_uppercase().to_string(),
                    place: e.place.name(),
                    x: e.rect.loc.x,
                    y: e.rect.loc.y,
                    width: e.rect.size.w,
                    height: e.rect.size.h,
                    inside: false,
                    lock: snap.auto && matches!(e.place, Place::Tile(_)),
                })
                .collect(),
            pictures_made,
            elements_placed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::new((x, y).into(), (w, h).into())
    }

    fn windows(n: usize) -> Vec<(u64, String)> {
        (1..=n).map(|i| (100 + i as u64, format!("Window {i}"))).collect()
    }

    /// The guide sits in the bottom right corner of `area` inset by
    /// `GUIDE_MARGIN` for Deskbar at every side (right, left, top, bottom)
    /// and on a second display offset in global coordinates, with every
    /// entry rect inside the guide panel.
    #[test]
    fn guide_place_for_deskbar_at_every_side() {
        let screen = r(0, 0, 1280, 800);
        let cases = [
            // Deskbar at right (164 pt wide) + 8 pt tiling margin
            ("deskbar-right", r(8, 8, 1100, 784), r(1116, 0, 164, 800)),
            // Deskbar at left (164 pt wide) + 8 pt margin
            ("deskbar-left", r(172, 8, 1100, 784), r(0, 0, 164, 800)),
            // Deskbar at top (36 pt tall) + 8 pt margin
            ("deskbar-top", r(8, 44, 1264, 748), r(0, 0, 1280, 36)),
            // Deskbar at bottom (36 pt tall) + 8 pt margin
            ("deskbar-bottom", r(8, 8, 1264, 748), r(0, 764, 1280, 36)),
            // Second display at x = 1280, Deskbar at bottom
            ("second-display", r(1288, 8, 1264, 748), r(1280, 764, 1280, 36)),
        ];
        let others = windows(3);
        for (name, area, deskbar) in cases {
            for auto in [false, true] {
                let g = guide_layout(area, &others, auto, auto.then_some(Tile::Left), 2.0);
                assert!(area.contains_rect(g.rect), "{name} auto={auto}: {:?} outside area {:?}", g.rect, area);
                assert!(!g.rect.overlaps(deskbar), "{name} auto={auto}: {:?} overlaps Deskbar {:?}", g.rect, deskbar);
                assert_eq!(g.rect.loc.x + g.rect.size.w, area.loc.x + area.size.w - GUIDE_MARGIN, "{name}: right margin");
                assert_eq!(g.rect.loc.y + g.rect.size.h, area.loc.y + area.size.h - GUIDE_MARGIN, "{name}: bottom margin");
                assert!(g.rect.contains_rect(g.screen), "{name}: screen well inside panel");
                for entry in &g.entries {
                    assert!(g.rect.contains_rect(entry.rect), "{name}: entry {entry:?} outside panel {:?}", g.rect);
                }
                if name != "second-display" {
                    assert!(screen.contains_rect(g.rect), "{name}: inside screen");
                }
            }
        }
    }

    /// At every fractional and integer scale (1×, 1.25×, 1.5×, 1.75×, 2×)
    /// and in both light and dark modes, the panel's dimensions land on
    /// exact whole device pixels, `guide_pixmap` renders to `(pw + u, ph + u)`,
    /// and Auto-Tiling draws the lock header cleanly above the mini-screen.
    #[test]
    fn guide_scales_and_renders_at_whole_device_pixels() {
        let area = r(8, 8, 1100, 784);
        let others = windows(3);
        for palette in [olo_theme::Palette::light(), olo_theme::Palette::dark()] {
            for s in [1.0f64, 1.25, 1.5, 1.75, 2.0] {
                let u = (s.floor() as i32).max(1);
                let std_g = guide_layout(area, &others, false, None, s);
                let auto_g = guide_layout(area, &others, true, Some(Tile::TopLeft), s);

                // Every logical size is a multiple of 4, so `size * scale` is an exact integer.
                for g in [&std_g, &auto_g] {
                    assert_eq!((g.rect.size.w as f64 * s).fract(), 0.0, "w exact at {s}");
                    assert_eq!((g.rect.size.h as f64 * s).fract(), 0.0, "h exact at {s}");
                    assert_eq!(g.physical_size, ((g.rect.size.w as f64 * s) as i32, (g.rect.size.h as f64 * s) as i32));
                    let pm = guide_pixmap(&palette, g, s).expect("guide pixmap");
                    assert_eq!((pm.width() as i32, pm.height() as i32), (g.physical_size.0 + u, g.physical_size.1 + u), "pixmap size at {s}");
                }
                // Auto-Tiling adds the lock header (`HEADER_H + HEADER_GAP`) plus one Unlock row.
                assert_eq!(auto_g.rect.size.h - std_g.rect.size.h, HEADER_H + HEADER_GAP + ROW_H + ROW_GAP);

                // Standard vs Auto-Tiling with the same row count differ by the lock header pixels.
                let auto_unlocked = guide_layout(area, &others, true, None, s);
                assert_eq!(auto_unlocked.rect.size.h - std_g.rect.size.h, HEADER_H + HEADER_GAP);
                let pm_std = guide_pixmap(&palette, &std_g, s).unwrap();
                let pm_auto = guide_pixmap(&palette, &auto_unlocked, s).unwrap();
                assert_ne!(pm_std.data(), pm_auto.data(), "auto-tiling padlock header & blue panes visibly differ");
            }
        }
    }

    /// On a small display (320 × 240, and an ultra-small 220 × 150), the
    /// guide still fits completely inside `area`, keeps all nine screen
    /// places, caps extra lines to what fits vertically, and keeps Unlock
    /// first when locked.
    #[test]
    fn guide_fits_a_small_display() {
        let many = windows(12);
        let small = r(0, 0, 320, 240);
        let g = guide_layout(small, &many, false, None, 1.0);
        assert!(small.contains_rect(g.rect), "320x240: {:?} outside {:?}", g.rect, small);
        assert_eq!(g.entries.iter().take(9).map(|e| e.letter).collect::<String>(), "qweasdzxc");
        assert!(g.lines().len() < MAX_LINES && !g.lines().is_empty(), "320x240 caps lines to fit: got {}", g.lines().len());

        let g_locked = guide_layout(small, &many, true, Some(Tile::Right), 1.0);
        assert!(small.contains_rect(g_locked.rect), "320x240 locked: {:?} outside {:?}", g_locked.rect, small);
        assert_eq!(g_locked.lines().first().map(|e| (e.place, e.letter)), Some((Place::Unlock(Tile::Right), 'u')));

        let tiny = r(0, 0, 220, 150);
        let g_tiny = guide_layout(tiny, &many, false, None, 1.0);
        assert!(tiny.contains_rect(g_tiny.rect), "220x150: {:?} outside {:?}", g_tiny.rect, tiny);
        assert_eq!(g_tiny.lines().len(), 0, "220x150 drops extra lines to keep screen picture inside");
    }

    /// Listings for 0, 3, and 12 other windows, both unlocked and locked:
    /// nine screen places always in `q w e a s d z x c` order, front-to-back
    /// swap windows capped at `MAX_LINES` (6), and `Unlock` (`u`) pinned
    /// first for a locked window without ever reusing `'u'` for a swap window.
    #[test]
    fn guide_lists_for_0_3_12_windows_and_locked() {
        let area = r(8, 8, 1264, 748);

        // 0 other windows, unlocked
        let g0 = guide_layout(area, &windows(0), false, None, 2.0);
        assert_eq!(g0.entries.iter().map(|e| e.letter).collect::<String>(), "qweasdzxc");
        assert_eq!(g0.lines().len(), 0);

        // 3 other windows, unlocked
        let g3 = guide_layout(area, &windows(3), false, None, 2.0);
        assert_eq!(g3.lines().iter().map(|e| (e.place, e.letter)).collect::<Vec<_>>(), [(Place::Window(101), 'j'), (Place::Window(102), 'k'), (Place::Window(103), 'l')]);

        // 12 other windows, unlocked -> capped at MAX_LINES (6), frontmost 6
        let g12 = guide_layout(area, &windows(12), false, None, 2.0);
        assert_eq!(g12.lines().len(), MAX_LINES);
        assert_eq!(
            g12.lines().iter().map(|e| (e.place, e.letter)).collect::<Vec<_>>(),
            [
                (Place::Window(101), 'j'),
                (Place::Window(102), 'k'),
                (Place::Window(103), 'l'),
                (Place::Window(104), 'h'),
                (Place::Window(105), 'u'),
                (Place::Window(106), 'i'),
            ]
        );

        // Locked window with 0, 3, and 12 other windows
        let l0 = guide_layout(area, &windows(0), true, Some(Tile::Left), 2.0);
        assert_eq!(l0.lines().iter().map(|e| (e.place, e.letter, e.label.as_deref())).collect::<Vec<_>>(), [(Place::Unlock(Tile::Left), 'u', Some("Unlock"))]);

        let l3 = guide_layout(area, &windows(3), true, Some(Tile::Left), 2.0);
        assert_eq!(
            l3.lines().iter().map(|e| (e.place, e.letter)).collect::<Vec<_>>(),
            [(Place::Unlock(Tile::Left), 'u'), (Place::Window(101), 'j'), (Place::Window(102), 'k'), (Place::Window(103), 'l')]
        );

        let l12 = guide_layout(area, &windows(12), true, Some(Tile::Left), 2.0);
        assert_eq!(l12.lines().len(), MAX_LINES);
        assert_eq!(
            l12.lines().iter().map(|e| (e.place, e.letter)).collect::<Vec<_>>(),
            [
                (Place::Unlock(Tile::Left), 'u'),
                (Place::Window(101), 'j'),
                (Place::Window(102), 'k'),
                (Place::Window(103), 'l'),
                (Place::Window(104), 'h'),
                (Place::Window(105), 'i'),
            ]
        );
        assert_eq!(l12.entries.iter().filter(|e| e.letter == 'u').count(), 1);
    }

    /// Guide pixmap caching: rasterizes once per unique `(scale, theme,
    /// guide)` and reuses the buffer with zero new rasterizations on repeat
    /// lookups; invalidates cleanly on scale or theme change.
    #[test]
    fn guide_pixmap_cache_reuses_buffer() {
        let area = r(8, 8, 1264, 748);
        let p = olo_theme::Palette::light();
        let g = guide_layout(area, &windows(2), false, None, 2.0);
        // Use a dedicated high theme generation so this test never collides with
        // another test sharing `DRAWN`.
        let gen_a = 9_000_001;
        let gen_b = 9_000_002;
        let (before, _) = counts();
        assert!(cached_guide(&p, &g, 2.0, gen_a).is_some());
        let (after_first, _) = counts();
        assert_eq!(after_first, before + 1);
        assert!(cached_guide(&p, &g, 2.0, gen_a).is_some());
        let (after_hit, _) = counts();
        assert_eq!(after_hit, after_first, "cache hit must rasterize 0 pictures");
        assert!(cached_guide(&p, &g, 1.5, gen_a).is_some());
        let (after_scale, _) = counts();
        assert_eq!(after_scale, after_hit + 1, "scale change rasterizes once");
        assert!(cached_guide(&p, &g, 1.5, gen_b).is_some());
        let (after_theme, _) = counts();
        assert_eq!(after_theme, after_scale + 1, "theme change rasterizes once");
    }
}
