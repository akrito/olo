//! BeOS window-management behaviour: what clicking and dragging the tab and
//! frame does, zoom, minimize and send-to-back.
//!
//! Double-clicking the tab rolls the window up; double-clicking its top
//! or bottom edge zooms it vertically, its left or right edge
//! horizontally (`toggle_zoom_along`); the corners only resize.

use super::bundles::panel::Input;
use std::{cell::RefCell, time::Instant};

use smithay::{
    desktop::{WindowSurface, layer_map_for_output, space::SpaceElement},
    input::{
        Seat,
        pointer::{
            AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, Focus, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
            GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData, MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
        },
    },
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{Logical, Point, Rectangle, Serial},
};

use super::{
    ResizeEdge, WindowElement,
    deco::{DOUBLE_CLICK, Part},
    tiling::Axis,
};
use crate::{
    focus::{KeyboardFocusTarget, PointerFocusTarget},
    state::{AnvilState, Backend},
};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

/// Use the outer thirds to pick a side or corner. In the centre, use the
/// corner in the pointer's quadrant.
fn nearest_edges(geo: Rectangle<i32, Logical>, at: Point<f64, Logical>) -> ResizeEdge {
    let fx = ((at.x - f64::from(geo.loc.x)) / f64::from(geo.size.w.max(1))).clamp(0.0, 1.0);
    let fy = ((at.y - f64::from(geo.loc.y)) / f64::from(geo.size.h.max(1))).clamp(0.0, 1.0);
    let third = |f: f64, low: ResizeEdge, high: ResizeEdge| if f < 1.0 / 3.0 { Some(low) } else if f > 2.0 / 3.0 { Some(high) } else { None };
    match (third(fx, ResizeEdge::LEFT, ResizeEdge::RIGHT), third(fy, ResizeEdge::TOP, ResizeEdge::BOTTOM)) {
        (Some(h), Some(v)) => h | v,
        (Some(h), None) => h,
        (None, Some(v)) => v,
        (None, None) => (if fx < 0.5 { ResizeEdge::LEFT } else { ResizeEdge::RIGHT }) | (if fy < 0.5 { ResizeEdge::TOP } else { ResizeEdge::BOTTOM }),
    }
}

/// Space left between a zoomed window and Deskbar.
const DESKBAR_GAP: i32 = 4;
/// A Deskbar no wider than this is folded away (`DeskbarSettings::folded`:
/// its button alone, 22 points): it takes no room from the windows.
const DESKBAR_FOLDED: i32 = 48;

/// The element rectangle a window had before it was zoomed or tiled.
#[derive(Default)]
pub(super) struct PreZoom(pub(super) RefCell<Option<Rectangle<i32, Logical>>>);

/// The element rectangle a tiled (or arranged) window was zoomed from, to
/// go back to when it is unzoomed (its own frame stays in [`PreZoom`]).
#[derive(Default)]
pub(super) struct ZoomedFrom(pub(super) RefCell<Option<Rectangle<i32, Logical>>>);

/// A press on `part` of a window's tab or frame: true if it is the
/// second of a double-click there.
fn double_click(window: &WindowElement, part: Part) -> bool {
    let mut deco = window.decoration();
    let (now, at) = (Instant::now(), deco.pointer);
    let prev = deco.last_press.replace((now, at, part));
    let double = prev.is_some_and(|(t, p, was)| was == part && now.duration_since(t) < DOUBLE_CLICK && (p - at).x.abs() + (p - at).y.abs() < 6.0);
    if double {
        deco.last_press = None;
    }
    double
}

fn cursor_for(part: Part) -> CursorIcon {
    match part {
        Part::Frame(e) if e == ResizeEdge::TOP_LEFT => CursorIcon::NwResize,
        Part::Frame(e) if e == ResizeEdge::TOP_RIGHT => CursorIcon::NeResize,
        Part::Frame(e) if e == ResizeEdge::BOTTOM_LEFT => CursorIcon::SwResize,
        Part::Frame(e) if e == ResizeEdge::BOTTOM_RIGHT => CursorIcon::SeResize,
        Part::Frame(e) if e == ResizeEdge::TOP => CursorIcon::NResize,
        Part::Frame(e) if e == ResizeEdge::BOTTOM => CursorIcon::SResize,
        Part::Frame(e) if e == ResizeEdge::LEFT => CursorIcon::WResize,
        Part::Frame(e) if e == ResizeEdge::RIGHT => CursorIcon::EResize,
        _ => CursorIcon::Default,
    }
}

impl<BackendData: Backend> AnvilState<BackendData> {
    pub fn deco_motion(&mut self, window: &WindowElement, location: Point<f64, Logical>) {
        let (title, content) = (window.window_label(), window.content_size());
        let mut deco = window.decoration();
        let part = deco.hit(&title, content, location);
        let bundled = deco.bundle.is_some();
        let left_panel = deco.hover == Part::Panel && part != Part::Panel;
        deco.hover = part;
        deco.pointer = location;
        let cut = if part != Part::Tab {
            None
        } else if window.meta().window_name.borrow().as_ref().is_some_and(|label| label.name.is_some()) {
            let tab = deco.tab_layout(&title, content);
            Some(smithay::utils::Rectangle::new((tab.x + tab.title_x(), 0).into(), (tab.title_space().max(1), olo_theme::deco::TAB_HEIGHT).into()))
        } else {
            deco.cut_title(&title, content)
        };
        drop(deco);
        let pressed = window.decoration().pressed;
        if matches!(pressed, Part::Tab | Part::Panel) && self.move_bundle_drag(window, location) {
            return;
        }
        if pressed == Part::Panel {
            self.panel_pointer(window, Input::Motion);
        } else if left_panel {
            self.leave_panel(window);
        }
        if bundled {
            self.point_bundle(window);
        }
        self.cursor_status = CursorImageStatus::Named(cursor_for(part));
        // On a title the tab cuts short: its tip. (Where it is on screen
        // is worked out when it shows: this is inside the pointer's
        // motion, which holds its lock.)
        self.tab_tip_hover(window, title, cut.filter(|r| r.to_f64().contains(location)));
    }

    pub fn deco_leave(&mut self, window: &WindowElement) {
        self.tab_tip_hover(window, String::new(), None);
        let mut deco = window.decoration();
        let bundled = deco.bundle.is_some();
        let left_panel = deco.hover == Part::Panel;
        let cancel = deco.pressed == Part::Panel;
        let tab = deco.pressed == Part::Tab;
        deco.hover = Part::None;
        deco.pressed = Part::None;
        drop(deco);
        if tab {
            self.cancel_bundle_drag();
        } else if cancel && !self.cancel_bundle_drag() {
            self.bundle_input(window, Input::Cancel);
        }
        if left_panel || cancel {
            self.leave_panel(window);
        }
        if bundled {
            self.point_bundle(window);
        }
        self.cursor_status = CursorImageStatus::default_named();
    }

