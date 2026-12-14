use std::cell::RefCell;

use smithay::{
    desktop::WindowSurface,
    input::{
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
            GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData, MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
        },
        touch::{GrabStartData as TouchGrabStartData, TouchGrab},
    },
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{IsAlive, Logical, Point, Serial, Size},
    wayland::{compositor::with_states, shell::xdg::SurfaceCachedState},
};

use super::{SurfaceData, WindowElement};
use crate::{
    focus::PointerFocusTarget,
    state::{AnvilState, Backend},
};

/// How far the pointer goes from a press on a window's tab before the
/// window moves, in points (the kit's lists' drag distance): a press and
/// release short of it is a click, which moves nothing, unzooms nothing
/// and takes no auto-tiled window out of its tile (Ben, 2026-11-04: a
/// click on a zoomed window's tab unzoomed it).
pub const MOVE_AFTER: f64 = 3.0;
/// The same for a finger (the touch screen's drag distance).
pub const TOUCH_MOVE_AFTER: f64 = 6.0;

pub struct PointerMoveSurfaceGrab<BackendData: Backend + 'static> {
    pub start_data: PointerGrabStartData<AnvilState<BackendData>>,
    pub window: WindowElement,
    pub initial_window_location: Point<i32, Logical>,
    /// The last pointer position, independent of where the window has drawn.
    pub last_location: Point<f64, Logical>,
    /// Another window of its app it is over, and where (`window_drop`):
    /// its app is told, and told where it is let go.
    pub over: Option<(WindowElement, Point<f64, Logical>)>,
    /// A click opens this bundle. A drag belongs to the entire frame.
    pub bundle_tab: Option<u64>,
    /// The pointer has gone `MOVE_AFTER` from the press: it's a move.
    pub started: bool,
    /// It was zoomed, and unzoomed as the move began (zoomed again if
    /// Escape ends the move).
    pub unzoomed: bool,
    /// Where it was as the move began (Escape puts it back).
    pub back_to: Option<Point<i32, Logical>>,
}

/// `delta` is past `distance` (a move, not a click).
fn past(delta: Point<f64, Logical>, distance: f64) -> bool {
    delta.x.hypot(delta.y) >= distance
}

impl<BackendData: Backend> PointerGrab<AnvilState<BackendData>> for PointerMoveSurfaceGrab<BackendData> {
    fn motion(
        &mut self,
        data: &mut AnvilState<BackendData>,
        handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>,
        _focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // While the grab is active, no client has pointer focus
        handle.motion(data, None, event);
        self.last_location = event.location;

        let delta = event.location - self.start_data.location;
        if !self.started {
            if !past(delta, MOVE_AFTER) {
                return;
            }
            self.started = true;
            // Once a press turns into a drag, it is not a click: grabbing the
            // tab again soon after placing the window must not double-click
            // (roll up) it.
            self.window.decoration().last_press = None;
            // (Taken by its tab, it goes where the pointer takes it: no
            // longer where it was asked to be when it next draws.)
            data.unfollow(&self.window);
            self.window.meta().moved_on_purpose.set(true);
            self.back_to = data.space.element_location(&self.window);
            let from = data.space.element_geometry(&self.window).unwrap_or_default();
            // The drag guide comes up (`snap`): out of a tile or a zoom,
            // it glides to its own size again, its tab still under the
            // pointer. One without the guide, zoomed, unzooms as it's
            // taken away, under the pointer.
            match data.snap_begin(&self.window, from, self.start_data.location, event.location) {
                Some(at) => self.initial_window_location = at,
                None => {
                    if data.unzoom_to_move(&self.window) {
                        self.unzoomed = true;
                        self.initial_window_location = self.start_data.location.to_i32_round();
                    }
                }
            }
        }
        let new_location = self.initial_window_location.to_f64() + delta;
        // (An auto-tiled window keeps its tile till let go.)
        if new_location.to_i32_round() != self.initial_window_location && !data.auto_moving(&self.window) {
            data.forget_tile(&self.window);
        }
        // Move the guide to another display if the pointer crossed onto
        // one; pointer position never places or resizes the window.
        data.snap_motion(&self.window, event.location);

        // (Still on its way back under the pointer, out of a place: there
        // it's headed, at the size it's getting back to.)
        if data.gliding(&self.window) {
            data.glide_under(&self.window, new_location.to_i32_round());
        } else {
            data.follower_moved(&self.window, new_location.to_i32_round());
            data.space.map_element(self.window.clone(), new_location.to_i32_round(), true);
        }
        if self.bundle_tab.is_some() {
            return;
        }
        // Over another of its app's windows (a window let go on another's
        // tab strip becomes tabs there): its app is told.
        let over = data.own_window_under(&self.window, event.location);
        if over.is_some() || self.over.is_some() {
            crate::window_drop::tell(&self.window, over.as_ref().map(|(w, at)| (w, *at)), false);
        }
        self.window.meta().ghost.set(over.is_some());
        self.over = over;
    }

