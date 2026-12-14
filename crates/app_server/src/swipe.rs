//! Touchpad swipes app_server keeps for itself (issue #60).
//!
//! Sideways, with the fingers Preferences ▸ Touchpad & Mouse gives
//! workspaces (`TouchpadSettings::workspace_swipe`: four unless set to
//! three), the display under the pointer slides to the workspace beside
//! it as the fingers go ([`WORKSPACE_TRAVEL`] for a whole one, however
//! wide the display), and settles on the nearer of the two when they
//! lift: the switch is made then, and the rest of the way is an
//! animation. Three fingers up open the Overview and down close it,
//! following the fingers the same way. Every other swipe reaches the
//! window under the pointer as it came: a kit window takes three fingers
//! or more sideways as Back and Forward (`olo_interface`'s `swiped_to`),
//! so whichever count workspaces don't have keeps doing that.
//!
//! Sideways swipes go with the fingers unless natural swiping is off
//! (`TouchpadSettings::natural_swipe`, [`AnvilState::swipe_way`]): then
//! fingers to the right bring in the next workspace. The kit turns Back
//! and Forward round the same way; up is the Overview either way.
//!
//! As on a Mac, fingers still moving as they lift carry on: where a
//! swipe lands is where they would have come to rest gliding as momentum
//! scrolling does (`momentum::flick`, `momentum::coast`), so a short
//! flick switches as well as a long, slow swipe. A swipe libinput calls
//! off lands the same way: it does that when the fingers lift one by one
//! (the last more than 100 ms after the first), which people do all the
//! time, and taking it back then undid swipes that had plainly gone far
//! enough. While they lift one by one libinput sends no moves ([`HELD`]),
//! so a lift that soon after the last move is judged as if it came right
//! after it: on a tester's MacBook Pro, flicks lifted 56 and 64 ms after
//! libinput's last move otherwise sprang back.
//!
//! What a swipe is for is decided once its fingers have moved [`DECIDE`]
//! points one way at least twice as far as the other ([`LEADS`]), or
//! [`DECIDE_ANYWAY`] points if they set off diagonally: until then its
//! begin is held back from the window, and sent with the way the fingers
//! went so far if the swipe is the window's. (A tester's swipe up that
//! set off 12 points left and 11 up switched the workspace.)
//!
//! While a display slides, `render::space_elements` draws its workspace's
//! windows [`Slide::offset`] points to the side, and the workspace beside
//! it next to them: its windows as they were left (parked, they show
//! their last frame) and its colour under the wallpaper. Deskbar, the
//! desktop, the wallpaper and windows on every workspace (picture in
//! picture, `all_workspaces`) stay where they are. Nothing is drawn for
//! it at rest: a display rests as soon as its slide has settled.
//!
//! Agents and tests swipe as a touchpad does: `SyntheticEvent::SwipeBegin`,
//! `SwipeMove` and `SwipeEnd`, or a whole `Swipe`. A synthetic swipe keeps
//! its own time ([`Moves::after`]): each move and the lift come as many
//! milliseconds after the event before as they say, so a flick is the
//! same however fast the requests arrive.

use std::{
    cell::RefCell,
    collections::VecDeque,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        input::InputTime,
        renderer::{
            element::{Id, Kind, solid::SolidColorRenderElement},
            utils::CommitCounter,
        },
    },
    input::pointer::{GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent},
    output::Output,
    utils::{Logical, Physical, Point, Rectangle, SERIAL_COUNTER as SCOUNTER, Serial},
};

use crate::{
    shell::WindowElement,
    state::{AnvilState, Backend},
};

/// How far a swipe's fingers move before it is decided (points of the
/// pointer's travel): sideways or up and down, and so whose it is.
const DECIDE: f64 = 8.0;

/// How many times further one way than the other the fingers go for a
/// swipe to be decided at [`DECIDE`].
const LEADS: f64 = 2.0;

/// How far fingers that set off diagonally go before their swipe is
/// decided anyway, the way they went further (points).
const DECIDE_ANYWAY: f64 = 6.0 * DECIDE;