    pub fn deco_button(&mut self, seat: &Seat<Self>, window: &WindowElement, button: u32, pressed: bool, serial: Serial) {
        let hover = window.decoration().hover;
        if pressed {
            self.tab_tip_pressed();
        }
        if !pressed {
            let was = std::mem::take(&mut window.decoration().pressed);
            if was == Part::Tab {
                self.release_bundle_drag(window, button == BTN_LEFT);
            } else if was == Part::Panel {
                if !self.release_bundle_drag(window, button == BTN_LEFT) {
                    self.panel_pointer(window, Input::Up);
                }
                if hover != Part::Panel {
                    self.leave_panel(window);
                }
            }
            if was == hover {
                match was {
                    Part::Close => {
                        tracing::info!(id = window.id(), "close box clicked");
                        self.close_window(window);
                    }
                    Part::Zoom => self.toggle_zoom(window),
                    _ => {}
                }
            }
            return;
        }

        match (button, hover) {
            (BTN_LEFT, Part::Panel) => {
                window.decoration().pressed = hover;
                let shift = seat.get_keyboard().is_some_and(|k| k.modifier_state().shift);
                self.panel_pointer(window, if shift { Input::RangeDown } else { Input::Down });
            }
            (BTN_LEFT, Part::Close | Part::Zoom) => window.decoration().pressed = hover,
            (BTN_RIGHT, Part::Bundle | Part::Panel) => self.bundle_context(window, false),
            (BTN_RIGHT, Part::Tab) => self.window_menu(window),
            (BTN_LEFT, Part::Tab) => {
                if self.dragging_outer_tab(window) {
                    window.decoration().pressed = Part::Tab;
                    return;
                }
                // A refused bundle drag must not start a regular tab
                // drag, which would detach the window on motion.
                if self.command_held() && self.has_bundle_strip() {
                    return;
                }
                if double_click(window, hover) {
                    self.toggle_rolled(window);
                    return;
                }
                let shift = seat.get_keyboard().map(|k| k.modifier_state().shift).unwrap_or(false);
                // ⌘-drag: along its group's tabs, out of the group, or into
                // another (shell/tabdrag.rs).
                if self.command_held() && self.groupable(window) {
                    self.start_tab_drag(window, serial);
                } else if shift {
                    self.start_tab_slide(window, serial);
                } else {
                    self.start_move(seat, window, serial);
                }
            }
            (BTN_LEFT, Part::Frame(edges)) => {
                let axis = match edges {
                    e if e == ResizeEdge::TOP || e == ResizeEdge::BOTTOM => Some(Axis::Vertical),
                    e if e == ResizeEdge::LEFT || e == ResizeEdge::RIGHT => Some(Axis::Horizontal),
                    _ => None,
                };
                if let Some(axis) = axis
                    && double_click(window, hover)
                {
                    self.toggle_zoom_along(window, axis);
                    return;
                }
                self.start_resize(seat, window, serial, edges);
            }
            _ => {}
        }
    }

    /// Use the press's actual client target after repointing. The grab
    /// clears pointer focus before dispatch so the app receives no click.
    pub(crate) fn begin_press_drag(&mut self, button: u32, serial: Serial) {
        let content = self.keymap.drag_key_held(self.settings.keyboard.drag_key());
        let bundle = button == BTN_LEFT && self.bundles.active();
        if !(bundle || content && matches!(button, BTN_LEFT | BTN_RIGHT)) || self.lock.locked() {
            return;
        }
        let pointer = self.pointer.clone();
        if pointer.is_grabbed() {
            return;
        }
        let Some((target, origin)) = pointer.current_focus_at() else { return };
        if let PointerFocusTarget::SSD(ssd) = &target {
            let w = &ssd.0;
            let part = w.decoration().hover;
            if bundle && part == Part::Tab && self.command_held() {
                self.press_outer_tab(w);
            } else if bundle && part == Part::Panel {
                self.press_row(w);
            } else if bundle
                && part == Part::Bundle
                && let Some(b) = self.bundles.of(w.id())
            {
                let id = b.id();
                let window = w.clone();
                let start = PointerGrabStartData { focus: Some((target, origin)), button, location: pointer.current_location() };
                self.tab_tip_pressed();
                self.begin_pointer_move(&pointer, window, start, serial, Some(id));
            }
            return;
        }
        let PointerFocusTarget::WlSurface(surface) = target else { return };
        if !content {
            return;
        }
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        // A subsurface leads to its toplevel. A popup is a separate
        // surface tree and has no window of its own here.
        let Some(window) = self.window_for_surface(&root).filter(|w| w.decorated() && !super::autotile::fullscreen(w) && w.meta().placed.get()) else { return };
        let Some(geometry) = self.space.element_geometry(&window) else { return };
        let location = pointer.current_location();
        let start_data = PointerGrabStartData { focus: Some((PointerFocusTarget::WlSurface(surface), origin)), button, location };
        if button == BTN_LEFT {
            self.begin_pointer_move(&pointer, window, start_data, serial, None);
        } else {
            let edges = nearest_edges(geometry, location);
            self.glide_finish(&window);
            self.begin_pointer_resize(&pointer, window, start_data, serial, edges);
        }
    }

    fn start_move(&mut self, seat: &Seat<Self>, window: &WindowElement, serial: Serial) {
        match window.0.underlying_surface() {
            WindowSurface::Wayland(w) => {
                let seat = seat.clone();
                let toplevel = w.clone();
                self.handle.insert_idle(move |data| data.move_request_xdg(&toplevel, &seat, serial));
            }
        }
    }

    fn start_resize(&mut self, seat: &Seat<Self>, window: &WindowElement, serial: Serial, edges: ResizeEdge) {
        match window.0.underlying_surface() {
            WindowSurface::Wayland(w) => {
                let seat = seat.clone();
                let toplevel = w.clone();
                self.handle.insert_idle(move |data| data.resize_request_xdg(&toplevel, &seat, serial, edges));
            }
        }
    }

    fn start_tab_slide(&mut self, window: &WindowElement, serial: Serial) {
        // Deferred like moves: we are inside the pointer's button handler.
        let window = window.clone();
        self.handle.insert_idle(move |data| {
            let Some(start_data) = data.pointer.grab_start_data() else {
                return;
            };
            let initial_offset = window.decoration().tab_offset;
            let grab = TabSlideGrab { start_data, window, initial_offset };
            let pointer = data.pointer.clone();
            pointer.set_grab(data, grab, serial, Focus::Keep);
        });
    }

    pub fn close_window(&mut self, window: &WindowElement) {
        window.meta().close_asked.set(Some(std::time::Instant::now()));
        match window.0.underlying_surface() {
            WindowSurface::Wayland(w) => w.send_close(),
        }
    }

    /// A right-click on the tab: the window's menu (Hide, Zoom, tiling,
    /// workspaces, Send to Back, Close), shown by the command palette,
    /// which stays running, at the pointer on its display.
    pub fn window_menu(&mut self, window: &WindowElement) {
        // Not the pointer's own location: this runs inside its grab.
        let Some(loc) = self.space.element_location(window) else { return };
        let at = loc.to_f64() + window.decoration().pointer;
        let Some(output) = self.space.output_under(at).next().cloned() else { return };
        let Some(geo) = self.space.output_geometry(&output) else { return };
        let (x, y) = ((at.x - geo.loc.x as f64).round(), (at.y - geo.loc.y as f64).round());
        let (id, x, y) = (window.id().to_string(), x.to_string(), y.to_string());
        self.spawn_program("olo-palette", &["--window-menu", &id, &x, &y, &output.name()]);
    }

