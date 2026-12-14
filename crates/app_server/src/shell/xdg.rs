use std::cell::RefCell;

use smithay::{
    backend::input::InputTime,
    desktop::{PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Window, WindowSurfaceType, find_popup_root_surface, get_popup_toplevel_coords, layer_map_for_output},
    input::{
        Seat,
        pointer::{Focus, GrabStartData as PointerGrabStartData, MotionEvent, PointerHandle},
    },
    output::Output,
    reexports::{
        wayland_protocols::xdg::{decoration as xdg_decoration, shell::server::xdg_toplevel},
        wayland_server::{
            Resource,
            protocol::{wl_output, wl_seat, wl_surface::WlSurface},
        },
    },
    utils::{IsAlive, Logical, Point, Rectangle, Serial, Size},
    wayland::{
        compositor::{self, with_states},
        seat::WaylandFocus,
        shell::xdg::{Configure, PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler, XdgShellState},
    },
};
use tracing::{trace, warn};

/// The app ids of clipboard tools' windows (`clipboard_helper`).
const CLIPBOARD_HELPERS: &[&str] = &["io.github.bugaevc.wl-clipboard"];

use crate::{
    desktop::{Centre, Centred},
    focus::KeyboardFocusTarget,
    shell::{TouchMoveSurfaceGrab, TouchResizeSurfaceGrab},
    state::{AnvilState, Backend},
};

use super::{FullscreenSurface, PointerMoveSurfaceGrab, PointerResizeSurfaceGrab, ResizeData, ResizeEdge, ResizeState, SurfaceData, WindowElement, place_new_window, tiling::CASCADE};

impl<BackendData: Backend> XdgShellHandler for AnvilState<BackendData> {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let t = std::time::Instant::now();
        // Do not send a configure here, the initial configure
        // of a xdg_surface has to be sent during the commit if
        // the surface is not already configured
        let window = WindowElement(Window::new_wayland_window(surface.clone()));
        let client = surface.wl_surface().client();
        let pid = client.as_ref().and_then(|c| crate::state::client_pid(c, &self.display_handle));
        if let (Some(pid), Some(c)) = (pid, &client) {
            *window.meta().owner.borrow_mut() = Some((pid, c.id()));
        }
        // New windows come up focused, as on BeOS (and active as they're
        // put in their place). One that has them only for having just
        // opened (not shown yet) passes on what it had.
        let before = match self.focused_window().filter(|w| !w.meta().placed.get()) {
            Some(new) => new.meta().focus_before.borrow().clone(),
            None => (self.seat.get_keyboard().and_then(|k| k.current_focus()), self.space.elements().find(|w| w.decoration().focused).cloned()),
        };
        let opener = before.1.clone();
        *window.meta().focus_before.borrow_mut() = before;
        let near = self.new_window_near(client.as_ref().map(|c| c.id()));
        place_new_window(&mut self.space, near, &window, true);
        // Opened from one of its app's floating windows (Preferences ▸
        // Sound's Try It, from the Sound panel), it floats too, over it:
        // zoomed by Focus or tiled, it would be under the window it was
        // opened from (Ben, 2026-11-06).
        if let (Some(opener), Some(client)) = (opener, &client)
            && opener.meta().owner.borrow().as_ref().is_some_and(|(_, c)| *c == client.id())
            && self.floats(&opener)
            && self.window_output(&window).is_some_and(|o| self.mode_now(&o) != olo_protocol::WindowingMode::Standard)
        {
            tracing::info!(window = window.id(), opener = opener.id(), "opened from its app's floating window: it floats too");
            Self::restore_float_override(&window, Some(true));
        }
        self.focus_window(&window);