/// How long libinput holds back a swipe's moves while its fingers lift
/// one by one, waiting to see how many stay (its gesture switch timeout):
/// a lift sooner than this after the last move is the fingers lifting as
/// they went, not resting first.
const HELD: Duration = Duration::from_millis(100);

/// How far three fingers go up to bring the Overview all the way out
/// (points of the pointer's travel), and down to put it all the way away.
pub const OVERVIEW_TRAVEL: f64 = 400.0;

/// How far the fingers go sideways to slide a whole workspace across
/// (points of the pointer's travel), on any display: half of it, or a
/// flick, switches.
pub const WORKSPACE_TRAVEL: f64 = 400.0;

/// How long after the event before it a synthetic swipe's move or lift
/// comes, unless it says: slow enough that it lands where it was left.
const SYNTHETIC_MS: u32 = 100;

/// How long a workspace takes to settle from a whole display away after
/// the fingers lift (from nearer, less, down to [`SETTLE_LEAST`] of it).
const SETTLE: Duration = Duration::from_millis(260);
const SETTLE_LEAST: f64 = 0.4;

/// How far past the first or last workspace the fingers can pull it, at
/// most (of the display's width): it gives, and comes back.
const PULL: f64 = 0.12;

/// What the swipe going on is for.
#[derive(Debug)]
pub enum Swipe {
    /// Not far enough yet to say: its begin, held back from the window,
    /// and how far the fingers have gone.
    Deciding { fingers: u32, serial: Serial, time: InputTime, dx: f64, dy: f64 },
    /// The window under the pointer's: everything goes to it as it comes.
    Window,
    /// Switching the workspace of display `output` (named), the fingers
    /// `travel` points to the right so far (left negative).
    Workspaces { output: String, travel: f64 },
    /// Holding the Overview: it was `from` of the way out, and the fingers
    /// have gone `up` points up since (down negative).
    Overview { from: f64, up: f64 },
    /// Kept, and nothing done with it (up or down with the Overview out
    /// the other way, or with nothing to show).
    Kept,
}

/// A display's workspaces sliding under the fingers, or settling after.
struct Slide {
    output: String,
    /// The display's width (points): the workspace beside is this far
    /// from the one showing.
    width: f64,
    /// Where the workspace showing is drawn while the fingers hold it:
    /// how far right of its place (points; left negative).
    offset: f64,
    /// Settling, once they lifted: since when, and from what offset.
    settling: Option<(Instant, f64)>,
    /// The workspaces beside it: the one before, on the left, and the one
    /// after, on the right (none past the first or the last).
    before: Option<Beside>,
    after: Option<Beside>,
}

/// A workspace beside the one showing, as a slide draws it.
struct Beside {
    /// Its windows, front first, where they were left.
    windows: Vec<(WindowElement, Point<i32, Logical>)>,
    /// Its colour (premultiplied: opaque), and the fill's id.
    color: [f32; 4],
    fill: Id,
}

impl Slide {
    /// Where the workspace showing is drawn now.
    fn offset(&self, now: Instant) -> f64 {
        match self.settling {
            Some((at, from)) => from * (1.0 - crate::overview::ease(now.saturating_duration_since(at).as_secs_f64() / self.settle_time(from).as_secs_f64())),
            None => self.offset,
        }
    }

    fn settle_time(&self, from: f64) -> Duration {
        SETTLE.mul_f64((from.abs() / self.width.max(1.0)).clamp(SETTLE_LEAST, 1.0))
    }

    /// Settled: where it was going, and nothing more to draw.
    fn settled(&self, now: Instant) -> bool {
        self.settling.is_some_and(|(at, from)| now.saturating_duration_since(at) >= self.settle_time(from))
    }

    /// The workspace uncovered at `offset`: before it for a slide to the
    /// right, after it for one to the left.
    fn beside(&self, offset: f64) -> Option<&Beside> {
        if offset > 0.0 { self.before.as_ref() } else { self.after.as_ref() }
    }