    /// Push the window behind all others (from its menu, as BeOS's
    /// right-click on the tab did).
    pub fn send_to_back(&mut self, window: &WindowElement) {
        self.space.lower_element(window);
        // Focus follows the new front-most window.
        let front = self.space.elements().next_back().cloned();
        if let Some(front) = front
            && &front != window
        {
            self.focus_window(&front);
        }
    }

    #[track_caller]
    pub fn focus_window(&mut self, window: &WindowElement) {
        // A window of a client going away takes nothing (`live`).
        if !live(window) {
            return;
        }
        // (Who brought it forward: a window over its group's front
        // mid-drag is found by this.)
        tracing::debug!(window = window.id(), app_id = window.app_id(), by = %std::panic::Location::caller(), "focused, to the front");
        self.space.raise_element(window, true);
        self.finish_launch(window);
        // What's under the pointer may have changed.
        self.repoint_soon();
        // Alerts stay over auto-tiled tiles and Focus's window (no other
        // floating window does: `keep_alerts_above`); then children over
        // parents, and what the person keeps on top by hand over all
        // (`keep_on_top_above`, picture in picture).
        self.keep_alerts_above();
        self.keep_alerts_over_focus();
        self.keep_children_above();
        // Menus up over another window or a layer (Deskbar's, left open
        // with Escape from a submenu) go: this window takes the keyboard
        // from them, and they'd stay up holding the pointer. Its own stay
        // up, and keep the keyboard: taken from them, it went to the
        // window while the pointer stayed with the menu (review,
        // 2026-11-28).
        if self.put_away_menus(window) == super::xdg::Menus::Own {
            return;
        }
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        let keyboard = self.seat.get_keyboard().unwrap();
        // A menu's popup grab may still be live (the menu that opened this
        // window is being torn down); left alone it would hand focus back
        // to the menu's window on the next key press.
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        keyboard.set_focus(self, Some(KeyboardFocusTarget::from(window.clone())), serial);
    }

    /// Each window that names a parent (a dialog, Tracker's Quick Look)
    /// in front of it, as `xdg_toplevel.set_parent` asks, like BeOS's
    /// floating and modal feels: whatever raised the parent, its children
    /// come back over it, in their order, and theirs over them. An alert
    /// that names none is over all its app's windows (BAlert's
    /// app-modal feel). Done wherever a window is raised, and once a turn
    /// for the rest.
    pub fn keep_children_above(&mut self) {
        use smithay::reexports::wayland_server::Resource;
        let client = |w: &WindowElement| w.wl_surface().and_then(|s| s.client()).map(|c| c.id());
        // Space only raises to the top: a child under its parent goes
        // there, which is just over the parent (only just raised itself).
        for _ in 0..=self.space.elements().count() {
            let order: Vec<WindowElement> = self.space.elements().cloned().collect();
            let under = order.iter().enumerate().find(|(i, w)| {
                let Some(parent) = w.0.toplevel().and_then(|t| t.parent()) else {
                    return crate::shell::groups::is_parentless_alert(w)
                        && client(w).is_some_and(|c| order[i + 1..].iter().any(|o| client(o) == Some(c.clone()) && !crate::shell::groups::is_parentless_alert(o)));
                };
                order[i + 1..].iter().any(|p| p.wl_surface().as_deref() == Some(&parent))
            });
            let Some((_, child)) = under else { break };
            self.space.raise_element(&child.clone(), false);
        }
        self.keep_on_top_above();
        self.keep_pips_above();
    }

    /// The windows kept on top (Always on Top) over the others, each with
    /// its own children (its dialogs over it still), in the order they
    /// are; picture in picture is raised over them after.
    fn keep_on_top_above(&mut self) {
        // (Once a turn: nothing to do, nothing made, with none on top.)
        if !self.space.elements().any(|w| w.meta().on_top.get()) {
            return;
        }
        let order: Vec<WindowElement> = self.space.elements().cloned().collect();
        let Some(first) = order.iter().position(|w| w.meta().on_top.get()) else { return };
        let on_top = |w: &WindowElement| -> bool {
            // Its own, or a parent's up the line (a dialog of one kept on top).
            let mut at = w.clone();
            for _ in 0..8 {
                if at.meta().on_top.get() {
                    return true;
                }
                let Some(parent) = at.0.toplevel().and_then(|t| t.parent()) else { return false };
                let Some(p) = order.iter().find(|o| o.wl_surface().as_deref() == Some(&parent)) else { return false };
                at = p.clone();
            }
            false
        };
        if order[first..].iter().all(|w| on_top(w) || w.meta().pip.get()) {
            return;
        }
        let raise: Vec<WindowElement> = order.iter().filter(|w| on_top(w)).cloned().collect();
        for w in &raise {
            self.space.raise_element(w, false);
        }
    }

    /// Always on Top on, off, or (`on` left out) the other way.
    pub fn set_on_top(&mut self, window: &WindowElement, on: Option<bool>) {
        let on = on.unwrap_or(!window.meta().on_top.get());
        window.meta().on_top.set(on);
        tracing::info!(window = window.id(), on, "always on top");
        if on {
            self.space.raise_element(window, false);
        }
        self.keep_children_above();
        // (Its window info says so at the next tick.)
        self.backend_data.wake(None);
    }

    /// Roll a window up to just its tab, or back down.
    pub fn toggle_rolled(&mut self, window: &WindowElement) {
        if !window.decorated() {
            return;
        }
        let rolled = !window.decoration().rolled;
        // A group rolls up together (its tabs stay side by side).
        let mut together = self.groups.mates(window);
        if together.is_empty() {
            together.push(window.clone());
        }
        for w in &together {
            w.decoration().rolled = rolled;
        }
        tracing::info!(id = window.id(), rolled, "rolled");
    }

    pub fn minimize_window(&mut self, window: &WindowElement) {
        self.minimize(window);
    }

    pub fn restore_window(&mut self, window: &WindowElement) {
        self.restore(window);
    }

    /// Where a window zooms to on the display it is (mostly) on: the
    /// tiling area, inside the margins (`Settings::tiling`).
    pub fn zoom_area(&self, window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        self.tile_area(&self.window_output(window)?)
    }

    /// Where `window` is, or is on its way to: its frame, but at the size
    /// it was asked while its app hasn't drawn that yet. (Moved and sized
    /// at once, it is at its new place straight away and at its new size
    /// only when its app draws it, a frame or more later: in between, its
    /// old size at the new place can be mostly on another display.)
    pub fn heading_frame(&self, window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        let frame = self.space.element_geometry(window)?;
        let WindowSurface::Wayland(t) = window.0.underlying_surface();
        Some(match super::heading_size(t) {
            Some(size) => Rectangle::new(frame.loc, window.outer_size(size)),
            None => frame,
        })
    }