        compositor::add_post_commit_hook(surface.wl_surface(), |state: &mut Self, _, surface| {
            if state.clipboard_helper(surface) {
                return;
            }
            let t = std::time::Instant::now();
            // (Where it goes once it has content: `place_on_content`.)
            // Picture in picture is placed by itself.
            state.pip_claim(surface);
            // A window coming back asks for its old size in its first
            // configure (sent just below).
            state.claim_placement(surface);
            // Auto-tiled: a new window opens in its tile; in Focus, zoomed.
            state.auto_claim(surface);
            state.focus_claim(surface);
            state.timings.within(|| "a window's placing after a commit".into(), t);
        });
        self.timings.within(|| "a new window".into(), t);
    }

    fn app_id_changed(&mut self, _surface: ToplevelSurface) {
        self.check_window_names();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.screen_fill_surface_gone(surface.wl_surface());
        // A clipboard tool's window, done: the keyboard back where it was.
        if let Some(i) = self.clipboard_helpers.iter().position(|(w, _)| w.0.toplevel().is_some_and(|t| t == &surface)) {
            let (helper, before) = self.clipboard_helpers.remove(i);
            helper.meta().fullscreen.set(false);
            self.clear_fullscreen_surface(surface.wl_surface(), None);
            // (Once the helper's client is gone, if it's going: see below.)
            self.handle.insert_idle(move |state| match before.filter(|w| state.space.element_location(w).is_some()) {
                Some(w) => state.focus_window(&w),
                None => state.focus_topmost(),
            });
            return;
        }
        // When the focused window goes, a child sheet/dialog hands focus back
        // to its parent window if still mapped (`SHEET-FOCUS`), otherwise the
        // next window down takes focus.
        let parent = surface.parent();
        let Some(window) = self.all_windows().into_iter().find(|w| w.0.toplevel().is_some_and(|t| t == &surface)) else {
            self.clear_fullscreen_surface(surface.wl_surface(), None);
            return;
        };
        window.meta().fullscreen.set(false);
        self.clear_fullscreen_surface(surface.wl_surface(), None);
        self.remember_placement(&window, surface.wl_surface().client().is_none());
        // (Its frame for a display's turn back goes with it: sensors.rs.)
        self.forget_kept_frame(&window);
        if self.space.element_location(&window).is_none() {
            return; // parked: not on screen, nothing to refocus
        }
        let keyboard = self.seat.get_keyboard().unwrap();
        let had_focus = match keyboard.current_focus() {
            Some(KeyboardFocusTarget::Window(w)) => w == window.0,
            Some(KeyboardFocusTarget::Bundle(w)) => w == window,
            None => true,
            _ => false,
        };
        self.space.unmap_elem(&window);
        // The pointer, if it was on it, is on what was behind it.
        self.repoint_soon();
        if had_focus {
            if surface.wl_surface().client().is_some() {
                self.focus_parent_or_topmost(parent.as_ref());
            } else {
                // Its client disconnected, its windows being destroyed one
                // by one: moving the focus now would send the keyboard's
                // leave to the client going away (wayland-backend aborts
                // for that, in a destructor). Once it's gone.
                self.handle.insert_idle(move |state| state.focus_parent_or_topmost(parent.as_ref()));
            }
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        // Do not send a configure here, the initial configure
        // of a xdg_surface has to be sent during the commit if
        // the surface is not already configured
        let t = std::time::Instant::now();

        self.unconstrain_popup(&surface);

        let popup = PopupKind::from(surface);
        if let Ok(root) = find_popup_root_surface(&popup) {
            self.screen_fill_surface_gone(&root);
        }
        if let Err(err) = self.popups.track_popup(popup) {
            warn!("Failed to track popup: {}", err);
        }
        self.timings.within(|| "a new popup".into(), t);
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            let geometry = positioner.get_geometry();
            state.geometry = geometry;
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let seat: Seat<AnvilState<BackendData>> = Seat::from_resource(&seat).unwrap();
        self.move_request_xdg(&surface, &seat, serial)
    }

    fn resize_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial, edges: xdg_toplevel::ResizeEdge) {
        let seat: Seat<AnvilState<BackendData>> = Seat::from_resource(&seat).unwrap();
        self.resize_request_xdg(&surface, &seat, serial, edges.into());
    }

    fn ack_configure(&mut self, surface: WlSurface, configure: Configure) {
        if let Configure::Toplevel(configure) = configure {
            with_states(&surface, |states| {
                if let Some(data) = states.data_map.get::<RefCell<SurfaceData>>() {
                    let mut data = data.borrow_mut();
                    // A client can skip straight to the final configure, as it
                    // does when a resize ends as soon as the button is pressed.
                    if let ResizeState::WaitingForFinalAck(released, serial) = data.resize_state
                        && configure.serial >= serial
                    {
                        data.resize_state = ResizeState::WaitingForCommit(released);
                    }
                }
            });

            let window = self.space.elements().find(|element| element.wl_surface().as_deref() == Some(&surface));
            if let Some(window) = window {
                use xdg_decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
                let is_ssd = configure.state.decoration_mode.map(|mode| mode == Mode::ServerSide).unwrap_or(false) || crate::state::kde_server_side(&surface);
                window.set_ssd(is_ssd);
            }
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, wl_output: Option<wl_output::WlOutput>) {
        // (A pointer its program hid while it rested: hidden only in full screen.)
        self.handle.insert_idle(|state| state.pointer_hide_apply());
        // NOTE: This is only one part of the solution. We can set the
        // location and configure size here, but the surface should be rendered fullscreen
        // independently from its buffer size
        let wl_surface = surface.wl_surface();
        // (Hidden too, on another workspace or in the scratchpad: its state
        // is the app's either way, and kept apart they disagreed.)
        let window = self.all_windows().into_iter().find(|window| window.wl_surface().map(|s| &*s == wl_surface).unwrap_or(false));
        // The display asked for (resolving a mirror to its source, and
        // requiring a mapped display), else the one the window is on (where
        // most of it is: Quick Look on the display it opened on), else the
        // one the person is at. Its size and the display it fills are the
        // same one's.
        let output = wl_output
            .as_ref()
            .and_then(Output::from_resource)
            .map(|o| crate::render::mirror_source(&o).unwrap_or(o))
            .filter(|o| self.space.output_geometry(o).is_some())
            .or_else(|| window.as_ref().and_then(|w| self.display_of(w)))
            .or_else(|| self.space.output_under(self.pointer.current_location()).next().cloned())
            .or_else(|| self.space.outputs().next().cloned());
        let geometry = output.as_ref().and_then(|o| self.space.output_geometry(o));

        if let (Some(geometry), Some(output), Some(window)) = (geometry, output, window) {
            let client = match self.display_handle.get_client(wl_surface.id()) {
                Ok(client) => client,
                Err(_) => return,
            };
            // Only store a `wl_output` that actually belongs to `output`.
            let mut fullscreen_output = wl_output.filter(|r| Output::from_resource(r).as_ref() == Some(&output));
            for client_output in output.client_outputs(&client) {
                fullscreen_output = Some(client_output);
            }
            // Full screen on one display only: off any other it filled.
            let others: Vec<Output> = self.space.outputs().chain(self.mirrors.iter()).filter(|o| **o != output).cloned().collect();
            let mut cleared_others = Vec::new();
            for o in others {
                if let Some(f) = o.user_data().get::<FullscreenSurface>()
                    && f.clear_if(|w| *w == window).is_some()
                {
                    self.backend_data.reset_buffers(&o);
                    cleared_others.push(o);
                }
            }
            if !cleared_others.is_empty() {
                self.backend_data.wake(Some(&cleared_others));
            }
            // If another live window currently fills `output`, transition it
            // out of fullscreen cleanly before handing the slot to `window`
            // so closing `window` later cannot strand the predecessor with
            // `meta().fullscreen == true` and no output slot.
            if let Some(prev) = output.user_data().get::<FullscreenSurface>().and_then(FullscreenSurface::get)
                && prev != window
            {
                self.leave_fullscreen(&prev);
                let prev_above = self.space.elements().position(|w| w == &window).zip(self.space.elements().position(|w| w == &prev)).is_some_and(|(wi, pi)| wi < pi);
                if prev_above {
                    self.space.raise_element_above(&window, &prev, false);
                }
            }
            // (Its place and size kept the first time, not again from full
            // screen.)
            if !window.meta().fullscreen.get()
                && let Some(at) = self.space.element_location(&window).or_else(|| self.parked.0.borrow().contains(&window).then(|| window.meta().saved_location.get()))
            {
                window.meta().before_fullscreen.set(Some(smithay::utils::Rectangle::new(at, window.0.geometry().size)));
            }
            window.meta().fullscreen.set(true);

            surface.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Fullscreen);
                state.size = Some(geometry.size);
                state.fullscreen_output = fullscreen_output;
            });
            output.user_data().insert_if_missing(FullscreenSurface::default);
            output.user_data().get::<FullscreenSurface>().unwrap().set(window.clone());
            // At its display's corner, where it's drawn (its place is kept
            // in `before_fullscreen`): left where it was, at the display's
            // size, most of it lay on the next display, which every "which
            // display is it on" then answered, and it was pushed onto that
            // one, off the display drawing it (tile-qa, seed 74).
            if self.space.element_location(&window).is_some() {
                self.space.relocate_element(&window, geometry.loc);
            } else {
                window.meta().saved_location.set(geometry.loc);
            }
            trace!("Fullscreening: {:?}", window);
        }

        // The protocol demands us to always reply with a configure,
        // regardless of we fulfilled the request or not
        if surface.is_initial_configure_sent() {
            surface.send_configure();
        } else {
            // Will be sent during initial configure
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.leave_fullscreen_inner(surface, None);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(window) = self.window_for_surface(surface.wl_surface()) {
            self.zoom_window(&window);
        }
        // The protocol demands us to always reply with a configure.
        if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(window) = self.window_for_surface(surface.wl_surface()) {
            self.unzoom_window(&window);
        } else {
            surface.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Maximized);
                state.size = None;
            });
        }
        if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        // Smithay's popup keyboard grab only hands the keyboard back to the
        // window on the next key press, so a menu's window would show no
        // caret (and a text field no selection) until then. Give it back,
        // ending the grab, as soon as the last popup of the grab is gone
        // (once the popup manager has seen it go: before, the grab hands
        // the keyboard back but stays, and refuses the next menu of any
        // other program, as Deskbar's right after a window's tab menu
        // put away with Escape).
        let gone = surface.wl_surface().clone();
        let root = self.popup_root_focus(&PopupKind::Xdg(surface));
        // The menu it was of: the one up now (its generation, `MenuBook`),
        // or an older one, whose going changes nothing of a menu begun
        // since (it gave its program the next menu's clipboard, and took
        // what the next had saved to give the keyboard back to).
        let gone_root = root.as_ref().and_then(|r| r.wl_surface().map(|s| s.into_owned()));
        let generation = self.popup_grab.as_ref().filter(|g| gone_root.is_some() && grab_root(g) == gone_root).map(|_| self.menus.generation());
        // Its program still has the keyboard, as far as setting the
        // clipboard goes, until it's given back below.
        if let Some(g) = generation
            && self.seat.get_keyboard().is_some_and(|k| k.with_grab(|_, grab| grab.is::<PopupKeyboardGrab<Self>>()).unwrap_or(false))
            && let Some(client) = gone.client()
        {
            self.menus.going(g, client.id());
        }
        self.handle.insert_idle(move |state| {
            if let Some(g) = generation {
                state.menus.gone(g);
            }
            state.popups.cleanup();
            // (The grab kept, ended with its menus, let go: it holds the
            // surface they were of.)
            if state.popup_grab.as_ref().is_some_and(|g| g.has_ended()) {
                state.popup_grab = None;
            }
            // A parent menu still open keeps its grab (and the keyboard).
            let open = root.as_ref().and_then(|r| r.wl_surface()).is_some_and(|w| smithay::desktop::PopupManager::popups_for_surface(&w).any(|(p, _)| p.alive() && *p.wl_surface() != gone));
            // Only for the menu up now: one begun since (opened as this
            // went, Deskbar's after a window's) has the keyboard, and what
            // had it before, as its own.
            if let Some(g) = generation
                && g == state.menus.generation()
                && let Some(keyboard) = state.seat.get_keyboard()
                && keyboard.is_grabbed()
                && !open
            {
                // Back to what had the keyboard as the menu opened (the
                // window clicked for it; for Deskbar's, which never takes
                // the keyboard, the window typed into), else the menu's
                // window (a popup gone can't always say whose it was: then
                // the grab's parent); not if its window went with it (the
                // tab menu's layer: the keyboard stays where its choice put
                // it).
                let before = state.menus.take_before(g);
                let start = keyboard.with_grab(|_, grab| grab.start_data().focus.clone()).flatten();
                let takes = |f: &KeyboardFocusTarget| f.alive() && !matches!(f, KeyboardFocusTarget::LayerSurface(l) if !l.can_receive_keyboard_focus());
                let back = match &root {
                    Some(r) if !r.alive() => None,
                    _ => before.filter(takes).or(root.clone().filter(takes)).or(start.filter(takes)),
                };
                // The grab first: it ignores focus changes until it thinks
                // itself over, which is only once the popup's surface has
                // gone too (a kit app keeps it a while), so the window
                // never got the keyboard back.
                if keyboard.with_grab(|_, grab| grab.is::<PopupKeyboardGrab<Self>>()).unwrap_or(false) {
                    keyboard.unset_grab(state);
                }
                if let Some(back) = back.filter(|r| r.alive()) {
                    keyboard.set_focus(state, Some(back), smithay::utils::SERIAL_COUNTER.next_serial());
                }
            }
            // Its window draws itself without the menu (a menu bar's title
            // let go; the window menu's clear layer closing) on its next
            // frame, which Olo's apps wait for: one now, not at whatever
            // next changes on screen, which may be a while (a click
            // meanwhile went to the window menu's layer, still there).
            if let Some(root) = root.as_ref().filter(|r| r.alive())
                && let Some(surface) = root.wl_surface()
                && let Some(output) = state.space.outputs().next().cloned()
            {
                let time: std::time::Duration = state.clock.now().into();
                smithay::desktop::utils::send_frames_surface_tree(&surface, &output, time, None, |_, _| Some(output.clone()));
            }
            // The pointer's popup grab likewise ends only on the next motion,
            // and then enters the window where the pointer was before that
            // motion (on the chosen item), dropping the motion itself: a
            // click on a menu title right after choosing an item would land
            // on the text under the item instead. Move the pointer where it
            // is now, which ends the grab and enters whatever is under it.
            let pointer = state.pointer.clone();
            let location = pointer.current_location();
            let under = state.surface_under(location);
            // (Where it is: not brought there.)
            state.repointing = true;
            pointer.motion(state, under, &MotionEvent { location, serial: smithay::utils::SERIAL_COUNTER.next_serial(), time: InputTime::now() });
            state.repointing = false;
            pointer.frame(state);
        });
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let t = std::time::Instant::now();
        self.grab_inner(surface, seat, serial);
        self.timings.within(|| "a popup's grab".into(), t);
    }
}

