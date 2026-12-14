//! Arranging windows from the keyboard (olo_protocol::shortcuts): tiling
//! one into part of its display, centering it, moving it to another
//! display, tiling, cascading or fanning them all out (and undoing that),
//! showing the desktop; zooming one along a single axis (top to bottom
//! or side to side, the other as it is); and putting
//! windows back on a display when theirs goes away (unplugged, or set to
//! mirror). Arranged and zoomed windows keep space around them
//! (`Settings::tiling`: gap and margin, Preferences ▸ Windows), are
//! refitted when it changes (`tiling_space_changed`), and remember how
//! they were, so Restore (or unzooming) puts them back.
//!
//! Tiled windows that meet move together: dragging the edge of one moves
//! the edges of the other tiled windows on that line (beside it across the
//! gap, or in line with it), as the split between them. They stay tiled,
//! in the parts they now have. Windows not tiled by a command are never
//! pushed, and a tiled window sized by hand with no tiled neighbours is
//! no longer tiled. Neighbours are paced like the dragged window: a new
//! size only once they have answered the last, and moved only when they
//! draw it (`Follower`), so nothing queues up or jumps ahead of its
//! picture.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use olo_protocol::Tile;
use smithay::{
    desktop::{WindowSurface, space::SpaceElement},
    output::Output,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{IsAlive, Logical, Point, Rectangle, Size},
};
use tracing::{debug, info};

use super::{
    WindowElement,
    wm::{PreZoom, ZoomedFrom},
};
use crate::state::{AnvilState, Backend};

/// The part of the display a window was tiled into (re-tiled when its
/// display changes).
#[derive(Default)]
struct Tiled(Cell<Option<Tile>>);

/// A part of the tile area, as fractions (x, y, width, height), as
/// `Tile::fraction` gives.
pub type Part = (f32, f32, f32, f32);

/// A window's own arrangement, kept while it wears its group's (or
/// another display's group's, on a trip there and back).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Arrangement {
    tile: Option<Tile>,
    part: Option<Part>,
    along: Option<ZoomedAlong>,
    /// Zoomed, and the frames Restore and unzooming go back to.
    zoomed: bool,
    pre: Option<Rectangle<i32, Logical>>,
    zoomed_from: Option<Rectangle<i32, Logical>>,
    /// Zoomed to a part of its display (`zoom_to_part`), which part:
    /// kept with the rest, or a group's tab clicked, a display left and
    /// come back to, lost it (and its size was the window's again):
    /// Astra's and Neon's reviews, 2026-11-28.
    to_part: Option<f64>,
}

/// Where a window was before an arrangement moved it, all Undo Window
/// Arrangement needs to put it back.
/// The last window arrangement, for Undo and Redo Window Arrangement: its
/// name (Edit-menu style: Undo Cascade), what kind it was, and whether it
/// has been undone (Redo puts it again).
#[derive(Clone, Debug)]
pub struct Arranged {
    pub name: String,
    pub kind: ArrangedKind,
    pub undone: bool,
}

#[derive(Clone, Debug)]
pub enum ArrangedKind {
    /// Windows placed (Tile All, Cascade, Fan Out, Show All, an
    /// arranger's): `State::arranged` holds how they were.
    Placed,
    /// Auto-tiling's tiles changed (its own undo holds the tree).
    Auto,
    /// Auto-tiling turned off by undoing turning it on: Redo turns it on
    /// again on that workspace's displays.
    AutoOn(u32, Vec<String>),
    /// Windows moved to another workspace or display (Deskbar's Move To,
    /// the keys): where each was (display, workspace).
    Moved(Vec<(WindowElement, Option<String>, u32)>),
}

#[derive(Clone, Debug)]
pub struct Placed {
    window: WindowElement,
    frame: Rectangle<i32, Logical>,
    tile: Option<Tile>,
    part: Option<Part>,
    /// Its own frame, if it was tiled or zoomed (for Restore).
    pre: Option<Rectangle<i32, Logical>>,
    /// Zoomed, or zoomed along one axis, and where unzooming goes back
    /// to: it is zoomed again, to unzoom as before.
    zoomed: bool,
    along: Option<ZoomedAlong>,
    zoomed_from: Option<Rectangle<i32, Logical>>,
    tab_offset: i32,
    /// Zoomed to a part of its display, which: so again after Undo.
    to_part: Option<f64>,
}

/// The part a tiled window has after its edges were dragged, in place of
/// its tile's own.
#[derive(Default)]
struct TilePart(Cell<Option<Part>>);

/// The way Zoom Vertically and Zoom Horizontally zoom a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    /// Top to bottom.
    Vertical,
    /// Side to side.
    Horizontal,
}

impl Axis {
    fn other(self) -> Axis {
        match self {
            Axis::Vertical => Axis::Horizontal,
            Axis::Horizontal => Axis::Vertical,
        }
    }
}

/// A window zoomed along one axis, and what unzooming it that way puts
/// back: the frame it was zoomed from, whether its own frame was kept
/// already (tiled, arranged or zoomed: Restore still goes back there),
/// and the tile it was in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ZoomedAlong {
    axis: Axis,
    from: Rectangle<i32, Logical>,
    kept: bool,
    tile: Option<(Tile, Option<Part>)>,
}

#[derive(Default)]
struct Along(Cell<Option<ZoomedAlong>>);

/// Zoomed to a part of its display (`zoom_to_part`), which part (0.75,
/// 0.5), until it's moved, sized or arranged otherwise (`set_tiled`): the
/// part, so the room changing (Deskbar coming or going, another display)
/// has it that part of the room again. (Kept as zoomed or not, a window
/// at 50% of 1,000 stayed 500 as the room became 800: Astra's review,
/// 2026-11-29.)
#[derive(Default)]
struct ToPart(Cell<Option<f64>>);

/// The least frame of content at least `content` (its app's least size,
/// its group's; 0: none that way), its decoration `extra` round it: a
/// point of content each way at least (a window that says no least size
/// still draws something: its tab and border alone were taken for a
/// frame), the sum saturating (an app may say any size: added as i32, a
/// huge one wrapped round: Astra's review, 2026-11-29).
pub(crate) fn least_outer(content: Size<i32, Logical>, extra: Size<i32, Logical>) -> Size<i32, Logical> {
    Size::from((content.w.max(1).saturating_add(extra.w), content.h.max(1).saturating_add(extra.h)))
}

/// The largest frame of content at most `most` (0: no largest that way),
/// its decoration `extra` round it, the sum saturating.
fn most_outer(most: Size<i32, Logical>, extra: Size<i32, Logical>) -> Size<i32, Logical> {
    let side = |most: i32, extra: i32| if most > 0 { most.saturating_add(extra) } else { 0 };
    Size::from((side(most.w, extra.w), side(most.h, extra.h)))
}

/// Whether a window held so is at a size of its own: not a tile's, a
/// zoom's (along an axis too) or a part of its display's. (Zoomed to a
/// part, it was taken for one of its own size: put back after a restart,
/// it was left at the size it asked for, off its part: Astra's and Neon's
/// reviews, 2026-11-29.)
fn of_own_size(tiled: bool, zoomed: bool, zoomed_along: bool, to_part: bool) -> bool {
    !tiled && !zoomed && !zoomed_along && !to_part
}

/// Whether a window held so is worked out again on a display it's moved
/// to, as a part of it (its frame not carried): zoomed, tiled, or zoomed
/// to a part. (Carried at the old display's size, a part zoom's trip
/// there and back wasn't known for one: Neon's review, 2026-11-29.)
fn follows_display(zoomed: bool, tiled: bool, to_part: bool) -> bool {
    zoomed || tiled || to_part
}

/// The frame Restore takes a window back to, asked before full screen or
/// Focus is left: the own frame a zoom kept (`pre`) first; else, full
/// screen, where it was (`before`: its frame's place then, and its
/// content's size) with its decoration round it again (`extra`, none for
/// a window that draws its own); else none (its frame as it is). (Full
/// screen first, a tiled or zoomed window that went full screen was given
/// its tile's size back; and its frame was taken as its content's size,
/// a window full screen having no decoration then, so Restore shrank it
/// by its tab and border, a little more each time: Astra's and Neon's
/// reviews, 2026-11-29.)
fn frame_to_go_back_to(pre: Option<Rectangle<i32, Logical>>, before: Option<Rectangle<i32, Logical>>, fullscreen: bool, extra: Size<i32, Logical>) -> Option<Rectangle<i32, Logical>> {
    pre.or_else(|| before.filter(|_| fullscreen).map(|b| Rectangle::new(b.loc, Size::from((b.size.w.saturating_add(extra.w), b.size.h.saturating_add(extra.h))))))
}

/// The frame for a window zoomed to `part` of `area` each way
/// (`zoom_to_part`), in its middle: at its largest `most` if that's less
/// (0: none that way), its least `least` if that's more, and within the
/// area whatever it asks.
fn part_frame(area: Rectangle<i32, Logical>, part: f64, least: Size<i32, Logical>, most: Size<i32, Logical>) -> Rectangle<i32, Logical> {
    let along = |room: i32, least: i32, most: i32| {
        let wanted = (f64::from(room) * part).round() as i32;
        let wanted = if most > 0 { wanted.min(most) } else { wanted };
        wanted.max(least).min(room)
    };
    let size: Size<i32, Logical> = Size::from((along(area.size.w, least.w, most.w), along(area.size.h, least.h, most.h)));
    Rectangle::new(area.loc + Point::from(((area.size.w - size.w) / 2, (area.size.h - size.h) / 2)), size)
}

/// The largest frame `window`'s app draws it at, each way (0: no
/// largest that way), its decoration round it.
fn most_frame(window: &WindowElement) -> Size<i32, Logical> {
    use smithay::wayland::{compositor::with_states, shell::xdg::SurfaceCachedState};
    let most = window.wl_surface().map(|s| with_states(&s, |st| st.cached_state.get::<SurfaceCachedState>().current().max_size)).unwrap_or_default();
    // (Its decoration as it's about to be, as `least_frame` has it: just
    // out of full screen, it has none yet, and its largest frame was taken
    // without it, then asked a size its tab and border smaller: Neon's
    // review, 2026-11-29.)
    let extra = if window.decorated() || window.will_be_decorated() { super::deco::extra_size() } else { Size::default() };
    most_outer(most, extra)
}

/// What goes along when a window moves to another display: its frame,
/// unless it follows the display (tiled or zoomed; zoomed along one axis,
/// the other is its own), the frame Restore puts back, and the frames
/// unzooming it puts back.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Carried {
    frame: Option<Rectangle<i32, Logical>>,
    pre: Option<Rectangle<i32, Logical>>,
    along_from: Option<Rectangle<i32, Logical>>,
    zoomed_from: Option<Rectangle<i32, Logical>>,
}

/// A window's last move to another display: the display it left and
/// its room there, what it had there, and what it was given on arrival.
/// Sent straight back, untouched, to that display as it was, it has what
/// it had again, rather than placed afresh (which would keep it shrunk to
/// a smaller display, and drift by rounding).
#[derive(Debug, Clone, PartialEq)]
struct Trip {
    home: String,
    home_area: Rectangle<i32, Logical>,
    left: Carried,
    /// How it was arranged when it left (its tile is its own, not
    /// carried: joining a group there hands it the group's).
    left_arrangement: Arrangement,
    arrived: Carried,
    /// It joined a group there by itself on arriving, at this frame
    /// (its app's, `sync_groups`): still there, untouched, it is as it
    /// arrived.
    joined: Option<Rectangle<i32, Logical>>,
}

/// `w`, just arrived from another display, joined a group there at
/// `frame` by itself: going back is still the round trip.
pub(crate) fn note_joined(w: &WindowElement, frame: Rectangle<i32, Logical>) {
    if let Some(t) = w.user_data().get::<Travelled>()
        && let Some(trip) = t.0.borrow_mut().as_mut()
    {
        trip.joined = Some(frame);
    }
}

#[derive(Default)]
struct Travelled(RefCell<Option<Trip>>);

/// What a window's last trip to another display left behind, kept over a
/// reload: the display's connector, its usable area then, and the frame
/// the window had there and the one Restore went back to there (x, y,
/// width, height each; a zoomed window has only the second).
pub type Left = (String, (i32, i32, i32, i32), Option<(i32, i32, i32, i32)>, Option<(i32, i32, i32, i32)>);

fn rect(r: Rectangle<i32, Logical>) -> (i32, i32, i32, i32) {
    (r.loc.x, r.loc.y, r.size.w, r.size.h)
}

fn unrect((x, y, w, h): (i32, i32, i32, i32)) -> Rectangle<i32, Logical> {
    Rectangle::new(Point::from((x, y)), Size::from((w, h)))
}

/// The display `w` last left and the frames it had there, if it had a
/// frame of its own or one for Restore (tiled, it follows the display).
pub(crate) fn trip_left(w: &WindowElement) -> Option<Left> {
    let t = w.user_data().get::<Travelled>()?;
    let t = t.0.borrow();
    let t = t.as_ref()?;
    (t.left.frame.is_some() || t.left.pre.is_some()).then(|| (t.home.clone(), rect(t.home_area), t.left.frame.map(rect), t.left.pre.map(rect)))
}

/// `frame` zoomed along `axis` of `area`: all of it that way, and as it
/// is the other (moved in only as far as it must to be on it).
pub fn zoom_along(frame: Rectangle<i32, Logical>, area: Rectangle<i32, Logical>, axis: Axis) -> Rectangle<i32, Logical> {
    let fit = |at: i32, len: i32, start: i32, room: i32| {
        let len = len.min(room);
        (at.clamp(start, start + room - len), len)
    };
    match axis {
        Axis::Vertical => {
            let (x, w) = fit(frame.loc.x, frame.size.w, area.loc.x, area.size.w);
            Rectangle::new(Point::from((x, area.loc.y)), Size::from((w, area.size.h)))
        }
        Axis::Horizontal => {
            let (y, h) = fit(frame.loc.y, frame.size.h, area.loc.y, area.size.h);
            Rectangle::new(Point::from((area.loc.x, y)), Size::from((area.size.w, h)))
        }
    }
}

/// `frame` unzoomed along `axis`: that way as `from` was, the other as
/// it is.
pub fn unzoom_along(frame: Rectangle<i32, Logical>, from: Rectangle<i32, Logical>, axis: Axis) -> Rectangle<i32, Logical> {
    match axis {
        Axis::Vertical => Rectangle::new(Point::from((frame.loc.x, from.loc.y)), Size::from((frame.size.w, from.size.h))),
        Axis::Horizontal => Rectangle::new(Point::from((from.loc.x, frame.loc.y)), Size::from((from.size.w, frame.size.h))),
    }
}

/// A window zoomed along `axis` of `area` from `from`, now at `frame`,
/// unzoomed: all of it as `from` was if zooming only moved it in or
/// narrowed it the other way to fit (and it hasn't moved since), else
/// that way as `from` was and the other as it is (`unzoom_along`).
pub fn unzoomed_along(frame: Rectangle<i32, Logical>, from: Rectangle<i32, Logical>, area: Rectangle<i32, Logical>, axis: Axis) -> Rectangle<i32, Logical> {
    if frame == zoom_along(from, area, axis) { from } else { unzoom_along(frame, from, axis) }
}

/// `frame` covers all of `area` along `axis`.
fn spans(frame: Rectangle<i32, Logical>, area: Rectangle<i32, Logical>, axis: Axis) -> bool {
    match axis {
        Axis::Vertical => frame.loc.y == area.loc.y && frame.size.h == area.size.h,
        Axis::Horizontal => frame.loc.x == area.loc.x && frame.size.w == area.size.w,
    }
}

/// The narrowest (and shortest) a tiled neighbour is pushed to.
const MIN_TILE: i32 = 160;

/// A side of a window's frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

/// A tiled window whose `side` follows the edge being dragged.
#[derive(Debug, Clone)]
struct Link {
    window: WindowElement,
    /// Its frame when the drag began.
    start: Rectangle<i32, Logical>,
    side: Side,
    /// The dragged window's side it follows.
    follows: Side,
    /// The smallest frame it takes (its app's minimum, or `MIN_TILE`).
    min: Size<i32, Logical>,
}

/// A tiled neighbour following a drag (and catching up after it): its
/// frame when the drag began and the one asked of it now (`asked` then).
#[derive(Debug)]
pub struct Follower {
    window: WindowElement,
    start: Rectangle<i32, Logical>,
    target: Rectangle<i32, Logical>,
    asked: Instant,
    /// The asks before this one (start and target), newest first, a few:
    /// a frame drawn for one of them (a round on its way as the drag was
    /// let go, and the tiles laid out again) goes where that one put it,
    /// not where the newest would put a frame of another size.
    before: Vec<(Rectangle<i32, Logical>, Rectangle<i32, Logical>)>,
}

/// Asks a follower remembers ([`Follower::before`]).
const ASKS_KEPT: usize = 3;

/// The longest a window is followed, waiting for it to draw the size it
/// was asked for, after it last was: an app that never does is left where
/// it is.
const FOLLOW_LIMIT: Duration = Duration::from_secs(2);

/// Whether `window`'s app lets it be `frame` big: within its least and
/// most sizes.
fn can_be(window: &WindowElement, frame: Size<i32, Logical>) -> bool {
    use smithay::wayland::{compositor::with_states, shell::xdg::SurfaceCachedState};
    let content = window.inner_size(frame);
    let Some(surface) = window.wl_surface() else { return true };
    let (min, max) = with_states(&surface, |st| {
        let s = *st.cached_state.get::<SurfaceCachedState>().current();
        (s.min_size, s.max_size)
    });
    let fits = |n: i32, lo: i32, hi: i32| n >= lo && (hi <= 0 || n <= hi);
    fits(content.w, min.w, max.w) && fits(content.h, min.h, max.h)
}

/// Each linked neighbour once, with its frame when the drag began and the
/// one it takes when the dragged window's size has changed by `d` (every
/// side of it that follows moved).
fn targets(links: &[Link], d: (i32, i32)) -> Vec<(WindowElement, Rectangle<i32, Logical>, Rectangle<i32, Logical>)> {
    fold_sides(links.iter().map(|l| (l.window.clone(), l.start, l.side, l.follows)), d)
}

/// `targets` for any key: (key, start, its side, the side it follows).
fn fold_sides<K: PartialEq>(links: impl Iterator<Item = (K, Rectangle<i32, Logical>, Side, Side)>, d: (i32, i32)) -> Vec<(K, Rectangle<i32, Logical>, Rectangle<i32, Logical>)> {
    let mut out: Vec<(K, Rectangle<i32, Logical>, Rectangle<i32, Logical>)> = Vec::new();
    for (k, start, side, follows) in links {
        match out.iter_mut().find(|(w, ..)| *w == k) {
            Some((_, _, r)) => *r = with_side(*r, side, moved(follows, d)),
            None => out.push((k, start, with_side(start, side, moved(follows, d)))),
        }
    }
    out
}

/// A tiled window's edges being dragged, and the neighbours that follow.
#[derive(Debug)]
pub struct TileDrag {
    window: WindowElement,
    /// Its frame when the drag began, and the sides being dragged.
    start: Rectangle<i32, Logical>,
    sides: Vec<Side>,
    links: Vec<Link>,
    /// The smallest frame it takes (its group's: a tab behind may take
    /// more than the front one's app).
    min: Size<i32, Logical>,
    /// Auto-tiled: each window's least size in its tree's terms
    /// (`auto_mins`), for `auto_keeps`.
    mins: HashMap<u64, (f32, f32)>,
    /// The size change last applied to the neighbours, and the one the
    /// drag has got to (which the next round applies: `rounds`).
    applied: (i32, i32),
    wanted: (i32, i32),
}

impl TileDrag {
    pub fn window(&self) -> WindowElement {
        self.window.clone()
    }

    /// `w` is the window dragged, or a neighbour following it.
    pub fn moves(&self, w: &WindowElement) -> bool {
        self.window == *w || self.links.iter().any(|l| l.window == *w)
    }
}

/// How far `side` of the dragged window moves when its size grows by
/// (dw, dh).
fn moved(side: Side, (dw, dh): (i32, i32)) -> i32 {
    match side {
        Side::Left => -dw,
        Side::Right => dw,
        Side::Top => -dh,
        Side::Bottom => dh,
    }
}