    /// The display a window is on (or on its way to, `heading_frame`):
    /// the one under the middle of its frame, else the one it overlaps
    /// most, else the main one.
    pub fn window_output(&self, window: &WindowElement) -> Option<smithay::output::Output> {
        // (Kept to a display: on it, wherever most of it lies.)
        if let Some((name, _)) = window.meta().confined.borrow().as_ref()
            && let Some(o) = self.space.outputs().find(|o| o.name() == *name)
        {
            return Some(o.clone());
        }
        let frame = self.heading_frame(window);
        if let Some(f) = frame {
            let middle = (f.loc + f.size.downscale(2).to_point()).to_f64();
            if let Some(o) = self.space.output_under(middle).next() {
                return Some(o.clone());
            }
        }
        let overlap = |o: &smithay::output::Output| {
            let (Some(f), Some(g)) = (frame, self.space.output_geometry(o)) else { return 0 };
            f.intersection(g).map_or(0, |r| r.size.w as i64 * r.size.h as i64)
        };
        self.space.outputs().filter(|o| overlap(o) > 0).max_by_key(|o| overlap(o)).cloned().or_else(|| self.main_output())
    }

    /// Where windows go on a display: all of it but Deskbar and panels.
    pub fn usable_area(&self, output: &smithay::output::Output) -> Option<Rectangle<i32, Logical>> {
        let geo = self.space.output_geometry(output)?;
        let map = layer_map_for_output(output);
        let zone = display_zone(geo, map.non_exclusive_zone());
        let deskbars = map.layers().filter(|l| l.namespace() == "deskbar").filter_map(|l| Some((map.layer_geometry(l)?, l.cached_state().exclusive_zone)));
        Some(usable_area_with_deskbar(geo, zone, deskbars))
    }

    /// A layer surface drew. If it is a Deskbar and the room beside it
    /// is another than when it last did (it folded away to the right, or
    /// came back), the windows arranged in that room, zoomed or tiled,
    /// take their places again in it (Ben, 2026-11-18: "when it collapses
    /// and expands the windows on the screen should expand/collapse to
    /// fill the space too"). Asked at every surface's commit: 3.6 µs
    /// each on average (500 of them, a test session with Deskbar's
    /// meters drawing), most of them not a layer's and answered at once.
    pub fn deskbar_drew(&mut self, surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface) {
        use smithay::{desktop::WindowSurfaceType, wayland::shell::wlr_layer::LAYER_SURFACE_ROLE};
        if smithay::wayland::compositor::get_role(surface) != Some(LAYER_SURFACE_ROLE) {
            return;
        }
        // (Any layer surface's: Deskbar's room, or a panel's zone kept
        // from the windows, changes the room for them as much: Astra's
        // review, 2026-11-28.)
        let of = |o: &smithay::output::Output| layer_map_for_output(o).layer_for_surface(surface, WindowSurfaceType::TOPLEVEL).is_some();
        let Some(output) = self.space.outputs().find(|o| of(o)).cloned() else { return };
        self.usable_maybe_changed(&[output]);
    }

    /// A layer changed its reservation. Refit tiled windows and move
    /// floating windows clear of the space the panel just took.
    pub fn usable_maybe_changed(&mut self, outputs: &[smithay::output::Output]) {
        use olo_protocol::deskbar::Spot;
        let mut moved = false;
        let mut new = false;
        let mut clear = Vec::new();
        for output in outputs {
            let Some(geo) = self.space.output_geometry(output) else { continue };
            let Some(area) = self.usable_area(output) else { continue };
            let map = layer_map_for_output(output);
            let zone = display_zone(geo, map.non_exclusive_zone());
            let free = Rectangle::new(geo.loc + zone.loc, zone.size);
            let was = self.layer_areas.entry(output.clone()).or_default();
            moved |= was.usable.unwrap_or(geo) != area;
            new |= was.usable.replace(area) != Some(area);
            let free_changed = was.free.replace(free) != Some(free);
            new |= free_changed;

            let bars = map.layers().filter(|l| l.namespace() == "deskbar").map(|l| {
                let st = l.cached_state();
                (map.layer_geometry(l), st.anchor, st.exclusive_zone)
            });
            if let DeskbarPresence::At(spot, bar) = deskbar_presence(geo, zone, bars)
                && was.deskbar.replace(spot) != Some(spot)
            {
                clear.push((output.clone(), spot, bar, area));
            }

            // The inside edge of the reservation bounds the new strip,
            // including when a Deskbar row shares that edge.
            if !free_changed {
                continue;
            }
            let limits = [geo.size.h, geo.size.w, geo.size.h, geo.size.w];
            let kept = panel_insets(&map, limits);
            for (edge, n) in newly_kept(kept, was, limits).into_iter().enumerate() {
                if n == 0 {
                    continue;
                }
                let (strip, spot) = match edge {
                    TOP => (Rectangle::new((geo.loc.x, free.loc.y - n).into(), (geo.size.w, n).into()), Spot::Top),
                    RIGHT => (Rectangle::new((free.loc.x + free.size.w, geo.loc.y).into(), (n, geo.size.h).into()), Spot::TopRight),
                    BOTTOM => (Rectangle::new((geo.loc.x, free.loc.y + free.size.h).into(), (geo.size.w, n).into()), Spot::Bottom),
                    _ => (Rectangle::new((free.loc.x - n, geo.loc.y).into(), (n, geo.size.h).into()), Spot::TopLeft),
                };
                // A window placed under Deskbar's column stays in it.
                clear.push((output.clone(), spot, strip, free));
            }
        }
        if moved {
            self.tiling_space_changed();
        }
        for (output, spot, bar, area) in clear {
            self.clear_floating_of_deskbar(&output, spot, bar, area);
        }
        if new {
            self.tell_usable_areas();
        }
    }

    /// Move covered floating windows clear of this edge. Shrink a
    /// window only if it no longer fits. Tiled and zoomed windows
    /// follow the usable area in `tiling_space_changed`.
    fn clear_floating_of_deskbar(&mut self, output: &smithay::output::Output, spot: olo_protocol::deskbar::Spot, bar: Rectangle<i32, Logical>, usable: Rectangle<i32, Logical>) {
        let all: Vec<WindowElement> = self.space.elements().filter(|w| !self.behind_in_group(w)).cloned().collect();
        for w in all {
            if w.meta().fullscreen.get()
                || self.is_zoomed(&w)
                || Self::tiled(&w).is_some()
                || Self::zoomed_axis(&w).is_some()
                || Self::zoomed_to_part(&w)
                || self.auto_tiled(&w)
                || self.window_output(&w).as_ref() != Some(output)
            {
                continue;
            }
            let Some(frame) = self.space.element_geometry(&w) else { continue };
            let check = if w.rolled() {
                Rectangle::new(frame.loc, smithay::utils::Size::from((frame.size.w, olo_theme::deco::TAB_HEIGHT.min(frame.size.h))))
            } else {
                frame
            };
            let Some(next) = frame_clear_of_deskbar(check, bar, usable, spot) else { continue };
            self.glide_stop(&w);
            if w.rolled() || next.size == frame.size {
                self.unfollow(&w);
                self.space.relocate_element(&w, next.loc);
            } else {
                self.set_frame(&w, next, false);
            }
        }
    }

