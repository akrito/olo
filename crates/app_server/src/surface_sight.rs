//! `olo_surface_sight_v1` (crates/interface/protocols): a program asks
//! whether a person sees one of its windows as presented on a display.
//! Camera counts down for another program's photo only while its
//! countdown is seen. sight.rs works out whether a window is seen; here
//! are the watches.
//!
//! A mark counts from the next commit with a buffer that the program
//! sends after it. Each such commit to a watched surface gets a ticket
//! (`SightTicket`) that goes with it until it applies, so a commit sent
//! before the mark and still waiting for its fence doesn't count when it
//! lands. Each frame drawn for a display keeps what it shows of the
//! watched windows on it, checked against what its render drew (a
//! window the frame didn't draw isn't seen in it), and that is applied
//! when the frame is presented: udev's at its vblank, headless's and
//! winit's as they are drawn. A shown run stays with the display it was
//! shown on: a frame there after the window left it, or the window seen
//! on another display, loses it as moved. The displays asleep or one
//! switched off, the screen locked and the screen saver started end a
//! shown run as each begins, not at the next tick, so a break shorter
//! than a tick still counts. The tick ends watches whose surface has
//! gone, and a shown run whose display was unplugged. While no watch
//! exists, nothing is worked out.
//!
//! The global is offered on app_server's direct socket only: wlproxy
//! passes on only the globals it knows (wlproxy's interfaces.rs), so
//! programs from outside Olo never see it.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use olo_protocol::Hidden;
use smithay::{
    backend::renderer::element::{Id, RenderElementStates},
    output::Output,
    reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource, Weak, backend::ClientId, protocol::wl_surface::WlSurface},
    wayland::{
        Dispatch2, GlobalDispatch2,
        compositor::{BufferAssignment, Cacheable, SurfaceAttributes, with_states},
    },
};

use crate::state::{AnvilState, Backend};

/// The protocol's server side, from its XML.
#[allow(non_upper_case_globals, non_camel_case_types, unused_imports, dead_code, missing_docs, clippy::all)]
pub mod protocol {
    use smithay::reexports::wayland_server::{self, protocol::*};
    pub mod __interfaces {
        use smithay::reexports::wayland_server::{backend as wayland_backend, protocol::__interfaces::*};
        wayland_scanner::generate_interfaces!("../interface/protocols/olo-surface-sight-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("../interface/protocols/olo-surface-sight-v1.xml");
}

use protocol::{
    olo_surface_sight_manager_v1::{self as manager, OloSurfaceSightManagerV1},
    olo_surface_sight_v1::{self as sight, OloSurfaceSightV1},
};

/// The most watches one client may hold at once.
const PER_CLIENT: usize = 4;
/// The most app_server holds in all.
const ALL: usize = 32;

/// Make the global (`AnvilState::init`).
pub fn init<B: Backend + 'static>(dh: &DisplayHandle) {
    dh.create_global::<AnvilState<B>, OloSurfaceSightManagerV1, _>(1, SightGlobal);
}

/// The global's data.
pub struct SightGlobal;
/// A bound manager's.
pub struct SightManager;
/// A watch's: its key in `Watches`.
pub struct WatchKey(u64);

/// The watches held, on `AnvilState`.
#[derive(Debug, Default)]
pub struct Watches {
    list: Vec<Watch>,
    /// The key the next watch gets.
    next: u64,
}

impl Watches {
    fn find(&mut self, key: u64) -> Option<&mut Watch> {
        self.list.iter_mut().find(|w| w.key == key)
    }
}

#[derive(Debug)]
struct Watch {
    key: u64,
    resource: OloSurfaceSightV1,
    client: ClientId,
    surface: Weak<WlSurface>,
    run: Run,
    /// How many marks it has had: what a frame learned for an earlier
    /// run doesn't count for this one.
    marks: u64,
}

/// Where a watch is between one mark and the next.
#[derive(Debug)]
enum Run {
    /// Not marked yet.
    Unmarked,
    /// Marked when the surface's last ticket was `after`; waiting for a
    /// frame presented with a commit of a later ticket and the window
    /// seen. `told`: the last reason sent with `hidden`.
    Waiting { after: u64, told: Option<Hidden> },
    /// Shown on `on`, and seen there in every frame presented since.
    Shown { on: Output },
    /// Lost after it was shown, for this reason, until the next mark.
    Lost(Hidden),
}

/// What a frame drawn for one display shows of the watched windows on
/// it, kept with the frame until it is presented (`sight_presented`).
#[derive(Debug, Default)]
pub struct Drawn(Vec<Answer>);

#[derive(Debug)]
struct Answer {
    key: u64,
    marks: u64,
    /// What hid the window in the frame (None: seen).
    hidden: Option<Hidden>,
    /// The frame holds a commit sent after the mark.
    marked: bool,
    output: Output,
    /// The watched surface's element: the kit draws a window's countdown
    /// and buttons on its toplevel surface itself.
    surface: Id,
}

impl Drawn {
    /// Checked against what the frame's render drew (`states`): a window
    /// found seen whose surface the render left out isn't seen in this
    /// frame. (Smithay keeps a state for every element on the display,
    /// damaged or not, so a window that didn't change still counts.)
    pub fn confirm(&mut self, states: &RenderElementStates) {
        for a in &mut self.0 {
            if a.hidden.is_none() && !states.element_was_presented(a.surface.clone()) {
                a.hidden = Some(Hidden::NotDrawn);
            }
        }
    }
}

/// The ticket of a commit that brought a watched surface a new buffer, in
/// the surface's cached state: it goes with that commit, and is current
/// once the commit is applied (after its fence, when it waits for one).
/// 0: a commit without one, which leaves the current ticket as it is.
#[derive(Debug, Default)]
struct SightTicket(u64);

impl Cacheable for SightTicket {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        SightTicket(std::mem::take(&mut self.0))
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        if self.0 != 0 {
            into.0 = self.0;
        }
    }
}