    fn relative_motion(
        &mut self,
        data: &mut AnvilState<BackendData>,
        handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>,
        focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &ButtonEvent) {
        handle.button(data, event);
        if handle.current_pressed().is_empty() {
            if let Some(id) = self.bundle_tab
                && !self.started
                && event.button == self.start_data.button
            {
                let w = self.window.clone();
                let at = self.last_location;
                data.handle.insert_idle(move |state| {
                    if !state.lock.locked()
                        && state.bundles.of(w.id()).is_some_and(|b| b.id() == id)
                        && let Some(origin) = state.space.element_location(&w)
                        && w.decoration().hit(&w.window_label(), w.content_size(), at - origin.to_f64()) == super::deco::Part::Bundle
                    {
                        let _ = state.open_bundle(&w);
                    }
                });
            }
            // No more buttons are pressed, release the grab.
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, details: AxisFrame) {
        handle.axis(data, details)
    }

    fn frame(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureSwipeBeginEvent) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureSwipeUpdateEvent) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureSwipeEndEvent) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GesturePinchBeginEvent) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GesturePinchUpdateEvent) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GesturePinchEndEvent) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureHoldBeginEvent) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureHoldEndEvent) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &PointerGrabStartData<AnvilState<BackendData>> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut AnvilState<BackendData>) {
        // A click: nothing moved.
        if !self.started {
            data.move_cancelled = false;
            return;
        }
        // Escape: back where it was, as it was (zoomed again; an
        // auto-tiled one in its tile), nothing told it was let go anywhere.
        if std::mem::take(&mut data.move_cancelled) {
            self.window.meta().ghost.set(false);
            if self.over.take().is_some() {
                crate::window_drop::tell(&self.window, None, false);
            }
            // (One that snaps glides back, as it was: `snap`.)
            if data.snap_end(&self.window, super::snap::End::Cancelled) {
                return;
            }
            if let Some(at) = self.back_to {
                data.space.map_element(self.window.clone(), at, true);
            }
            if self.unzoomed {
                data.zoom_window(&self.window);
            }
            data.auto_dropped(&self.window, self.start_data.location);
            return;
        }
        // Let go where it was taken: a move by hand, counted
        // (`WindowMeta::counted_move`).
        self.window.meta().counted_move();
        // Placed by a drag-guide key: it's there (`snap`).
        if data.snap_end(&self.window, super::snap::End::Dropped) {
            self.window.meta().ghost.set(false);
            if self.over.take().is_some() {
                crate::window_drop::tell(&self.window, None, false);
            }
            return;
        }
        if let Some((onto, at)) = self.over.take() {
            crate::window_drop::tell(&self.window, Some((&onto, at)), true);
        }
        self.window.meta().ghost.set(false);
        data.auto_dropped(&self.window, self.last_location);
    }
}

pub struct TouchMoveSurfaceGrab<BackendData: Backend + 'static> {
    pub start_data: TouchGrabStartData<AnvilState<BackendData>>,
    pub window: WindowElement,
    pub initial_window_location: Point<i32, Logical>,
    /// The last position of the finger that started the move.
    pub last_location: Point<f64, Logical>,
    /// The finger has gone `TOUCH_MOVE_AFTER` from where it touched.
    pub started: bool,
    /// The touch was taken away (a gesture began, the screen went): the
    /// window is as it was, not let go where it is.
    pub cancelled: bool,
}