    /// Windows leave a gap beside a Deskbar column. Tracker needs the
    /// whole area between panels so it can use the corner below the bar.
    pub fn usable_areas(&self) -> Vec<olo_protocol::UsableArea> {
        let frame = |a: Rectangle<i32, Logical>| olo_protocol::Frame { x: a.loc.x, y: a.loc.y, width: a.size.w, height: a.size.h };
        self.space
            .outputs()
            .filter_map(|o| {
                let geo = self.space.output_geometry(o)?;
                let zone = display_zone(geo, layer_map_for_output(o).non_exclusive_zone());
                let free = frame(Rectangle::new(geo.loc + zone.loc, zone.size));
                Some(olo_protocol::UsableArea { output: o.name(), area: frame(self.usable_area(o)?), free: Some(free) })
            })
            .collect()
    }

    /// Tells those who asked (`EventKind::UsableAreas`: the kit, for its
    /// windows that fit what they show) where windows go now, if that
    /// changed since it last told: Deskbar folded away or back, a display
    /// come, gone or set another way. (Asked as Deskbar's room changes and
    /// as the displays do; a few rectangles compared.)
    pub fn tell_usable_areas(&mut self) {
        let areas = self.usable_areas();
        if areas != self.usable_told {
            self.usable_told = areas.clone();
            self.overview_resized();
            self.ipc.broadcast(olo_protocol::Event::UsableAreasChanged { areas });
        }
    }

    /// Zoom (maximize) a window into the tiling area, frame included.
    pub fn zoom_window(&mut self, window: &WindowElement) {
        let Some(area) = self.zoom_area(window) else {
            return;
        };
        // (On its way somewhere: here instead.)
        self.glide_stop(window);
        if let Some(location) = self.space.element_location(window)
            && !self.is_zoomed(window)
        {
            let here = Rectangle::new(location, window.geometry().size);
            window.user_data().insert_if_missing(PreZoom::default);
            window.user_data().insert_if_missing(ZoomedFrom::default);
            let pre = window.user_data().get::<PreZoom>().unwrap();
            // Tiled or arranged (its own frame already kept): come back
            // here, not to its own frame.
            let arranged = pre.0.borrow().is_some();
            *window.user_data().get::<ZoomedFrom>().unwrap().0.borrow_mut() = arranged.then_some(here);
            pre.0.borrow_mut().get_or_insert(here);
        }
        let content = window.inner_size(area.size);
        match window.0.underlying_surface() {
            WindowSurface::Wayland(t) => {
                t.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Maximized);
                    state.size = Some(content);
                });
                if t.is_initial_configure_sent() {
                    t.send_pending_configure();
                }
            }
        }
        // Moved, not mapped again: mapping raises and activates, and a
        // zoom keeps its place in the stack (Zoom All, a refit when the
        // margins change, a client's own maximize).
        if self.space.element_location(window).is_some() {
            self.space.relocate_element(window, area.loc);
        } else {
            self.space.map_element(window.clone(), area.loc, true);
        }
    }

    /// The frame unzooming `window` goes back to, if it is kept.
    pub fn pre_zoom(window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        window.user_data().get::<PreZoom>().and_then(|p| *p.0.borrow())
    }

    /// A window back from a reload, zoomed as it was, `pre` the frame
    /// Restore goes back to. Marked zoomed first, so `zoom_window` keeps
    /// no frame of its own for Restore (it would take the frame the window
    /// has now, a smaller screen's). One put away (on a workspace not
    /// showing) is zoomed as it shows again (`refit_on_map`).
    pub fn zoom_restored(&mut self, window: &WindowElement, pre: Option<Rectangle<i32, Logical>>) {
        window.user_data().insert_if_missing(PreZoom::default);
        window.user_data().insert_if_missing(ZoomedFrom::default);
        *window.user_data().get::<PreZoom>().unwrap().0.borrow_mut() = pre;
        *window.user_data().get::<ZoomedFrom>().unwrap().0.borrow_mut() = None;
        let WindowSurface::Wayland(t) = window.0.underlying_surface();
        t.with_pending_state(|state| state.states.set(xdg_toplevel::State::Maximized));
        if self.space.element_location(window).is_some() {
            self.zoom_window(window);
        } else {
            window.meta().refit_on_map.set(true);
        }
    }

    pub fn unzoom_window(&mut self, window: &WindowElement) {
        // Zoomed from a tile, or a place Tile All gave it: back there (its
        // own frame stays remembered, for Restore).
        let from = window.user_data().get::<ZoomedFrom>().and_then(|z| z.0.borrow_mut().take());
        if let Some(tile) = Self::tiled(window) {
            self.retile(window, tile);
            return;
        }
        // (What it remembers moves with its display; in reach, whatever
        // happened to the displays meanwhile.)
        if let Some(frame) = from {
            let frame = self.put_back_at(frame);
            self.set_frame(window, frame, false);
            return;
        }
        let pre = window.user_data().get::<PreZoom>().and_then(|p| p.0.borrow_mut().take()).map(|r| self.put_back_at(r));
        // (Gliding back: its own frame is where it glides to.)
        if let Some(r) = pre.filter(|_| self.glide_frames) {
            self.set_frame(window, r, false);
            return;
        }
        self.glide_stop(window);
        // (Worked out before taking the surface's lock: inner_size takes it
        // too, and taking it twice hangs the whole desktop.)
        let size = pre.map(|r| window.inner_size(r.size));
        match window.0.underlying_surface() {
            WindowSurface::Wayland(t) => {
                t.with_pending_state(|state| {
                    state.states.unset(xdg_toplevel::State::Maximized);
                    state.size = size;
                });
                if t.is_initial_configure_sent() {
                    t.send_pending_configure();
                }
            }
        }
        if let Some(r) = pre {
            self.space.relocate_element(window, r.loc);
        }
    }

    pub fn is_zoomed(&self, window: &WindowElement) -> bool {
        match window.0.underlying_surface() {
            WindowSurface::Wayland(t) => t.with_pending_state(|s| s.states.contains(xdg_toplevel::State::Maximized)),
        }
    }

    /// Zoom, or unzoom, at the person's word (the tab's box, the key,
    /// Deskbar's menu): the window glides there (`glide`). An auto-tiled
    /// one's is its tree's to show.
    pub fn toggle_zoom(&mut self, window: &WindowElement) {
        if self.auto_tiled(window) {
            if self.is_zoomed(window) {
                self.unzoom_window(window);
            } else {
                self.zoom_window(window);
            }
            return;
        }
        // (On its way into a zoom, it's as good as zoomed.)
        if self.is_zoomed(window) || self.glide_goal(window).is_some_and(|(_, zoom)| zoom) {
            self.glided(|s| s.unzoom_window(window));
        } else {
            self.zoom_gliding(window);
        }
    }

    /// `zoom_window`, the window gliding into the zoom's frame: what it
    /// unzooms to is kept now, from where it is (where it's going, if
    /// it's on its way), and it's zoomed once it's there.
    fn zoom_gliding(&mut self, window: &WindowElement) {
        let (Some(area), Some(location)) = (self.zoom_area(window), self.space.element_location(window)) else { return self.zoom_window(window) };
        let here = self.glide_goal(window).map_or(Rectangle::new(location, window.geometry().size), |(to, _)| to);
        if here == area {
            return self.zoom_window(window);
        }
        window.user_data().insert_if_missing(PreZoom::default);
        window.user_data().insert_if_missing(ZoomedFrom::default);
        {
            let pre = window.user_data().get::<PreZoom>().unwrap();
            // Tiled or arranged (its own frame already kept): come back
            // here, not to its own frame.
            let arranged = pre.0.borrow().is_some();
            *window.user_data().get::<ZoomedFrom>().unwrap().0.borrow_mut() = arranged.then_some(here);
            pre.0.borrow_mut().get_or_insert(here);
        }
        self.glided(|s| s.set_frame(window, area, false));
        self.glide_then_zoom(window);
    }
}