    /// Where `travel` points of the fingers put the workspace showing:
    /// the display's width for [`WORKSPACE_TRAVEL`], and no further;
    /// past the first or the last workspace, giving less and less
    /// ([`PULL`]).
    fn follow(&self, travel: f64) -> f64 {
        let along = travel * self.width / WORKSPACE_TRAVEL;
        let beside = if along > 0.0 { self.before.is_some() } else { self.after.is_some() };
        if beside {
            along.clamp(-self.width, self.width)
        } else {
            let most = PULL * self.width;
            along.signum() * most * along.abs() / (along.abs() + most)
        }
    }
}

/// The swipe going on's events: when it began and its fingers' moves
/// since (event time in microseconds, and how far), the last
/// `momentum::WINDOW` of them, to tell a flick when
/// they lift.
#[derive(Debug, Default)]
pub struct Moves {
    began: u64,
    moves: VecDeque<(u64, f64, f64)>,
}

impl Moves {
    fn begin(&mut self, time: InputTime) {
        self.began = time.micros();
        self.moves.clear();
    }

    fn moved(&mut self, time: InputTime, dx: f64, dy: f64) {
        let t = time.micros();
        self.moves.push_back((t, dx, dy));
        while self.moves.front().is_some_and(|m| t.saturating_sub(m.0) > crate::momentum::WINDOW.as_micros() as u64) {
            self.moves.pop_front();
        }
    }

    /// A synthetic swipe's next event's time: `ms` after the last one
    /// ([`SYNTHETIC_MS`] unless given).
    pub fn after(&self, ms: Option<u32>) -> InputTime {
        let last = self.moves.back().map_or(self.began, |m| m.0);
        InputTime::from_micros(last + u64::from(ms.unwrap_or(SYNTHETIC_MS)) * 1000)
    }

    /// How much further the fingers lifting at `time` carry it (points,
    /// x and y): where a flick would glide to rest, nothing if they were
    /// slow or resting.
    fn carry(&mut self, time: InputTime) -> (f64, f64) {
        let mut lift = time.micros();
        let moves = std::mem::take(&mut self.moves);
        // (Lifted while libinput held its moves back: as it went.)
        if let Some(&(last, ..)) = moves.back()
            && lift.saturating_sub(last) < HELD.as_micros() as u64
        {
            lift = lift.min(last + crate::momentum::STEP.as_micros() as u64);
        }
        let speed = crate::momentum::flick(moves.iter().map(|m| (Duration::from_micros(lift.saturating_sub(m.0)), m.1, m.2)));
        speed.map_or((0.0, 0.0), |(vx, vy)| (crate::momentum::coast(vx), crate::momentum::coast(vy)))
    }
}

/// Whether a swipe whose fingers have gone `x`, `y` is decided: once one
/// way leads, or diagonally far enough that they've shown which they
/// meant.
fn decided(x: f64, y: f64) -> bool {
    let (far, most, least) = (x.hypot(y), x.abs().max(y.abs()), x.abs().min(y.abs()));
    far >= DECIDE_ANYWAY || (far >= DECIDE && most >= LEADS * least)
}

thread_local! {
    /// The display sliding, if one is (the pointer is on one display at a
    /// time, and a swipe's fingers on one touchpad).
    static SLIDE: RefCell<Option<Slide>> = const { RefCell::new(None) };
}

/// What `render` draws of display `output`'s slide this frame.
pub struct Drawn {
    /// How far right of their places its workspace's windows go (points).
    pub offset: f64,
    /// The workspace beside, uncovered: its windows, front first, each
    /// where it was left, to be drawn `beside_offset` to the right of it.
    pub beside: Vec<(WindowElement, Point<i32, Logical>)>,
    pub beside_offset: f64,
}