impl<BackendData: Backend> TouchGrab<AnvilState<BackendData>> for TouchMoveSurfaceGrab<BackendData> {
    fn down(
        &mut self,
        _data: &mut AnvilState<BackendData>,
        _handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>,
        _focus: Option<(<AnvilState<BackendData> as smithay::input::SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        _event: &smithay::input::touch::DownEvent,
    ) {
    }

    fn up(&mut self, data: &mut AnvilState<BackendData>, handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>, event: &smithay::input::touch::UpEvent) {
        if event.slot != self.start_data.slot {
            return;
        }

        handle.up(data, event);
        handle.unset_grab(self, data);
    }

    fn motion(
        &mut self,
        data: &mut AnvilState<BackendData>,
        _handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>,
        _focus: Option<(<AnvilState<BackendData> as smithay::input::SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        event: &smithay::input::touch::MotionEvent,
    ) {
        if event.slot != self.start_data.slot {
            return;
        }

        self.last_location = event.location;
        let delta = event.location - self.start_data.location;
        if !self.started {
            if !past(delta, TOUCH_MOVE_AFTER) {
                return;
            }
            self.started = true;
            // Once a press turns into a drag, it is not a click: grabbing the
            // tab again soon after placing the window must not double-click
            // (roll up) it.
            self.window.decoration().last_press = None;
            data.unfollow(&self.window);
            // (Its places come up, as when it's moved by the pointer:
            // `snap`.)
            let from = data.space.element_geometry(&self.window).unwrap_or_default();
            match data.snap_begin(&self.window, from, self.start_data.location, event.location) {
                Some(at) => self.initial_window_location = at,
                None => {
                    if data.unzoom_to_move(&self.window) {
                        self.initial_window_location = self.start_data.location.to_i32_round();
                    }
                }
            }
        }
        let new_location = self.initial_window_location.to_f64() + delta;
        // (An auto-tiled window keeps its tile till let go.)
        if new_location.to_i32_round() != self.initial_window_location && !data.auto_moving(&self.window) {
            data.forget_tile(&self.window);
        }
        data.snap_motion(&self.window, event.location);
        if data.gliding(&self.window) {
            data.glide_under(&self.window, new_location.to_i32_round());
        } else {
            data.follower_moved(&self.window, new_location.to_i32_round());
            data.space.map_element(self.window.clone(), new_location.to_i32_round(), true);
        }
    }

    fn frame(&mut self, _data: &mut AnvilState<BackendData>, _handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>) {}

    fn cancel(&mut self, data: &mut AnvilState<BackendData>, handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>) {
        self.cancelled = true;
        handle.cancel(data);
        handle.unset_grab(self, data);
    }

    fn shape(&mut self, data: &mut AnvilState<BackendData>, handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>, event: &smithay::input::touch::ShapeEvent) {
        handle.shape(data, event);
    }

    fn orientation(&mut self, data: &mut AnvilState<BackendData>, handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>, event: &smithay::input::touch::OrientationEvent) {
        handle.orientation(data, event);
    }

    fn start_data(&self) -> &smithay::input::touch::GrabStartData<AnvilState<BackendData>> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut AnvilState<BackendData>) {
        // A tap: nothing moved.
        if !self.started {
            return;
        }
        // Let go in a place's pad: it's there; taken away: as it was
        // (`snap`).
        let how = if self.cancelled { super::snap::End::Cancelled } else { super::snap::End::Dropped };
        if !self.cancelled {
            self.window.meta().counted_move();
        }
        if data.snap_end(&self.window, how) {
            return;
        }
        let at = if self.cancelled { self.start_data.location } else { self.last_location };
        data.auto_dropped(&self.window, at);
    }
}

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct ResizeEdge: u32 {
        const NONE = 0;
        const TOP = 1;
        const BOTTOM = 2;
        const LEFT = 4;
        const TOP_LEFT = 5;
        const BOTTOM_LEFT = 6;
        const RIGHT = 8;
        const TOP_RIGHT = 9;
        const BOTTOM_RIGHT = 10;
    }
}