/// Shift-drag on the tab slides it along the window's top edge.
pub struct TabSlideGrab<BackendData: Backend + 'static> {
    start_data: PointerGrabStartData<AnvilState<BackendData>>,
    window: WindowElement,
    initial_offset: i32,
}

impl<BackendData: Backend> PointerGrab<AnvilState<BackendData>> for TabSlideGrab<BackendData> {
    fn motion(
        &mut self,
        data: &mut AnvilState<BackendData>,
        handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>,
        _focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        let dx = (event.location.x - self.start_data.location.x).round() as i32;
        let title = self.window.window_label();
        let content = self.window.content_size();
        let mut deco = self.window.decoration();
        let frame_w = content.w + 2 * olo_theme::deco::BORDER;
        let tab_w = deco.tab_layout(&title, content).width;
        deco.tab_offset = (self.initial_offset + dx).clamp(0, (frame_w - tab_w).max(0));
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
        handle.gesture_swipe_begin(data, event)
    }

    fn gesture_swipe_update(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureSwipeUpdateEvent) {
        handle.gesture_swipe_update(data, event)
    }

    fn gesture_swipe_end(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureSwipeEndEvent) {
        handle.gesture_swipe_end(data, event)
    }

    fn gesture_pinch_begin(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GesturePinchBeginEvent) {
        handle.gesture_pinch_begin(data, event)
    }

    fn gesture_pinch_update(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GesturePinchUpdateEvent) {
        handle.gesture_pinch_update(data, event)
    }

    fn gesture_pinch_end(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GesturePinchEndEvent) {
        handle.gesture_pinch_end(data, event)
    }

    fn gesture_hold_begin(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureHoldBeginEvent) {
        handle.gesture_hold_begin(data, event)
    }

    fn gesture_hold_end(&mut self, data: &mut AnvilState<BackendData>, handle: &mut PointerInnerHandle<'_, AnvilState<BackendData>>, event: &GestureHoldEndEvent) {
        handle.gesture_hold_end(data, event)
    }

    fn start_data(&self) -> &PointerGrabStartData<AnvilState<BackendData>> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut AnvilState<BackendData>) {}
}

/// Settled placement state of Deskbar on one output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeskbarPresence {
    /// No Deskbar surface on this output, or Deskbar is folded away.
    Absent,
    /// Deskbar is mid-transition between row and corner sizes/zones.
    Transition,
    /// Active unfolded Deskbar at `Spot` covering global rectangle `bar`.
    At(olo_protocol::deskbar::Spot, Rectangle<i32, Logical>),
}

/// Classifies the Deskbar layer surface(s) on an output into a settled
/// [`DeskbarPresence`] with global coordinates.
fn deskbar_presence(
    geo: Rectangle<i32, Logical>,
    zone: Rectangle<i32, Logical>,
    deskbars: impl IntoIterator<Item = (Option<Rectangle<i32, Logical>>, smithay::wayland::shell::wlr_layer::Anchor, smithay::wayland::shell::wlr_layer::ExclusiveZone)>,
) -> DeskbarPresence {
    use olo_protocol::deskbar::Spot;
    use smithay::wayland::shell::wlr_layer::{Anchor, ExclusiveZone};

    let mut saw_transition = false;
    for (geom, anchor, ez) in deskbars {
        if let ExclusiveZone::Exclusive(px) = ez
            && px > 0
        {
            if anchor.contains(Anchor::TOP) && !anchor.contains(Anchor::BOTTOM) {
                if zone.loc.y > 0 {
                    return DeskbarPresence::At(Spot::Top, Rectangle::new(geo.loc, (geo.size.w, zone.loc.y).into()));
                }
                saw_transition = true;
                continue;
            }
            if anchor.contains(Anchor::BOTTOM) && !anchor.contains(Anchor::TOP) {
                let bot = geo.size.h - (zone.loc.y + zone.size.h);
                if bot > 0 {
                    return DeskbarPresence::At(Spot::Bottom, Rectangle::new((geo.loc.x, geo.loc.y + zone.loc.y + zone.size.h).into(), (geo.size.w, bot).into()));
                }
                saw_transition = true;
                continue;
            }
        }
        let Some(g) = geom else {
            saw_transition = true;
            continue;
        };
        if g.size.w <= 0 || g.size.h <= 0 {
            saw_transition = true;
            continue;
        }
        if g.size.w <= DESKBAR_FOLDED {
            return DeskbarPresence::Absent;
        }
        if g.size.w >= geo.size.w {
            // Corner anchor still carrying a row-width transition buffer.
            saw_transition = true;
            continue;
        }
        let bottom = anchor.contains(Anchor::BOTTOM) && !anchor.contains(Anchor::TOP);
        let left = anchor.contains(Anchor::LEFT) && !anchor.contains(Anchor::RIGHT);
        let spot = match (bottom, left) {
            (false, false) => Spot::TopRight,
            (false, true) => Spot::TopLeft,
            (true, false) => Spot::BottomRight,
            (true, true) => Spot::BottomLeft,
        };
        return DeskbarPresence::At(spot, Rectangle::new(geo.loc + g.loc, g.size));
    }
    if saw_transition { DeskbarPresence::Transition } else { DeskbarPresence::Absent }
}

/// If floating window `frame` overlaps `bar` (Deskbar's rect in global
/// coordinates), returns a new frame clear of Deskbar inside `usable`:
/// shifted beside the column or above/below the row while keeping its size
/// when `usable` has room, or shrunk along that axis to fit `usable`.
/// Returns `None` when `frame` does not touch `bar`.
fn frame_clear_of_deskbar(frame: Rectangle<i32, Logical>, bar: Rectangle<i32, Logical>, usable: Rectangle<i32, Logical>, spot: olo_protocol::deskbar::Spot) -> Option<Rectangle<i32, Logical>> {
    use olo_protocol::deskbar::Spot;
    let overlaps =
        frame.loc.x < bar.loc.x + bar.size.w && bar.loc.x < frame.loc.x + frame.size.w && frame.loc.y < bar.loc.y + bar.size.h && bar.loc.y < frame.loc.y + frame.size.h;
    if !overlaps || usable.size.w <= 0 || usable.size.h <= 0 {
        return None;
    }
    let mut next = frame;
    match spot {
        Spot::TopLeft | Spot::BottomLeft => {
            next.size.w = frame.size.w.min(usable.size.w).max(1);
            next.loc.x = usable.loc.x;
        }
        Spot::TopRight | Spot::BottomRight => {
            next.size.w = frame.size.w.min(usable.size.w).max(1);
            next.loc.x = (usable.loc.x + usable.size.w - next.size.w).max(usable.loc.x);
        }
        Spot::Top => {
            next.size.h = frame.size.h.min(usable.size.h).max(1);
            next.loc.y = usable.loc.y;
        }
        Spot::Bottom => {
            next.size.h = frame.size.h.min(usable.size.h).max(1);
            next.loc.y = (usable.loc.y + usable.size.h - next.size.h).max(usable.loc.y);
        }
    }
    (next != frame).then_some(next)
}