/// Display `output`'s slide, as it is drawn now: None when it isn't
/// sliding.
pub fn drawn(output: &str) -> Option<Drawn> {
    SLIDE.with(|s| {
        let s = s.borrow();
        let slide = s.as_ref().filter(|s| s.output == output)?;
        let offset = slide.offset(Instant::now());
        let (beside, beside_offset) = match slide.beside(offset) {
            Some(b) => (b.windows.clone(), offset - offset.signum() * slide.width),
            None => (Vec::new(), 0.0),
        };
        Some(Drawn { offset, beside, beside_offset })
    })
}

/// The colour of the workspace beside, over the part of display `output`
/// it shows on (`scale` its scale), under the wallpaper as a workspace's
/// colour is: the workspace showing's colour is the screen's clear colour.
pub fn beside_fill(output: &str, scale: f64, height: i32) -> Option<SolidColorRenderElement> {
    SLIDE.with(|s| {
        let s = s.borrow();
        let slide = s.as_ref().filter(|s| s.output == output)?;
        let offset = slide.offset(Instant::now());
        let beside = slide.beside(offset)?;
        // (Its part, from the display's left edge in points: left of the
        // workspace showing, or right of it.)
        let (from, to) = if offset > 0.0 { (0.0, offset) } else { (slide.width + offset, slide.width) };
        let (x0, x1) = ((from * scale).round() as i32, (to * scale).round() as i32);
        let rect: Rectangle<i32, Physical> = Rectangle::new((x0, 0).into(), (x1 - x0, height).into());
        (rect.size.w > 0 && rect.size.h > 0).then(|| SolidColorRenderElement::new(beside.fill.clone(), rect, CommitCounter::default(), beside.color, Kind::Unspecified))
    })
}

/// Whether display `output` is sliding (its full-screen window is drawn
/// as every window is meanwhile, so it can slide).
pub fn sliding(output: &str) -> bool {
    SLIDE.with(|s| s.borrow().as_ref().is_some_and(|s| s.output == output))
}

/// Whether a slide is settling, so the displays draw on until it has.
pub fn settling() -> bool {
    SLIDE.with(|s| s.borrow().as_ref().is_some_and(|s| s.settling.is_some()))
}

/// Display `output`'s slide ends where it is: its workspace switched
/// some other way (a shortcut, Deskbar, an agent), or it settled.
pub fn end_slide(output: &str) {
    SLIDE.with(|s| {
        let mut s = s.borrow_mut();
        if s.as_ref().is_some_and(|s| s.output == output) {
            *s = None;
        }
    });
}

fn slide_mut<T>(output: &str, f: impl FnOnce(&mut Slide) -> T) -> Option<T> {
    SLIDE.with(|s| s.borrow_mut().as_mut().filter(|s| s.output == output).map(f))
}