impl<BackendData: Backend + 'static> AnvilState<BackendData> {
    // The kit sends a choice and destroys its popup on separate sockets.
    // Either can arrive first. Only release this menu's own grabs.
    pub(super) fn finish_tab_menu(&mut self, pid: i32) -> Result<(), super::bundles::Block> {
        if let Some(grab) = self.popup_grab.as_ref().filter(|g| !g.has_ended()) {
            let Some(KeyboardFocusTarget::LayerSurface(layer)) = grab.keyboard_grab_start_data().focus.as_ref() else {
                return Err(super::bundles::Block::Input);
            };
            let client = layer.wl_surface().client();
            if layer.namespace() != "window-menu" || client.and_then(|c| crate::state::client_pid(&c, &self.display_handle)) != Some(pid) {
                return Err(super::bundles::Block::Input);
            }
            self.put_away_menus_for(None);
        } else {
            // Smithay can keep an ended pointer grab until the next motion.
            self.let_go_of_menu_devices();
        }
        Ok(())
    }

    fn grab_inner(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let seat: Seat<AnvilState<BackendData>> = Seat::from_resource(&seat).unwrap();
        let kind = PopupKind::Xdg(surface);
        let Some(root) = self.popup_root_focus(&kind) else { return };
        // A window's menu (its tab right-clicked: `window_menu`) asks as
        // the button may still be down, with no press of its own to name
        // (the press was app_server's, on the tab); refused, it showed with
        // no grab, and its clear layer outlived it when put away with
        // Escape, taking the next click (Deskbar's). It takes the pointer
        // from that press instead.
        let window_menu = matches!(&root, crate::focus::KeyboardFocusTarget::LayerSurface(l) if l.namespace() == "window-menu");
        let root_wl = root.wl_surface().map(|s| s.into_owned());
        // Menus of another surface's still up (a window's menu, which
        // doesn't wait for theirs to go, over Deskbar's) are put away, and
        // the keyboard and pointer let go of, before this one is asked for:
        // Smithay's grab is one for the seat, and asked while theirs was up
        // it told this menu's program it had broken the protocol, cutting
        // it off; asked after theirs had just gone, putting theirs away
        // after emptied this one's (reviews, 2026-11-28). What had the
        // keyboard before them is kept, for when this menu goes.
        let submenu = self.popup_grab.as_ref().is_some_and(|g| !g.has_ended() && grab_root(g) == root_wl);
        let foreign = self.popup_grab.as_ref().is_some_and(|g| replaces(g.has_ended(), grab_root(g).as_ref(), root_wl.as_ref()));
        if foreign {
            if let Some(mut older) = self.popup_grab.take() {
                older.ungrab(PopupUngrabStrategy::All);
            }
            self.let_go_of_menu_devices();
        }
        // A submenu asks with its menu's grab's serial; a menu with the
        // press that opened it (or the last grab's, a menu just gone whose
        // keyboard grab is still there a turn). Both checked before either
        // device's grab is taken: the pointer refusing it had left the
        // keyboard the new menu's.
        let parent = self.popup_grab.as_ref().map(|g| g.serial());
        let (keyboard, pointer) = (seat.get_keyboard(), seat.get_pointer());
        let keyboard_ok = keyboard.as_ref().is_none_or(|k| serial_ok(k.is_grabbed(), window_menu, k.has_grab(serial), parent.is_some_and(|p| k.has_grab(p))));
        let pointer_ok = pointer.as_ref().is_none_or(|p| serial_ok(p.is_grabbed(), window_menu, p.has_grab(serial), parent.is_some_and(|s| p.has_grab(s))));
        if !(keyboard_ok && pointer_ok) {
            // (As Smithay's grab ungrabbed would: the popup put away.)
            if let Some(root_wl) = root_wl.as_ref() {
                let _ = smithay::desktop::PopupManager::dismiss_popup(root_wl, &kind);
            }
            return;
        }
        let Ok(grab) = self.popups.grab_popup(root, kind, &seat, serial) else { return };
        self.screen_fill_cancel();
        // A menu's first popup (not a submenu): a generation of its own
        // (`MenuBook`), and what has the keyboard now gets it back when the
        // menu goes; what a menu put away for it, or one just gone, would
        // have given it back to, if any.
        if !submenu {
            let carried = self.menus.handed_on();
            let before = carried.or_else(|| keyboard.as_ref().and_then(|k| k.current_focus()));
            self.menus.begun(before);
        }
        if let Some(keyboard) = keyboard {
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = pointer {
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
        // (A submenu's grab holds its menu's too: ended, it puts away the
        // lot.)
        self.popup_grab = Some(grab);
    }

    /// The keyboard's and the pointer's popup grabs let go of, menus put
    /// away: each would otherwise end only on its next event, and until
    /// then a slow program's menu, gone or going, took the keys, the wheel
    /// and the clicks meant for what took them.
    fn let_go_of_menu_devices(&mut self) {
        if let Some(keyboard) = self.seat.get_keyboard()
            && keyboard.with_grab(|_, g| g.is::<PopupKeyboardGrab<Self>>()).unwrap_or(false)
        {
            keyboard.unset_grab(self);
        }
        let pointer = self.pointer.clone();
        if pointer.with_grab(|_, g| g.is::<PopupPointerGrab<Self>>()).unwrap_or(false) {
            pointer.unset_grab(self, smithay::utils::SERIAL_COUNTER.next_serial(), InputTime::now());
        }
    }

    /// The menus up (the last popup grab's: a menu and its submenus) put
    /// away, all of them, unless they are `window`'s own: a window taking
    /// the keyboard (opened, brought forward, switched to) leaves them
    /// nothing to answer. Left up, Deskbar's menu stayed over the new
    /// window, holding the pointer, until a click outside it: its
    /// Applications submenu closed with Escape, then DeskCalc started and
    /// had the keyboard under it (QA, 2026-11-28). `window`'s own stay
    /// up, with the keyboard (`Menus::Own`).
    pub(crate) fn put_away_menus(&mut self, window: &WindowElement) -> Menus {
        let taking = window.wl_surface().map(|s| s.into_owned());
        let menus = self.put_away_menus_for(taking.as_ref());
        if menus == Menus::PutAway {
            tracing::info!(window = window.id(), app_id = window.app_id(), "a window took the keyboard: the menus up put away");
        }
        menus
    }

    /// The menus up put away unless they're `taking`'s (the surface
    /// taking the keyboard: a window, or a layer that takes it as it
    /// shows, the palette or the emoji picker over Deskbar's menu), as
    /// `put_away_menus`. The pointer and the keyboard are let go of at
    /// once: each popup grab of theirs ends only on its next event, and
    /// until then a slow program's menu, gone or going, took the wheel
    /// and the clicks meant for what's under the pointer (review,
    /// 2026-11-28).
    pub(crate) fn put_away_menus_for(&mut self, taking: Option<&WlSurface>) -> Menus {
        let Some(grab) = self.popup_grab.as_mut() else { return Menus::None };
        let root = grab_root(grab);
        let menus = menus_of(grab.has_ended(), root.as_ref(), taking);
        match menus {
            // (Ended: the grab let go of, it holds the surface they were of.)
            Menus::None => {
                self.popup_grab = None;
                return menus;
            }
            Menus::Own => return menus,
            Menus::PutAway => {}
        }
        grab.ungrab(PopupUngrabStrategy::All);
        self.popup_grab = None;
        // (The keyboard is `taking`'s now, not to go back to what had it as
        // the menus opened.)
        self.menus.put_away();
        self.let_go_of_menu_devices();
        // What's under the pointer has it now, its cursor and its hover.
        self.repoint_soon();
        menus
    }
}

/// The surface a popup grab's menus belong to (the window or layer they
/// opened from).
fn grab_root<BackendData: Backend + 'static>(grab: &smithay::desktop::PopupGrab<AnvilState<BackendData>>) -> Option<WlSurface> {
    grab.keyboard_grab_start_data().focus.as_ref().and_then(|r| r.wl_surface().map(|s| s.into_owned()))
}