/// The edges of a display, as `panel_insets` and `newly_kept` count them.
const TOP: usize = 0;
const RIGHT: usize = 1;
const BOTTOM: usize = 2;
const LEFT: usize = 3;

/// Add the reservations on each edge, including signed margins.
/// Deskbar already handles its own moves and folds.
fn panel_insets(map: &smithay::desktop::LayerMap, limits: [i32; 4]) -> [Vec<(String, i32)>; 4] {
    use smithay::wayland::shell::wlr_layer::{Anchor, ExclusiveZone};
    let mut panels: [Vec<_>; 4] = Default::default();
    for layer in map.layers().filter(|l| l.namespace() != "deskbar") {
        let st = layer.cached_state();
        let ExclusiveZone::Exclusive(n) = st.exclusive_zone else { continue };
        // Match Smithay's effective_exclusive_edge. An explicit edge
        // wins, then a single anchor or the middle of three anchors.
        let edge = st.exclusive_edge.or_else(|| match st.anchor.bits().count_ones() {
            1 => Some(st.anchor),
            3 => match st.anchor.complement() {
                Anchor::TOP => Some(Anchor::BOTTOM),
                Anchor::BOTTOM => Some(Anchor::TOP),
                Anchor::LEFT => Some(Anchor::RIGHT),
                Anchor::RIGHT => Some(Anchor::LEFT),
                _ => None,
            },
            _ => None,
        });
        let (i, margin) = match edge {
            Some(Anchor::TOP) => (TOP, st.margin.top),
            Some(Anchor::RIGHT) => (RIGHT, st.margin.right),
            Some(Anchor::BOTTOM) => (BOTTOM, st.margin.bottom),
            Some(Anchor::LEFT) => (LEFT, st.margin.left),
            _ => continue,
        };
        let depth = (i64::from(n) + i64::from(margin)).clamp(0, i64::from(limits[i])) as i32;
        if depth > 0 {
            panels[i].push((layer.namespace().to_owned(), depth));
        }
    }
    panels
}

/// The namespace identifies a panel across a restart. Remember the
/// last panel that left each edge until a panel takes its place or it
/// moves elsewhere. Another client may still be using the same edge.
fn newly_kept(now: [Vec<(String, i32)>; 4], was: &mut crate::state::LayerAreas, limits: [i32; 4]) -> [i32; 4] {
    let mut growth = [0; 4];
    for (edge, panels) in now.iter().enumerate() {
        let old = &was.panels[edge];
        let depth = |list: &[(String, i32)]| list.iter().fold(0i32, |sum, (_, n)| sum.saturating_add(*n)).min(limits[edge]);
        let delta = depth(panels) - depth(old);
        let gone = &mut was.gone[edge];
        // The layer map preserves order when a client leaves. Comparing
        // the first difference also handles two copies of the same panel.
        let same = old.iter().zip(panels).take_while(|(a, b)| a == b).count();
        if panels.len() < old.len() {
            *gone = old.get(same).cloned();
        }
        if delta > 0 {
            let restart = gone.take().is_some_and(|panel| panels.len() > old.len() && panel.1 == delta && panels.get(same) == Some(&panel));
            if !restart {
                growth[edge] = delta;
            }
        }
        if let Some((name, _)) = gone
            && now.iter().enumerate().any(|(i, others)| i != edge && others.iter().any(|(other, _)| other == name))
        {
            *gone = None;
        }
    }
    was.panels = now;
    growth
}

/// A negative margin can extend Smithay's zone past the monitor, and
/// an oversized reservation can put its origin beyond the far edge.
/// Clip both ends before translating to desktop coordinates.
fn display_zone(geo: Rectangle<i32, Logical>, zone: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let clip = |start: i32, length: i32, limit| {
        let end = start.saturating_add(length).clamp(0, limit);
        let start = start.clamp(0, limit);
        (start, (end - start).max(0))
    };
    let (x, w) = clip(zone.loc.x, zone.size.w, geo.size.w);
    let (y, h) = clip(zone.loc.y, zone.size.h, geo.size.h);
    Rectangle::new((x, y).into(), (w, h).into())
}

/// Computes the usable window area on an output from its geometry, its
/// non-exclusive layer zone, and any Deskbar layer surfaces.
///
/// Corner Deskbars reserve no edge (`ExclusiveZone::Neutral`), so windows stop
/// beside them; folded Deskbars and exclusive-zone row Deskbars do not
/// side-trim the area even if a row's width rounds 1 pt under `geo.size.w` at
/// fractional scale or during a transition frame.
fn usable_area_with_deskbar(
    geo: Rectangle<i32, Logical>,
    zone: Rectangle<i32, Logical>,
    deskbars: impl IntoIterator<Item = (Rectangle<i32, Logical>, smithay::wayland::shell::wlr_layer::ExclusiveZone)>,
) -> Rectangle<i32, Logical> {
    use smithay::wayland::shell::wlr_layer::ExclusiveZone;
    let mut area = Rectangle::new(geo.loc + zone.loc, zone.size);
    let bar = deskbars.into_iter().find_map(|(g, ez)| {
        let exclusive = matches!(ez, ExclusiveZone::Exclusive(_));
        (!exclusive && g.size.w > DESKBAR_FOLDED && g.size.h > 0 && g.size.w < geo.size.w).then_some(g)
    });
    if let Some(bar) = bar.map(|b| Rectangle::new(geo.loc + b.loc, b.size)) {
        if bar.loc.x + bar.size.w / 2 >= area.loc.x + area.size.w / 2 {
            let right = bar.loc.x - DESKBAR_GAP;
            area.size.w = area.size.w.min((right - area.loc.x).max(0));
        } else {
            let left = bar.loc.x + bar.size.w + DESKBAR_GAP;
            area.size.w = (area.size.w - (left - area.loc.x).max(0)).max(0);
            area.loc.x = area.loc.x.max(left);
        }
    }
    area
}

/// Whether `window`'s client is still there. A client that disconnects
/// has its windows destroyed one by one; while that goes on its other
/// windows are still in the space, and an event naming one (the keyboard
/// entering it, as the next window down takes focus) names an object of
/// a client that's gone, which wayland-backend aborts the process for
/// (it happens in a destructor, which can't unwind): killing an app with
/// two windows took app_server down.
pub fn live(window: &WindowElement) -> bool {
    use smithay::reexports::wayland_server::Resource;
    window.wl_surface().is_some_and(|s| s.is_alive() && s.client().is_some())
}