impl From<xdg_toplevel::ResizeEdge> for ResizeEdge {
    #[inline]
    fn from(x: xdg_toplevel::ResizeEdge) -> Self {
        Self::from_bits(x as u32).unwrap()
    }
}

impl From<ResizeEdge> for xdg_toplevel::ResizeEdge {
    #[inline]
    fn from(x: ResizeEdge) -> Self {
        Self::try_from(x.bits()).unwrap()
    }
}

/// Ask for the size being dragged to, unless the client hasn't yet answered
/// the last one: a configure per pointer motion would queue up faster than
/// the client can draw, and the window would lag ever further behind. What
/// waits goes out on the client's next commit (`resize_caught_up`).
pub(super) fn send_when_caught_up(xdg: &smithay::wayland::shell::xdg::ToplevelSurface) {
    if !awaiting_ack(xdg) {
        xdg.send_pending_configure();
    }
}

pub(super) fn awaiting_ack(xdg: &smithay::wayland::shell::xdg::ToplevelSurface) -> bool {
    with_states(xdg.wl_surface(), |states| states.data_map.get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>().is_some_and(|d| !d.lock().unwrap().pending_configures().is_empty()))
}

/// The size it was last asked and hasn't drawn yet, if any: one waiting
/// to go, sent and not answered, or answered and not yet committed
/// (`Some(None)`: asked to choose its own). Only the size: a configure
/// that changes just a state, activated say, needn't be drawn again, and
/// a kit app doesn't.
fn undrawn_ask(xdg: &smithay::wayland::shell::xdg::ToplevelSurface) -> Option<Option<Size<i32, Logical>>> {
    use smithay::wayland::shell::xdg::{ToplevelCachedState, XdgToplevelSurfaceData};
    with_states(xdg.wl_surface(), |states| {
        let data = states.data_map.get::<XdgToplevelSurfaceData>()?.lock().unwrap();
        // The size of the configure its last commit drew (none: not yet
        // mapped, nothing on screen to settle).
        let drawn = states.cached_state.get::<ToplevelCachedState>().current().last_acked.as_ref().map(|c| c.state.size)?;
        let asked = data
            .server_pending
            .as_ref()
            .filter(|_| data.has_pending_changes())
            .map(|s| s.size)
            .or_else(|| data.pending_configures().last().map(|c| c.state.size))
            .or_else(|| data.last_acked.as_ref().map(|c| c.state.size))?;
        (data.initial_configure_sent && asked != drawn).then_some(asked)
    })
}

/// It hasn't yet drawn the size it was last asked (`WindowInfo::settling`).
pub fn settling(xdg: &smithay::wayland::shell::xdg::ToplevelSurface) -> bool {
    undrawn_ask(xdg).is_some()
}

/// The content size it was asked and is on its way to, while it hasn't
/// drawn it yet.
pub fn heading_size(xdg: &smithay::wayland::shell::xdg::ToplevelSurface) -> Option<Size<i32, Logical>> {
    undrawn_ask(xdg).flatten().filter(|s| s.w > 0 && s.h > 0)
}

/// The client committed: send the size the drag got to meanwhile.
pub fn resize_caught_up(xdg: &smithay::wayland::shell::xdg::ToplevelSurface) {
    if xdg.has_pending_changes() {
        send_when_caught_up(xdg);
    }
}