/// Whose the menus up are as a surface takes the keyboard
/// (`put_away_menus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Menus {
    /// None up: there's no grab, or its menus have gone already.
    None,
    /// Another surface's: put away.
    PutAway,
    /// Its own: kept up, and the keyboard with them (taken from them, it
    /// went to the window as the pointer stayed with the menu).
    Own,
}

/// Whose the menus of a popup grab are (`root`: the window or layer
/// they belong to, Deskbar's say; `ended`: they've gone already) as
/// `taking` takes the keyboard (`put_away_menus`).
fn menus_of<S: PartialEq>(ended: bool, root: Option<&S>, taking: Option<&S>) -> Menus {
    match root {
        _ if ended => Menus::None,
        None => Menus::None,
        Some(_) if root == taking => Menus::Own,
        Some(_) => Menus::PutAway,
    }
}

/// Where `frame` goes to be in `area` as far as it can, moved, not made
/// smaller: its right and bottom edges brought in, then its left and top
/// (one wider or taller than the area at the area's left or top).
fn kept_in(frame: smithay::utils::Rectangle<i32, smithay::utils::Logical>, area: smithay::utils::Rectangle<i32, smithay::utils::Logical>) -> smithay::utils::Point<i32, smithay::utils::Logical> {
    let x = frame.loc.x.min(area.loc.x + area.size.w - frame.size.w).max(area.loc.x);
    let y = frame.loc.y.min(area.loc.y + area.size.h - frame.size.h).max(area.loc.y);
    smithay::utils::Point::from((x, y))
}

/// The largest part of the requested size that fits, subject to the
/// application's minimum. A window larger even at its minimum is anchored
/// at the output's start and the output clips what extends past it.
fn screen_window_size(wanted: Size<i32, Logical>, room: Size<i32, Logical>, minimum: Size<i32, Logical>) -> Size<i32, Logical> {
    (wanted.w.min(room.w).max(minimum.w), wanted.h.min(room.h).max(minimum.h)).into()
}

/// Whether a menu about to be asked for, of `new` (the surface it is
/// of), replaces menus up of another surface's (`older`, their grab's
/// root; `ended`: they've gone already): put away first (`grab_inner`).
fn replaces<S: PartialEq>(ended: bool, older: Option<&S>, new: Option<&S>) -> bool {
    !ended && older.is_some() && older != new
}

/// Whether a device's grab may become a menu's: it has none, or the menu
/// asks with its grab's serial (`own`: the press that opened it), or its
/// menu's (`parent`, a submenu's); a window's menu, which app_server
/// opens on its own press, may always.
fn serial_ok(grabbed: bool, window_menu: bool, own: bool, parent: bool) -> bool {
    !grabbed || window_menu || own || parent
}

/// What app_server keeps of the menus up, each menu a generation (its
/// submenus its own): what had the keyboard as it began, for when it goes
/// (`F`); and the program (`C`) whose menu has just gone, which may still
/// set the clipboard until its going is done (a Copy chosen from a menu
/// copies as the menu goes). A popup gone late (its program slow to
/// destroy it) changes these only for its own menu, never for one begun
/// since: it gave its program the next menu's clipboard, and took what
/// the next had saved, the keyboard then given back to nothing (reviews,
/// 2026-11-28).
#[derive(Debug)]
pub struct MenuBook<F, C> {
    generation: u64,
    before: Option<(u64, F)>,
    gone: Option<(u64, C)>,
}

impl<F, C> Default for MenuBook<F, C> {
    fn default() -> Self {
        MenuBook { generation: 0, before: None, gone: None }
    }
}

impl<F, C: PartialEq> MenuBook<F, C> {
    /// A menu's first popup took a grab: a generation of its own, `before`
    /// what had the keyboard as it began.
    pub fn begun(&mut self, before: Option<F>) -> u64 {
        self.generation += 1;
        self.before = before.map(|f| (self.generation, f));
        self.generation
    }

    /// The menu up now (or last).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The menu up now put away for a window taking the keyboard: nothing
    /// to give it back to.
    pub fn put_away(&mut self) {
        self.before = None;
    }

