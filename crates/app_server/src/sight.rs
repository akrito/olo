//! Whether a person can see a window, told to the program that drew it
//! (`Request::WatchSight`). Camera counts down for another program's
//! capture only while its countdown and Cancel button are seen. It is
//! worked out at each tick while somebody watches, and nothing is done
//! while nobody does.

use std::rc::Rc;

use olo_protocol::{Event, Hidden, Reply, Sight};
use smithay::{
    desktop::{WindowSurface, layer_map_for_output, space::SpaceElement as _},
    output::Output,
    reexports::wayland_server::Resource as _,
    utils::Rectangle,
    wayland::shell::wlr_layer::Layer,
};

use crate::{
    ipc::Conn,
    shell::WindowElement,
    state::{AnvilState, Backend},
};

/// A connection watching a window of its process.
pub struct Watch {
    conn: Rc<Conn>,
    pid: Option<i32>,
    surface: u32,
    /// What it was told last.
    told: Option<Sight>,
}

impl<B: Backend> AnvilState<B> {
    /// Starts telling `conn` whether its window `surface` is seen: now,
    /// right after the answer, and at each change.
    pub fn watch_sight(&mut self, conn: &Rc<Conn>, surface: u32) {
        self.ipc.sight.retain(|w| !(Rc::ptr_eq(&w.conn, conn) && w.surface == surface));
        self.ipc.sight.push(Watch { conn: conn.clone(), pid: conn.peer_pid(), surface, told: None });
        conn.send(&Reply::Ok);
        self.tell_sight_watchers();
    }

    /// The watches `conn` held, ended with it.
    pub fn sight_closed(&mut self, conn: &Rc<Conn>) {
        self.ipc.sight.retain(|w| !Rc::ptr_eq(&w.conn, conn));
    }

    /// Each watching connection told what changed for it (nothing done
    /// while none watches).
    pub fn tell_sight_watchers(&mut self) {
        if self.ipc.sight.is_empty() {
            return;
        }
        let mut watches = std::mem::take(&mut self.ipc.sight);
        watches.retain(|w| !w.conn.is_dead());
        for w in &mut watches {
            let sight = self.sight(w.pid, w.surface, w.told.as_ref());
            if w.told.as_ref() != Some(&sight) {
                w.conn.send(&Reply::Event { event: Event::SightChanged { sight: sight.clone() } });
                w.told = Some(sight);
            }
        }
        self.ipc.sight = watches;
    }

    /// Whether the window `surface` of process `pid` is seen now. `told`
    /// is what its watcher heard last: a display it was seen on that has
    /// gone since was disconnected, wherever the window went after.
    fn sight(&self, pid: Option<i32>, surface: u32, told: Option<&Sight>) -> Sight {
        let window = pid.and_then(|pid| {
            self.all_windows().into_iter().find(|w| {
                w.wl_surface()
                    .is_some_and(|s| s.id().protocol_id() == surface && self.display_handle.get_client(s.id()).ok().and_then(|c| crate::state::client_pid(&c, &self.display_handle)) == Some(pid))
            })
        });
        let output = window.as_ref().and_then(|w| self.display_of(w));
        let gone = told.filter(|t| t.seen).and_then(|t| t.output.as_deref()).is_some_and(|was| !self.space.outputs().any(|o| o.name() == was));
        let hidden = if self.lock.locked() {
            Some(Hidden::Locked)
        } else if self.power.display_asleep() {
            Some(Hidden::ScreenOff)
        } else if self.saver.running() {
            Some(Hidden::ScreenSaver)
        } else if gone {
            Some(Hidden::Disconnected)
        } else {
            match &window {
                Some(w) => self.hidden(w, output.as_ref()),
                None => Some(Hidden::NoWindow),
            }
        };
        Sight { seen: hidden.is_none(), hidden, local: B::LOCAL_SCREENS && output.is_some(), output: output.map(|o| o.name()) }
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
        None
    }
}