/// A resize let go (`serial`): the window asked for its last size
/// (`last`), no longer resizing, and its left and top sides where the drag
/// left them, if it was by those. `initial`: where it began, and its size.
fn end_resize<BackendData: Backend>(
    data: &mut AnvilState<BackendData>,
    window: &WindowElement,
    edges: ResizeEdge,
    initial: (Point<i32, Logical>, Size<i32, Logical>),
    last: Size<i32, Logical>,
    serial: Serial,
) {
    // (A resize finished; a cancelled one never comes here.)
    if last != initial.1 {
        window.meta().counted_move();
    }
    let WindowSurface::Wayland(xdg) = window.0.underlying_surface();
    xdg.with_pending_state(|state| {
        state.states.unset(xdg_toplevel::State::Resizing);
        state.size = Some(last);
    });
    // (With neighbours following, it goes with theirs, in the drag's last
    // round: `tile_drag_end`.)
    if !data.drag_in_rounds() {
        xdg.send_pending_configure();
    }
    let mut anchored_at = data.space.element_location(window);
    if edges.intersects(ResizeEdge::TOP_LEFT)
        && let Some(location) = anchored_at.as_mut()
    {
        let geometry = window.0.geometry();
        if edges.intersects(ResizeEdge::LEFT) {
            location.x = initial.0.x + (initial.1.w - geometry.size.w);
        }
        if edges.intersects(ResizeEdge::TOP) {
            location.y = initial.0.y + (initial.1.h - geometry.size.h);
        }
        data.space.map_element(window.clone(), *location, true);
    }
    with_states(&window.wl_surface().unwrap(), |states| {
        let mut data = states.data_map.get::<RefCell<SurfaceData>>().unwrap().borrow_mut();
        if let ResizeState::Resizing(resize) = data.resize_state {
            data.resize_state = match anchored_at {
                Some(location) => ResizeState::WaitingForFinalAck(ReleasedResize { resize, location }, serial),
                None => ResizeState::NotResizing,
            };
        } else {
            panic!("invalid resize state: {:?}", data.resize_state);
        }
    });
}

/// Information about the resize operation.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct ResizeData {
    /// The edges the surface is being resized with.
    pub edges: ResizeEdge,
    /// The initial window location.
    pub initial_window_location: Point<i32, Logical>,
    /// The initial window size (geometry width and height).
    pub initial_window_size: Size<i32, Logical>,
}

/// A released resize can place a late buffer while the window stays
/// where the resize last put it.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct ReleasedResize {
    pub resize: ResizeData,
    pub location: Point<i32, Logical>,
}

/// State of the resize operation.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Default)]
pub enum ResizeState {
    /// The surface is not being resized.
    #[default]
    NotResizing,
    /// The surface is currently being resized.
    Resizing(ResizeData),
    /// The resize has finished, and the surface needs to ack the final configure.
    WaitingForFinalAck(ReleasedResize, Serial),
    /// The resize has finished, and the surface needs to commit its final state.
    WaitingForCommit(ReleasedResize),
}

pub struct PointerResizeSurfaceGrab<BackendData: Backend + 'static> {
    pub start_data: PointerGrabStartData<AnvilState<BackendData>>,
    pub window: WindowElement,
    pub edges: ResizeEdge,
    pub initial_window_location: Point<i32, Logical>,
    pub initial_window_size: Size<i32, Logical>,
    pub last_window_size: Size<i32, Logical>,
}