/// The last ticket a surface's commits were given, in its data map.
#[derive(Debug, Default)]
struct Tickets(AtomicU64);

/// The last ticket given to `surface`'s commits (0: none yet).
fn last_ticket(surface: &WlSurface) -> u64 {
    with_states(surface, |s| s.data_map.get::<Tickets>().map_or(0, |t| t.0.load(Ordering::Relaxed)))
}

/// The ticket of `surface`'s current commit, the last applied that had
/// one.
fn current_ticket(surface: &WlSurface) -> u64 {
    with_states(surface, |s| s.cached_state.get::<SightTicket>().current().0)
}

/// A reason as the protocol numbers it.
fn wire(why: Hidden) -> sight::Hidden {
    match why {
        Hidden::NoWindow => sight::Hidden::NoWindow,
        Hidden::NotDrawn => sight::Hidden::NotDrawn,
        Hidden::Minimized => sight::Hidden::Minimized,
        Hidden::Rolled => sight::Hidden::Rolled,
        Hidden::Away => sight::Hidden::Away,
        Hidden::BehindTab => sight::Hidden::BehindTab,
        Hidden::Covered => sight::Hidden::Covered,
        Hidden::Overlay => sight::Hidden::Overlay,
        Hidden::OffScreen => sight::Hidden::OffScreen,
        Hidden::ScreenOff => sight::Hidden::ScreenOff,
        Hidden::ScreenSaver => sight::Hidden::ScreenSaver,
        Hidden::Locked => sight::Hidden::Locked,
        Hidden::Disconnected => sight::Hidden::Disconnected,
        Hidden::Moved => sight::Hidden::Moved,
    }
}