impl<B: Backend + 'static> AnvilState<B> {
    /// Fingers put down on the touchpad to swipe (`fingers` of them).
    pub fn swipe_begin(&mut self, fingers: u32, time: InputTime) {
        self.stop_glide();
        // (One left going: a touchpad never sends two, but an agent can.)
        if self.swipe.is_some() {
            self.swipe_end(true, time);
        }
        self.swipe_moves.begin(time);
        self.swipe = Some(Swipe::Deciding { fingers, serial: SCOUNTER.next_serial(), time, dx: 0.0, dy: 0.0 });
    }

    /// The swipe's fingers moved by `dx`, `dy` points.
    pub fn swipe_update(&mut self, dx: f64, dy: f64, time: InputTime) {
        let pointer = self.pointer.clone();
        if self.swipe.is_some() {
            self.swipe_moves.moved(time, dx, dy);
        }
        self.swipe = match self.swipe.take() {
            None => None,
            Some(Swipe::Deciding { fingers, serial, time: began, dx: x, dy: y }) => {
                let (x, y) = (x + dx, y + dy);
                if !decided(x, y) {
                    Some(Swipe::Deciding { fingers, serial, time: began, dx: x, dy: y })
                } else {
                    let swipe = self.swipe_for(fingers, x, y);
                    if matches!(swipe, Swipe::Window) {
                        pointer.gesture_swipe_begin(self, &GestureSwipeBeginEvent { serial, time: began, fingers });
                        pointer.gesture_swipe_update(self, &GestureSwipeUpdateEvent { time, delta: (x, y).into() });
                    }
                    Some(self.swipe_moved(swipe, x, y))
                }
            }
            Some(Swipe::Window) => {
                pointer.gesture_swipe_update(self, &GestureSwipeUpdateEvent { time, delta: (dx, dy).into() });
                Some(Swipe::Window)
            }
            Some(swipe) => Some(self.swipe_moved(swipe, dx, dy)),
        };
    }

    /// The swipe's fingers lifted (`cancelled`: the touchpad called it
    /// off, as when they lift one by one or another comes down; what
    /// app_server keeps lands as if they lifted, a window's is sent as
    /// called off).
    pub fn swipe_end(&mut self, cancelled: bool, time: InputTime) {
        let pointer = self.pointer.clone();
        let (carry_x, carry_y) = self.swipe_moves.carry(time);
        match self.swipe.take() {
            None | Some(Swipe::Kept) => {}
            // (Too short to say: the window's, as it would have been, but
            // for one called off that it never knew had begun.)
            Some(Swipe::Deciding { fingers, serial, time: began, dx, dy }) => {
                if !cancelled {
                    pointer.gesture_swipe_begin(self, &GestureSwipeBeginEvent { serial, time: began, fingers });
                    if dx != 0.0 || dy != 0.0 {
                        pointer.gesture_swipe_update(self, &GestureSwipeUpdateEvent { time, delta: (dx, dy).into() });
                    }
                    pointer.gesture_swipe_end(self, &GestureSwipeEndEvent { serial: SCOUNTER.next_serial(), time, cancelled: false });
                }
            }
            Some(Swipe::Window) => pointer.gesture_swipe_end(self, &GestureSwipeEndEvent { serial: SCOUNTER.next_serial(), time, cancelled }),
            Some(Swipe::Workspaces { output, travel }) => self.settle_slide(&output, travel, carry_x * self.swipe_way()),
            Some(Swipe::Overview { from, up }) => {
                // (Up is negative y.)
                let at = from + (up - carry_y) / OVERVIEW_TRAVEL;
                self.let_go_overview(at >= 0.5);
            }
        }
    }

    /// What a swipe of `fingers` that has gone `x`, `y` is for.
    fn swipe_for(&mut self, fingers: u32, x: f64, y: f64) -> Swipe {
        // (Not over what holds the pointer: a window being moved, a menu,
        // Twitcher, the lock screen. Each takes the swipe as it did.)
        if self.pointer.is_grabbed() || self.twitch.is_some() || self.lock.locked() {
            return Swipe::Window;
        }
        // (Going away counts as away: fingers up take it back from there.)
        let out = self.overview.as_ref().is_some_and(|o| !o.leaving());
        if y.abs() > x.abs() {
            if fingers != 3 {
                return Swipe::Window;
            }
            return match (y < 0.0, out) {
                (true, false) | (false, true) => Swipe::Overview { from: self.overview_out(), up: 0.0 },
                // (Up with it out, or down with it away: nothing to do, and
                // nothing to a window behind the Overview.)
                (true, true) => Swipe::Kept,
                (false, false) => Swipe::Window,
            };
        }
        let workspaces = if self.settings.touchpad.workspace_swipe == 3 { 3 } else { 4 };
        if fingers != workspaces {
            return Swipe::Window;
        }
        // (Not with the Overview out, which shows every workspace, nor in
        // Olo Rescue, which keeps to its own.)
        if self.overview.is_some() || self.rescue.is_some() {
            return Swipe::Kept;
        }
        let at = self.pointer.current_location();
        let Some(output) = self.space.output_under(at).next().cloned() else { return Swipe::Kept };
        self.start_slide(&output);
        Swipe::Workspaces { output: output.name(), travel: 0.0 }
    }

    /// Which way a workspace slides for the fingers: 1 with them (natural
    /// swiping), -1 against them, so fingers to the right bring in the
    /// next one (`TouchpadSettings::natural_swipe`).
    pub fn swipe_way(&self) -> f64 {
        if self.settings.touchpad.natural_swipe { 1.0 } else { -1.0 }
    }

    /// `swipe`, kept, after its fingers moved `dx`, `dy` more.
    fn swipe_moved(&mut self, swipe: Swipe, dx: f64, dy: f64) -> Swipe {
        match swipe {
            Swipe::Workspaces { output, travel } => {
                let travel = travel + dx * self.swipe_way();
                if slide_mut(&output, |s| s.offset = s.follow(travel)).is_some() {
                    self.backend_data.wake(None);
                }
                Swipe::Workspaces { output, travel }
            }
            Swipe::Overview { from, up } => {
                let up = up - dy;
                if self.hold_overview(from + up / OVERVIEW_TRAVEL) { Swipe::Overview { from, up } } else { Swipe::Kept }
            }
            other => other,
        }
    }

    /// Display `output` starts sliding from where it is: the workspaces
    /// beside the one it shows, as they were left. (From rest, even if the
    /// last swipe is still settling: what a swipe does depends on its own
    /// fingers alone, the same however soon it comes.)
    fn start_slide(&mut self, output: &Output) {
        let Some(width) = self.space.output_geometry(output).map(|g| f64::from(g.size.w)) else { return };
        let desk = self.capture_desk(output);
        let beside = |index: u32| -> Beside {
            let windows = desk.parked.iter().rev().filter(|(_, ws)| *ws == index).map(|(w, _)| (w.clone(), w.meta().saved_location.get())).collect();
            let c = desk.colors.get(index as usize).copied().unwrap_or(smithay::backend::renderer::Color32F::BLACK);
            Beside { windows, color: [c.r(), c.g(), c.b(), 1.0], fill: Id::new() }
        };
        let (showing, last) = (desk.showing, desk.last);
        let slide = Slide { output: output.name(), width, offset: 0.0, settling: None, before: (showing > 0).then(|| beside(showing - 1)), after: (showing < last).then(|| beside(showing + 1)) };
        SLIDE.with(|s| *s.borrow_mut() = Some(slide));
    }

    /// The fingers sliding display `output` lifted, `travel` points from
    /// where they began and `carry` more to go as a flick: it switches to
    /// the workspace beside if that would be more than half in where they
    /// carried it, and either way settles from where they left it.
    fn settle_slide(&mut self, name: &str, travel: f64, carry: f64) {
        // (A flick back carries it to where the swipe began, not past.)
        let carried = if (travel + carry) * travel < 0.0 { 0.0 } else { travel + carry };
        let Some((offset, width, lands)) = slide_mut(name, |s| (s.offset, s.width, s.follow(carried))) else { return };
        let Some(output) = self.space.outputs().find(|o| o.name() == name).cloned() else {
            end_slide(name);
            return;
        };
        let showing = self.showing(&output);
        let has = |before: bool| slide_mut(name, |s| if before { s.before.is_some() } else { s.after.is_some() }).unwrap_or(false);
        let to = if lands.abs() <= width / 2.0 {
            None
        } else if lands > 0.0 && has(true) {
            Some((showing - 1, offset - width))
        } else if lands < 0.0 && has(false) {
            Some((showing + 1, offset + width))
        } else {
            None
        };
        let from = match to {
            Some((index, from)) => {
                // (Switched now, so what the switch sets off, and what is
                // asked of it, is the workspace's it went to; the slide
                // drawn from there, beside the one it left.)
                self.switch_workspace_on(&output, index);
                self.start_slide(&output);
                from
            }
            None => offset,
        };
        slide_mut(name, |s| s.settling = Some((Instant::now(), from)));
        self.backend_data.wake(None);
    }

    /// Before each frame: a slide that has settled ends.
    pub fn slide_tick(&mut self) {
        let done = SLIDE.with(|s| s.borrow().as_ref().filter(|s| s.settled(Instant::now())).map(|s| s.output.clone()));
        if let Some(output) = done {
            end_slide(&output);
            self.backend_data.wake(None);
        }
    }
}