impl<BackendData: Backend> PointerGrab<AnvilState<BackendData>> for PointerResizeSurfaceGrab<BackendData> {
    fn motion(
        &mut self,
        data: &mut AnvilState<BackendData>,
        handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>,
        _focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // While the grab is active, no client has pointer focus
        handle.motion(data, None, event);

        // It is impossible to get `min_size` and `max_size` of dead toplevel, so we return early.
        if !self.window.alive() {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }
        let e = self.edges;
        data.tile_drag_begin(&self.window, &super::tiling::sides_of(e.intersects(ResizeEdge::LEFT), e.intersects(ResizeEdge::RIGHT), e.intersects(ResizeEdge::TOP), e.intersects(ResizeEdge::BOTTOM)));

        let (mut dx, mut dy) = (event.location - self.start_data.location).into();

        let mut new_window_width = self.initial_window_size.w;
        let mut new_window_height = self.initial_window_size.h;

        let left_right = ResizeEdge::LEFT | ResizeEdge::RIGHT;
        let top_bottom = ResizeEdge::TOP | ResizeEdge::BOTTOM;

        if self.edges.intersects(left_right) {
            if self.edges.intersects(ResizeEdge::LEFT) {
                dx = -dx;
            }

            new_window_width = (self.initial_window_size.w as f64 + dx) as i32;
        }

        if self.edges.intersects(top_bottom) {
            if self.edges.intersects(ResizeEdge::TOP) {
                dy = -dy;
            }

            new_window_height = (self.initial_window_size.h as f64 + dy) as i32;
        }

        let (min_size, max_size) = if let Some(surface) = self.window.wl_surface() {
            with_states(&surface, |states| {
                let mut guard = states.cached_state.get::<SurfaceCachedState>();
                let data = guard.current();
                (data.min_size, data.max_size)
            })
        } else {
            ((0, 0).into(), (0, 0).into())
        };

        let min_width = min_size.w.max(1);
        let min_height = min_size.h.max(1);
        let max_width = if max_size.w == 0 { i32::MAX } else { max_size.w };
        let max_height = if max_size.h == 0 { i32::MAX } else { max_size.h };

        // Tiled neighbours keep a minimum size, and follow.
        let init = self.initial_window_size;
        let (dw, dh) = data.tile_drag_limit((new_window_width - init.w, new_window_height - init.h));
        (new_window_width, new_window_height) = (init.w + dw, init.h + dh);
        new_window_width = new_window_width.max(min_width).min(max_width);
        new_window_height = new_window_height.max(min_height).min(max_height);
        // (With neighbours following, its size goes with theirs, in a
        // round: `rounds`.)
        let rounds = data.tile_drag_want((new_window_width - init.w, new_window_height - init.h));

        self.last_window_size = (new_window_width, new_window_height).into();

        match &self.window.0.underlying_surface() {
            WindowSurface::Wayland(xdg) => {
                xdg.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Resizing);
                    state.size = Some(self.last_window_size);
                });
                if rounds {
                    data.tile_drag_next();
                } else {
                    send_when_caught_up(xdg);
                }
            }
        }
    }

    fn relative_motion(
        &mut self,
        data: &mut AnvilState<BackendData>,
        handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>,
        focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &ButtonEvent) {
        handle.button(data, event);
        if handle.current_pressed().is_empty() {
            // No more buttons are pressed, release the grab.
            handle.unset_grab(self, data, event.serial, event.time, true);
            // If toplevel is dead, we can't resize it.
            if self.window.alive() {
                end_resize(data, &self.window, self.edges, (self.initial_window_location, self.initial_window_size), self.last_window_size, event.serial);
            }
            // After its last size went: the neighbours keep their parts,
            // and an auto-tiled split moves just there, asking the
            // window for the size that gives it.
            data.tile_drag_end();
        }
    }

    fn axis(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, details: AxisFrame) {
        handle.axis(data, details)
    }

    fn frame(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureSwipeBeginEvent) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureSwipeUpdateEvent) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureSwipeEndEvent) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GesturePinchBeginEvent) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GesturePinchUpdateEvent) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GesturePinchEndEvent) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureHoldBeginEvent) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureHoldEndEvent) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &PointerGrabStartData<AnvilState<BackendData>> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut AnvilState<BackendData>) {}
}

pub struct TouchResizeSurfaceGrab<BackendData: Backend + 'static> {
    pub start_data: TouchGrabStartData<AnvilState<BackendData>>,
    pub window: WindowElement,
    pub edges: ResizeEdge,
    pub initial_window_location: Point<i32, Logical>,
    pub initial_window_size: Size<i32, Logical>,
    pub last_window_size: Size<i32, Logical>,
}