impl<B: Backend> AnvilState<B> {
    /// For a frame being drawn for `output` (not a mirror's): what it
    /// shows of each watched window counted on that display, and that a
    /// window shown there has left it. Empty, and nothing worked out,
    /// while no watch is waiting or shown.
    pub fn sight_drawn(&self, output: &Output) -> Drawn {
        let mut answers = Vec::new();
        for w in &self.sight_watches.list {
            let after = match &w.run {
                Run::Waiting { after, .. } => Some(*after),
                Run::Shown { .. } => None,
                Run::Unmarked | Run::Lost(_) => continue,
            };
            let Ok(surface) = w.surface.upgrade() else { continue };
            let window = self.window_of_surface(&surface);
            let (on, hidden) = self.sight_of(window.as_ref());
            // (Counted on the display it's on, and once shown, on the one
            // it was shown on too: a frame there after it left is one
            // without it, moved, even when it comes back before the other
            // display draws. With no window, on the one it was shown on,
            // or any before it was shown.)
            let (counted, hidden) = match (&on, &w.run) {
                (Some(now), Run::Shown { on }) if now != on && on == output => (true, Some(Hidden::Moved)),
                (Some(now), _) => (now == output, hidden),
                (None, Run::Shown { on }) => (on == output, hidden),
                (None, _) => (true, hidden),
            };
            if counted {
                let marked = after.is_some_and(|after| current_ticket(&surface) > after);
                answers.push(Answer { key: w.key, marks: w.marks, hidden, marked, output: output.clone(), surface: Id::from_wayland_resource(&surface) });
            }
        }
        Drawn(answers)
    }

    /// Before a commit to `surface` is cached (`shell::new_surface`'s
    /// hook): one that brings a watched surface a new buffer is given the
    /// surface's next ticket. A program's requests are handled in order,
    /// so every commit it sent before a mark has a ticket no later than
    /// the one the mark saw, and one sent before the watch was made has
    /// none. Nothing while no watch exists.
    pub fn sight_ticket(&self, surface: &WlSurface) {
        let watches = &self.sight_watches.list;
        if watches.is_empty() || !watches.iter().any(|w| w.surface == *surface) {
            return;
        }
        with_states(surface, |s| {
            if matches!(s.cached_state.get::<SurfaceAttributes>().pending().buffer, Some(BufferAssignment::NewBuffer(_))) {
                let given = s.data_map.get_or_insert_threadsafe(Tickets::default).0.fetch_add(1, Ordering::Relaxed) + 1;
                s.cached_state.get::<SightTicket>().pending().0 = given;
            }
        });
    }

    /// The frame `drawn` came from was presented at `time`
    /// (CLOCK_MONOTONIC): each watch told what it showed.
    pub fn sight_presented(&mut self, drawn: Drawn, time: Duration) {
        for a in drawn.0 {
            let Some(w) = self.sight_watches.find(a.key).filter(|w| w.marks == a.marks) else { continue };
            match (&mut w.run, a.hidden) {
                (Run::Waiting { .. }, None) if a.marked => {
                    let local = self.backend_data.output_local(&a.output);
                    let secs = time.as_secs();
                    w.resource.shown((secs >> 32) as u32, secs as u32, time.subsec_nanos(), local.into());
                    w.run = Run::Shown { on: a.output };
                }
                (Run::Waiting { told, .. }, Some(why)) if *told != Some(why) => {
                    w.resource.hidden(wire(why));
                    *told = Some(why);
                }
                // (Shown on one display, seen on another: moved.)
                (Run::Shown { on }, None) if *on != a.output => {
                    w.resource.lost(wire(Hidden::Moved));
                    w.run = Run::Lost(Hidden::Moved);
                }
                (Run::Shown { .. }, Some(why)) => {
                    w.resource.lost(wire(why));
                    w.run = Run::Lost(why);
                }
                _ => {}
            }
        }
    }

    /// What ends a shown run without a frame: the screen locked, asleep
    /// or showing the screen saver, or the display it was shown on
    /// unplugged or switched off.
    fn shown_break(&self, on: &Output) -> Option<Hidden> {
        self.screen_hidden().or_else(|| {
            if !self.space.outputs().any(|o| o == on) {
                Some(Hidden::Disconnected)
            } else if !self.backend_data.output_on(on) {
                Some(Hidden::ScreenOff)
            } else {
                None
            }
        })
    }