    /// What had the keyboard before menu `generation`, taken: none for
    /// another's.
    pub fn take_before(&mut self, generation: u64) -> Option<F> {
        match self.before.take() {
            Some((g, f)) if g == generation => Some(f),
            other => {
                self.before = other;
                None
            }
        }
    }

    /// What had the keyboard before the menu up now, handed on to the menu
    /// that puts it away.
    pub fn handed_on(&mut self) -> Option<F> {
        self.before.take().map(|(_, f)| f)
    }

    /// Menu `generation`, its program `client`'s, is going.
    pub fn going(&mut self, generation: u64, client: C) {
        self.gone = Some((generation, client));
    }

    /// Menu `generation`'s going done (another's left as it is).
    pub fn gone(&mut self, generation: u64) {
        if self.gone.as_ref().is_some_and(|(g, _)| *g == generation) {
            self.gone = None;
        }
    }

    /// Whether `client`'s menu is going: it may still set the clipboard.
    pub fn just_gone(&self, client: &C) -> bool {
        self.gone.as_ref().is_some_and(|(_, c)| c == client)
    }
}

impl<BackendData: Backend> AnvilState<BackendData> {
    /// A window clipboard tools make only to set the clipboard (wl-copy,
    /// wl-paste: a 1x1 surface to get the keyboard with, as Wayland
    /// asks, when a program can't use data-control): never shown, tiled,
    /// decorated or listed; it has the keyboard for its moment, and gives
    /// it back when it goes (`toplevel_destroyed`). True for one (on any
    /// commit), so it is left out of the rest.
    fn clipboard_helper(&mut self, surface: &WlSurface) -> bool {
        if self.clipboard_helpers.iter().any(|(w, _)| w.wl_surface().as_deref() == Some(surface)) {
            return true;
        }
        let Some(window) = self.space.elements().find(|w| w.wl_surface().as_deref() == Some(surface)).cloned() else { return false };
        if !CLIPBOARD_HELPERS.contains(&window.app_id().as_str()) {
            return false;
        }
        let before = self.focused_window().filter(|w| *w != window);
        self.space.unmap_elem(&window);
        if let Some(t) = window.0.toplevel()
            && !t.is_initial_configure_sent()
        {
            t.send_configure();
        }
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, Some(KeyboardFocusTarget::from(window.clone())), serial);
        }
        tracing::info!(app_id = window.app_id(), "a clipboard tool's window, kept out of sight");
        self.clipboard_helpers.push((window, before));
        true
    }

    /// The window (or layer surface) a popup belongs to, as a keyboard focus.
    fn popup_root_focus(&self, popup: &PopupKind) -> Option<KeyboardFocusTarget> {
        let root = find_popup_root_surface(popup).ok()?;
        self.space.elements().find(|w| w.wl_surface().map(|s| *s == root).unwrap_or(false)).cloned().map(KeyboardFocusTarget::from).or_else(|| {
            self.space
                .outputs()
                .find_map(|o| {
                    let map = layer_map_for_output(o);
                    map.layer_for_surface(&root, WindowSurfaceType::TOPLEVEL).cloned()
                })
                .map(KeyboardFocusTarget::LayerSurface)
        })
    }

    pub fn resize_request_xdg(&mut self, surface: &ToplevelSurface, seat: &Seat<Self>, serial: Serial, edges: ResizeEdge) {
        // (On its way somewhere: there, before its edge is taken in hand.)
        if let Some(window) = self.window_for_surface(surface.wl_surface()) {
            self.glide_finish(&window);
        }
        if let Some(touch) = seat.get_touch()
            && touch.has_grab(serial)
        {
            let start_data = touch.grab_start_data().unwrap();
            tracing::info!(?start_data);

            // If the client disconnects after requesting a move
            // we can just ignore the request
            let Some(window) = self.window_for_surface(surface.wl_surface()) else {
                tracing::info!("no window");
                return;
            };

            // If the focus was for a different surface, ignore the request.
            if start_data.focus.is_none() || !start_data.focus.as_ref().unwrap().0.same_client_as(&surface.wl_surface().id()) {
                tracing::info!("different surface");
                return;
            }
            let geometry = window.0.geometry();
            let loc = self.space.element_location(&window).unwrap();
            let (initial_window_location, initial_window_size) = (loc, geometry.size);

            with_states(surface.wl_surface(), move |states| {
                states.data_map.get::<RefCell<SurfaceData>>().unwrap().borrow_mut().resize_state = ResizeState::Resizing(ResizeData { edges, initial_window_location, initial_window_size });
            });

            surface.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Resizing);
            });
            surface.send_pending_configure();

            // Taken in hand: no longer on its way to a tile it was asked into.
            self.unfollow(&window);
            window.meta().moved_on_purpose.set(true);
            let grab = TouchResizeSurfaceGrab { start_data, window, edges, initial_window_location, initial_window_size, last_window_size: initial_window_size };

            touch.set_grab(self, grab, serial);
            return;
        }

        let pointer = seat.get_pointer().unwrap();

        // Check that this surface has a click grab.
        if !pointer.has_grab(serial) {
            return;
        }

        let start_data = pointer.grab_start_data().unwrap();

        let window = self.window_for_surface(surface.wl_surface()).unwrap();

        // If the focus was for a different surface, ignore the request.
        if start_data.focus.is_none() || !start_data.focus.as_ref().unwrap().0.same_client_as(&surface.wl_surface().id()) {
            return;
        }

        self.begin_pointer_resize(&pointer, window, start_data, serial, edges);
    }

    pub(super) fn begin_pointer_resize(&mut self, pointer: &PointerHandle<Self>, window: WindowElement, start_data: PointerGrabStartData<Self>, serial: Serial, edges: ResizeEdge) {
        let Some(surface) = window.0.toplevel() else { return };
        let geometry = window.0.geometry();
        let loc = self.space.element_location(&window).unwrap();
        let (initial_window_location, initial_window_size) = (loc, geometry.size);

        with_states(surface.wl_surface(), move |states| {
            states.data_map.get::<RefCell<SurfaceData>>().unwrap().borrow_mut().resize_state = ResizeState::Resizing(ResizeData { edges, initial_window_location, initial_window_size });
        });

        // Resizing from the press, before it moves: a client can get
        // ready (the kit makes room in its swapchain, which costs a frame,
        // while nothing moves yet).
        surface.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Resizing);
        });
        surface.send_pending_configure();

        // Taken in hand: no longer on its way to a tile it was asked into.
        self.unfollow(&window);
        window.meta().moved_on_purpose.set(true);
        let grab = PointerResizeSurfaceGrab { start_data, window, edges, initial_window_location, initial_window_size, last_window_size: initial_window_size };

        pointer.set_grab(self, grab, serial, Focus::Clear);
    }

    /// `window` unzoomed as it's taken to be moved (once a press on its
    /// tab has moved past the drag distance): true if it was zoomed, and
    /// is now under the pointer at its own size.
    pub fn unzoom_to_move(&mut self, window: &WindowElement) -> bool {
        let Some(surface) = window.0.toplevel() else { return false };
        let changed = surface.with_pending_state(|state| {
            if state.states.unset(xdg_toplevel::State::Maximized) {
                state.size = None;
                true
            } else {
                false
            }
        });
        if changed {
            surface.send_configure();
        }
        changed
    }

    pub fn move_request_xdg(&mut self, surface: &ToplevelSurface, seat: &Seat<Self>, serial: Serial) {
        if let Some(touch) = seat.get_touch()
            && touch.has_grab(serial)
        {
            let start_data = touch.grab_start_data().unwrap();

            // If the client disconnects after requesting a move
            // we can just ignore the request
            let Some(window) = self.window_for_surface(surface.wl_surface()) else {
                return;
            };

            // If the focus was for a different surface, ignore the request.
            if start_data.focus.is_none() || !start_data.focus.as_ref().unwrap().0.same_client_as(&surface.wl_surface().id()) {
                return;
            }

            // (Zoomed, it unzooms once the finger has moved it: a tap
            // leaves it as it is, `TouchMoveSurfaceGrab::started`.)
            let initial_window_location = self.space.element_location(&window).unwrap();

            // Taken in hand: no longer on its way to a tile it was asked into.
            self.unfollow(&window);
            window.meta().moved_on_purpose.set(true);
            let last_location = start_data.location;
            let grab = TouchMoveSurfaceGrab { start_data, window, initial_window_location, last_location, started: false, cancelled: false };

            touch.set_grab(self, grab, serial);
            return;
        }

        let pointer = seat.get_pointer().unwrap();

        // Check that this surface has a click grab.
        if !pointer.has_grab(serial) {
            return;
        }

        let start_data = pointer.grab_start_data().unwrap();

        // If the client disconnects after requesting a move
        // we can just ignore the request
        let Some(window) = self.window_for_surface(surface.wl_surface()) else {
            return;
        };
        // Not shown yet (its first frame's buffer may come after this, as
        // Vulkan's present commits it on its own): once it is in its place.
        if !window.meta().placed.get() {
            window.meta().pending_move.set(Some(serial));
            return;
        }

        // If the focus was for a different surface, ignore the request.
        if start_data.focus.is_none() || !start_data.focus.as_ref().unwrap().0.same_client_as(&surface.wl_surface().id()) {
            return;
        }

        // Moved with a press on another of its app's windows (a tab torn
        // off its strip, now a window under the pointer): from here, not
        // from where that press was.
        let mut start_data = start_data;
        let pressed_on_it = match start_data.focus.as_ref().map(|(f, _)| f) {
            Some(crate::focus::PointerFocusTarget::SSD(ssd)) => ssd.0 == window,
            Some(f) => f.wl_surface().is_some_and(|s| *s == *surface.wl_surface()),
            None => true,
        };
        if !pressed_on_it {
            start_data.location = pointer.current_location();
        }
        self.begin_pointer_move(&pointer, window, start_data, serial, None);
    }

    pub(super) fn begin_pointer_move(&mut self, pointer: &PointerHandle<Self>, window: WindowElement, start_data: PointerGrabStartData<Self>, serial: Serial, bundle_tab: Option<u64>) {
        // The grab unzooms once the pointer moves past the drag threshold.
        // Pressing and releasing a zoomed window leaves it zoomed.
        let Some(initial_window_location) = self.space.element_location(&window) else { return };
        // Taken in hand: no longer on its way to a tile it was asked into.
        if bundle_tab.is_none() {
            self.unfollow(&window);
            window.meta().moved_on_purpose.set(true);
        }
        let last_location = start_data.location;
        let grab = PointerMoveSurfaceGrab { bundle_tab, start_data, window, initial_window_location, last_location, over: None, started: false, unzoomed: false, back_to: None };

        pointer.set_grab(self, grab, serial, Focus::Clear);
    }

    pub(crate) fn unconstrain_popup(&self, popup: &PopupSurface) {
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else {
            return;
        };
        let popup_offset = get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));

        // Popups of layer surfaces (Deskbar's menus): keep them on the
        // layer's output.
        for output in self.space.outputs() {
            let map = layer_map_for_output(output);
            let Some(layer) = map.layer_for_surface(&root, WindowSurfaceType::TOPLEVEL) else {
                continue;
            };
            let Some(layer_geo) = map.layer_geometry(layer) else {
                return;
            };
            let Some(out_geo) = self.space.output_geometry(output) else {
                return;
            };
            let mut target = smithay::utils::Rectangle::from_size(out_geo.size);
            target.loc -= layer_geo.loc;
            target.loc -= popup_offset;
            popup.with_pending_state(|state| {
                state.geometry = state.positioner.get_unconstrained_geometry(target);
            });
            return;
        }

        let Some(window) = self.window_for_surface(&root) else {
            return;
        };

        let Some(window_geo) = self.space.element_geometry(&window) else {
            return;
        };
        // The display it's kept on: the one under its anchor (a menu
        // opens where it was asked for, on whichever display that part of
        // its window lies), else its window's. Never the union of every
        // display its window touches: slid back into that, a popup
        // crossed from one display onto the next (Chrome's menu, from a
        // window across two, by 52 points; Codex, 2026-11-19).
        let parent = window_geo.loc + window.content_offset() + popup_offset;
        let anchor = popup.with_pending_state(|state| state.positioner.anchor_rect);
        let at = (parent + anchor.loc + anchor.size.downscale(2).to_point()).to_f64();
        let output = self.space.output_under(at).next().cloned().or_else(|| self.window_output(&window));
        let Some(mut target) = output.and_then(|o| self.space.output_geometry(&o)) else {
            return;
        };

        // The target geometry for the positioner should be relative to its
        // parent's geometry: the client's window geometry, which sits
        // inside our decoration frame.
        target.loc -= popup_offset;
        target.loc -= window_geo.loc;
        target.loc -= window.content_offset();

        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}