/// `r` with `side` moved by `m`.
fn with_side(r: Rectangle<i32, Logical>, side: Side, m: i32) -> Rectangle<i32, Logical> {
    let (mut l, mut t, mut rr, mut b) = (r.loc.x, r.loc.y, r.loc.x + r.size.w, r.loc.y + r.size.h);
    match side {
        Side::Left => l += m,
        Side::Right => rr += m,
        Side::Top => t += m,
        Side::Bottom => b += m,
    }
    Rectangle::new((l, t).into(), ((rr - l).max(1), (b - t).max(1)).into())
}

/// The fractions of `area` that `part` would turn into `r` (its inverse).
pub fn fraction_of(area: Rectangle<i32, Logical>, r: Rectangle<i32, Logical>, gap: i32) -> Part {
    let half = gap / 2;
    let (aw, ah) = (area.size.w.max(1), area.size.h.max(1));
    let (mut l, mut rr) = (r.loc.x - area.loc.x, r.loc.x + r.size.w - area.loc.x);
    let (mut t, mut b) = (r.loc.y - area.loc.y, r.loc.y + r.size.h - area.loc.y);
    if l > 0 {
        l -= gap - half;
    }
    if rr < aw {
        rr += half;
    }
    if t > 0 {
        t -= gap - half;
    }
    if b < ah {
        b += half;
    }
    let f = |v: i32, len: i32| v.clamp(0, len) as f32 / len as f32;
    (f(l, aw), f(t, ah), f(rr, aw) - f(l, aw), f(b, ah) - f(t, ah))
}

/// The sides a resize drags.
pub fn sides_of(left: bool, right: bool, top: bool, bottom: bool) -> Vec<Side> {
    [(left, Side::Left), (right, Side::Right), (top, Side::Top), (bottom, Side::Bottom)].into_iter().filter(|(on, _)| *on).map(|(_, s)| s).collect()
}

/// The other tiled windows' sides on the line of `dragged`'s `side`: those
/// meeting it across the gap, and those in line with it. `others` are
/// their frames.
fn links_for(dragged: Rectangle<i32, Logical>, sides: &[Side], others: &[(WindowElement, Rectangle<i32, Logical>)], gap: i32) -> Vec<Link> {
    const NEAR: i32 = 2;
    let mut out = Vec::new();
    let right = |r: &Rectangle<i32, Logical>| r.loc.x + r.size.w;
    let bottom = |r: &Rectangle<i32, Logical>| r.loc.y + r.size.h;
    for &follows in sides {
        for (w, r) in others {
            let side = match follows {
                Side::Left if (right(r) + gap - dragged.loc.x).abs() <= NEAR => Some(Side::Right),
                Side::Left if (r.loc.x - dragged.loc.x).abs() <= NEAR => Some(Side::Left),
                Side::Right if (r.loc.x - gap - right(&dragged)).abs() <= NEAR => Some(Side::Left),
                Side::Right if (right(r) - right(&dragged)).abs() <= NEAR => Some(Side::Right),
                Side::Top if (bottom(r) + gap - dragged.loc.y).abs() <= NEAR => Some(Side::Bottom),
                Side::Top if (r.loc.y - dragged.loc.y).abs() <= NEAR => Some(Side::Top),
                Side::Bottom if (r.loc.y - gap - bottom(&dragged)).abs() <= NEAR => Some(Side::Top),
                Side::Bottom if (bottom(r) - bottom(&dragged)).abs() <= NEAR => Some(Side::Bottom),
                _ => None,
            };
            if let Some(side) = side {
                out.push(Link { window: w.clone(), start: *r, side, follows, min: Size::from((MIN_TILE, MIN_TILE)) });
            }
        }
    }
    out
}

/// The frames a drag that changed the dragged window's size by `d` asks:
/// its neighbours' (`targets`) and its own.
fn drag_frames(t: &TileDrag, d: (i32, i32)) -> Vec<(WindowElement, Rectangle<i32, Logical>)> {
    let mut frames: Vec<(WindowElement, Rectangle<i32, Logical>)> = targets(&t.links, d).into_iter().map(|(w, _, r)| (w, r)).collect();
    frames.push((t.window.clone(), t.sides.iter().fold(t.start, |r, &side| with_side(r, side, moved(side, d)))));
    frames
}

/// The furthest from 0 towards `to` that `ok` takes, given it takes 0
/// and what it takes is all of a piece (a least size holds a split at
/// one end of what it may be).
fn furthest(to: i32, ok: impl Fn(i32) -> bool) -> i32 {
    if ok(to) {
        return to;
    }
    let (mut lo, mut hi) = (0, to.abs());
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if ok(mid * to.signum()) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo * to.signum()
}

/// The size change (dw, dh) cut down so no linked neighbour gets smaller
/// than `MIN_TILE`.
fn limit(links: &[Link], (mut dw, mut dh): (i32, i32)) -> (i32, i32) {
    for l in links {
        let (len, min) = if matches!(l.side, Side::Left | Side::Right) { (l.start.size.w, l.min.w) } else { (l.start.size.h, l.min.h) };
        // How far its side may move: out freely, in down to the minimum.
        let (lo, hi) = match l.side {
            Side::Left | Side::Top => (i32::MIN / 2, (len - min).max(0)),
            Side::Right | Side::Bottom => ((min - len).min(0), i32::MAX / 2),
        };
        let m = moved(l.follows, (dw, dh)).clamp(lo, hi);
        match l.follows {
            Side::Left => dw = -m,
            Side::Right => dw = m,
            Side::Top => dh = -m,
            Side::Bottom => dh = m,
        }
    }
    (dw, dh)
}

/// The diagonal step between cascaded windows, as when they open.
pub(super) const CASCADE: i32 = 24;

/// `area` less `margin` all round.
pub(super) fn inset(area: Rectangle<i32, Logical>, margin: i32) -> Rectangle<i32, Logical> {
    let m = margin.min(area.size.w / 4).min(area.size.h / 4).max(0);
    Rectangle::new(area.loc + Point::from((m, m)), area.size - Size::from((2 * m, 2 * m)))
}

/// The part (x, y, w, h fractions) of `area`, with `gap` between it and
/// whatever is beside it (edges inside the area give up half each).
pub fn part(area: Rectangle<i32, Logical>, (x, y, w, h): (f32, f32, f32, f32), gap: i32) -> Rectangle<i32, Logical> {
    let (l, r) = part_span(x, w, area.size.w, gap);
    let (t, b) = part_span(y, h, area.size.h, gap);
    Rectangle::new(area.loc + Point::from((l, t)), Size::from((r - l, b - t)))
}

/// A part's ends along one side of the area (`from` and `span` fractions of
/// `len`), each inside the area given way by the gap (half each), never by
/// more than half of what it spans: a part at the area's edge narrower
/// than the gap (5% of 400 points under a gap of 48) was put a point tall
/// outside the area (review, 2026-11-28). A point long at least.
fn part_span(from: f32, span: f32, len: i32, gap: i32) -> (i32, i32) {
    let at = |f: f32| (f * len as f32).round() as i32;
    let (lo, hi) = (at(from), at(from + span));
    let half = gap / 2;
    let (mut before, mut after) = (if lo > 0 { gap - half } else { 0 }, if hi < len { half } else { 0 });
    let room = ((hi - lo) / 2).max(0);
    if before + after > room {
        let total = before + after;
        (before, after) = (before * room / total, after * room / total);
    }
    (lo + before, (hi - after).max(lo + before + 1))
}

/// `n` windows in a grid over `area`: as square as the area allows, the
/// last row's windows wider if it has fewer.
pub fn grid(area: Rectangle<i32, Logical>, n: usize, gap: i32) -> Vec<Rectangle<i32, Logical>> {
    if n == 0 {
        return Vec::new();
    }
    // The columns whose worst cell (the last row's are wider) is closest
    // to a window's usual shape, 4:3.
    let (w, h) = (area.size.w.max(1) as f32, area.size.h.max(1) as f32);
    let cost = |cols: usize| {
        let rows = n.div_ceil(cols);
        let last = n - (rows - 1) * cols;
        let off = |a: f32| (a / (4.0 / 3.0)).ln().abs();
        off((w / cols as f32) / (h / rows as f32)).max(off((w / last as f32) / (h / rows as f32)))
    };
    let cols = (1..=n).min_by(|a, b| cost(*a).total_cmp(&cost(*b))).unwrap_or(1);
    let rows = n.div_ceil(cols);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let (row, col) = (i / cols, i % cols);
        let in_row = if row == rows - 1 { n - row * cols } else { cols };
        let f = (col as f32 / in_row as f32, row as f32 / rows as f32, 1.0 / in_row as f32, 1.0 / rows as f32);
        out.push(part(area, f, gap));
    }
    out
}

/// Rolled-up windows sharing `cell`, fanned out in it: each takes the
/// whole cell (so it fills it when unrolled), their tabs (`tabs` wide)
/// side by side along its top as Fan Out puts them, a row of tabs lower
/// (`tab_h`) when a row is full. Each one's frame and tab offset.
pub fn fan_in(cell: Rectangle<i32, Logical>, tabs: &[i32], tab_h: i32) -> Vec<(Rectangle<i32, Logical>, i32)> {
    let (mut x, mut row) = (0, 0);
    tabs.iter()
        .map(|&tab| {
            if x > 0 && x + tab > cell.size.w {
                (x, row) = (0, row + 1);
            }
            let down = (row * tab_h).min((cell.size.h - tab_h).max(0));
            let frame = Rectangle::new(cell.loc + Point::from((0, down)), Size::from((cell.size.w, (cell.size.h - down).max(1))));
            let offset = x;
            x += tab;
            (frame, offset)
        })
        .collect()
}

/// How much of a window's top edge must be in the area for it to be in
/// reach: enough of its tab or frame to take hold of.
const REACH: (i32, i32) = (48, olo_theme::deco::TAB_HEIGHT);
/// The least of a window's top edge on a display that still takes hold of
/// it (a window left hanging off an edge is put back so, not pulled in).
const GRAB: i32 = 32;

/// Whether a window at `frame` can be taken hold of in `area`: its top
/// edge is inside the area top to bottom, and enough of it across.
pub fn in_reach(frame: Rectangle<i32, Logical>, area: Rectangle<i32, Logical>) -> bool {
    let (w, h) = REACH;
    let top = Rectangle::new(frame.loc, Size::from((frame.size.w, h.min(frame.size.h))));
    frame.loc.y >= area.loc.y && frame.loc.y + h <= area.loc.y + area.size.h && top.intersection(area).is_some_and(|r| r.size.w >= w.min(frame.size.w))
}

/// A window moved by `delta` along with its display: the frames it
/// remembers (Restore's, and what unzooming puts back) move with it.
pub fn shift_remembered(window: &WindowElement, delta: Point<i32, Logical>) {
    if delta == Point::default() {
        return;
    }
    let shift = |r: Rectangle<i32, Logical>| Rectangle::new(r.loc + delta, r.size);
    if let Some(p) = window.user_data().get::<PreZoom>() {
        let moved = p.0.borrow().map(shift);
        *p.0.borrow_mut() = moved;
    }
    if let Some(f) = window.user_data().get::<ZoomedFrom>() {
        let moved = f.0.borrow().map(shift);
        *f.0.borrow_mut() = moved;
    }
    if let Some(a) = window.user_data().get::<Along>() {
        a.0.set(a.0.get().map(|z| ZoomedAlong { from: shift(z.from), ..z }));
    }
}

/// `frame` moved as little as it takes to be in reach in `area`: it may
/// still hang off any edge but the top.
pub fn into_reach(frame: Rectangle<i32, Logical>, area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let (w, h) = REACH;
    let w = w.min(frame.size.w);
    let x = frame.loc.x.clamp(area.loc.x + w - frame.size.w, area.loc.x + area.size.w - w);
    let y = frame.loc.y.clamp(area.loc.y, (area.loc.y + area.size.h - h).max(area.loc.y));
    Rectangle::new(Point::from((x, y)), frame.size)
}

/// Not a fixed-size window (an alert, a panel such as DeskCalc's).
pub(crate) fn resizable(w: &WindowElement) -> bool {
    use smithay::wayland::{compositor::with_states, shell::xdg::SurfaceCachedState};
    w.wl_surface().is_none_or(|s| {
        with_states(&s, |st| {
            let mut cached = st.cached_state.get::<SurfaceCachedState>();
            let c = cached.current();
            sizes_resizable(c.min_size, c.max_size)
        })
    })
}

/// Whether a window whose app gives it these least and most sizes can be
/// sized both ways (a most of 0 is none): not one of a fixed size either
/// way, as an alert is, or a panel that is as tall as what it shows (a
/// Preferences panel, `fits_content`).
pub(crate) fn sizes_resizable(min: Size<i32, Logical>, max: Size<i32, Logical>) -> bool {
    (max.w == 0 || max.w > min.w) && (max.h == 0 || max.h > min.h)
}

/// Where an arrangement (`AnvilState::arrange`) puts a window asked into
/// part `fraction` of `area` (`gap` between tiles): that part, given way
/// inwards to stay in the area where the window's least frame (`least`:
/// its app's least size with the tab and border; nothing for none) is
/// bigger, as a tile is (`give_way`), so it is never laid out at a size
/// it can't be drawn at. None for a window that doesn't tile (`tiles`
/// false: it floats, or is of a fixed size), which stays as it is.
/// An arranger's answer worked out (`plan_arrangement`): the tiling area,
/// each window to place with its part and frame there, and how many
/// windows asked for float.
pub struct ArrangePlan {
    pub area: Rectangle<i32, Logical>,
    pub placed: Vec<ArrangedWindow>,
    pub floating: usize,
    /// The frames the windows Focus zoomed go back to as it is left, for
    /// Undo (`unzoomed_frame`).
    pub own: Vec<(WindowElement, Rectangle<i32, Logical>)>,
    /// The windows' least sizes don't fit the parts asked for, settled
    /// together (`settle_cells`): refused, nothing moved.
    pub conflict: bool,
}

/// `window`'s frame in `own` (what leaving Focus gives it back), if any.
fn own_frame_of<W: PartialEq>(window: &W, own: &[(W, Rectangle<i32, Logical>)]) -> Option<Rectangle<i32, Logical>> {
    own.iter().find(|(w, _)| w == window).map(|(_, f)| *f)
}

/// A window an arrangement places: the part it was asked into, and its
/// frame there.
pub type ArrangedWindow = (WindowElement, Rectangle<i32, Logical>, Rectangle<i32, Logical>);

/// Why an arrangement placing `placed` windows, `floating` of those asked
/// for floating, is refused (`conflict`: their least sizes don't fit the
/// parts asked for); None if it goes ahead.
pub fn arrangement_refused(placed: usize, floating: usize, conflict: bool) -> Option<&'static str> {
    match (placed, floating) {
        (0, 0) => Some("none of those windows are on the active display"),
        (0, _) => Some("those windows float (an alert, a dialog or a fixed-size panel) or are full screen: they are left as they are"),
        _ if conflict => Some("those windows can't be made that small: at their least sizes the parts asked for overlap, and nothing was moved"),
        _ => None,
    }
}

/// The least part of an area an arranger may ask for, each way.
const LEAST_PART: f32 = 0.05;

/// The part of the tiling area a placement asks for, as fractions of it,
/// kept in it: its origin leaves room for the least part (a twentieth)
/// before that is taken, so a part asked for at the edge (x 0.99, w
/// 0.01) stays on the display rather than running 4% past it, for a
/// window with no least size to give way by (review, 2026-11-28).
pub fn placement_fraction(p: &olo_protocol::Placement) -> (f32, f32, f32, f32) {
    let clamp = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
    let (x, y) = (clamp(p.x).min(1.0 - LEAST_PART), clamp(p.y).min(1.0 - LEAST_PART));
    (x, y, clamp(p.w).min(1.0 - x).max(LEAST_PART), clamp(p.h).min(1.0 - y).max(LEAST_PART))
}

pub fn arranged_frame(area: Rectangle<i32, Logical>, fraction: (f32, f32, f32, f32), gap: i32, least: Size<i32, Logical>, tiles: bool) -> Option<Rectangle<i32, Logical>> {
    tiles.then(|| give_way(part(area, fraction, gap), least, area))
}