    /// At each tick, and as the displays fall asleep or one is switched
    /// off, the screen locks or the screen saver starts, while watches
    /// exist: those whose surface was destroyed end, and a shown run
    /// whose display was switched off or unplugged, or whose screen locked
    /// or started the screen saver, is lost at once.
    pub fn sight_tick(&mut self) {
        if self.sight_watches.list.is_empty() {
            return;
        }
        let mut list = std::mem::take(&mut self.sight_watches.list);
        list.retain_mut(|w| {
            if !w.surface.is_alive() {
                w.resource.ended(sight::End::SurfaceGone);
                return false;
            }
            if let Run::Shown { on } = &w.run
                && let Some(why) = self.shown_break(on)
            {
                w.resource.lost(wire(why));
                w.run = Run::Lost(why);
            }
            true
        });
        self.sight_watches.list = list;
    }

    /// Whether watch `key` has seen its window since shown without a
    /// break, and sees it now: what hides it if not.
    fn sight_checked(&self, key: u64) -> Option<Hidden> {
        let Some(w) = self.sight_watches.list.iter().find(|w| w.key == key) else { return Some(Hidden::NoWindow) };
        match &w.run {
            // (On another display than the one it was shown on, seen
            // there: moved, before any frame there says so.)
            Run::Shown { on } => self.shown_break(on).or_else(|| {
                let window = w.surface.upgrade().ok().and_then(|s| self.window_of_surface(&s));
                let (now, hidden) = self.sight_of(window.as_ref());
                hidden.or_else(|| (now.as_ref() != Some(on)).then_some(Hidden::Moved))
            }),
            Run::Lost(why) => Some(*why),
            Run::Unmarked | Run::Waiting { .. } => Some(Hidden::NoWindow),
        }
    }
}

impl<B: Backend + 'static> GlobalDispatch2<OloSurfaceSightManagerV1, AnvilState<B>> for SightGlobal {
    fn bind(&self, _state: &mut AnvilState<B>, _dh: &DisplayHandle, _client: &Client, resource: New<OloSurfaceSightManagerV1>, data_init: &mut DataInit<'_, AnvilState<B>>) {
        data_init.init(resource, SightManager);
    }
}

impl<B: Backend + 'static> Dispatch2<OloSurfaceSightManagerV1, AnvilState<B>> for SightManager {
    fn request(&self, state: &mut AnvilState<B>, client: &Client, _resource: &OloSurfaceSightManagerV1, request: manager::Request, _dh: &DisplayHandle, data_init: &mut DataInit<'_, AnvilState<B>>) {
        match request {
            manager::Request::GetSight { id, surface } => {
                let watches = &mut state.sight_watches;
                let key = watches.next;
                watches.next += 1;
                let theirs = watches.list.iter().filter(|w| w.client == client.id()).count();
                let full = theirs >= PER_CLIENT || watches.list.len() >= ALL;
                let resource = data_init.init(id, WatchKey(key));
                if state.window_of_surface(&surface).is_none() {
                    resource.ended(sight::End::NotAWindow);
                } else if full {
                    resource.ended(sight::End::TooMany);
                } else {
                    let watch = Watch { key, resource, client: client.id(), surface: surface.downgrade(), run: Run::Unmarked, marks: 0 };
                    state.sight_watches.list.push(watch);
                }
            }
            // (Its watches go on.)
            manager::Request::Destroy => {}
        }
    }
}

impl<B: Backend + 'static> Dispatch2<OloSurfaceSightV1, AnvilState<B>> for WatchKey {
    fn request(&self, state: &mut AnvilState<B>, _client: &Client, resource: &OloSurfaceSightV1, request: sight::Request, _dh: &DisplayHandle, _data_init: &mut DataInit<'_, AnvilState<B>>) {
        match request {
            sight::Request::Mark => {
                if let Some(w) = state.sight_watches.find(self.0) {
                    w.marks += 1;
                    w.run = Run::Waiting { after: w.surface.upgrade().ok().as_ref().map_or(0, last_ticket), told: None };
                }
            }
            sight::Request::Check { serial } => {
                let hidden = state.sight_checked(self.0);
                resource.checked(serial, hidden.is_none().into(), wire(hidden.unwrap_or(Hidden::NoWindow)));
            }
            sight::Request::Destroy => {}
        }
    }

    fn destroyed(&self, state: &mut AnvilState<B>, _client: ClientId, _resource: &OloSurfaceSightV1) {
        state.sight_watches.list.retain(|w| w.key != self.0);
    }
}