#[cfg(test)]
mod tests {
    use super::{DESKBAR_FOLDED, DESKBAR_GAP, DeskbarPresence, deskbar_presence, frame_clear_of_deskbar, usable_area_with_deskbar};
    use olo_protocol::deskbar::Spot;
    use smithay::{
        utils::{Logical, Rectangle},
        wayland::shell::wlr_layer::{Anchor, ExclusiveZone},
    };

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn a_zone_with_reversed_edges_is_empty() {
        let display = r(0, 0, 1280, 800);
        // Smithay floors both lengths today. Check our own boundary too.
        let mut zone = r(800, 500, 0, 0);
        zone.size.w = -320;
        zone.size.h = -200;
        assert_eq!(super::display_zone(display, zone), r(800, 500, 0, 0));
    }

    #[test]
    fn usable_area_trims_corner_deskbar_and_leaves_exclusive_row_alone() {
        let geo = r(0, 0, 1280, 800);
        let full_zone = r(0, 0, 1280, 800);

        // Top-right and bottom-right corner columns stop windows on the right.
        let right_bar = (r(1280 - 172, 0, 172, 220), ExclusiveZone::Neutral);
        assert_eq!(usable_area_with_deskbar(geo, full_zone, [right_bar]), r(0, 0, 1280 - 172 - DESKBAR_GAP, 800));

        // Top-left and bottom-left corner columns stop windows on the left.
        let left_bar = (r(0, 580, 172, 220), ExclusiveZone::Neutral);
        assert_eq!(usable_area_with_deskbar(geo, full_zone, [left_bar]), r(172 + DESKBAR_GAP, 0, 1280 - 172 - DESKBAR_GAP, 800));

        // Folded Deskbar leaves the full width to windows.
        let folded = (r(1280 - DESKBAR_FOLDED, 0, DESKBAR_FOLDED, 28), ExclusiveZone::Neutral);
        assert_eq!(usable_area_with_deskbar(geo, full_zone, [folded]), geo);

        // Top row reserving 30 pt: never side-trimmed even if fractional-scale
        // rounding reports 1279 pt wide or a transition frame still has 172 pt.
        let top_zone = r(0, 30, 1280, 770);
        assert_eq!(usable_area_with_deskbar(geo, top_zone, [(r(0, 0, 1279, 30), ExclusiveZone::Exclusive(30))]), r(0, 30, 1280, 770));
        assert_eq!(usable_area_with_deskbar(geo, top_zone, [(r(0, 0, 172, 30), ExclusiveZone::Exclusive(30))]), r(0, 30, 1280, 770));

        // Second display offset at x = 1280 with left column and bottom row.
        let geo2 = r(1280, 0, 1280, 800);
        assert_eq!(usable_area_with_deskbar(geo2, full_zone, [(r(0, 0, 172, 200), ExclusiveZone::Neutral)]), r(1280 + 172 + DESKBAR_GAP, 0, 1280 - 172 - DESKBAR_GAP, 800));
        let bottom_zone = r(0, 0, 1280, 770);
        assert_eq!(usable_area_with_deskbar(geo2, bottom_zone, [(r(0, 770, 1279, 30), ExclusiveZone::Exclusive(30))]), r(1280, 0, 1280, 770));
    }

    #[test]
    fn floating_frames_move_or_shrink_clear_only_when_deskbar_covers_them() {
        let geo = r(0, 0, 1280, 800);
        let left_bar = r(0, 0, 172, 180);
        let left_usable = r(176, 0, 1104, 800);
        // Covered by TopLeft: moves right keeping size when display has room.
        assert_eq!(frame_clear_of_deskbar(r(28, 36, 760, 706), left_bar, left_usable, Spot::TopLeft), Some(r(176, 36, 760, 706)));
        // Wider than usable: shrinks width to usable width.
        assert_eq!(frame_clear_of_deskbar(r(20, 36, 1200, 500), left_bar, left_usable, Spot::TopLeft), Some(r(176, 36, 1104, 500)));
        // Untouched by TopLeft: stays exactly where it is.
        assert_eq!(frame_clear_of_deskbar(r(400, 36, 500, 400), left_bar, left_usable, Spot::TopLeft), None);
        assert_eq!(frame_clear_of_deskbar(r(20, 300, 400, 300), left_bar, left_usable, Spot::TopLeft), None);

        // Along the Bottom: window whose foot touches the bottom moves up keeping size;
        // taller-than-usable window shrinks height to usable height.
        let bot_bar = r(0, 770, 1280, 30);
        let bot_usable = r(0, 0, 1280, 770);
        assert_eq!(frame_clear_of_deskbar(r(40, 100, 760, 700), bot_bar, bot_usable, Spot::Bottom), Some(r(40, 70, 760, 700)));
        assert_eq!(frame_clear_of_deskbar(r(40, 10, 760, 790), bot_bar, bot_usable, Spot::Bottom), Some(r(40, 0, 760, 770)));
        assert_eq!(frame_clear_of_deskbar(r(40, 40, 500, 400), bot_bar, bot_usable, Spot::Bottom), None);

        // Along the Top: window under top edge moves down keeping size.
        let top_bar = r(0, 0, 1280, 30);
        let top_usable = r(0, 30, 1280, 770);
        assert_eq!(frame_clear_of_deskbar(r(40, 8, 600, 500), top_bar, top_usable, Spot::Top), Some(r(40, 30, 600, 500)));
        assert_eq!(frame_clear_of_deskbar(r(40, 40, 600, 500), top_bar, top_usable, Spot::Top), None);

        // TopRight: covered window shifts left, untouched window stays put.
        let right_bar = r(1108, 0, 172, 180);
        let right_usable = r(0, 0, 1104, 800);
        assert_eq!(frame_clear_of_deskbar(r(700, 40, 500, 400), right_bar, right_usable, Spot::TopRight), Some(r(604, 40, 500, 400)));
        assert_eq!(frame_clear_of_deskbar(r(100, 40, 500, 400), right_bar, right_usable, Spot::TopRight), None);

        // Presence classification: rows use full edge strip, folded is Absent,
        // row-width buffer on corner anchor is Transition.
        assert_eq!(
            deskbar_presence(geo, r(0, 0, 1280, 770), [(Some(r(0, 770, 172, 30)), Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT, ExclusiveZone::Exclusive(30))]),
            DeskbarPresence::At(Spot::Bottom, r(0, 770, 1280, 30))
        );
        assert_eq!(
            deskbar_presence(geo, geo, [(Some(r(1280 - DESKBAR_FOLDED, 0, DESKBAR_FOLDED, 26)), Anchor::TOP | Anchor::RIGHT, ExclusiveZone::Neutral)]),
            DeskbarPresence::Absent
        );
        assert_eq!(
            deskbar_presence(geo, geo, [(Some(r(0, 0, 1280, 30)), Anchor::TOP | Anchor::LEFT, ExclusiveZone::Neutral)]),
            DeskbarPresence::Transition
        );
    }
}