/// Windows asked into `cells` side by side in `area` (`gap` between
/// them), each with its least frame (`least`, a point each way at least),
/// settled together, across and then down, by the lines between them.
/// A line is the edges that touch: a cell's edge and the edge a gap on of
/// a cell beside it, and the edges along one divider of cells stacked on
/// it (a T's stem and both its arms are one line); edges at one place
/// that don't touch (two rows split at the same place, a full-width row
/// between them) are lines of their own. Each line keeps its place where
/// every cell is at least its least and every two cells facing each
/// other across empty space keep their gap (or what they had, if less);
/// where that isn't so, the lines move as little as makes it so, pushing
/// on through cells with no room to spare to those with some (three
/// columns of 300 at least 400, 300 and 200: 400, 300, 200), never past
/// the area's sides. The cells as settled, which are the windows' frames;
/// None where they can't all be their least in the area with their gaps
/// (no window moves then: the batch is refused before any does).
/// (Each given way on its own, a window 600 wide at the least asked into
/// the left half of 1,000 overlapped the one beside it: Astra's review of
/// the arranger. Moved only into its next neighbour, a feasible three
/// columns were refused, and one grown into its neighbour's gap ate the
/// gap: Astra's and Neon's reviews, 2026-11-28. Lines by their place
/// alone, two rows split at one place were held to one split, and cells
/// apart from each other had no gap kept between them; a cell of no width
/// was taken; sizes summed past what an i32 holds: their reviews,
/// 2026-11-29.)
pub fn settle_cells(cells: &[Rectangle<i32, Logical>], least: &[Size<i32, Logical>], area: Rectangle<i32, Logical>, gap: i32) -> Option<Vec<Rectangle<i32, Logical>>> {
    let mut cells: Vec<Rectangle<i32, Logical>> = cells.to_vec();
    let gap = i64::from(gap.max(0));
    let near = |a: i64, b: i64| (a - b).abs() <= 1;
    for axis in [0, 1] {
        // (Along the axis, and across it.)
        let span = |r: &Rectangle<i32, Logical>| -> (i64, i64) {
            if axis == 0 { (i64::from(r.loc.x), i64::from(r.loc.x) + i64::from(r.size.w)) } else { (i64::from(r.loc.y), i64::from(r.loc.y) + i64::from(r.size.h)) }
        };
        let across = |r: &Rectangle<i32, Logical>| -> (i64, i64) {
            if axis == 0 { (i64::from(r.loc.y), i64::from(r.loc.y) + i64::from(r.size.h)) } else { (i64::from(r.loc.x), i64::from(r.loc.x) + i64::from(r.size.w)) }
        };
        let need = |s: &Size<i32, Logical>| i64::from(if axis == 0 { s.w } else { s.h }).max(1);
        let (a0, a1) = span(&area);
        if least.iter().any(|l| need(l) > a1 - a0) {
            return None;
        }
        // The edges: each cell's near (2i) and far (2i + 1), where each is.
        let n = cells.len();
        let at: Vec<i64> = cells.iter().flat_map(|c| [span(c).0, span(c).1]).collect();
        // Which touch, joined into lines (the area's own sides one each).
        let mut line: Vec<usize> = (0..2 * n).collect();
        fn root(line: &mut [usize], mut e: usize) -> usize {
            while line[e] != e {
                line[e] = line[line[e]];
                e = line[e];
            }
            e
        }
        let join = |line: &mut Vec<usize>, a: usize, b: usize| {
            let (ra, rb) = (root(line, a), root(line, b));
            if ra != rb {
                line[ra] = rb;
            }
        };
        let touch = |i: usize, j: usize, reach: i64| {
            let ((ia, ib), (ja, jb)) = (across(&cells[i]), across(&cells[j]));
            ia < jb + reach && ja < ib + reach
        };
        for i in 0..n {
            for j in 0..n {
                if i == j {
                    continue;
                }
                // (Side by side across the gap: one's far edge, the
                // other's near, where they face each other along some of
                // their length: two cells meeting only at a corner, as
                // diagonal quarters with no gap do, face nothing, and
                // joined, the two were held to one split: Astra's and
                // Neon's reviews, 2026-11-29.)
                if (near(at[2 * i + 1] + gap, at[2 * j]) || near(at[2 * i + 1], at[2 * j])) && touch(i, j, 0) {
                    join(&mut line, 2 * i + 1, 2 * j);
                }
                // (One over the other, edges along one divider: near with
                // near, far with far, where the cells meet across the gap.)
                if j > i && touch(i, j, gap + 1) {
                    if near(at[2 * i], at[2 * j]) {
                        join(&mut line, 2 * i, 2 * j);
                    }
                    if near(at[2 * i + 1], at[2 * j + 1]) {
                        join(&mut line, 2 * i + 1, 2 * j + 1);
                    }
                }
            }
        }
        let lines: Vec<usize> = (0..2 * n).map(|e| root(&mut line, e)).collect();
        // Each line's place: its first edge's; each edge, so far from it.
        let mut home = vec![0i64; 2 * n];
        for e in 0..2 * n {
            home[lines[e]] = at[lines[e]];
        }
        let off = |e: usize| at[e] - home[lines[e]];
        // How far each line may go: inside the area (an edge on a side
        // stays there).
        let mut low = vec![i64::MIN / 4; 2 * n];
        let mut high = vec![i64::MAX / 4; 2 * n];
        for e in 0..2 * n {
            let l = lines[e];
            let (lo_ok, hi_ok) = (a0 - off(e), a1 - off(e));
            low[l] = low[l].max(lo_ok);
            high[l] = high[l].min(hi_ok);
            if near(at[e], a0) || near(at[e], a1) {
                low[l] = low[l].max(home[l]);
                high[l] = high[l].min(home[l]);
            }
        }
        // What lines keep from each other: P[b] - P[a] >= w.
        let mut keep: Vec<(usize, usize, i64)> = Vec::new();
        for (i, l) in least.iter().enumerate() {
            let (ne, fe) = (2 * i, 2 * i + 1);
            keep.push((lines[ne], lines[fe], need(l) + off(ne) - off(fe)));
        }
        for i in 0..n {
            for j in 0..n {
                let (hi, lo) = (at[2 * i + 1], at[2 * j]);
                // (Facing each other across empty space: the gap kept, or
                // what they had if less.)
                if i != j && hi <= lo && lines[2 * i + 1] != lines[2 * j] && touch(i, j, 0) {
                    keep.push((lines[2 * i + 1], lines[2 * j], (lo - hi).min(gap) + off(2 * i + 1) - off(2 * j)));
                }
            }
        }
        if keep.iter().any(|&(a, b, w)| a == b && w > 0) {
            return None;
        }
        // The earliest and latest each line can be (none can be both
        // where that isn't so).
        let mut earliest = low.clone();
        let mut latest = high.clone();
        for _ in 0..=2 * n {
            let mut moved = false;
            for &(a, b, w) in &keep {
                if earliest[a] + w > earliest[b] {
                    earliest[b] = earliest[a] + w;
                    moved = true;
                }
                if latest[b] - w < latest[a] {
                    latest[a] = latest[b] - w;
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
        if (0..2 * n).any(|l| lines[l] == l && earliest[l] > latest[l]) {
            return None;
        }
        // Each line where it was if it may be, pushed on as little as what
        // it keeps from the lines before it asks.
        let mut place: Vec<i64> = (0..2 * n).map(|l| home[l].clamp(earliest[l], latest[l].max(earliest[l]))).collect();
        for _ in 0..=2 * n {
            let mut moved = false;
            for &(a, b, w) in &keep {
                if place[a] + w > place[b] {
                    place[b] = (place[a] + w).min(latest[b]);
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
        if keep.iter().any(|&(a, b, w)| place[b] - place[a] < w) {
            return None;
        }
        for (i, c) in cells.iter_mut().enumerate() {
            let (lo, hi) = (place[lines[2 * i]] + off(2 * i), place[lines[2 * i + 1]] + off(2 * i + 1));
            let (lo, hi) = (i32::try_from(lo).ok()?, i32::try_from(hi).ok()?);
            *c = if axis == 0 { Rectangle::new((lo, c.loc.y).into(), (hi - lo, c.size.h).into()) } else { Rectangle::new((c.loc.x, lo).into(), (c.size.w, hi - lo).into()) };
        }
    }
    let overlap =
        |a: &Rectangle<i32, Logical>, b: &Rectangle<i32, Logical>| a.loc.x < b.loc.x + b.size.w && b.loc.x < a.loc.x + a.size.w && a.loc.y < b.loc.y + b.size.h && b.loc.y < a.loc.y + a.size.h;
    let short = cells.iter().zip(least).any(|(c, l)| c.size.w < l.w.max(1) || c.size.h < l.h.max(1));
    let clash = (0..cells.len()).any(|i| (i + 1..cells.len()).any(|j| overlap(&cells[i], &cells[j])));
    (!short && !clash).then_some(cells)
}

impl<BackendData: Backend> AnvilState<BackendData> {
    pub(super) fn tile_gap(&self) -> i32 {
        self.settings.tiling.gap.min(200) as i32
    }

    /// Where tiled and zoomed windows go on a display: its usable area
    /// inside the margins.
    pub(crate) fn tile_area(&self, output: &Output) -> Option<Rectangle<i32, Logical>> {
        Some(inset(self.usable_area(output)?, self.settings.tiling.margin.min(400) as i32))
    }

    /// The display shortcuts act on: the focused window's, else the one a
    /// workspace was last switched on or the pointer last pressed on,
    /// else the pointer's.
    pub fn active_output(&self) -> Option<Output> {
        // Pressed on since the focused window was chosen or typed in (its
        // Deskbar, its desktop): that display.
        if let Some(o) = self.pressed_display.as_ref().and_then(|name| self.space.outputs().find(|o| o.name() == *name)) {
            return Some(o.clone());
        }
        if let Some(w) = self.focused_window() {
            return self.window_output(&w);
        }
        // Where a workspace was last switched, or a press last landed.
        if let Some(o) = self.last_display.as_ref().and_then(|name| self.space.outputs().find(|o| o.name() == *name)) {
            return Some(o.clone());
        }
        let pointer = self.pointer.current_location();
        self.space.output_under(pointer).next().cloned().or_else(|| self.main_output())
    }

    /// Put a window's frame (tab and border included) at `frame`, no longer
    /// zoomed. `remember`: keep where it was, for Restore.
    pub fn set_frame(&mut self, window: &WindowElement, frame: Rectangle<i32, Logical>, remember: bool) {
        let Some(location) = self.space.element_location(window) else { return };
        debug!(window = window.id(), ?frame, remember, "set frame");
        if remember {
            window.user_data().insert_if_missing(PreZoom::default);
            let pre = window.user_data().get::<PreZoom>().unwrap();
            pre.0.borrow_mut().get_or_insert(Rectangle::new(location, window.geometry().size));
        }
        // Gliding there (a place taken as it's dragged, `snap`; a
        // shortcut's; or already on its way somewhere): each size on the
        // way is asked as the glide gets to it (`glide`), no longer
        // zoomed from now.
        if self.glide_frames || self.gliding(window) {
            let WindowSurface::Wayland(t) = window.0.underlying_surface();
            t.with_pending_state(|state| state.states.unset(xdg_toplevel::State::Maximized));
            self.glide_to(window, frame);
            return;
        }
        // Put here now: no longer on its way to where a drag or a layout
        // asked before (that would put it back by its old edges when it
        // draws this size).
        self.unfollow(window);
        // (Before taking the surface's lock: inner_size takes it too.)
        let content = window.inner_size(frame.size);
        match window.0.underlying_surface() {
            WindowSurface::Wayland(t) => {
                t.with_pending_state(|state| {
                    state.states.unset(xdg_toplevel::State::Maximized);
                    state.size = Some(content);
                });
                if t.is_initial_configure_sent() {
                    t.send_pending_configure();
                }
            }
        }
        self.space.relocate_element(window, frame.loc);
    }

    pub(super) fn tiled(window: &WindowElement) -> Option<Tile> {
        window.user_data().get::<Tiled>().and_then(|t| t.0.get())
    }

    /// Tiled into `tile` (or not), in its tile's own part. Either way
    /// no longer zoomed along one axis: every arrangement, and any hand
    /// move or resize, comes through here.
    pub(super) fn set_tiled(window: &WindowElement, tile: Option<Tile>) {
        window.user_data().insert_if_missing(Tiled::default);
        window.user_data().get::<Tiled>().unwrap().0.set(tile);
        Self::set_part(window, None);
        Self::set_zoomed_along(window, None);
        Self::set_zoomed_to_part(window, None);
    }

    fn zoomed_along(window: &WindowElement) -> Option<ZoomedAlong> {
        window.user_data().get::<Along>().and_then(|a| a.0.get())
    }

    fn set_zoomed_along(window: &WindowElement, z: Option<ZoomedAlong>) {
        window.user_data().insert_if_missing(Along::default);
        window.user_data().get::<Along>().unwrap().0.set(z);
    }

    /// The axis a window is zoomed along alone, if it is.
    pub fn zoomed_axis(window: &WindowElement) -> Option<Axis> {
        Self::zoomed_along(window).map(|z| z.axis)
    }

    /// Which ways (width, height) Olo holds a window to the size it gave
    /// it: both, zoomed or tiled; the one way, zoomed along one axis.
    pub fn held_size(&self, window: &WindowElement) -> (bool, bool) {
        // (Zoomed to a part of its display too: a size it was given, as a
        // zoom's is, so a window that fits what it shows scrolls in it
        // rather than taking its own height back.)
        if self.is_zoomed(window) || Self::tiled(window).is_some() || Self::zoomed_to_part(window) {
            return (true, true);
        }
        match Self::zoomed_axis(window) {
            Some(Axis::Vertical) => (false, true),
            Some(Axis::Horizontal) => (true, false),
            None => (false, false),
        }
    }

    /// Tell each window which of its sides are held (xdg's tiled states):
    /// all four in a tile (tiling's or auto-tiling's), top and bottom
    /// zoomed vertically, left and right horizontally; so an app sizing
    /// itself (Terminal keeping its columns) asks only for what it can
    /// have, and doesn't flicker to a size that is put back.
    pub fn sync_held_sides(&mut self) {
        use xdg_toplevel::State;
        let windows: Vec<WindowElement> = self.space.elements().cloned().collect();
        for w in windows {
            let (across, down) = if self.auto_tiled(&w) { (true, true) } else { self.held_size(&w) };
            let WindowSurface::Wayland(t) = w.0.underlying_surface();
            let changed = t.with_pending_state(|s| {
                let mut changed = false;
                for (state, on) in [(State::TiledLeft, across), (State::TiledRight, across), (State::TiledTop, down), (State::TiledBottom, down)] {
                    if s.states.contains(state) != on {
                        changed = true;
                        if on {
                            s.states.set(state);
                        } else {
                            s.states.unset(state);
                        }
                    }
                }
                changed
            });
            if changed && t.is_initial_configure_sent() {
                t.send_pending_configure();
            }
        }
    }

    /// Zoom a window along `axis` (Zoom Vertically, Zoom Horizontally),
    /// or unzoom it that way, the other way left as it is. Zoomed along
    /// both, it is zoomed; a zoomed window zoomed along one is unzoomed
    /// the other way. Unzoomed, it goes back that way to where it was
    /// (into its tile, if it was in one).
    pub fn toggle_zoom_along(&mut self, window: &WindowElement, axis: Axis) {
        let (Some(area), Some(here)) = (self.zoom_area(window), self.space.element_geometry(window)) else { return };
        let pre = window.user_data().get::<PreZoom>().and_then(|p| *p.0.borrow());
        let along = Self::zoomed_along(window);
        let tile = Self::tiled(window).map(|t| (t, Self::custom_part(window)));
        if self.is_zoomed(window) {
            // Zoomed both ways: just the other way now.
            let zoomed_from = window.user_data().get::<ZoomedFrom>().and_then(|z| z.0.borrow_mut().take());
            let stays = axis.other();
            let z = match along {
                Some(z) => ZoomedAlong { axis: stays, ..z },
                None => ZoomedAlong { axis: stays, from: zoomed_from.or(pre).unwrap_or(here), kept: zoomed_from.is_some(), tile },
            };
            Self::set_tiled(window, None);
            // Back to the frame it had zoomed that way, as it was when it
            // zoomed both ways (`ZoomedFrom`), not as that way's zoom began:
            // sized along the other axis since, or taken from its group's,
            // it came back at the old size.
            let frame = match (along, zoomed_from) {
                (Some(a), Some(f)) if a.axis == stays => f,
                _ => zoom_along(z.from, area, stays),
            };
            self.set_frame(window, frame, true);
            Self::set_zoomed_along(window, Some(z));
        } else if let Some(z) = along.filter(|z| z.axis == axis) {
            // Back that way.
            Self::set_zoomed_along(window, None);
            match z.tile {
                Some((tile, part)) => {
                    Self::set_tile_state(window, Some(tile), part);
                    self.retile(window, tile);
                }
                None => self.set_frame(window, unzoomed_along(here, z.from, area, axis), false),
            }
            // (After: retiling keeps where it is.)
            if !z.kept
                && let Some(p) = window.user_data().get::<PreZoom>()
            {
                p.0.borrow_mut().take();
            }
        } else if along.is_some() {
            // Zoomed the other way already: both ways is zoomed, and
            // unzooms back to just that way, as it is now. (Not as the
            // way's zoom began: sized by hand along the other axis since,
            // or taken from its group's, it came back at that width.)
            self.zoom_window(window);
            if let Some(f) = window.user_data().get::<ZoomedFrom>() {
                *f.0.borrow_mut() = Some(here);
            }
        } else if let Some(pre) = pre.filter(|_| tile.is_none() && spans(here, area, axis)) {
            // Zoomed this way, then sized or moved by hand the other way
            // (which forgot it): back that way all the same.
            if let Some(p) = window.user_data().get::<PreZoom>() {
                p.0.borrow_mut().take();
            }
            self.set_frame(window, unzoom_along(here, pre, axis), false);
        } else {
            let z = ZoomedAlong { axis, from: here, kept: pre.is_some(), tile };
            Self::set_tiled(window, None);
            self.set_frame(window, zoom_along(here, area, axis), true);
            Self::set_zoomed_along(window, Some(z));
        }
        info!(window = window.id(), ?axis, along = ?Self::zoomed_axis(window), zoomed = self.is_zoomed(window), "zoomed along");
    }

    pub(super) fn set_part(window: &WindowElement, part: Option<Part>) {
        window.user_data().insert_if_missing(TilePart::default);
        window.user_data().get::<TilePart>().unwrap().0.set(part);
    }

    pub(super) fn custom_part(window: &WindowElement) -> Option<Part> {
        window.user_data().get::<TilePart>().and_then(|p| p.0.get())
    }

    /// How a window is tiled (its tile, and the part its edges were
    /// dragged to), to keep across a restart.
    pub fn tile_state(window: &WindowElement) -> (Option<Tile>, Option<Part>) {
        (Self::tiled(window), Self::tiled(window).and(Self::custom_part(window)))
    }

    /// A window back from a restart, tiled as it was.
    pub fn set_tile_state(window: &WindowElement, tile: Option<Tile>, part: Option<Part>) {
        Self::set_tiled(window, tile);
        Self::set_part(window, tile.and(part));
    }

    /// After a reload: the trip `w` was on, so that its display coming back
    /// gives it back the frame it had there (`trip_left`).
    pub(crate) fn restore_trip(w: &WindowElement, (home, area, frame, pre): &Left) {
        let left = Carried { frame: frame.map(unrect), pre: pre.map(unrect), along_from: None, zoomed_from: None };
        let trip = Trip { home: home.clone(), home_area: unrect(*area), left, left_arrangement: Self::arrangement_of(w), arrived: Carried { frame: None, pre: None, ..left }, joined: None };
        w.user_data().insert_if_missing(Travelled::default);
        *w.user_data().get::<Travelled>().unwrap().0.borrow_mut() = Some(trip);
    }

    /// `w`'s own arrangement (its tile, the part its edges were dragged
    /// to, its zoom along one axis), to give back later
    /// ([`Self::rearrange`]).
    pub(crate) fn arrangement_of(w: &WindowElement) -> Arrangement {
        let WindowSurface::Wayland(t) = w.0.underlying_surface();
        Arrangement {
            tile: Self::tiled(w),
            part: Self::custom_part(w),
            along: Self::zoomed_along(w),
            zoomed: t.with_pending_state(|s| s.states.contains(xdg_toplevel::State::Maximized)),
            pre: w.user_data().get::<PreZoom>().and_then(|p| *p.0.borrow()),
            zoomed_from: w.user_data().get::<ZoomedFrom>().and_then(|z| *z.0.borrow()),
            to_part: Self::part_zoomed(w),
        }
    }

    /// `w` arranged as it was ([`Self::arrangement_of`]), zoomed again if
    /// it was (told so now; its frame is put back by whoever called,
    /// `refit` say).
    pub(crate) fn rearrange(w: &WindowElement, a: Arrangement) {
        Self::set_tile_state(w, a.tile, a.part);
        Self::set_zoomed_along(w, a.along);
        Self::set_zoomed_to_part(w, a.to_part);
        w.user_data().insert_if_missing(PreZoom::default);
        w.user_data().insert_if_missing(ZoomedFrom::default);
        *w.user_data().get::<PreZoom>().unwrap().0.borrow_mut() = a.pre;
        *w.user_data().get::<ZoomedFrom>().unwrap().0.borrow_mut() = a.zoomed_from;
        let WindowSurface::Wayland(t) = w.0.underlying_surface();
        t.with_pending_state(|s| {
            if a.zoomed {
                s.states.set(xdg_toplevel::State::Maximized);
            } else {
                s.states.unset(xdg_toplevel::State::Maximized);
            }
        });
        if t.is_initial_configure_sent() {
            t.send_pending_configure();
        }
    }

    /// Give `w` the arrangement `leader` has: its tile and part, its zoom
    /// (along an axis too), and the frames Restore and unzooming go back
    /// to. A group is one window to arranging, so whichever of its
    /// windows is in front later (a tab clicked, a window back from
    /// another workspace), the group stays where it is.
    pub(super) fn share_arrangement(&mut self, leader: &WindowElement, w: &WindowElement) {
        Self::set_tile_state(w, Self::tiled(leader), Self::custom_part(leader));
        Self::set_zoomed_along(w, Self::zoomed_along(leader));
        Self::set_zoomed_to_part(w, Self::part_zoomed(leader));
        let pre = leader.user_data().get::<PreZoom>().and_then(|p| *p.0.borrow());
        let from = leader.user_data().get::<ZoomedFrom>().and_then(|z| *z.0.borrow());
        w.user_data().insert_if_missing(PreZoom::default);
        w.user_data().insert_if_missing(ZoomedFrom::default);
        *w.user_data().get::<PreZoom>().unwrap().0.borrow_mut() = pre;
        *w.user_data().get::<ZoomedFrom>().unwrap().0.borrow_mut() = from;
        let zoomed = self.is_zoomed(leader);
        if self.is_zoomed(w) != zoomed {
            let WindowSurface::Wayland(t) = w.0.underlying_surface();
            t.with_pending_state(|s| {
                if zoomed {
                    s.states.set(xdg_toplevel::State::Maximized);
                } else {
                    s.states.unset(xdg_toplevel::State::Maximized);
                }
            });
            if t.is_initial_configure_sent() {
                t.send_pending_configure();
            }
        }
    }

    /// Tile a window into part of its display (a tiling command: its
    /// tile's own part).
    pub fn tile_window(&mut self, window: &WindowElement, tile: Tile) {
        let Some(area) = self.window_output(window).and_then(|o| self.tile_area(&o)) else { return };
        let frame = self.given_way(window, part(area, tile.fraction(), self.tile_gap()), area);
        self.set_frame(window, frame, true);
        Self::set_tiled(window, Some(tile));
    }

    /// `window` was arranged into `cell` of `area`: tiled there, so
    /// dragging an edge resizes its neighbours, and re-tiled into the
    /// same part when its display changes.
    fn set_cell(&mut self, window: &WindowElement, area: Rectangle<i32, Logical>, cell: Rectangle<i32, Logical>) {
        Self::set_tiled(window, Some(Tile::Cell));
        Self::set_part(window, Some(fraction_of(area, cell, self.tile_gap())));
    }

    /// Put a tiled window back in its part of its display: its tile's, or
    /// the one its edges were dragged to.
    pub fn retile(&mut self, window: &WindowElement, tile: Tile) {
        let Some(custom) = Self::custom_part(window) else { return self.tile_window(window, tile) };
        let Some((area, gap)) = self.tile_area_of(window) else { return };
        let frame = self.arranged_frame(window, area, gap).unwrap_or_else(|| self.given_way(window, part(area, custom, gap), area));
        self.set_frame(window, frame, true);
    }

    /// Where an arranged window (its own part of the tiling area,
    /// `custom_part`) goes in `area`: settled with the others arranged in
    /// it, as they were when arranged (`settle_cells`), so the area
    /// changing (Deskbar coming, going) keeps them side by side. (Each
    /// given way on its own from its part, halves settled to 600 and 400
    /// overlapped by 60 in an area of 900: Astra's review, 2026-11-29.)
    /// None where they can't all be settled there.
    fn arranged_frame(&self, window: &WindowElement, area: Rectangle<i32, Logical>, gap: i32) -> Option<Rectangle<i32, Logical>> {
        let mates: Vec<WindowElement> =
            self.space.elements().filter(|w| !self.behind_in_group(w) && Self::custom_part(w).is_some() && self.tile_area_of(w).is_some_and(|(a, _)| a == area)).cloned().collect();
        let at = mates.iter().position(|w| w == window)?;
        let cells: Vec<Rectangle<i32, Logical>> = mates.iter().filter_map(|w| Self::custom_part(w).map(|f| part(area, f, gap))).collect();
        let leasts: Vec<Size<i32, Logical>> = mates.iter().map(|w| self.least_frame(w)).collect();
        settle_cells(&cells, &leasts, area, gap).map(|settled| settled[at])
    }

    /// Where a tiled window belongs now (what `retile` would make it): its
    /// part of the tiling area, given way to what it and its group can be
    /// at the least.
    pub(super) fn tile_frame(&self, window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        let tile = Self::tiled(window)?;
        let (area, gap) = self.tile_area_of(window)?;
        if Self::custom_part(window).is_some()
            && let Some(frame) = self.arranged_frame(window, area, gap)
        {
            return Some(frame);
        }
        let fraction = Self::custom_part(window).unwrap_or_else(|| tile.fraction());
        Some(self.given_way(window, part(area, fraction, gap), area))
    }

    /// The area a tiled window's part is of, and the gap: an auto-tiled
    /// one's tree's (alone with smart gaps, the whole usable area and
    /// none), else its display's tiling area. (Put back in its tile on
    /// a display it came back to, it had the margins smart gaps doesn't:
    /// tile-qa, two displays, seed 72.)
    pub(crate) fn tile_area_of(&self, window: &WindowElement) -> Option<(Rectangle<i32, Logical>, i32)> {
        self.auto_area_of(window).or_else(|| Some((self.window_output(window).and_then(|o| self.tile_area(&o))?, self.tile_gap())))
    }

    /// An edge drag of `window` (`sides`) is starting or going on: the
    /// first time, find its tiled neighbours. A tiled window with none is
    /// being sized away from its tile by hand: no longer tiled.
    pub fn tile_drag_begin(&mut self, window: &WindowElement, sides: &[Side]) {
        if self.tile_drag.as_ref().is_some_and(|d| d.window == *window) {
            return;
        }
        // Dragged, it goes where the drag puts it: not still after a
        // target from before (a drag let go a moment ago makes the window
        // dragged a follower, `tile_drag_end`), which would pull each frame
        // it draws back there, against the drag.
        self.unfollow(window);
        let mut links = Vec::new();
        let start = self.space.element_geometry(window).unwrap_or_default();
        if Self::tiled(window).is_some()
            && !self.is_zoomed(window)
            && let (Some(output), Some(frame)) = (self.window_output(window), self.space.element_geometry(window))
        {
            let others: Vec<_> = self
                .windows_on(&output)
                .into_iter()
                .filter(|w| w != window && Self::tiled(w).is_some() && !self.is_zoomed(w))
                .filter_map(|w| Some((w.clone(), self.space.element_geometry(&w)?)))
                .collect();
            links = links_for(frame, sides, &others, self.tile_gap());
            for l in &mut links {
                l.min = self.min_frame(&l.window);
            }
        }
        // (An auto-tiled window stays a tile: its edges at the side of the
        // display just don't move.)
        if links.is_empty() && !self.auto_tiled(window) {
            self.forget_tile(window);
        }
        let min = self.min_frame(window);
        let mins = match self.window_output(window).and_then(|o| self.tile_area(&o)) {
            Some(area) if self.auto_tiled(window) && !links.is_empty() => self.auto_mins(&self.all_windows(), area),
            _ => HashMap::new(),
        };
        self.tile_drag = Some(TileDrag { window: window.clone(), start, sides: sides.to_vec(), links, min, mins, applied: (0, 0), wanted: (0, 0) });
    }

    /// The smallest frame a window takes: its app's minimum content size
    /// (if it gives one) with the tab and border, and never under
    /// `MIN_TILE`. In a group, the group's: they share one frame, as big
    /// as the biggest least size among them (windows of different apps
    /// put together by hand).
    pub(crate) fn min_frame(&self, window: &WindowElement) -> Size<i32, Logical> {
        let least = self.least_frame(window);
        Size::from((least.w.max(MIN_TILE), least.h.max(MIN_TILE)))
    }

    /// The smallest frame `window`'s app draws it at (its group's), with
    /// no floor of Olo's.
    fn least_frame(&self, window: &WindowElement) -> Size<i32, Logical> {
        use smithay::wayland::{compositor::with_states, shell::xdg::SurfaceCachedState};
        let least = |w: &WindowElement| w.wl_surface().map(|s| with_states(&s, |st| st.cached_state.get::<SurfaceCachedState>().current().min_size)).unwrap_or_default();
        // (Its group's as it is about to be: windows coming back from
        // another workspace together are placed before the groups are
        // made again, and each placed by its own least size would be put
        // back by the group's a frame later.)
        let content = self.mates_to_be(window).iter().map(least).fold(least(window), |a, b| Size::from((a.w.max(b.w), a.h.max(b.h))));
        // Its frame round the content: what Olo's decoration adds, not
        // its frame less its content now (before it first draws, that is
        // something else, and the tile beside it would move as it does).
        let extra = if window.decorated() || window.will_be_decorated() { super::deco::extra_size() } else { Size::default() };
        least_outer(content, extra)
    }

    /// `frame`, a part of `area`, for `window`: no smaller than its app
    /// draws it, and given way inwards to stay in `area` as
    /// `keep_in_tile_area` would push it once drawn so. A tile then asks
    /// for where the window ends up, rather than passing through its part
    /// on the way (a flicker, each time it is put back: from another
    /// workspace, from being hidden).
    pub(super) fn given_way(&self, window: &WindowElement, frame: Rectangle<i32, Logical>, area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        give_way(frame, self.least_frame(window), area)
    }

    /// The size change the drag may make: neighbours keep their least
    /// sizes, and so does the window dragged (its group's); auto-tiled,
    /// only as far as its tree lays the tiles out where the drag has them
    /// (`auto_keeps`: what it shows is what stays as it's let go, not an
    /// edge held off by a least size the drag didn't count, the tiles
    /// jumping there).
    pub fn tile_drag_limit(&self, d: (i32, i32)) -> (i32, i32) {
        let Some(t) = self.tile_drag.as_ref() else { return d };
        let (mut dw, mut dh) = limit(&t.links, d);
        if !t.links.is_empty() {
            dw = dw.max((t.min.w - t.start.size.w).min(0));
            dh = dh.max((t.min.h - t.start.size.h).min(0));
        }
        // An auto-tiled window's sides at the edge of the display stay.
        if self.auto_tiled(&t.window) {
            let moves = |s: &Side| self.auto_side_moves(&t.window, *s);
            if !t.sides.iter().filter(|s| matches!(s, Side::Left | Side::Right)).any(moves) {
                dw = 0;
            }
            if !t.sides.iter().filter(|s| matches!(s, Side::Top | Side::Bottom)).any(moves) {
                dh = 0;
            }
            if !t.links.is_empty() {
                let keeps = |d: (i32, i32)| self.auto_keeps(&t.window, &drag_frames(t, d), &t.mins);
                // (Where it began isn't as its tree lays it out: something
                // else moved it, and it's put back as it's let go whatever
                // the drag does.)
                if !keeps((dw, dh)) && keeps((0, 0)) {
                    dw = furthest(dw, |x| keeps((x, 0)));
                    dh = furthest(dh, |y| keeps((dw, y)));
                }
            }
        }
        (dw, dh)
    }

    /// The dragged window's size changed by `d` from where it began: its
    /// neighbours' sides move with it, in the next round (`rounds`): true
    /// if it has neighbours that follow (its own size then goes with
    /// theirs, `tile_drag_next`).
    pub fn tile_drag_want(&mut self, d: (i32, i32)) -> bool {
        let Some(t) = self.tile_drag.as_mut() else { return false };
        t.wanted = d;
        !t.links.is_empty()
    }

    /// A drag whose neighbours follow, its steps shown in rounds.
    pub fn drag_in_rounds(&self) -> bool {
        self.tile_drag.as_ref().is_some_and(|t| !t.links.is_empty())
    }

    /// The next round of a drag, unless one is on its way: the dragged
    /// window's size (its pending state, the grab's) and its neighbours',
    /// for where the drag has got to, asked at once.
    pub fn tile_drag_next(&mut self) {
        if self.in_round() {
            return;
        }
        let Some(t) = self.tile_drag.as_mut() else { return };
        if t.links.is_empty() || !t.window.alive() {
            return;
        }
        let d = t.wanted;
        let mut windows = vec![t.window.clone()];
        if t.applied != d {
            t.applied = d;
            for (w, start, target) in targets(&t.links, d) {
                self.ask_to_follow(&w, start, target);
                windows.push(w);
            }
        }
        self.round_send(&windows);
    }

    /// Ask a neighbour that began at `start` for the frame `target`: now
    /// if it has answered the last size asked, else when it does. It moves
    /// when it draws it (`tile_follower_drew`).
    pub(super) fn follow(&mut self, window: &WindowElement, start: Rectangle<i32, Logical>, target: Rectangle<i32, Logical>) {
        self.ask_to_follow(window, start, target);
        // (A drag's last round being made: it goes with that.)
        if let Some(collecting) = self.round_collecting.as_mut() {
            collecting.push(window.clone());
            return;
        }
        let WindowSurface::Wayland(t) = window.0.underlying_surface();
        // (One in a drag's round has its size sent with the round.)
        if t.is_initial_configure_sent() && !self.round_has(window) {
            super::grabs::send_when_caught_up(t);
        }
    }

    /// `follow`, the size left to send (a round sends it).
    fn ask_to_follow(&mut self, window: &WindowElement, start: Rectangle<i32, Logical>, target: Rectangle<i32, Logical>) {
        // (Asked by a layout or a drag while it glides somewhere: theirs
        // now, `glide`.)
        if !self.glide_stepping {
            self.glide_stop(window);
        }
        let asked = Instant::now();
        match self.tile_followers.iter_mut().find(|f| f.window == *window) {
            Some(f) => {
                if f.target != target {
                    f.before.insert(0, (f.start, f.target));
                    f.before.truncate(ASKS_KEPT);
                }
                (f.start, f.target, f.asked) = (start, target, asked);
            }
            None => {
                // Its ask before this one: where it is, at the size last
                // asked of it (the window dragged, whose last round may be
                // on its way as the drag is let go and it is laid out
                // again: a frame of that comes where the drag put it).
                let WindowSurface::Wayland(t) = window.0.underlying_surface();
                let pending = t.with_pending_state(|s| s.size);
                let before = match (self.space.element_geometry(window), pending) {
                    (Some(geo), Some(size)) => {
                        // (Outside the surface's lock: `outer_size` takes it too.)
                        let frame = window.outer_size(size);
                        if frame != target.size { vec![(geo, Rectangle::new(geo.loc, frame))] } else { Vec::new() }
                    }
                    _ => Vec::new(),
                };
                self.tile_followers.push(Follower { window: window.clone(), start, target, asked, before });
            }
        }
        let content = window.inner_size(target.size);
        // (Following a drag, it's being resized by hand as much as the
        // window dragged: so told, an app keeps room to grow, as the kit's
        // does, rather than making new buffers at every step, a new
        // swapchain of GPU memory each, and each new buffer checked and
        // freed here too, which a round then waits for.)
        // (And one gliding to a frame, at each size on its way but the
        // last: `glide`.)
        let resizing = self.tile_drag.is_some() || self.glide_resizing;
        let WindowSurface::Wayland(t) = window.0.underlying_surface();
        t.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Maximized);
            if resizing {
                state.states.set(xdg_toplevel::State::Resizing);
            } else {
                state.states.unset(xdg_toplevel::State::Resizing);
            }
            state.size = Some(content);
        });
    }

    /// Where `window` began, if it is still on its way to a frame it was
    /// asked for (`follow`).
    pub(super) fn following_from(&self, window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        self.tile_followers.iter().find(|f| f.window == *window).map(|f| f.start)
    }

    /// `window` is where it was going (put there by other means): it
    /// follows no more.
    pub(super) fn unfollow(&mut self, window: &WindowElement) {
        self.tile_followers.retain(|f| f.window != *window);
    }

    /// `window`, still to draw a size it was asked for, has been moved
    /// (by its tab, under the pointer) to `at`: what it draws goes there,
    /// not back where it was when it was asked.
    pub(super) fn follower_moved(&mut self, window: &WindowElement, at: Point<i32, Logical>) {
        if let Some(f) = self.tile_followers.iter_mut().find(|f| f.window == *window) {
            (f.start.loc, f.target.loc) = (at, at);
            for (start, target) in &mut f.before {
                (start.loc, target.loc) = (at, at);
            }
        }
    }

    /// A window committed: if it is following a drag, put it where the
    /// size it drew belongs (the sides that don't move where they were)
    /// and ask for the frame the drag has got to since. Once it has
    /// caught up with a drag that's over, it's done: it has drawn the
    /// last size asked (or one it can't be). Having answered isn't
    /// enough: an app may answer a size and draw it a frame later, and
    /// that frame would land unplaced, its far side out past its tile.
    pub fn tile_follower_drew(&mut self, window: &WindowElement) {
        let Some(i) = self.tile_followers.iter().position(|f| f.window == *window) else { return };
        let (start, target, asked) = (self.tile_followers[i].start, self.tile_followers[i].target, self.tile_followers[i].asked);
        let (Some(loc), Some(geo)) = (self.space.element_location(window), self.space.element_geometry(window)) else {
            self.tile_followers.remove(i);
            return;
        };
        // Drawn for an ask before the newest: placed by that one (its size
        // and edges together, as the round it came in showed them).
        let (from, to) = match geo.size == target.size {
            true => (start, target),
            false => self.tile_followers[i].before.iter().find(|(_, t)| t.size == geo.size).copied().unwrap_or((start, target)),
        };
        // Held by the side that moved less (the one not dragged): a side
        // a pixel off by rounding as the other went 125 px had a frame of
        // the size before hung from the dragged side, 125 px out over its
        // neighbour (auto-fuzz seed 37).
        let moved = |a0: i32, a1: i32, b0: i32, b1: i32| ((b0 - a0).abs(), ((b0 + b1) - (a0 + a1)).abs());
        let (dl, dr) = moved(from.loc.x, from.size.w, to.loc.x, to.size.w);
        let (dt, db) = moved(from.loc.y, from.size.h, to.loc.y, to.size.h);
        let x = if dl > dr { to.loc.x + to.size.w - geo.size.w } else { to.loc.x };
        let y = if dt > db { to.loc.y + to.size.h - geo.size.h } else { to.loc.y };
        let at = Point::from((x, y)) - (geo.loc - loc);
        debug!(target: "olo::rounds", window = window.id(), drew = ?(geo.size.w, geo.size.h), target = ?(target.loc.x, target.loc.y, target.size.w, target.size.h), in_round = self.round_has(window), "follower drew");
        if at != loc {
            self.space.relocate_element(window, at);
        }
        match window.0.underlying_surface() {
            WindowSurface::Wayland(t) => {
                if t.has_pending_changes() {
                    if !self.drag_in_rounds() && !self.round_has(window) {
                        super::grabs::send_when_caught_up(t);
                    }
                } else if self.tile_drag.is_none() && !super::grabs::awaiting_ack(t) && (geo.size == target.size || !can_be(window, target.size) || asked.elapsed() > FOLLOW_LIMIT) {
                    self.tile_followers.remove(i);
                }
            }
        }
    }

    /// The drag ended: the dragged window and its neighbours keep the
    /// parts they now have.
    pub fn tile_drag_end(&mut self) {
        let Some(mut t) = self.tile_drag.take() else { return };
        if t.links.is_empty() {
            return;
        }
        // The dragged window's frame in the round on its way, before the
        // last one changes what's applied.
        let on_its_way = drag_frames(&t, t.applied).pop().map(|(_, r)| r);
        // Where it was let go, the last round (after the one on its way):
        // its size (`end_resize` left it to send) and its neighbours'.
        let mut windows = vec![t.window.clone()];
        if t.applied != t.wanted {
            t.applied = t.wanted;
            for (w, start, target) in targets(&t.links, t.wanted) {
                self.ask_to_follow(&w, start, target);
                windows.push(w);
            }
        }
        // (The neighbours resized no longer, `ask_to_follow`: told in it
        // too, so they fit their buffers to their size again.)
        for l in &t.links {
            let WindowSurface::Wayland(x) = l.window.0.underlying_surface();
            x.with_pending_state(|state| state.states.unset(xdg_toplevel::State::Resizing));
            if !windows.contains(&l.window) {
                windows.push(l.window.clone());
            }
        }
        let window = t.window.clone();
        let gap = self.tile_gap();
        if let Some(area) = self.window_output(&t.window).and_then(|o| self.tile_area(&o)) {
            self.tile_followers.retain(|f| f.window.alive());
            // The frames the drag asked for (they may not have drawn them yet).
            for (w, r) in drag_frames(&t, t.applied) {
                Self::set_part(&w, Some(fraction_of(area, r, gap)));
            }
            // The dragged window follows now too, from where the drag put
            // it: laid out again below, a frame it draws for a round on
            // its way still goes there (`Follower::before`), whichever
            // edge was dragged.
            if let Some(last) = drag_frames(&t, t.applied).pop().map(|(_, r)| r)
                && !self.tile_followers.iter().any(|f| f.window == window)
            {
                let before = on_its_way.filter(|r| *r != last).map(|r| vec![(t.start, r)]).unwrap_or_default();
                self.tile_followers.push(Follower { window: window.clone(), start: t.start, target: last, asked: Instant::now(), before });
            }
            // Auto-tiled: the splits move just there, and what that lays out
            // otherwise than the drag left it (a least size holding an edge
            // off where it went) goes in the same round.
            self.round_collecting = Some(Vec::new());
            self.auto_drag_ended(&window);
            for w in self.round_collecting.take().unwrap_or_default() {
                if !windows.contains(&w) {
                    windows.push(w);
                }
            }
        }
        self.round_last(windows);
    }

    /// In a tile or zoomed (Restore would change it).
    pub fn arranged(&self, window: &WindowElement) -> bool {
        Self::tiled(window).is_some() || self.is_zoomed(window) || Self::zoomed_to_part(window) || self.auto_tiled(window)
    }

    /// Back to how it was before it was tiled or zoomed.
    pub fn restore_frame(&mut self, window: &WindowElement) {
        self.forget_tile(window);
        self.unzoom_window(window);
    }

    /// It was moved or resized by hand (or Restored): no longer in a tile,
    /// so unzooming it or moving it to another display won't put it back.
    pub fn forget_tile(&mut self, window: &WindowElement) {
        Self::set_tiled(window, None);
        if self.tile_drag.as_ref().is_some_and(|d| d.window == *window) {
            self.tile_drag = None;
        }
        if let Some(z) = window.user_data().get::<ZoomedFrom>() {
            z.0.borrow_mut().take();
        }
    }

    /// Put somewhere on purpose at a size of its own (`Request::Place`):
    /// that is its own frame now, so Restore leaves it there rather than
    /// taking it back to the one it had before it was last tiled or
    /// zoomed.
    pub fn forget_own_frame(&mut self, window: &WindowElement) {
        if let Some(p) = window.user_data().get::<PreZoom>() {
            p.0.borrow_mut().take();
        }
    }

    /// A window's own size (not tiled or zoomed), as it is now.
    pub(crate) fn own_frame(&self, window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        let pre = window.user_data().get::<PreZoom>().and_then(|p| *p.0.borrow());
        pre.or_else(|| self.space.element_geometry(window))
    }

    /// [`Self::own_frame`] as leaving full screen or Focus will make it,
    /// asked before either is left: full screen, the frame it had before
    /// (its content's size then, as a frame); zoomed by Focus, the frame
    /// it was zoomed from (`PreZoom`, which leaving takes).
    pub(crate) fn own_frame_before_leaving(&self, window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        let pre = window.user_data().get::<PreZoom>().and_then(|p| *p.0.borrow());
        // (Its decoration as it will be again: `decoration().enabled`
        // stays while it's full screen, where `decorated` doesn't.)
        let extra = if window.decoration().enabled { super::deco::extra_size() } else { Size::default() };
        frame_to_go_back_to(pre, window.meta().before_fullscreen.get(), window.meta().fullscreen.get(), extra).or_else(|| self.space.element_geometry(window))
    }

    /// `window` out of full screen, as if its app asked (back where it
    /// was, as big): before an arrangement of it (tiling, zooming,
    /// centring it, the scratchpad), which a full-screen window would
    /// otherwise keep over, its app drawing the display's size wherever
    /// it was put.
    pub fn leave_fullscreen(&mut self, window: &WindowElement) {
        if !window.meta().fullscreen.get() && !super::autotile::fullscreen(window) {
            return;
        }
        let WindowSurface::Wayland(t) = window.0.underlying_surface();
        tracing::info!(window = window.id(), "out of full screen, to be arranged");
        self.leave_fullscreen_inner(t.clone(), Some(window));
    }

    pub fn center_window(&mut self, window: &WindowElement) {
        self.center_window_at(window, None);
    }

    /// [`Self::center_window`] at `size` (else its own frame's).
    pub fn center_window_at(&mut self, window: &WindowElement, size: Option<Size<i32, Logical>>) {
        let (Some(area), Some(frame)) = (self.window_output(window).and_then(|o| self.tile_area(&o)), self.own_frame(window)) else {
            return;
        };
        let frame = size.unwrap_or(frame.size);
        let size = Size::from((frame.w.min(area.size.w), frame.h.min(area.size.h)));
        let loc = area.loc + Point::from(((area.size.w - size.w) / 2, (area.size.h - size.h) / 2));
        // Centering is the window's own place now.
        Self::set_tiled(window, None);
        if let Some(p) = window.user_data().get::<PreZoom>() {
            p.0.borrow_mut().take();
        }
        self.set_frame(window, Rectangle::new(loc, size), false);
    }

    /// Zoom to `part` of its display each way (Zoom ▸ Zoom to 75%, Zoom
    /// to 50%), in the middle of the tiling area: no larger than its app
    /// draws it (a window with a largest size is centred at that: Ben,
    /// 2026-11-20, "if it's a window with a max size … just center it at
    /// the max size") and no smaller than its least. Not xdg's zoom (it
    /// isn't maximized), and no longer in a tile; its own frame is kept
    /// as a zoom keeps it, so Restore ("Back to Its Own Size") takes it
    /// back there.
    /// `own`: its own frame as it was before it was floated out of a tile
    /// for this (floating puts the tile's size back only as its app draws
    /// it, after: read from the space then, the tile's frame was kept as
    /// its own, and Restore gave it the tile's: Astra's review,
    /// 2026-11-28); None, as it is now.
    pub fn zoom_to_part(&mut self, window: &WindowElement, part: f64, own: Option<Rectangle<i32, Logical>>) {
        let (Some(area), Some(own)) = (self.zoom_area(window), own.or_else(|| self.own_frame(window))) else { return };
        window.user_data().insert_if_missing(PreZoom::default);
        window.user_data().get::<PreZoom>().unwrap().0.borrow_mut().get_or_insert(own);
        Self::set_tiled(window, None);
        if let Some(z) = window.user_data().get::<ZoomedFrom>() {
            z.0.borrow_mut().take();
        }
        // (The least of its group's tabs, as they're kept one size: by its
        // own least alone, a group put in the middle at 500 grew to its
        // other tab's 700 from the same left: Astra's review, 2026-11-28.)
        let frame = part_frame(area, part, self.least_frame(window), most_frame(window));
        self.set_frame(window, frame, false);
        Self::set_zoomed_to_part(window, Some(part));
    }

    /// Zoomed to a part of its display ([`Self::zoom_to_part`]), and not
    /// moved or sized since: Restore has somewhere to take it back from.
    pub fn zoomed_to_part(window: &WindowElement) -> bool {
        Self::part_zoomed(window).is_some()
    }

    /// `frame` kept as the window's own, for Restore to take it back to
    /// (a part zoom's, put back after a reload).
    pub(crate) fn keep_own_frame(window: &WindowElement, frame: Rectangle<i32, Logical>) {
        window.user_data().insert_if_missing(PreZoom::default);
        window.user_data().get::<PreZoom>().unwrap().0.replace(Some(frame));
    }

    /// The part of its display it's zoomed to, if it is.
    pub fn part_zoomed(window: &WindowElement) -> Option<f64> {
        window.user_data().get::<ToPart>().and_then(|t| t.0.get())
    }

    pub(crate) fn set_zoomed_to_part(window: &WindowElement, part: Option<f64>) {
        window.user_data().insert_if_missing(ToPart::default);
        window.user_data().get::<ToPart>().unwrap().0.set(part);
    }

    /// Where a window zoomed to a part of its display goes in the room as
    /// it is now (`part_zoomed`): that part of it, in its middle.
    fn part_zoom_frame(&self, window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        let part = Self::part_zoomed(window)?;
        let area = self.zoom_area(window)?;
        Some(part_frame(area, part, self.least_frame(window), most_frame(window)))
    }

    /// The displays left to right (then top to bottom).
    fn outputs_in_order(&self) -> Vec<Output> {
        let mut outputs: Vec<Output> = self.space.outputs().cloned().collect();
        outputs.sort_by_key(|o| self.space.output_geometry(o).map(|g| (g.loc.x, g.loc.y)).unwrap_or_default());
        outputs
    }

    /// Move a window to the next (or previous) display, to the same place
    /// on it: tiled or zoomed as it was, else at the same relative spot.
    pub fn window_to_next_output(&mut self, window: &WindowElement, back: bool) {
        let outputs = self.outputs_in_order();
        let Some(from) = self.window_output(window) else { return };
        let Some(i) = outputs.iter().position(|o| *o == from) else { return };
        if outputs.len() < 2 {
            return;
        }
        let to = outputs[if back { (i + outputs.len() - 1) % outputs.len() } else { (i + 1) % outputs.len() }].clone();
        window.meta().moved_by_hand();
        self.move_to_output(window, &from, &to, false);
        self.focus_window(window);
    }

    /// Put a window on `to`, where it was on `from` (a display that may be
    /// gone: then just a free cascade spot). It counts as arriving there:
    /// if it joins a group by itself, its own frame is kept for when it
    /// is alone again, and going back is still the round trip. `home`:
    /// back to the display it was taken from without the person moving it
    /// (it was unplugged, and is back): exactly as it left, whatever Olo
    /// did with it meanwhile.
    pub(crate) fn move_to_output(&mut self, window: &WindowElement, from: &Output, to: &Output, home: bool) {
        // (No longer kept to the display it leaves.)
        if self.auto.confined.remove(&window.id()) {
            *window.meta().confined.borrow_mut() = None;
        }
        self.carry_to_output(window, from, to, home);
        window.meta().arrived.set(self.space.element_geometry(window));
        // Full screen, it fills the display it's on now, at its size (off
        // the one it left: the display it left drew it, over its own
        // workspace, while it was in a tile's place on this one; tile-qa).
        if window.meta().fullscreen.get()
            && let WindowSurface::Wayland(t) = window.0.underlying_surface()
        {
            // (And where it goes back to, leaving full screen, at the same
            // place on this display: it went back to the other.)
            if let (Some(b), Some(src), Some(dst)) = (window.meta().before_fullscreen.get(), self.usable_area(from), self.usable_area(to)) {
                window.meta().before_fullscreen.set(Some(same_place(b, src, dst)));
            }
            smithay::wayland::shell::xdg::XdgShellHandler::fullscreen_request(self, t.clone(), None);
        }
        // The tiles on both displays looked at again: back home in a tree
        // that kept its place, as it left it, it came back with what it
        // had then (its margins, smart gaps turned on meanwhile), and no
        // change of tiles laid it out.
        self.auto.changed();
    }

    fn carry_to_output(&mut self, window: &WindowElement, from: &Output, to: &Output, home: bool) {
        let (Some(dest), Some(zoom_dest)) = (self.usable_area(to), self.tile_area(to)) else { return };
        let zoomed = self.is_zoomed(window);
        let along = Self::zoomed_along(window);
        let src = self.usable_area(from);
        let trip = window.user_data().get::<Travelled>().and_then(|t| t.0.borrow_mut().take());
        let left_arrangement = Self::arrangement_of(window);
        if let (Some(here), Some(src)) = (self.carried(window), src) {
            // Each frame at the same relative place on the new display.
            let rel = |v: i32, origin: i32, len: i32, dlen: i32, size: i32| {
                let f = (v - origin) as f32 / (len - size).max(1) as f32;
                (f.clamp(0.0, 1.0) * (dlen - size).max(0) as f32).round() as i32
            };
            let place = |r: Rectangle<i32, Logical>| {
                let size = Size::from((r.size.w.min(dest.size.w), r.size.h.min(dest.size.h)));
                let loc = dest.loc + Point::from((rel(r.loc.x, src.loc.x, src.size.w, dest.size.w, size.w), rel(r.loc.y, src.loc.y, src.size.h, dest.size.h, size.h)));
                Rectangle::new(loc, size)
            };
            // Back where it came from, as it arrived (or in the group it
            // joined by itself there, untouched since).
            let geometry = self.space.element_geometry(window);
            let arranged = Self::arrangement_of(window);
            let joined_only = |t: &Trip| t.joined.is_some_and(|g| window.meta().joined.get().is_some_and(|j| j.group == g && j.untouched(geometry, arranged)));
            // (Its display come back: back to it even if its room there
            // isn't what it was, its frames moved with the room and kept
            // in it. On a person's screens Deskbar comes back to the
            // display a moment after the windows do, so the room beside it
            // was another, and a window cut down to fit the other display
            // stayed so: found on a laptop with a monitor, 2026-12-14.)
            let back = trip.as_ref().filter(|t| t.home == to.name() && (t.home_area == dest || home) && (home || t.arrived == here || joined_only(t)));
            if let Some(t) = &back {
                // Its own frame and arrangement are the ones it goes back
                // to now.
                window.meta().joined.set(None);
                Self::rearrange(window, t.left_arrangement);
            }
            let there = match &back {
                Some(t) if t.home_area == dest => t.left,
                Some(t) => {
                    let onto = |r: Rectangle<i32, Logical>| {
                        let size = Size::from((r.size.w.min(dest.size.w), r.size.h.min(dest.size.h)));
                        let loc = r.loc - t.home_area.loc + dest.loc;
                        let x = loc.x.clamp(dest.loc.x, dest.loc.x + dest.size.w - size.w);
                        let y = loc.y.clamp(dest.loc.y, dest.loc.y + dest.size.h - size.h);
                        Rectangle::new(Point::from((x, y)), size)
                    };
                    Carried { frame: t.left.frame.map(onto), pre: t.left.pre.map(onto), along_from: t.left.along_from.map(onto), zoomed_from: t.left.zoomed_from.map(onto) }
                }
                None => {
                    // What unzooming it puts back goes along too.
                    let along_from = here.along_from.map(place);
                    let zoomed_from = here.zoomed_from.map(|r| match (along, along_from) {
                        (Some(z), Some(f)) => zoom_along(f, zoom_dest, z.axis),
                        _ => place(r),
                    });
                    // Zoomed along an axis: placed, then along it there.
                    let frame = here.frame.map(place).map(|f| match along {
                        Some(z) if !zoomed => zoom_along(f, zoom_dest, z.axis),
                        _ => f,
                    });
                    Carried { frame, pre: here.pre.map(place), along_from, zoomed_from }
                }
            };
            info!(window = window.id(), from = from.name(), to = to.name(), back = back.is_some(), ?here, ?there, zoomed, ?along, "to another display");
            window.user_data().insert_if_missing(Travelled::default);
            // A dock can lose several monitors while the lid stays shut.
            // Keep the frame from the panel, before a smaller screen cut it down.
            let onward = !home && !window.meta().moved_on_purpose.get() && window.meta().away.borrow().as_ref().is_some_and(|(key, _)| *key != crate::desktop::display_key(from));
            let next = match trip.as_ref().filter(|_| onward && back.is_none()) {
                Some(t) => Trip { arrived: there, joined: None, ..t.clone() },
                None => Trip { home: from.name(), home_area: src, left: here, left_arrangement, arrived: there, joined: None },
            };
            *window.user_data().get::<Travelled>().unwrap().0.borrow_mut() = Some(next);
            if let Some(p) = window.user_data().get::<PreZoom>() {
                *p.0.borrow_mut() = there.pre;
            }
            if let (Some(z), Some(from), None) = (along, there.along_from, &back) {
                Self::set_zoomed_along(window, Some(ZoomedAlong { from, ..z }));
            }
            if let Some(f) = window.user_data().get::<ZoomedFrom>() {
                *f.0.borrow_mut() = there.zoomed_from;
            }
            match there.frame {
                Some(frame) => {
                    self.set_frame(window, frame, false);
                    if back.is_some() || along.is_some() {
                        // As it was, on a display as it was, or zoomed
                        // along its axis there already: nothing to fit.
                        return;
                    }
                }
                // Tiled or zoomed: somewhere on the new display first, so
                // it is "on" it, for `refit` to put it in its place there.
                None => self.space.relocate_element(window, there.along_from.map_or(dest.loc, |f| f.loc)),
            }
        } else {
            let slot = self.free_cascade_slot(to, window);
            self.space.relocate_element(window, slot);
        }
        self.refit(window);
    }

    /// What goes along with a window to another display (`Carried`).
    fn carried(&self, window: &WindowElement) -> Option<Carried> {
        let frame = self.space.element_geometry(window)?;
        let along = Self::zoomed_along(window);
        let follows = follows_display(self.is_zoomed(window), Self::tiled(window).is_some(), Self::zoomed_to_part(window));
        Some(Carried {
            frame: (!follows).then_some(frame),
            pre: window.user_data().get::<PreZoom>().and_then(|p| *p.0.borrow()),
            along_from: along.map(|z| z.from),
            zoomed_from: window.user_data().get::<ZoomedFrom>().and_then(|f| *f.0.borrow()),
        })
    }

    /// How far the display `frame` was on, among `then` (by name), has
    /// moved since: what was remembered there moves as much.
    pub fn display_moved(&self, frame: Rectangle<i32, Logical>, then: &[(String, Rectangle<i32, Logical>)]) -> Point<i32, Logical> {
        let middle = frame.loc + frame.size.downscale(2).to_point();
        then.iter()
            .find(|(_, r)| r.contains(middle))
            .and_then(|(name, was)| {
                let now = self.space.outputs().find(|o| o.name() == *name)?;
                Some(self.space.output_geometry(now)?.loc - was.loc)
            })
            .unwrap_or_default()
    }

    /// `frame` as it is if it is in reach on any display; else brought
    /// into reach on the one it is (mostly) on, or the nearest
    /// (`into_reach`): where a window put somewhere by number goes.
    pub fn reachable(&self, frame: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        let areas: Vec<(Rectangle<i32, Logical>, Rectangle<i32, Logical>)> = self.space.outputs().filter_map(|o| Some((self.space.output_geometry(o)?, self.usable_area(o)?))).collect();
        if areas.iter().any(|(_, area)| in_reach(frame, *area)) {
            return frame;
        }
        let overlap = |g: &Rectangle<i32, Logical>| frame.intersection(*g).map_or(0, |r| r.size.w as i64 * r.size.h as i64);
        let far = |g: &Rectangle<i32, Logical>| {
            let c = frame.loc + frame.size.downscale(2).to_point();
            let dx = (g.loc.x - c.x).max(c.x - (g.loc.x + g.size.w)).max(0) as i64;
            let dy = (g.loc.y - c.y).max(c.y - (g.loc.y + g.size.h)).max(0) as i64;
            dx * dx + dy * dy
        };
        let best = areas.iter().filter(|(g, _)| overlap(g) > 0).max_by_key(|(g, _)| overlap(g)).or_else(|| areas.iter().min_by_key(|(g, _)| far(g)));
        best.map_or(frame, |(_, area)| into_reach(frame, *area))
    }

    /// The first diagonal slot on a display no other window sits on.
    fn free_cascade_slot(&self, output: &Output, window: &WindowElement) -> Point<i32, Logical> {
        let area = self.usable_area(output).unwrap_or_default();
        let origin = area.loc + Point::from((48, 40));
        let taken: Vec<Point<i32, Logical>> = self.space.elements().filter(|w| *w != window).filter_map(|w| self.space.element_location(w)).collect();
        let slots = ((area.size.h / 3) / CASCADE).max(1);
        let n = (0..slots).find(|i| !taken.contains(&(origin + Point::from((i * CASCADE, i * CASCADE))))).unwrap_or(0);
        origin + Point::from((n * CASCADE, n * CASCADE))
    }

    /// `window`, its frame `frame` as drawn, drew another size than it was
    /// asked, one it can be.
    fn drawn_otherwise(window: &WindowElement, frame: Size<i32, Logical>) -> bool {
        use smithay::wayland::{compositor::with_states, shell::xdg::SurfaceCachedState};
        let WindowSurface::Wayland(t) = window.0.underlying_surface();
        let Some(asked) = t.with_pending_state(|s| s.size) else { return false };
        let least = with_states(t.wl_surface(), |st| st.cached_state.get::<SurfaceCachedState>().current().min_size);
        // (Outside the surface's lock: `inner_size` takes it too.)
        let content = window.inner_size(frame);
        content != asked && asked.w >= least.w && asked.h >= least.h
    }

    /// A tiled or zoomed window its app keeps bigger than its tile (it
    /// won't be smaller than its least size: a third of a narrow display
    /// is less than StyledEdit's) gives way inwards, so it stays in the
    /// tiling area rather than hanging out past its edge.
    pub fn keep_in_tile_area(&mut self, window: &WindowElement) {
        // (Full screen, it's held by its display, not a tile; a Scrolling
        // column, kept to its display, lies past its edges on purpose.)
        if window.meta().fullscreen.get() || window.meta().confined.borrow().is_some() {
            return;
        }
        // (Zoomed along one axis, it keeps its own place along the other.)
        let held = Self::tiled(window).is_some() || self.is_zoomed(window);
        if !held || self.tile_drag.as_ref().is_some_and(|t| t.window == *window) {
            return;
        }
        // Still drawing the size it had (an arrangement has just asked
        // for its tile's): not kept bigger, only not there yet. Pushed
        // in now, it would stay where that size fitted.
        if super::groups::size_on_the_way(window).is_some() {
            return;
        }
        let (Some(loc), Some(geo)) = (self.space.element_location(window), self.space.element_geometry(window)) else { return };
        // (An auto-tiled window's own area: alone with smart gaps, the
        // whole usable area, not pushed in by the margin it hasn't.)
        let Some(area) = self.auto_area_of(window).map(|(a, _)| a).or_else(|| self.window_output(window).and_then(|o| self.tile_area(&o))) else { return };
        let inside = |pos: i32, len: i32, lo: i32, span: i32| if len <= span { pos.clamp(lo, lo + span - len) } else { lo };
        let x = inside(geo.loc.x, geo.size.w, area.loc.x, area.size.w);
        let y = inside(geo.loc.y, geo.size.h, area.loc.y, area.size.h);
        // Nor when what it drew isn't the size it acked, and could be (its
        // least size fits): a frame drawn before, the size asked to come
        // (the kit's apps answer a new window's first configure with a
        // frame at their own size, then their tile's). Pushed in by that
        // frame, a new Terminal stayed over its neighbour, at its tile's
        // size but where its first frame had fitted (auto-fuzz, seed 7).
        // (Asked only of one that would move: nothing more on every
        // commit.)
        if (x, y) != (geo.loc.x, geo.loc.y) && !Self::drawn_otherwise(window, geo.size) {
            self.space.relocate_element(window, loc + Point::from((x - geo.loc.x, y - geo.loc.y)));
        }
    }

    /// Neither in a tile nor zoomed (wholly or along an axis): a window of
    /// its own size, where it was put.
    pub(crate) fn own_size(&self, window: &WindowElement) -> bool {
        of_own_size(Self::tiled(window).is_some(), self.is_zoomed(window), Self::zoomed_along(window).is_some(), Self::zoomed_to_part(window))
    }

    /// Fit a window to the display it is on now: re-tile or re-zoom it
    /// there (along its axis, if it is zoomed along one), else shrink it
    /// to fit and bring its tab into view. A window that fits and can be
    /// reached stays exactly where it is, even hanging off an edge, as
    /// people leave windows: this runs whenever a window comes back
    /// (from another workspace, from being hidden) and when displays
    /// change, and nothing should move then for no reason.
    pub fn refit(&mut self, window: &WindowElement) {
        // Full screen, it fills its display at the display's size (kept so
        // as the scale changes, `shell::mod`): its tile or own frame waits
        // for it to leave full screen. (Put back in its tile as it came
        // back to its workspace, a full-screen Viewer drew its tile's size
        // over the whole display, black around it; tile-qa.)
        if window.meta().fullscreen.get() {
            return;
        }
        // Compared with where it is heading (`heading_frame`), not with
        // what it last drew: an app slow to answer (Spotify behind other
        // windows, a frame callback a second) still drew the size it had
        // before it was last asked, so Deskbar folded away and back
        // within that time found it "already" at the room's size, asked
        // nothing, and it went on to draw the folded room's width, under
        // Deskbar for good.
        // (Zoomed first: a tiled window can be zoomed, and stays so.)
        if self.is_zoomed(window) {
            if let Some(area) = self.zoom_area(window)
                && self.heading_frame(window) != Some(area)
            {
                self.zoom_window(window);
            }
            return;
        }
        if let Some(tile) = Self::tiled(window) {
            self.retile(window, tile);
            return;
        }
        // A step of a glide can already fit while its destination no
        // longer does. Compare the fit with where the glide will end.
        let destination = || self.glide_goal(window).map(|(frame, _)| frame).or_else(|| self.heading_frame(window));
        // (Zoomed to a part: that part of the room as it is now.)
        if let Some(frame) = self.part_zoom_frame(window) {
            if destination() != Some(frame) {
                self.set_frame(window, frame, false);
            }
            return;
        }
        if let Some(z) = Self::zoomed_along(window) {
            let (Some(area), Some(frame)) = (self.zoom_area(window), destination()) else { return };
            let fitted = zoom_along(frame, area, z.axis);
            if fitted != frame {
                self.set_frame(window, fitted, false);
            }
            return;
        }
        // Not drawn yet, its frame is its decoration alone: grown from
        // that to the least its app needs, it was told that size (Disk
        // Usage at its least, 600 × 440, the scale changed before its
        // first frame: tools/dev/first-frame-check). It's fitted as it
        // shows, at its own size.
        if window.content_size().is_empty() {
            window.meta().refit_on_map.set(true);
            return;
        }
        // A window of its own size only has to be on the display (the
        // margins are for arranging).
        let area = self.window_output(window).and_then(|o| self.usable_area(&o));
        let (Some(area), Some(frame)) = (area, self.space.element_geometry(window)) else { return };
        // Back up to the least its app needs, as far as there's room: a
        // display that was too small for it (a bigger scale, a smaller
        // screen) squeezed it under that, and a roomier one gives it back.
        let least = super::groups::least_frame(window);
        let size = Size::from((frame.size.w.max(least.w).min(area.size.w), frame.size.h.max(least.h).min(area.size.h)));
        if size == frame.size && in_reach(frame, area) {
            return;
        }
        let loc = Point::from((frame.loc.x.clamp(area.loc.x, area.loc.x + area.size.w - size.w), frame.loc.y.clamp(area.loc.y, area.loc.y + area.size.h - size.h)));
        if size != frame.size {
            self.set_frame(window, Rectangle::new(loc, size), false);
        } else if loc != frame.loc {
            self.space.relocate_element(window, loc);
        }
    }

    /// Windows on a display on this workspace, back to front; a group
    /// counts as its front window (the rest follow it).
    pub(super) fn windows_on(&self, output: &Output) -> Vec<WindowElement> {
        let all: Vec<WindowElement> = self.space.elements().cloned().collect();
        all.into_iter().filter(|w| self.window_output(w).as_ref() == Some(output) && !self.behind_in_group(w)).collect()
    }

    fn placed(&self, windows: &[WindowElement]) -> Vec<Placed> {
        windows
            .iter()
            .filter_map(|w| {
                Some(Placed {
                    window: w.clone(),
                    frame: self.space.element_geometry(w)?,
                    tile: Self::tiled(w),
                    part: Self::custom_part(w),
                    pre: w.user_data().get::<PreZoom>().and_then(|p| *p.0.borrow()),
                    zoomed: self.is_zoomed(w),
                    along: Self::zoomed_along(w),
                    zoomed_from: w.user_data().get::<ZoomedFrom>().and_then(|f| *f.0.borrow()),
                    tab_offset: w.decoration().tab_offset,
                    to_part: Self::part_zoomed(w),
                })
            })
            .collect()
    }

    /// Keep how `windows` are now, for Undo Window Arrangement, the step
    /// called `name` (Undo Cascade).
    pub(super) fn remember_arrangement(&mut self, windows: &[WindowElement], name: &str) {
        self.auto_forget_undo();
        self.arranged = self.placed(windows);
        self.arranged_among = self.display_frames();
        self.arrangement_step(name, ArrangedKind::Placed);
    }

    /// The last arrangement is now `name` (of `kind`), not undone: said to
    /// those who show it (Deskbar's menu).
    pub fn arrangement_step(&mut self, name: &str, kind: ArrangedKind) {
        self.arrangement = Some(Arranged { name: name.to_owned(), kind, undone: false });
        self.tell_arrangement();
    }

    /// What Undo and Redo Window Arrangement would do, by name.
    pub fn arrangement_names(&self) -> (Option<String>, Option<String>) {
        match &self.arrangement {
            Some(a) if a.undone => (None, Some(a.name.clone())),
            Some(a) => (Some(a.name.clone()), None),
            None => (None, None),
        }
    }

    fn tell_arrangement(&mut self) {
        let (undo, redo) = self.arrangement_names();
        self.ipc.broadcast(olo_protocol::Event::ArrangementUndoChanged { undo, redo });
    }

    /// `windows` about to move to another workspace or display: where each
    /// is now kept as the step `name` (Undo Move to Workspace 2).
    pub fn remember_moves(&mut self, windows: &[WindowElement], name: &str) {
        let was = windows.iter().map(|w| (w.clone(), self.display_of(w).map(|o| o.name()), self.workspace_of(w))).collect();
        self.auto_forget_undo();
        self.arrangement_step(name, ArrangedKind::Moved(was));
    }

    /// Undo Window Arrangement (⌃⌘Z): the last arrangement taken back
    /// (nothing if it's undone already: Redo puts it again).
    pub fn undo_window_arrangement(&mut self) {
        if self.arrangement.as_ref().is_some_and(|a| !a.undone) {
            self.arrangement_back(true);
        }
    }

    /// Redo Window Arrangement (⇧⌃⌘Z): the arrangement undone put again.
    pub fn redo_window_arrangement(&mut self) {
        if self.arrangement.as_ref().is_some_and(|a| a.undone) {
            self.arrangement_back(false);
        }
    }

    /// The last arrangement swapped with how things are (each kind keeps
    /// what it takes back, and takes back to the other way after), now
    /// `undone` or not.
    fn arrangement_back(&mut self, undone: bool) {
        let Some(mut a) = self.arrangement.take() else { return };
        match std::mem::replace(&mut a.kind, ArrangedKind::Placed) {
            ArrangedKind::Placed => {
                self.undo_arrangement();
                a.kind = ArrangedKind::Placed;
            }
            ArrangedKind::Auto => {
                let turned_on = self.auto_turned_on_undo();
                if !self.auto_undo() {
                    return;
                }
                a.kind = match turned_on {
                    Some((ws, outputs)) => ArrangedKind::AutoOn(ws, outputs),
                    None => ArrangedKind::Auto,
                };
            }
            // Redo of turning auto-tiling on: turning it on again (which is
            // a step of its own, as it was).
            ArrangedKind::AutoOn(ws, outputs) => {
                for o in self.space.outputs().filter(|o| outputs.contains(&o.name())).cloned().collect::<Vec<_>>() {
                    self.set_windowing_mode(olo_protocol::WindowingMode::AutoTiling, Some(ws), Some(o));
                }
                return;
            }
            ArrangedKind::Moved(was) => {
                let now: Vec<(WindowElement, Option<String>, u32)> = was
                    .iter()
                    .filter(|(w, _, _)| self.space.elements().any(|e| e == w) || self.parked.0.borrow().contains(w))
                    .map(|(w, _, _)| (w.clone(), self.display_of(w).map(|o| o.name()), self.workspace_of(w)))
                    .collect();
                for (w, output, ws) in &was {
                    let to = output.as_ref().and_then(|n| self.space.outputs().find(|o| &o.name() == n).cloned());
                    match to {
                        Some(to) => self.move_to_display_workspace(w, &to, *ws),
                        None => self.move_to_workspace(w, *ws),
                    }
                }
                a.kind = ArrangedKind::Moved(now);
            }
        }
        a.undone = undone;
        info!(name = a.name, undone, "window arrangement taken back");
        self.arrangement = Some(a);
        self.tell_arrangement();
    }

    /// Every window the last arrangement moved back where and how big it
    /// was (those still open); again, as the arrangement had them.
    pub fn undo_arrangement(&mut self) {
        let before = std::mem::take(&mut self.arranged);
        let among = std::mem::take(&mut self.arranged_among);
        let windows: Vec<WindowElement> = before.iter().map(|p| p.window.clone()).filter(|w| self.space.element_location(w).is_some()).collect();
        let now = self.placed(&windows);
        // The displays as they were: each back exactly where it was (out
        // past an edge too, as it was left); else where it can be reached.
        let same_displays = among == self.display_frames();
        for p in &before {
            if !windows.contains(&p.window) {
                continue;
            }
            // Where its display is now, if that moved since.
            let delta = self.display_moved(p.frame, &among);
            let shift = |r: Rectangle<i32, Logical>| Rectangle::new(r.loc + delta, r.size);
            let p = &Placed { frame: shift(p.frame), pre: p.pre.map(shift), zoomed_from: p.zoomed_from.map(shift), along: p.along.map(|z| ZoomedAlong { from: shift(z.from), ..z }), ..p.clone() };
            if p.zoomed {
                self.zoom_window(&p.window);
            } else {
                let frame = if same_displays { p.frame } else { self.put_back_at(p.frame) };
                self.set_frame(&p.window, frame, false);
            }
            Self::set_tiled(&p.window, p.tile);
            Self::set_part(&p.window, p.tile.and(p.part));
            Self::set_zoomed_along(&p.window, p.along);
            Self::set_zoomed_to_part(&p.window, p.to_part);
            p.window.user_data().insert_if_missing(PreZoom::default);
            p.window.user_data().get::<PreZoom>().unwrap().0.replace(p.pre);
            p.window.user_data().insert_if_missing(ZoomedFrom::default);
            p.window.user_data().get::<ZoomedFrom>().unwrap().0.replace(p.zoomed_from);
            p.window.decoration().tab_offset = p.tab_offset;
        }
        info!(windows = windows.len(), "undid an arrangement");
        self.arranged = now;
        self.arranged_among = self.display_frames();
    }

    /// Every window on the active display at the top left of it, stacked
    /// with their tabs side by side along the top (as BeOS people slid
    /// them by hand), in the order their tabs are now from the left. Each
    /// starts where the tab before it ends and is narrowed so it stops
    /// beside Deskbar, but never below a quarter of the display (so four
    /// always fit, narrower ones more); past that the rest go as far
    /// right as they fit, their tabs slid along them to keep stepping
    /// right, and overlap only when there's no room left for them.
    /// `keep`: all but that window, left where it is.
    pub fn fan_out(&mut self, keep: Option<&WindowElement>) {
        let Some(output) = self.arranged_output(keep) else { return };
        let (Some(area), Some(screen)) = (self.tile_area(&output), self.space.output_geometry(&output)) else { return };
        let (windows, kept) = self.windows_to_arrange(&output, keep);
        // (Remembered even if there is nothing to arrange: Undo then has
        // nothing to undo, rather than redoing the arrangement before.)
        self.remember_arrangement(&windows, "Fan Out");
        if windows.is_empty() {
            return;
        }
        let tab_x = |s: &Self, w: &WindowElement| {
            let at = s.space.element_location(w).unwrap_or_default();
            let (title, size) = (w.window_label(), w.geometry().size);
            at.x + w.decoration().tab_layout(&title, size).x
        };
        let mut order: Vec<(i32, usize, WindowElement)> = windows.iter().enumerate().map(|(z, w)| (tab_x(self, w), windows.len() - z, w.clone())).collect();
        order.sort_by_key(|(x, z, _)| (*x, *z));
        let narrowest = screen.size.w / 4;
        let right = area.loc.x + area.size.w;
        let mut x = area.loc.x;
        for (_, _, w) in &order {
            let own = self.own_frame(w).unwrap_or_default().size;
            // Its tab as wide as its title wants (as on a wide window).
            let tab = {
                let title = w.window_label();
                let mut d = w.decoration();
                d.tab_offset = 0;
                d.tab_layout(&title, Size::from((area.size.w, 1))).width
            };
            // No narrower than it can be (or it would grow past Deskbar).
            let min = self.min_frame(w);
            let width = own.w.min((right - x).max(narrowest)).min(area.size.w).max(min.w).max(1);
            let at = x.min(right - width).max(area.loc.x);
            let height = own.h.min(area.size.h).max(min.h).max(1);
            // Pushed left of where its tab should go: its tab slides along
            // to there, as far as the window is wide.
            let offset = (x - at).clamp(0, (width - tab).max(0));
            Self::set_tiled(w, None);
            if let Some(p) = w.user_data().get::<PreZoom>() {
                p.0.borrow_mut().take();
            }
            self.set_frame(w, Rectangle::new(Point::from((at, area.loc.y)), Size::from((width, height))), false);
            w.decoration().tab_offset = offset;
            x = at + offset + tab;
        }
        self.bring_back(kept);
        info!(windows = order.len(), "fanned out");
    }

    /// The display an arranging command works on: the kept window's, else
    /// the active one.
    fn arranged_output(&self, keep: Option<&WindowElement>) -> Option<Output> {
        keep.and_then(|w| self.window_output(w)).or_else(|| self.active_output())
    }

    /// The windows on `output` an arranging command moves: all of them,
    /// or all but `keep`, which it hands back if it is there.
    fn windows_to_arrange(&self, output: &Output, keep: Option<&WindowElement>) -> (Vec<WindowElement>, Option<WindowElement>) {
        let mut windows = self.windows_on(output);
        let kept = keep.filter(|k| windows.contains(k)).cloned();
        windows.retain(|w| Some(w) != kept.as_ref());
        (windows, kept)
    }

    /// The window an arrangement left alone, in front and focused again.
    fn bring_back(&mut self, kept: Option<WindowElement>) {
        if let Some(w) = kept {
            self.space.raise_element(&w, false);
            self.focus_window(&w);
        }
    }

    /// Every window on the active display in a grid, in reading order of
    /// where they are now; the rolled-up ones fanned out in one cell.
    pub fn tile_all(&mut self) {
        let Some(output) = self.active_output() else { return };
        let Some(area) = self.tile_area(&output) else { return };
        let mut windows = self.windows_on(&output);
        self.remember_arrangement(&windows, "Tile All");
        windows.sort_by_key(|w| {
            let g = self.space.element_geometry(w).unwrap_or_default();
            (g.loc.y + g.size.h / 2, g.loc.x + g.size.w / 2)
        });
        self.tile_grid(area, &windows);
        info!(windows = windows.len(), "tiled all");
    }

    /// `windows` (in reading order) tiled in a grid over `area`, a cell
    /// each, except the rolled-up ones: those share the last cell, fanned
    /// out in it (`fan_in`), rather than each leaving a cell nearly empty.
    fn tile_grid(&mut self, area: Rectangle<i32, Logical>, windows: &[WindowElement]) {
        let (rolled, open): (Vec<WindowElement>, Vec<WindowElement>) = windows.iter().cloned().partition(|w| w.rolled());
        let mut cells = grid(area, open.len() + usize::from(!rolled.is_empty()), self.tile_gap());
        let shared = if rolled.is_empty() { None } else { cells.pop() };
        for (w, cell) in open.iter().zip(cells) {
            self.set_frame(w, cell, true);
            self.set_cell(w, area, cell);
        }
        let Some(cell) = shared else { return };
        let tabs: Vec<i32> = rolled
            .iter()
            .map(|w| {
                let (title, content) = (w.window_label(), w.inner_size(cell.size));
                let mut d = w.decoration();
                d.tab_offset = 0;
                d.tab_layout(&title, content).width
            })
            .collect();
        for (w, (frame, offset)) in rolled.iter().zip(fan_in(cell, &tabs, olo_theme::deco::TAB_HEIGHT)) {
            let min = self.min_frame(w);
            let size = Size::from((frame.size.w.max(min.w), frame.size.h.max(min.h)));
            // Wider than the cell (an app's least width): as far left as
            // it must go to stay in the area, its tab kept where the fan
            // put it (moved with its frame, it lay over the others' tabs).
            let x = frame.loc.x.min(area.loc.x + area.size.w - size.w).max(area.loc.x);
            let frame = Rectangle::new(Point::from((x, frame.loc.y)), size);
            self.set_frame(w, frame, true);
            self.set_cell(w, area, frame);
            w.decoration().tab_offset = offset + cell.loc.x - x;
        }
    }

    /// Every resizable window on the active display zoomed; if they all
    /// are, every one unzoomed (back into its tile or cell, if it had
    /// one, as Zoom does).
    pub fn zoom_all(&mut self) {
        let Some(output) = self.active_output() else { return };
        let windows: Vec<WindowElement> = self.windows_on(&output).into_iter().filter(resizable).collect();
        self.remember_arrangement(&windows, "Zoom All");
        if windows.is_empty() {
            return;
        }
        let unzoom = windows.iter().all(|w| self.is_zoomed(w));
        for w in &windows {
            match (unzoom, self.is_zoomed(w)) {
                (true, _) => self.unzoom_window(w),
                (false, false) => self.zoom_window(w),
                _ => {}
            }
        }
        info!(windows = windows.len(), unzoom, "zoomed all");
    }

    /// The active display, the area tiling uses on it, and its windows,
    /// front first: what an arranger (`Request::Arrange`) works with.
    pub fn arrangement(&self) -> Option<(Output, Rectangle<i32, Logical>, Vec<WindowElement>)> {
        let output = self.active_output()?;
        let area = self.tile_area(&output)?;
        let mut windows = self.windows_on(&output);
        windows.reverse();
        Some((output, area, windows))
    }

    /// Windows of the active display put in parts of its tiling area (an
    /// arranger's answer), as Tile All puts them in cells: undoable, and
    /// tiled so their edges move together. A window that floats (an
    /// alert, a dialog, a fixed-size panel such as Preferences ▸
    /// Terminal, one tagged floating or floated by hand: what tiling
    /// never puts in a tile) is left as it is, and the rest are never
    /// made smaller than their apps draw them, given way inwards as a
    /// tile is (`arranged_frame`). (Put in a quarter, Preferences'
    /// fixed-size panels were laid out at a size they can't be drawn at,
    /// a field collapsed to nothing and check boxes over the columns
    /// beside them, and Speed Test's too: QA, 2026-11-28.) How many it
    /// placed, and how many of those asked for it left floating.
    pub fn arrange(&mut self, plan: ArrangePlan) -> (usize, usize) {
        let ArrangePlan { area, placed, floating, own, .. } = plan;
        if placed.is_empty() {
            return (0, floating);
        }
        // (Undo puts back the windows placed, not the others on the
        // display: a panel it left floating, moved by hand since, went
        // back where it had been: review, 2026-11-28.)
        let mut windows: Vec<WindowElement> = Vec::new();
        for (w, ..) in &placed {
            if !windows.contains(w) {
                windows.push(w.clone());
            }
        }
        self.remember_arrangement(&windows, "Arrangement");
        // (Those Focus zoomed, at the frames leaving it gave them back:
        // the space still has the zoomed buffers' sizes, their programs
        // yet to answer, and Undo put a window back zoomed-sized where it
        // had been: review, 2026-11-28.)
        for p in &mut self.arranged {
            if let Some(frame) = own_frame_of(&p.window, &own) {
                p.frame = frame;
            }
        }
        for (w, cell, frame) in &placed {
            self.set_frame(w, *frame, true);
            self.set_cell(w, area, *cell);
        }
        info!(windows = placed.len(), floating, "arranged");
        (placed.len(), floating)
    }

    /// What `arrange` would do with an arranger's answer, nothing changed
    /// yet: the windows of the active display it names that it can put in
    /// their parts (each with its part and frame), and how many of those
    /// it names float. (So one it can do nothing with is refused before
    /// anything is done for it: Focus left for Standard, its windows put
    /// back: review, 2026-11-28.)
    pub fn plan_arrangement(&self, placements: &[olo_protocol::Placement]) -> ArrangePlan {
        let Some((_, area, windows)) = self.arrangement() else { return ArrangePlan { area: Rectangle::default(), placed: Vec::new(), floating: 0, own: Vec::new(), conflict: false } };
        let gap = self.tile_gap();
        let mut floating = 0;
        // (Each window that tiles, its part and its least frame.)
        type Asked = (WindowElement, Rectangle<i32, Logical>, Size<i32, Logical>);
        let mut asked: Vec<Asked> = Vec::new();
        for p in placements {
            let Some(w) = windows.iter().find(|w| w.meta().id == p.id) else { continue };
            let fraction = placement_fraction(p);
            // (One full screen is left as it is too: placed as it was,
            // it was told a tile's size and kept full screen, the tile's
            // bookkeeping and the screen's at odds: review, 2026-11-28.)
            let tiles = resizable(w) && !self.floats(w) && !w.meta().fullscreen.get();
            if tiles {
                asked.push((w.clone(), part(area, fraction, gap), self.least_frame(w)));
            } else {
                info!(window = w.id(), app_id = w.app_id(), "arranging: it floats, left as it is");
                floating += 1;
            }
        }
        // Settled together: a shared edge moved where one needs the room
        // and its neighbour has it, the cells kept as settled (put back in
        // them later, `retile` gives way again from there); refused where
        // they still overlap.
        let cells: Vec<Rectangle<i32, Logical>> = asked.iter().map(|(_, cell, _)| *cell).collect();
        let leasts: Vec<Size<i32, Logical>> = asked.iter().map(|(.., least)| *least).collect();
        let (placed, conflict) = match settle_cells(&cells, &leasts, area, gap) {
            Some(frames) => (asked.into_iter().zip(frames).map(|((w, ..), frame)| (w, frame, frame)).collect::<Vec<_>>(), false),
            None => {
                info!(windows = asked.len(), "arranging: at their least sizes the parts overlap: refused");
                (asked.into_iter().map(|(w, cell, _)| (w, cell, cell)).collect(), true)
            }
        };
        // What leaving Focus gives each placed window back (`unzoom_window`),
        // when the arrangement will leave it (`arranging`).
        let leaving = self.active_output().is_some_and(|o| self.mode_now(&o) == olo_protocol::WindowingMode::Focus);
        let own = if leaving { placed.iter().filter_map(|(w, ..)| Some((w.clone(), self.unzoomed_frame(w)?))).collect() } else { Vec::new() };
        ArrangePlan { area, placed, floating, own, conflict }
    }

    /// The frame a window Focus zoomed goes back to as Focus is left
    /// (`unzoom_window`): the one it was zoomed from, else its own before;
    /// None if it isn't so zoomed, or has a tile to go back to.
    fn unzoomed_frame(&self, window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        if !window.meta().focus_zoomed.get() || !self.is_zoomed(window) || Self::tiled(window).is_some() {
            return None;
        }
        let from = window.user_data().get::<ZoomedFrom>().and_then(|z| *z.0.borrow());
        let pre = window.user_data().get::<PreZoom>().and_then(|p| *p.0.borrow());
        from.or(pre).map(|r| self.put_back_at(r))
    }

    /// The resizable windows of app `app_id` on this workspace (not its
    /// alerts or other fixed-size panels) in a grid on the active display,
    /// in front, in reading order of where they are now: an app showing
    /// all its documents at once (Terminal's groups). False if it has none.
    pub fn tile_app(&mut self, app_id: &str) -> bool {
        let Some(output) = self.active_output() else { return false };
        let Some(area) = self.tile_area(&output) else { return false };
        let mut windows: Vec<WindowElement> = self.space.elements().filter(|w| w.app_id() == app_id && resizable(w) && !self.behind_in_group(w)).cloned().collect();
        if windows.is_empty() {
            return false;
        }
        self.remember_arrangement(&windows, "Show All");
        windows.sort_by_key(|w| {
            let g = self.space.element_geometry(w).unwrap_or_default();
            (g.loc.y + g.size.h / 2, g.loc.x + g.size.w / 2)
        });
        self.tile_grid(area, &windows);
        for w in &windows {
            self.space.raise_element(w, false);
        }
        if let Some(front) = windows.last() {
            self.focus_window(front);
        }
        info!(app_id, windows = windows.len(), "tiled an app's windows");
        true
    }

    /// Every window on the active display stacked diagonally from the top
    /// left, as they open, front-most last; each its own size where it
    /// fits. `keep`: all but that window, left where it is, in front.
    pub fn cascade_all(&mut self, keep: Option<&WindowElement>) {
        let Some(output) = self.arranged_output(keep) else { return };
        let Some(area) = self.tile_area(&output) else { return };
        let (windows, kept) = self.windows_to_arrange(&output, keep);
        self.remember_arrangement(&windows, "Cascade");
        let n = windows.len() as i32;
        for (i, w) in windows.iter().enumerate() {
            let step = if n > 1 { CASCADE.min((area.size.h / 3) / (n - 1)).max(4) } else { 0 };
            let at = area.loc + Point::from((i as i32 * step, i as i32 * step));
            let own = self.own_frame(w).unwrap_or_default();
            let room: Size<i32, Logical> = Size::from((area.size.w - (at.x - area.loc.x), area.size.h - (at.y - area.loc.y)));
            let size = Size::from((own.size.w.min(room.w).max(1), own.size.h.min(room.h).max(1)));
            Self::set_tiled(w, None);
            if let Some(p) = w.user_data().get::<PreZoom>() {
                p.0.borrow_mut().take();
            }
            self.set_frame(w, Rectangle::new(at, size), false);
            self.space.raise_element(w, false);
        }
        if kept.is_some() {
            self.bring_back(kept);
        } else if let Some(front) = windows.last() {
            self.focus_window(front);
        }
    }

    /// Hide every window on this workspace; again, bring them back.
    pub fn show_desktop(&mut self) {
        let hidden: Vec<WindowElement> = std::mem::take(&mut self.desktop_shown);
        let back: Vec<WindowElement> = hidden.into_iter().filter(|w| w.meta().minimized.get() && self.parked.0.borrow().contains(w)).collect();
        if !back.is_empty() {
            for w in &back {
                self.restore(w);
            }
            return;
        }
        let visible: Vec<WindowElement> = self.space.elements().cloned().collect();
        for w in visible.iter().rev() {
            self.minimize(w);
        }
        self.desktop_shown = visible;
    }

    /// After displays came or went: windows left on none go to the main
    /// display, cascaded; the rest are fitted to the display they are on
    /// (re-tiled, re-zoomed, or shrunk to fit).
    pub fn rehome_windows(&mut self) {
        // A change of layout can put a parked window on another display
        // when its original display is missing (display_of).
        self.sight_changed = true;
        let all: Vec<WindowElement> = self.space.elements().cloned().collect();
        for w in &all {
            self.rehome_window(w);
        }
        // The pointer too, if it was on a display that's gone.
        let pointer = self.pointer.current_location();
        if self.space.output_under(pointer).next().is_none()
            && let Some(g) = self.main_output().and_then(|o| self.space.output_geometry(&o))
        {
            self.warp_pointer((g.loc + g.size.downscale(2).to_point()).to_f64());
        }
    }

    fn on_a_display(&self, r: Rectangle<i32, Logical>) -> bool {
        self.space.outputs().any(|o| self.space.output_geometry(o).is_some_and(|g| g.overlaps(r)))
    }

    /// Where a remembered frame goes back to (Restore, unzooming, undoing
    /// an arrangement): just there while some of its top edge is on a
    /// display to take hold of, as the person may have left it hanging
    /// off one; else brought into reach ([`Self::reachable`]).
    pub(crate) fn put_back_at(&self, frame: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        let top = Rectangle::new(frame.loc, Size::from((frame.size.w, olo_theme::deco::TAB_HEIGHT.min(frame.size.h))));
        let held = self.space.outputs().filter_map(|o| self.space.output_geometry(o)).any(|g| top.intersection(g).is_some_and(|r| r.size.w >= GRAB.min(frame.size.w) && r.size.h >= top.size.h));
        if held { frame } else { self.reachable(frame) }
    }

    /// A window back from another workspace or from being hidden:
    /// rehomed if the displays changed while it was away, else just as
    /// it was (only re-tiled or re-zoomed, if the room for that changed:
    /// the Deskbar may have moved). A window someone made bigger than its
    /// display, across two, stays so.
    pub fn welcome_back(&mut self, w: &WindowElement, displays_changed: bool) {
        if displays_changed {
            self.rehome_window(w);
        } else if Self::tiled(w).is_some() || self.is_zoomed(w) || Self::zoomed_along(w).is_some() || Self::zoomed_to_part(w) {
            self.refit(w);
        }
    }

    /// The space around arranged windows changed (`Settings::tiling`):
    /// tiled and zoomed windows on this workspace take their places again
    /// with it, at once; the rest when they come back (`welcome_back`).
    pub fn tiling_space_changed(&mut self) {
        self.auto.changed();
        let all: Vec<WindowElement> = self.space.elements().filter(|w| !self.behind_in_group(w)).cloned().collect();
        for w in &all {
            self.welcome_back(w, false);
        }
    }

    /// One window (mapped): onto the main display if it is on none, then
    /// fitted to the display it is on.
    pub fn rehome_window(&mut self, w: &WindowElement) {
        let Some(frame) = self.space.element_geometry(w) else { return };
        if !self.on_a_display(frame) {
            let Some(main) = self.main_output() else { return };
            let slot = self.free_cascade_slot(&main, w);
            info!(window = w.id(), "window to the main display");
            // Smaller if it would run off the display from there.
            let area = self.usable_area(&main).unwrap_or_default();
            let room: Size<i32, Logical> = Size::from((area.loc.x + area.size.w - slot.x, area.loc.y + area.size.h - slot.y));
            self.space.relocate_element(w, slot);
            if (frame.size.w > room.w || frame.size.h > room.h) && room.w > area.size.w / 2 && room.h > area.size.h / 2 {
                self.set_frame(w, Rectangle::new(slot, Size::from((frame.size.w.min(room.w), frame.size.h.min(room.h)))), false);
            }
        }
        // Its own frame (for Restore) goes along if it was elsewhere.
        let pre = w.user_data().get::<PreZoom>().and_then(|p| *p.0.borrow());
        if let Some(r) = pre
            && !self.on_a_display(r)
            && let Some(at) = self.space.element_location(w)
        {
            w.user_data().get::<PreZoom>().unwrap().0.replace(Some(Rectangle::new(at, r.size)));
        }
        if let Some(z) = Self::zoomed_along(w)
            && !self.on_a_display(z.from)
            && let Some(at) = self.space.element_location(w)
        {
            Self::set_zoomed_along(w, Some(ZoomedAlong { from: Rectangle::new(at, z.from.size), ..z }));
        }
        self.refit(w);
    }
}

/// `frame` grown to `least` where it is smaller, kept inside `area` as
/// far as it fits (else at its start).
fn give_way(frame: Rectangle<i32, Logical>, least: Size<i32, Logical>, area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let size = Size::from((frame.size.w.max(least.w), frame.size.h.max(least.h)));
    if size == frame.size {
        return frame;
    }
    let inside = |pos: i32, len: i32, lo: i32, span: i32| if len <= span { pos.clamp(lo, lo + span - len) } else { lo };
    Rectangle::new(Point::from((inside(frame.loc.x, size.w, area.loc.x, area.size.w), inside(frame.loc.y, size.h, area.loc.y, area.size.h))), size)
}

/// `r`, a frame in display area `src`, at the same place in `dst`, as
/// big as fits: each edge's share of the room left over kept (the left
/// third, the middle, against the right edge).
pub fn same_place(r: Rectangle<i32, Logical>, src: Rectangle<i32, Logical>, dst: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let size = Size::from((r.size.w.min(dst.size.w), r.size.h.min(dst.size.h)));
    let rel = |v: i32, origin: i32, len: i32, dlen: i32, size: i32| {
        let f = (v - origin) as f32 / (len - size).max(1) as f32;
        (f.clamp(0.0, 1.0) * (dlen - size).max(0) as f32).round() as i32
    };
    let loc = dst.loc + Point::from((rel(r.loc.x, src.loc.x, src.size.w, dst.size.w, size.w), rel(r.loc.y, src.loc.y, src.size.h, dst.size.h, size.h)));
    Rectangle::new(loc, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Zoom to 75% and 50%: that much of the tiling area each way, in
    /// its middle; a window with a largest size centred at it; one whose
    /// least is more, at its least; never past the area.
    #[test]
    fn zoomed_to_a_part_of_the_display() {
        let area = Rectangle::new(Point::from((8, 8)), Size::from((1096, 784)));
        let none = Size::default();
        assert_eq!(part_frame(area, 0.75, none, none), Rectangle::new(Point::from((145, 106)), Size::from((822, 588))));
        assert_eq!(part_frame(area, 0.5, none, none), Rectangle::new(Point::from((282, 204)), Size::from((548, 392))));
        // A largest size: centred at it (each way it has one).
        assert_eq!(part_frame(area, 0.75, none, Size::from((500, 0))), Rectangle::new(Point::from((306, 106)), Size::from((500, 588))));
        // A least size more than the part: at the least, still centred.
        assert_eq!(part_frame(area, 0.5, Size::from((700, 300)), none), Rectangle::new(Point::from((206, 204)), Size::from((700, 392))));
        // Never past the area, whatever it asks.
        assert_eq!(part_frame(area, 0.5, Size::from((2000, 2000)), none), area);
    }

    /// Restore after full screen, Focus or a zoom: the own frame a zoom
    /// kept first; full screen, where it was with its decoration round its
    /// content again (no offset added: the place saved is its frame's);
    /// else nothing kept (its frame as it is). (Astra's and Neon's reviews,
    /// 2026-11-29: a 650 × 511 frame came back 640 × 480, and a tiled
    /// window that went full screen came back at its tile's size.)
    #[test]
    fn restore_goes_back_to_the_frame_it_had() {
        let r = |x, y, w, h| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
        let deco = Size::<i32, Logical>::from((10, 31));
        let before = Some(r(72, 64, 640, 480));
        assert_eq!(frame_to_go_back_to(None, before, true, deco), Some(r(72, 64, 650, 511)), "full screen: its frame round its content");
        assert_eq!(frame_to_go_back_to(None, before, true, Size::default()), Some(r(72, 64, 640, 480)), "one that draws its own frame");
        let kept = Some(r(100, 90, 700, 500));
        assert_eq!(frame_to_go_back_to(kept, before, true, deco), kept, "a zoom's own frame first");
        assert_eq!(frame_to_go_back_to(None, before, false, deco), None, "not full screen: its frame as it is");
    }

    /// A least frame has a point of content each way and its decoration;
    /// a largest frame its decoration where it has a largest; neither
    /// wraps round for an app that says a huge size (Astra's review,
    /// 2026-11-29).
    #[test]
    fn least_and_largest_frames_hold_their_decoration() {
        let deco = Size::<i32, Logical>::from((10, 31));
        assert_eq!(least_outer(Size::from((0, 0)), deco), Size::from((11, 32)), "no least said: a point of content");
        assert_eq!(least_outer(Size::from((300, 200)), deco), Size::from((310, 231)));
        assert_eq!(least_outer(Size::from((i32::MAX, i32::MAX - 5)), deco), Size::from((i32::MAX, i32::MAX)), "saturating");
        assert_eq!(most_outer(Size::from((600, 0)), deco), Size::from((610, 0)), "no largest that way: none");
        assert_eq!(most_outer(Size::from((i32::MAX, 400)), deco), Size::from((i32::MAX, 431)));
    }

    /// A window zoomed to a part isn't of its own size, and follows its
    /// display to another as a tile does (Astra's and Neon's reviews,
    /// 2026-11-29).
    #[test]
    fn a_part_zoom_is_the_displays_not_its_own() {
        assert!(of_own_size(false, false, false, false));
        assert!(!of_own_size(false, false, false, true), "zoomed to a part");
        assert!(!of_own_size(true, false, false, false) && !of_own_size(false, true, false, false) && !of_own_size(false, false, true, false));
        assert!(follows_display(false, false, true), "zoomed to a part");
        assert!(follows_display(true, false, false) && follows_display(false, true, false));
        assert!(!follows_display(false, false, false));
    }

    /// With no gap, two cells meeting only at a corner (diagonal quarters)
    /// face nothing and settle apart; a decorated window's least is a
    /// point of content and its frame, so a remainder smaller than that is
    /// refused (Astra's and Neon's reviews, 2026-11-29).
    #[test]
    fn cells_at_a_corner_settle_apart_and_a_frame_needs_its_decoration() {
        let r = |x, y, w, h| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
        let area = r(0, 0, 1000, 600);
        let quarters = [r(0, 0, 500, 300), r(500, 300, 500, 300)];
        let wide = [Size::from((700, 100)), Size::from((700, 100))];
        let settled = settle_cells(&quarters, &wide, area, 0).expect("diagonal quarters, each 700 wide: they fit");
        assert_eq!((settled[0].size.w, settled[1].size.w), (700, 700));
        assert!(settled[0].loc.x == 0 && settled[1].loc.x + settled[1].size.w == 1000);
        // A decorated window with no least of its own beside one that
        // takes 995: five points left, eleven needed.
        let halves = [r(0, 0, 500, 600), r(500, 0, 500, 600)];
        let deco = Size::<i32, Logical>::from((10, 31));
        let leasts = [Size::from((995, 100)), least_outer(Size::from((0, 0)), deco)];
        assert_eq!(settle_cells(&halves, &leasts, area, 0), None, "five points can't hold a frame of eleven");
        let leasts = [Size::from((989, 100)), least_outer(Size::from((0, 0)), deco)];
        let fits = settle_cells(&halves, &leasts, area, 0).expect("eleven left: it fits");
        assert_eq!((fits[0].size.w, fits[1].size.w), (989, 11));
    }

    /// Windows arranged side by side settle their shared edges together:
    /// one wider at its least than its half takes the room from the one
    /// beside it, as far as that has room over its own least, and their
    /// frames never overlap; where they would, the batch is refused.
    #[test]
    fn arranged_windows_settle_their_shared_edges() {
        let r = |x, y, w, h| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
        let s = |w, h| Size::<i32, Logical>::from((w, h));
        let area = r(0, 0, 1000, 600);
        // (Astra's case: halves of 1,000 with no gap, least 600 and 300.)
        let halves = [r(0, 0, 500, 600), r(500, 0, 500, 600)];
        assert_eq!(settle_cells(&halves, &[s(600, 100), s(300, 100)], area, 0), Some(vec![r(0, 0, 600, 600), r(600, 0, 400, 600)]));
        // (The one on the right the wider: its near edge moves.)
        assert_eq!(settle_cells(&halves, &[s(300, 100), s(700, 100)], area, 0), Some(vec![r(0, 0, 300, 600), r(300, 0, 700, 600)]));
        // (Nothing short: as asked.)
        assert_eq!(settle_cells(&halves, &[s(200, 100), s(200, 100)], area, 0), Some(halves.to_vec()));
        // (Not room enough over the other's least: refused.)
        assert_eq!(settle_cells(&halves, &[s(600, 100), s(450, 100)], area, 0), None);
        // (With a gap: the gap kept between the settled edges.)
        let gapped = [r(0, 0, 492, 600), r(508, 0, 492, 600)];
        let settled = settle_cells(&gapped, &[s(600, 100), s(300, 100)], area, 16).expect("room for both");
        assert_eq!(settled, vec![r(0, 0, 600, 600), r(616, 0, 384, 600)]);
        // (Down too: a top half too short for its least, over a bottom
        // half with room; and a quarter beside them untouched.)
        let quarters = [r(0, 0, 500, 300), r(0, 300, 500, 300), r(500, 0, 500, 600)];
        let settled = settle_cells(&quarters, &[s(100, 380), s(100, 100), s(100, 100)], area, 0).expect("room below");
        assert_eq!(settled, vec![r(0, 0, 500, 380), r(0, 380, 500, 220), r(500, 0, 500, 600)]);
        // (A window alone too big for its part, nothing beside it: given
        // way inwards, as before.)
        assert_eq!(settle_cells(&[r(800, 0, 200, 600)], &[s(300, 100)], area, 0), Some(vec![r(700, 0, 300, 600)]));
        // (Three columns of 300, at least 400, 300 and 200: the push goes
        // on through the middle one, which has no room, to the last;
        // and the same the other way round.)
        let thirds = [r(0, 0, 300, 600), r(300, 0, 300, 600), r(600, 0, 300, 600)];
        let area3 = r(0, 0, 900, 600);
        assert_eq!(settle_cells(&thirds, &[s(400, 100), s(300, 100), s(200, 100)], area3, 0), Some(vec![r(0, 0, 400, 600), r(400, 0, 300, 600), r(700, 0, 200, 600)]));
        assert_eq!(settle_cells(&thirds, &[s(200, 100), s(300, 100), s(400, 100)], area3, 0), Some(vec![r(0, 0, 200, 600), r(200, 0, 300, 600), r(500, 0, 400, 600)]));
        // (The gap is kept: halves with a gap of 16 at least 500 and 492
        // need 1,008 of 1,000: refused, not grown into the gap.)
        assert_eq!(settle_cells(&gapped, &[s(500, 100), s(492, 100)], area, 16), None);
        // (A T: two cells on the left, one on the right, one line between
        // them all: it goes to the wider left one's least, 650, both left
        // ones with it, nothing left between.)
        let t = [r(0, 0, 500, 300), r(0, 300, 500, 300), r(500, 0, 500, 600)];
        assert_eq!(settle_cells(&t, &[s(600, 100), s(650, 100), s(300, 100)], area, 0), Some(vec![r(0, 0, 650, 300), r(0, 300, 650, 300), r(650, 0, 350, 600)]));
        // (A cell of no width isn't taken: halves, the first at least the
        // whole width, the other saying no least size: refused, not the
        // second given 0 at the right edge: Astra's review, 2026-11-29.)
        assert_eq!(settle_cells(&halves, &[s(1000, 100), s(0, 100)], area, 0), None);
        // (Least sizes past what fits, as big as an i32 holds: refused,
        // not summed past it.)
        assert_eq!(settle_cells(&halves, &[s(i32::MAX, 100), s(i32::MAX, 100)], area, 0), None);
        assert_eq!(settle_cells(&quarters, &[s(100, i32::MAX - 5), s(100, 100), s(100, 100)], area, 0), None);
        // (Cells apart across empty space keep their gap: the left and
        // right thirds with a gap of 16, at least 670 and 322, need
        // 1,008: refused, not 8 between them; at least 700 and 250, there
        // is room, and the one on the right gives way: Neon's review,
        // 2026-11-29.)
        let apart = [r(0, 0, 322, 600), r(678, 0, 322, 600)];
        assert_eq!(settle_cells(&apart, &[s(670, 100), s(322, 100)], area, 16), None);
        assert_eq!(settle_cells(&apart, &[s(700, 100), s(250, 100)], area, 16), Some(vec![r(0, 0, 700, 600), r(716, 0, 284, 600)]));
        // (Two rows split at one place, a full-width row between them:
        // each split its own line, the top's to 600 and the bottom's to
        // 400, not both held to one and refused: Astra's review,
        // 2026-11-29.)
        let rows = [r(0, 0, 500, 300), r(500, 0, 500, 300), r(0, 300, 1000, 100), r(0, 400, 500, 200), r(500, 400, 500, 200)];
        let leasts = [s(600, 1), s(300, 1), s(1, 1), s(300, 1), s(600, 1)];
        assert_eq!(settle_cells(&rows, &leasts, area, 0), Some(vec![r(0, 0, 600, 300), r(600, 0, 400, 300), r(0, 300, 1000, 100), r(0, 400, 400, 200), r(400, 400, 600, 200)]));
        // (Settled again in a narrower area, as Deskbar's coming makes it:
        // halves of 900 at least 600 and 300 are 600 and 300, not two
        // halves of 450 each settled alone and overlapping.)
        let narrower = r(0, 0, 900, 600);
        assert_eq!(settle_cells(&[r(0, 0, 450, 600), r(450, 0, 450, 600)], &[s(600, 100), s(300, 100)], narrower, 0), Some(vec![r(0, 0, 600, 600), r(600, 0, 300, 600)]));
    }

    /// A frame carried to another display: the same place on it, as big
    /// as fits.
    #[test]
    fn same_place_on_another_display() {
        let r = |x, y, w, h| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
        let (src, dst) = (r(0, 0, 2560, 1440), r(2560, 0, 1920, 1200));
        // Top left stays top left; against the right edge stays there; the
        // middle stays the middle.
        assert_eq!(same_place(r(0, 0, 640, 400), src, dst), r(2560, 0, 640, 400));
        assert_eq!(same_place(r(1920, 1040, 640, 400), src, dst), r(2560 + 1280, 800, 640, 400));
        assert_eq!(same_place(r(960, 520, 640, 400), src, dst), r(2560 + 640, 400, 640, 400));
        // Bigger than the room: as big as it.
        assert_eq!(same_place(r(0, 0, 2560, 1440), src, dst), r(2560, 0, 1920, 1200));
    }

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    /// A drag held by its tree goes as far as it may, either way.
    #[test]
    fn a_drag_goes_as_far_as_it_may() {
        assert_eq!(furthest(300, |x| x <= 137), 137);
        assert_eq!(furthest(-300, |x| x >= -42), -42);
        assert_eq!(furthest(80, |_| true), 80);
        assert_eq!(furthest(80, |x| x == 0), 0);
    }

    #[test]
    fn zooming_along_one_axis_keeps_the_other() {
        let area = r(0, 30, 1280, 770);
        let w = r(100, 200, 500, 300);
        assert_eq!(zoom_along(w, area, Axis::Vertical), r(100, 30, 500, 770));
        assert_eq!(zoom_along(w, area, Axis::Horizontal), r(0, 200, 1280, 300));
        // Both ways is the whole area.
        assert_eq!(zoom_along(zoom_along(w, area, Axis::Vertical), area, Axis::Horizontal), area);
        // Partly off the area: pulled in, and no wider than it.
        assert_eq!(zoom_along(r(1000, 0, 500, 300), area, Axis::Vertical), r(780, 30, 500, 770));
        assert_eq!(zoom_along(r(-50, 0, 1500, 300), area, Axis::Vertical), r(0, 30, 1280, 770));
    }

    #[test]
    fn unzooming_along_one_axis_leaves_the_other() {
        let area = r(0, 30, 1280, 770);
        let from = r(100, 200, 500, 300);
        let zoomed = zoom_along(from, area, Axis::Vertical);
        assert!(spans(zoomed, area, Axis::Vertical) && !spans(zoomed, area, Axis::Horizontal));
        assert_eq!(unzoom_along(zoomed, from, Axis::Vertical), from);
        // Moved across while zoomed: it stays where it was moved to.
        let moved = r(400, 30, 500, 770);
        assert_eq!(unzoom_along(moved, from, Axis::Vertical), r(400, 200, 500, 300));
        assert_eq!(unzoom_along(r(0, 50, 1280, 300), from, Axis::Horizontal), r(100, 50, 500, 300));
    }

    #[test]
    fn into_reach_moves_as_little_as_it_takes() {
        let area = r(1280, 0, 960, 540);
        // Above the top: down to it, still hanging off the right.
        assert_eq!(into_reach(r(1907, -32, 937, 434), area), r(1907, 0, 937, 434));
        // Off the right: back to 48 px in.
        assert_eq!(into_reach(r(2300, 100, 400, 300), area), r(2192, 100, 400, 300));
        // Off the left, and below the bottom: its tab comes up.
        assert_eq!(into_reach(r(500, 600, 400, 300), area), r(1280 + 48 - 400, 540 - olo_theme::deco::TAB_HEIGHT, 400, 300));
        // Already in reach, hanging off: left alone.
        let hanging = r(2000, 300, 900, 600);
        assert!(in_reach(hanging, area));
        assert_eq!(into_reach(hanging, area), hanging);
        // Narrower than the reach: all of it across.
        assert_eq!(into_reach(r(2230, 10, 30, 30), area), r(2210, 10, 30, 30));
    }

    #[test]
    fn unzooming_along_puts_back_what_fitting_changed() {
        let area = r(8, 8, 944, 524);
        // Hanging off the left and wider than the area: zooming pulled it
        // in and narrowed it; unzooming puts both back.
        let from = r(-153, 81, 1061, 451);
        let zoomed = zoom_along(from, area, Axis::Vertical);
        assert_eq!(zoomed, r(8, 8, 944, 524));
        assert_eq!(unzoomed_along(zoomed, from, area, Axis::Vertical), from);
        let zoomed = zoom_along(from, area, Axis::Horizontal);
        assert_eq!(unzoomed_along(zoomed, from, area, Axis::Horizontal), from);
        // Moved across since: it stays where it was moved to.
        assert_eq!(unzoomed_along(r(40, 8, 944, 524), from, area, Axis::Vertical), r(40, 81, 944, 451));
    }

    #[test]
    fn halves_leave_the_gap_between_them() {
        let area = r(0, 0, 1000, 600);
        assert_eq!(part(area, Tile::Left.fraction(), 10), r(0, 0, 495, 600));
        assert_eq!(part(area, Tile::Right.fraction(), 10), r(505, 0, 495, 600));
        assert_eq!(part(area, Tile::BottomRight.fraction(), 10), r(505, 305, 495, 295));
        assert_eq!(part(area, Tile::CenterThird.fraction(), 0), r(333, 0, 334, 600));
        assert_eq!(inset(area, 8), r(8, 8, 984, 584));
    }

    #[test]
    fn dragged_parts_come_back_as_they_were() {
        // A part's frame turned back into fractions makes the same frame.
        let area = r(8, 8, 1088, 784);
        for tile in [Tile::Left, Tile::TopRight, Tile::BottomRight, Tile::CenterThird] {
            let frame = part(area, tile.fraction(), 8);
            assert_eq!(part(area, fraction_of(area, frame, 8), 8), frame, "{tile:?}");
        }
        // The left half dragged 130 px narrower stays that size.
        let narrower = with_side(part(area, Tile::Left.fraction(), 8), Side::Right, moved(Side::Left, (130, 0)));
        assert_eq!(narrower.size.w, 540 - 130);
        assert_eq!(part(area, fraction_of(area, narrower, 8), 8), narrower);
        // Growing by 130 to the left moves that side left; the right stays.
        let grown = with_side(r(556, 404, 540, 388), Side::Left, moved(Side::Left, (130, 0)));
        assert_eq!(grown, r(426, 404, 670, 388));
    }

    #[test]
    fn a_neighbour_on_two_sides_follows_both() {
        // Dragging the bottom-right corner of the top-left window: the
        // window to its lower right follows across the bottom (its top)
        // and in line on the right (its right), both at once.
        let links = [(1, r(500, 400, 500, 400), Side::Top, Side::Bottom), (1, r(500, 400, 500, 400), Side::Right, Side::Right), (2, r(0, 400, 492, 400), Side::Top, Side::Bottom)];
        let t = fold_sides(links.into_iter(), (30, -20));
        assert_eq!(t.len(), 2);
        assert_eq!(t[0], (1, r(500, 400, 500, 400), r(500, 380, 530, 420)));
        assert_eq!(t[1], (2, r(0, 400, 492, 400), r(0, 380, 492, 420)));
    }

    #[test]
    fn grids() {
        let area = r(0, 0, 1600, 900);
        assert_eq!(grid(area, 1, 0), [area]);
        assert_eq!(grid(area, 2, 0), [r(0, 0, 800, 900), r(800, 0, 800, 900)]);
        // Three on a wide display: side by side, or two and one wide.
        let three = grid(area, 3, 0);
        assert_eq!(three.len(), 3);
        let covered: i32 = three.iter().map(|c| c.size.w * c.size.h).sum();
        assert_eq!(covered, 1600 * 900);
        // Five: three over two, the bottom two wider.
        let five = grid(area, 5, 0);
        assert_eq!(five[0], r(0, 0, 533, 450));
        assert_eq!(five[3], r(0, 450, 800, 450));
        assert!(grid(area, 0, 8).is_empty());
    }

    #[test]
    fn rolled_windows_fan_out_in_one_cell() {
        let cell = r(800, 450, 300, 400);
        let fanned = fan_in(cell, &[120, 100, 90, 140], 21);
        // Side by side along the top, each the whole cell.
        assert_eq!(fanned[0], (cell, 0));
        assert_eq!(fanned[1], (cell, 120));
        // The third's tab won't fit beside them: a row lower.
        assert_eq!(fanned[2], (r(800, 471, 300, 379), 0));
        assert_eq!(fanned[3], (r(800, 471, 300, 379), 90));
        // However many, the tabs stay in the cell.
        let many = fan_in(r(0, 0, 100, 50), &[100; 6], 21);
        assert!(many.iter().all(|(f, _)| f.loc.y + 21 <= 50 && f.size.h >= 21));
        assert!(fan_in(cell, &[], 21).is_empty());
    }

    #[test]
    fn a_window_too_big_for_its_tile_gives_way_inwards() {
        let area = r(8, 8, 2048, 524);
        // The right third, for a window that won't be under 290 wide: in
        // from the right edge, as keep_in_tile_area pushes it once drawn.
        let third = r(1800, 8, 256, 524);
        assert_eq!(give_way(third, Size::from((290, 100)), area), r(1766, 8, 290, 524));
        // The left third grows rightwards; one that fits stays as it is.
        assert_eq!(give_way(r(8, 8, 256, 524), Size::from((290, 100)), area), r(8, 8, 290, 524));
        assert_eq!(give_way(third, Size::from((200, 100)), area), third);
        // Bigger than the whole area: at its start.
        assert_eq!(give_way(third, Size::from((3000, 100)), area), r(8, 8, 3000, 524));
    }

    /// What an arrangement does with a window it is asked to put in a
    /// part (IPC's `Arrange`, `ui-lint --tiles`): a window that floats
    /// (a fixed-size panel) stays as it is; one that tiles takes its part,
    /// never smaller than its least frame, given way inwards.
    #[test]
    fn arranging_leaves_what_floats_and_holds_the_least() {
        // A 1440 × 900 display's tiling area beside Deskbar, 8 apart.
        let area = r(8, 8, 1240, 884);
        let quarter = (0.0, 0.0, 0.5, 0.5);
        // Preferences ▸ Terminal: fixed, 910 × 631. Asked into a quarter,
        // it stays as it is (no frame), rather than being laid out at
        // 620 × 438 over its own check boxes.
        assert_eq!(arranged_frame(area, quarter, 8, Size::from((910, 631)), false), None);
        // A window that tiles and fits: its part, exactly as `part` makes it.
        assert_eq!(arranged_frame(area, quarter, 8, Size::from((250, 191)), true), Some(part(area, quarter, 8)));
        assert_eq!(arranged_frame(area, quarter, 8, Size::from((250, 191)), true), Some(r(8, 8, 616, 438)));
        // Asked into a tenth (124 × 88): Tracker's least, 250 × 191, kept,
        // from where the part starts.
        let tenth = (0.5, 0.5, 0.1, 0.1);
        assert_eq!(arranged_frame(area, tenth, 8, Size::from((250, 191)), true), Some(r(632, 454, 250, 191)));
        // In the corner: given way inwards, inside the area.
        let corner = (0.9, 0.9, 0.1, 0.1);
        let f = arranged_frame(area, corner, 8, Size::from((250, 191)), true).unwrap();
        assert_eq!(f.size, Size::from((250, 191)));
        assert_eq!((f.loc.x + f.size.w, f.loc.y + f.size.h), (area.loc.x + area.size.w, area.loc.y + area.size.h));
    }

    /// A part asked for at the area's edge, smaller than the least an
    /// arranger may ask for, stays inside the area, its origin moved in
    /// (a window with no least size had its frame 4% past the display);
    /// what's out of range or not a number is brought into it.
    #[test]
    fn a_part_at_the_edge_stays_in_the_area() {
        let at = |x: f32, y: f32, w: f32, h: f32| olo_protocol::Placement { id: 1, x, y, w, h };
        let area = r(8, 8, 1240, 884);
        for p in [at(0.99, 0.99, 0.01, 0.01), at(1.0, 1.0, 0.0, 0.0), at(1.5, -0.5, 2.0, f32::NAN), at(0.97, 0.0, 0.5, 1.0)] {
            let (x, y, w, h) = placement_fraction(&p);
            assert!(x + w <= 1.0 + 1e-6 && y + h <= 1.0 + 1e-6 && w >= LEAST_PART && h >= LEAST_PART, "{p:?}: {:?}", (x, y, w, h));
            // A window with no least: its frame is its part, in the area.
            let f = arranged_frame(area, (x, y, w, h), 8, Size::from((0, 0)), true).unwrap();
            assert!(f.loc.x >= area.loc.x && f.loc.y >= area.loc.y && f.loc.x + f.size.w <= area.loc.x + area.size.w && f.loc.y + f.size.h <= area.loc.y + area.size.h, "{p:?}: {f:?} past {area:?}");
        }
        assert_eq!(placement_fraction(&at(0.99, 0.5, 0.01, 0.5)), (0.95, 0.5, 0.05, 0.5));
        // Asked as it fits: as asked.
        assert_eq!(placement_fraction(&at(0.5, 0.0, 0.5, 1.0)), (0.5, 0.0, 0.5, 1.0));
    }

    /// A part's gap never takes more than half of what it spans: at the
    /// area's foot, 5% of 400 points under a gap of 48, it stays in the
    /// area (it was a point tall, 4 points below it); gaps of 8 as ever.
    #[test]
    fn a_parts_gap_is_capped_by_its_span() {
        let area = r(0, 0, 800, 400);
        let p = part(area, (0.0, 0.95, 1.0, 0.05), 48);
        assert!(p.loc.y >= area.loc.y && p.loc.y + p.size.h <= area.loc.y + area.size.h, "{p:?} out of {area:?}");
        assert_eq!((p.loc.y, p.size.h), (390, 10));
        assert_eq!(part(area, (0.0, 0.0, 0.5, 0.5), 8), r(0, 0, 396, 196));
        assert_eq!(part(area, (0.5, 0.5, 0.5, 0.5), 8), r(404, 204, 396, 196));
        // Nothing to span: a point.
        assert_eq!(part(area, (1.0, 1.0, 0.0, 0.0), 48).size, Size::from((1, 1)));
    }

    /// Undo after an Arrange out of Focus puts a window back at the frame
    /// leaving Focus gave it (`own_frame_of`), not the zoomed size the
    /// space still had; others at their frames as they were.
    #[test]
    fn undo_after_focus_has_the_frames_out_of_it() {
        let own = [("styled-edit", r(100, 80, 600, 400))];
        assert_eq!(own_frame_of(&"styled-edit", &own), Some(r(100, 80, 600, 400)));
        assert_eq!(own_frame_of(&"tracker", &own), None);
    }

    /// An arrangement with nothing to place is refused, saying why, and
    /// only one with something goes ahead (leaving Focus for it).
    #[test]
    fn an_arrangement_with_nothing_to_place_is_refused() {
        assert_eq!(arrangement_refused(0, 0, false), Some("none of those windows are on the active display"));
        assert!(arrangement_refused(0, 2, false).is_some_and(|why| why.contains("float")));
        assert_eq!(arrangement_refused(1, 0, false), None);
        assert_eq!(arrangement_refused(2, 1, false), None);
        assert!(arrangement_refused(2, 0, true).is_some_and(|why| why.contains("overlap")));
    }

    /// Which windows can be sized both ways, by their least and most
    /// sizes: not a fixed one (an alert), nor one fixed one way (a
    /// Preferences panel as tall as its content).
    #[test]
    fn fixed_sizes_are_not_resizable() {
        let s = |w: i32, h: i32| Size::<i32, Logical>::from((w, h));
        // No most: resizable.
        assert!(sizes_resizable(s(250, 191), s(0, 0)));
        assert!(sizes_resizable(s(0, 0), s(0, 0)));
        // A most above the least both ways.
        assert!(sizes_resizable(s(250, 191), s(4000, 3000)));
        // Fixed both ways (Preferences ▸ Terminal, an alert).
        assert!(!sizes_resizable(s(910, 631), s(910, 631)));
        // Fixed one way only: as tall as it shows, any width.
        assert!(!sizes_resizable(s(500, 420), s(0, 420)));
        assert!(!sizes_resizable(s(500, 420), s(500, 0)));
    }
}