/// Whether the surface has a buffer (has been mapped with content), so its
/// app id and title have been set.
fn surface_initial_mapped(surface: &WlSurface) -> bool {
    smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false)
}

impl<BackendData: Backend> AnvilState<BackendData> {
    /// Transition `surface` (and `known`, if already held by the caller — e.g.
    /// a window still in `waiting_for_display`) out of fullscreen cleanly:
    /// clears `meta().fullscreen`, restores its pre-fullscreen size & position
    /// without raising it or prematurely mapping a waiting window, preserves
    /// any pending size on a redundant unset for an already-normal window, and
    /// clears `FullscreenSurface` on every output holding it.
    pub(crate) fn leave_fullscreen_inner(&mut self, surface: ToplevelSurface, known: Option<&WindowElement>) {
        // (A pointer its program hid while it rested: hidden only in full screen.)
        self.handle.insert_idle(|state| state.pointer_hide_apply());
        let window = known.cloned().or_else(|| self.all_windows().into_iter().find(|w| w.wl_surface().as_deref() == Some(surface.wl_surface())));
        let before = window.as_ref().and_then(|w| w.meta().before_fullscreen.take());
        let was_fullscreen = window.as_ref().is_some_and(|w| w.meta().fullscreen.get()) || surface.with_pending_state(|state| state.states.contains(xdg_toplevel::State::Fullscreen));
        let ret = surface.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Fullscreen);
            // Only overwrite pending size when actually leaving fullscreen (or
            // when a saved pre-fullscreen frame is present); a redundant late
            // unset after a compositor-initiated leave must keep the pending
            // restore size already configured for the window.
            if let Some(r) = before {
                state.size = Some(r.size);
            } else if was_fullscreen {
                state.size = None;
            }
            state.fullscreen_output.take()
        });
        if let Some(w) = &window {
            w.meta().fullscreen.set(false);
            if let Some(r) = before {
                // Keep existing Z-order for an already-mapped window so a late
                // unset cannot raise it in front of a newer fullscreen window,
                // and never map a window still waiting for its saved display.
                if self.parked.0.borrow().contains(w) {
                    w.meta().saved_location.set(r.loc);
                } else if self.space.element_location(w).is_some() {
                    self.space.relocate_element(w, r.loc);
                }
            }
        }
        // Clear `FullscreenSurface` on every output holding this window,
        // even when `state.fullscreen_output` was `None` (client had not
        // bound that output's `wl_output`) or its resource is gone, and
        // without clobbering another window's fullscreen slot.
        self.clear_fullscreen_surface(surface.wl_surface(), ret.as_ref());

        // The protocol demands us to always reply with a configure,
        // regardless of we fulfilled the request or not
        if surface.is_initial_configure_sent() {
            surface.send_configure();
        } else {
            // Will be sent during initial configure
        }
    }

    /// Remove `wl_surface` from any output's [`FullscreenSurface`] slot
    /// without clobbering another window's fullscreen slot or requiring
    /// `state.fullscreen_output` to have been bound by the client.
    pub(crate) fn clear_fullscreen_surface(&mut self, wl_surface: &WlSurface, hint: Option<&wl_output::WlOutput>) {
        let mut outputs: Vec<Output> = self.space.outputs().chain(self.mirrors.iter()).cloned().collect();
        if let Some(output) = hint.and_then(Output::from_resource)
            && !outputs.contains(&output)
        {
            outputs.push(output);
        }
        let mut cleared = Vec::new();
        for output in outputs {
            let Some(fullscreen) = output.user_data().get::<FullscreenSurface>() else { continue };
            if let Some(w) = fullscreen.clear_if(|w| w.wl_surface().as_deref() == Some(wl_surface)) {
                trace!("Unfullscreening: {:?}", w);
                self.backend_data.reset_buffers(&output);
                cleared.push(output);
            }
        }
        if !cleared.is_empty() {
            self.backend_data.wake(Some(&cleared));
        }
    }

    /// A window's first commit with content: put it where it goes (back
    /// where it was, or over its parent) before it is drawn. From the
    /// compositor's commit handler, once it has taken the buffer in and the
    /// window knows its size: post-commit hooks run before that, and a
    /// window placed there was placed a commit late (a frame of it in its
    /// cascade slot first: Quick Look's flash) or, placed by a size not
    /// known yet, in the wrong place.
    /// A new window, its first content's size known, moved into the room
    /// windows have on its display (`usable_area`: beside Deskbar), as far
    /// as it fits there; moved, never made smaller. Put where the cascade
    /// puts new windows, 48 points in, a panel made to fit beside Deskbar
    /// (544 across on a 720-point screen) ran 44 points under it
    /// (review, 2026-11-28). Not one Focus zooms, tiled or full screen:
    /// those have their places.
    fn place_beside_deskbar(&mut self, surface: &WlSurface) {
        let Some(window) = self.space.elements().find(|w| w.wl_surface().as_deref() == Some(surface)).cloned() else { return };
        if window.meta().fullscreen.get() || self.is_zoomed(&window) || Self::tiled(&window).is_some() {
            return;
        }
        let area = self.window_output(&window).and_then(|o| self.usable_area(&o));
        let (Some(mut frame), Some(area)) = (self.space.element_geometry(&window), area) else { return };
        if crate::power::unattended() && super::tiling::resizable(&window) && (frame.size.w > area.size.w || frame.size.h > area.size.h) {
            let min = with_states(surface, |s| s.cached_state.get::<SurfaceCachedState>().current().min_size);
            let limit = window.inner_size(area.size);
            let content = window.content_size();
            let fit = screen_window_size(content, limit, min);
            if fit != content {
                frame.size = window.outer_size(fit);
                frame.loc = kept_in(frame, area);
                self.set_frame(&window, frame, false);
                return;
            }
        }
        let at = kept_in(frame, area);
        if at != frame.loc {
            self.space.relocate_element(&window, at);
        }
    }

    /// Centre a new window on its destination display. A launch token
    /// can send it to a workspace that the display no longer shows.
    fn place_in_middle(&mut self, surface: &WlSurface, window: &WindowElement) {
        use smithay::desktop::space::SpaceElement;

        if self.settings.tiling.new_window_place() != olo_protocol::NewWindowPlace::Center {
            return;
        }
        if window.0.toplevel().is_some_and(|t| t.parent().is_some()) || super::groups::is_parentless_alert(window) || crate::layout::opens_under_pointer(surface) {
            return;
        }
        if window.meta().fullscreen.get() || self.is_zoomed(window) || Self::tiled(window).is_some() {
            return;
        }
        let Some(output) = self.display_of(window) else { return };
        let Some(usable) = self.usable_area(&output) else { return };
        let size = SpaceElement::geometry(window).size;
        // Match Center Window (center_window_at). The extra point of
        // an odd gap goes on the right or bottom.
        let centre = |size: Size<i32, Logical>| usable.loc + Point::from(((usable.size.w - size.w) / 2, (usable.size.h - size.h) / 2));
        let centred = centre(size);
        let at = |i: i32| kept_in(Rectangle::new(centred + Point::from((i * CASCADE, i * CASCADE)), size), usable);
        let mapped = self.space.element_location(window).is_some();
        let others: Vec<_> = if mapped {
            self.space.elements().filter(|w| *w != window).filter_map(|w| self.space.element_geometry(w)).collect()
        } else {
            let parked = self.parked.0.borrow();
            let workspace = window.meta().workspace.get();
            parked
                .iter()
                .filter(|w| *w != window && !w.meta().minimized.get() && w.meta().workspace.get() == workspace && self.display_of(w).as_ref() == Some(&output))
                .map(|w| Rectangle::new(w.meta().saved_location.get(), SpaceElement::geometry(w).size))
                .collect()
        };
        // Compare offsets from each frame's own centred position.
        // Rounding their half heights separately made an odd and an
        // even window miss each other by a point.
        let free = |p: Point<i32, Logical>| !others.iter().any(|o| o.loc == p || o.loc - centre(o.size) == p - centred);
        let steps = ((usable.size.h / 3) / CASCADE).max(1);
        let to = at((0..steps).find(|&i| free(at(i))).unwrap_or(0));
        window.meta().centred.set(Some(Centred { on: Centre::Display, frame: Rectangle::new(to, size) }));
        if mapped {
            self.space.relocate_element(window, to);
        } else {
            window.meta().saved_location.set(to);
        }
        // Leaving an automatic group restores the frame on arrival.
        if window.meta().arrived.get().is_some() {
            window.meta().arrived.set(Some(Rectangle::new(to, size)));
        }
    }

    /// Keep the old centre when a window resizes itself, within the
    /// space beside Deskbar.
    pub(crate) fn keep_in_middle(&mut self, window: &WindowElement, was: Rectangle<i32, Logical>, size: Size<i32, Logical>) {
        let Some(area) = self.window_output(window).and_then(|o| self.usable_area(&o)) else { return };
        let middle = was.loc + was.size.downscale(2).to_point();
        let to = kept_in(Rectangle::new(middle - size.downscale(2).to_point(), size), area);
        window.meta().centred.set(Some(Centred { on: Centre::Display, frame: Rectangle::new(to, size) }));
        self.space.relocate_element(window, to);
    }

    /// The proxy replays window geometry before the first empty commit.
    /// On a fresh screen ask for the part that fits before attaching any
    /// content. Other new windows get the same bounds with no size hint
    /// until they draw. A returning window on its own display keeps its place.
    pub(crate) fn fit_first_screen_configure(&self, surface: &WlSurface, window: &WindowElement) {
        if !crate::power::unattended() {
            return;
        }
        let Some(toplevel) = window.0.toplevel().filter(|t| !t.is_initial_configure_sent()) else { return };
        let Some(area) = self.window_output(window).and_then(|output| self.usable_area(&output)) else { return };
        let room = window.inner_size(area.size);
        let cached = with_states(surface, |s| *s.cached_state.get::<SurfaceCachedState>().current());
        let resize = super::tiling::sizes_resizable(cached.min_size, cached.max_size);
        toplevel.with_pending_state(|state| {
            state.bounds = Some(room);
            if resize
                && state.size.is_none()
                && let Some(Rectangle { size, .. }) = cached.geometry
            {
                let fitted = screen_window_size(size, room, cached.min_size);
                if fitted != size {
                    state.size = Some(fitted);
                }
            }
        });
    }

    pub(crate) fn place_on_content(&mut self, surface: &WlSurface, window: &WindowElement) {
        // (Placed before: only a move asked for before it showed, now.
        // Nothing else is looked up at its every commit: a video's window
        // found itself among the windows at each frame: Astra's review,
        // 2026-11-28.)
        if window.meta().placed.get() {
            self.move_asked_before(window);
            return;
        }
        // (Placed now, its first content: its alerts opened before it
        // showed go over it where it is, below.)
        let first = surface_initial_mapped(surface);
        self.place_first_content(surface, window);
        // A new toplevel can take focus before it sets its app id.
        if first && self.focused_window().as_ref() == Some(window) {
            self.finish_launch(window);
        }
        if first {
            // Even a new window without a saved place can duplicate a
            // restore key. Check once its first content has been placed.
            self.check_window_names();
            self.recentre_children(surface);
        }
    }

    /// [`Self::place_on_content`]'s placing.
    fn place_first_content(&mut self, surface: &WlSurface, window: &WindowElement) {
        if surface_initial_mapped(surface) && !self.place_pip(surface) && self.restore_placement(surface) {
            self.place_over_parent(surface);
            self.place_alert(surface);
            self.place_under_pointer(surface);
            let launch = window.meta().launch_place.borrow_mut().take();
            if let Some((display, workspace)) = launch {
                let to = self.space.outputs().find(|o| o.name() == display).cloned();
                if let Some(to) = to {
                    self.move_to_display_workspace(window, &to, workspace);
                } else {
                    self.move_to_workspace(window, workspace);
                }
            } else {
                self.place_on_app_workspace(surface);
            }
            self.place_in_middle(surface, window);
            self.place_by_app_pin(surface);
            self.place_beside_deskbar(surface);
            // New (not one coming back as it was): it glows a moment, if asked.
            let a = &self.settings.appearance;
            if a.glow_new_windows && a.glow_seconds > 0 {
                window.meta().glow.set(Some((std::time::Instant::now(), std::time::Duration::from_secs(a.glow_seconds.min(60) as u64))));
            }
        }
        self.move_asked_before(window);
    }

    /// A move asked for before it showed: now, from where it is, once it's
    /// placed.
    fn move_asked_before(&mut self, window: &WindowElement) {
        if window.meta().placed.get()
            && let Some(serial) = window.meta().pending_move.take()
            && let Some(toplevel) = window.0.toplevel().cloned()
        {
            let seat = self.seat.clone();
            self.move_request_xdg(&toplevel, &seat, serial);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MenuBook, Menus, kept_in, menus_of, replaces, serial_ok};

    /// A new window is moved into the room beside Deskbar, as far as it
    /// fits: a panel 544 across, put at the cascade's 48 on a 720-point
    /// screen whose room ends at 544, goes to 0; one that fits stays; one
    /// wider than the room goes to its left edge, as big as it was.
    #[test]
    fn a_new_window_is_kept_beside_deskbar() {
        use smithay::utils::{Point, Rectangle};
        let r = |x: i32, y: i32, w: i32, h: i32| Rectangle::<i32, smithay::utils::Logical>::new((x, y).into(), (w, h).into());
        let area = r(0, 0, 544, 450);
        assert_eq!(kept_in(r(48, 40, 544, 417), area), Point::from((0, 33)));
        assert_eq!(kept_in(r(48, 40, 300, 200), area), Point::from((48, 40)));
        assert_eq!(kept_in(r(48, 40, 700, 200), area), Point::from((0, 40)));
        assert_eq!(kept_in(r(48, 40, 300, 600), area), Point::from((48, 0)));
        // A display to the right of another: its own area.
        assert_eq!(kept_in(r(1500, 60, 544, 417), r(1440, 0, 544, 450)), Point::from((1440, 33)));
    }

    /// A window taking the keyboard puts away another surface's menus
    /// (Deskbar's, over a window that just opened), never its own, and
    /// does nothing once they've gone.
    #[test]
    fn a_window_taking_the_keyboard_puts_away_others_menus() {
        let (deskbar, deskcalc) = ("deskbar", "deskcalc");
        // Deskbar's menu up, DeskCalc opening: put away.
        assert_eq!(menus_of(false, Some(&deskbar), Some(&deskcalc)), Menus::PutAway);
        // A window whose own menu is up taking the keyboard again: kept,
        // and the keyboard with it (not the window's while the pointer
        // stays the menu's).
        assert_eq!(menus_of(false, Some(&deskcalc), Some(&deskcalc)), Menus::Own);
        // The menus gone already (chosen from, Escape): nothing to do.
        assert_eq!(menus_of(true, Some(&deskbar), Some(&deskcalc)), Menus::None);
        assert_eq!(menus_of(true, Some(&deskcalc), Some(&deskcalc)), Menus::None);
        // No surface to say whose they are: left alone.
        assert_eq!(menus_of(false, None, Some(&deskcalc)), Menus::None);
        // A window with no surface (gone): another's menus still go.
        assert_eq!(menus_of(false, Some(&deskbar), None), Menus::PutAway);
    }

    /// A menu asked for while another surface's menus are up replaces
    /// them, put away first; not its own menu's (a submenu), and not ones
    /// gone already (just destroyed: their handle sees the new menu's).
    #[test]
    fn a_menu_replaces_anothers_before_it_is_asked_for() {
        let (deskbar, window) = ("deskbar", "styled-edit");
        assert!(replaces(false, Some(&deskbar), Some(&window)));
        assert!(!replaces(false, Some(&window), Some(&window)));
        assert!(!replaces(true, Some(&deskbar), Some(&window)));
        assert!(!replaces(false, None, Some(&window)));
        // A device's grab: free, the menu's own press, its menu's grab
        // (a submenu), or the window menu; else refused, before either
        // device is taken.
        assert!(serial_ok(false, false, false, false));
        assert!(serial_ok(true, false, true, false));
        assert!(serial_ok(true, false, false, true));
        assert!(serial_ok(true, true, false, false));
        assert!(!serial_ok(true, false, false, false));
    }

    /// Two popups' goings queued (each run a turn later): the older's,
    /// its window gone too, neither takes the next menu's saved keyboard
    /// focus nor ends its clipboard grace; the next's own does. A menu
    /// that replaced another hands on what had the keyboard before it.
    #[test]
    fn a_menu_gone_late_leaves_the_next_ones_alone() {
        let mut book: MenuBook<&str, &str> = MenuBook::default();
        let a = book.begun(Some("terminal"));
        // A's popup goes (its going queued), its program may copy.
        book.going(a, "styled-edit");
        assert!(book.just_gone(&"styled-edit"));
        // B's menu begins before A's going runs.
        let b = book.begun(Some("deskcalc"));
        book.going(b, "deskbar");
        // A's going runs: B's saved focus and grace stay B's.
        book.gone(a);
        assert_eq!(book.take_before(a), None);
        assert!(book.just_gone(&"deskbar") && !book.just_gone(&"styled-edit"));
        // B's own.
        book.gone(b);
        assert!(!book.just_gone(&"deskbar"));
        assert_eq!(book.take_before(b), Some("deskcalc"));
        assert_eq!(book.take_before(b), None);
        // Replaced while up: the next begins with what had the keyboard
        // before the first.
        let c = book.begun(Some("tracker"));
        let carried = book.handed_on();
        let d = book.begun(carried);
        assert_eq!(book.take_before(c), None);
        assert_eq!(book.take_before(d), Some("tracker"));
        // Put away for a window: nothing to give back.
        let e = book.begun(Some("viewer"));
        book.put_away();
        assert_eq!(book.take_before(e), None);
    }
}