impl<BackendData: Backend> TouchGrab<AnvilState<BackendData>> for TouchResizeSurfaceGrab<BackendData> {
    fn down(
        &mut self,
        _data: &mut AnvilState<BackendData>,
        _handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>,
        _focus: Option<(<AnvilState<BackendData> as smithay::input::SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        _event: &smithay::input::touch::DownEvent,
    ) {
    }

    fn up(&mut self, data: &mut AnvilState<BackendData>, handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>, event: &smithay::input::touch::UpEvent) {
        if event.slot != self.start_data.slot {
            return;
        }
        handle.unset_grab(self, data);
        // If toplevel is dead, we can't resize it.
        if self.window.alive() {
            end_resize(data, &self.window, self.edges, (self.initial_window_location, self.initial_window_size), self.last_window_size, event.serial);
        }
        // (As a pointer's, `PointerResizeSurfaceGrab::button`.)
        data.tile_drag_end();
    }

    fn motion(
        &mut self,
        data: &mut AnvilState<BackendData>,
        handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>,
        _focus: Option<(<AnvilState<BackendData> as smithay::input::SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        event: &smithay::input::touch::MotionEvent,
    ) {
        if event.slot != self.start_data.slot {
            return;
        }

        // It is impossible to get `min_size` and `max_size` of dead toplevel, so we return early.
        if !self.window.alive() {
            handle.unset_grab(self, data);
            return;
        }
        let e = self.edges;
        data.tile_drag_begin(&self.window, &super::tiling::sides_of(e.intersects(ResizeEdge::LEFT), e.intersects(ResizeEdge::RIGHT), e.intersects(ResizeEdge::TOP), e.intersects(ResizeEdge::BOTTOM)));

        let (mut dx, mut dy) = (event.location - self.start_data.location).into();

        let mut new_window_width = self.initial_window_size.w;
        let mut new_window_height = self.initial_window_size.h;

        let left_right = ResizeEdge::LEFT | ResizeEdge::RIGHT;
        let top_bottom = ResizeEdge::TOP | ResizeEdge::BOTTOM;

        if self.edges.intersects(left_right) {
            if self.edges.intersects(ResizeEdge::LEFT) {
                dx = -dx;
            }

            new_window_width = (self.initial_window_size.w as f64 + dx) as i32;
        }

        if self.edges.intersects(top_bottom) {
            if self.edges.intersects(ResizeEdge::TOP) {
                dy = -dy;
            }

            new_window_height = (self.initial_window_size.h as f64 + dy) as i32;
        }

        let (min_size, max_size) = if let Some(surface) = self.window.wl_surface() {
            with_states(&surface, |states| {
                let mut guard = states.cached_state.get::<SurfaceCachedState>();
                let data = guard.current();
                (data.min_size, data.max_size)
            })
        } else {
            ((0, 0).into(), (0, 0).into())
        };

        let min_width = min_size.w.max(1);
        let min_height = min_size.h.max(1);
        let max_width = if max_size.w == 0 { i32::MAX } else { max_size.w };
        let max_height = if max_size.h == 0 { i32::MAX } else { max_size.h };

        // Tiled neighbours keep a minimum size, and follow.
        let init = self.initial_window_size;
        let (dw, dh) = data.tile_drag_limit((new_window_width - init.w, new_window_height - init.h));
        (new_window_width, new_window_height) = (init.w + dw, init.h + dh);
        new_window_width = new_window_width.max(min_width).min(max_width);
        new_window_height = new_window_height.max(min_height).min(max_height);
        // (With neighbours following, its size goes with theirs, in a
        // round: `rounds`.)
        let rounds = data.tile_drag_want((new_window_width - init.w, new_window_height - init.h));

        self.last_window_size = (new_window_width, new_window_height).into();

        match self.window.0.underlying_surface() {
            WindowSurface::Wayland(xdg) => {
                xdg.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Resizing);
                    state.size = Some(self.last_window_size);
                });
                if rounds {
                    data.tile_drag_next();
                } else {
                    send_when_caught_up(xdg);
                }
            }
        }
    }

    fn frame(&mut self, _data: &mut AnvilState<BackendData>, _handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>) {}

    fn cancel(&mut self, data: &mut AnvilState<BackendData>, handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>) {
        handle.cancel(data);
        handle.unset_grab(self, data);
    }

    fn shape(&mut self, data: &mut AnvilState<BackendData>, handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>, event: &smithay::input::touch::ShapeEvent) {
        handle.shape(data, event);
    }

    fn orientation(&mut self, data: &mut AnvilState<BackendData>, handle: &mut smithay::input::touch::TouchInnerHandle<'_, AnvilState<BackendData>>, event: &smithay::input::touch::OrientationEvent) {
        handle.orientation(data, event);
    }

    fn start_data(&self) -> &smithay::input::touch::GrabStartData<AnvilState<BackendData>> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut AnvilState<BackendData>) {}
}
