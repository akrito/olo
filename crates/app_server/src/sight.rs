//! Whether a person can see a window: all of its content on a display
//! that is on, with nothing over it (another window above it, a panel,
//! or a menu of another window or of a layer surface, which go over
//! every window), the screen unlocked, awake and without the screen
//! saver. The watches of `olo_surface_sight_v1` (surface_sight.rs) ask
//! for each frame drawn while one exists, and nothing here runs
//! otherwise.

use olo_protocol::Hidden;
use smithay::{
    desktop::{WindowSurface, layer_map_for_output, space::SpaceElement as _, utils::bbox_from_surface_tree},
    output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::Rectangle,
    wayland::shell::wlr_layer::Layer,
};

use crate::{
    shell::WindowElement,
    state::{AnvilState, Backend},
};

impl<B: Backend> AnvilState<B> {
    /// The window whose surface is `surface`, shown or parked: that very
    /// object. A protocol id names a surface only within its client's
    /// connection, so two programs' windows often have the same one.
    pub(crate) fn window_of_surface(&self, surface: &WlSurface) -> Option<WindowElement> {
        let its = |w: &&WindowElement| w.wl_surface().is_some_and(|s| s.as_ref() == surface);
        if let Some(w) = self.space.elements().find(its) {
            return Some(w.clone());
        }
        self.parked.0.borrow().iter().find(its).cloned()
    }

    /// What hides the whole screen from a person now: the lock, the
    /// displays asleep, the screen saver.
    pub(crate) fn screen_hidden(&self) -> Option<Hidden> {
        if self.lock.locked() {
            Some(Hidden::Locked)
        } else if self.power.display_asleep() {
            Some(Hidden::ScreenOff)
        } else if self.saver.running() {
            Some(Hidden::ScreenSaver)
        } else {
            None
        }
    }

    /// Whether `w` (None: no window) is seen now, as the next frame would
    /// draw it: the display it counts on, and what hides it if anything.
    pub(crate) fn sight_of(&self, w: Option<&WindowElement>) -> (Option<Output>, Option<Hidden>) {
        let output = w.and_then(|w| self.display_of(w));
        let hidden = self.screen_hidden().or_else(|| match w {
            Some(w) => self.hidden(w, output.as_ref()),
            None => Some(Hidden::NoWindow),
        });
        (output, hidden)
    }

    /// What hides `w`, on `output`, from a person in front of it.
    fn hidden(&self, w: &WindowElement, output: Option<&Output>) -> Option<Hidden> {
        let meta = w.meta();
        if meta.minimized.get() {
            return Some(Hidden::Minimized);
        }
        let Some(at) = self.space.element_location(w) else { return Some(Hidden::Away) };
        if w.rolled() {
            return Some(Hidden::Rolled);
        }
        if self.behind_in_group(w) {
            return Some(Hidden::BehindTab);
        }
        if meta.covered.get() {
            return Some(Hidden::Covered);
        }
        if self.overview.is_some() || self.twitch.is_some() || self.hints.active() || self.veil.is_some() {
            return Some(Hidden::Overlay);
        }
        // (A window being resized has drawn: only its first frame counts.)
        let drawn = match w.0.underlying_surface() {
            WindowSurface::Wayland(t) => smithay::backend::renderer::utils::with_renderer_surface_state(t.wl_surface(), |s| s.buffer().is_some()).unwrap_or(false),
        };
        if !drawn {
            return Some(Hidden::NotDrawn);
        }
        let Some(output) = output else { return Some(Hidden::OffScreen) };
        if !self.backend_data.output_on(output) {
            return Some(Hidden::ScreenOff);
        }
        // During a swipe and its return, a window can be partly off screen
        // and its controls take no clicks. Its resting position stays mapped.
        if crate::swipe::slides(output) {
            return Some(Hidden::OffScreen);
        }
        let Some(screen) = self.space.output_geometry(output) else { return Some(Hidden::OffScreen) };
        let geo = w.geometry();
        let fullscreen = crate::shell::shown_fullscreen(&self.space, output);
        let content = if fullscreen.as_ref() == Some(w) {
            screen
        } else if w.decorated() {
            Rectangle::new(at - geo.loc + crate::shell::deco::content_offset(), w.content_size())
        } else {
            Rectangle::new(at, geo.size)
        };
        if screen.intersection(content) != Some(content) {
            return Some(Hidden::OffScreen);
        }
        if fullscreen.is_some_and(|f| f != *w) {
            return Some(Hidden::Covered);
        }
        // (Above it in the stack, overlapping its content: another window's
        // frame, or a panel in front of the windows.)
        let above = self.space.elements().skip_while(|e| *e != w).skip(1);
        for e in above {
            if let Some(there) = self.space.element_location(e)
                && Rectangle::new(there, e.geometry().size).overlaps(content)
            {
                return Some(Hidden::Covered);
            }
        }
        let layers = layer_map_for_output(output);
        for layer in layers.layers() {
            if matches!(layer.layer(), Layer::Top | Layer::Overlay)
                && let Some(g) = layers.layer_geometry(layer)
                && Rectangle::new(g.loc + screen.loc, g.size).overlaps(content)
            {
                return Some(Hidden::Covered);
            }
        }
        // (Let go: `layer_menus` takes the map again.)
        drop(layers);
        // (Menus go over every window, wherever the window they belong to
        // is in the stack: another window's, or a layer surface's on this
        // display, of any layer. Its own menus are its own content.)
        for e in self.space.elements().filter(|e| *e != w) {
            if let Some(there) = self.space.element_location(e)
                && e.menu_rects(there - e.geometry().loc).iter().any(|m| m.overlaps(content))
            {
                return Some(Hidden::Covered);
            }
        }
        let all = [Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background];
        for (menu, at) in crate::shell::layer_menus(output, &all) {
            if bbox_from_surface_tree(&menu, at.to_i32_round() + screen.loc).overlaps(content) {
                return Some(Hidden::Covered);
            }
        }
        None
    }
}
