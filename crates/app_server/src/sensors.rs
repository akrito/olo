//! The built-in display turned with the computer in tablet mode, and its
//! brightness following the room's light (Preferences ▸ Displays,
//! "Rotate automatically" and "Adjust brightness automatically"; an ASUS
//! ProArt PX13's accelerometer, light sensor and tablet switch, 2026-12-12).
//!
//! Each sensor is read on a thread of its own and only while it's
//! wanted ([`AnvilState::follow_sensors`], run at every change of the
//! power state and of the settings): the accelerometer in tablet mode
//! (the tablet switch on, `SW_TABLET_MODE`) while the display is awake,
//! the light while the setting
//! is on and the display is lit, not dimmed, not asleep. At rest in
//! laptop mode, neither is read.
//!
//! The light moves the brightness by [`STEP`] every [`RAMP`], so a change
//! of light fades in; the person's own brightness, set with the keys or
//! the slider while it follows, is kept as their bias from the light's
//! level (`olo_system::light`).
//!
//! A test's desktop reads no sensor; `OLO_SENSORS=1` gives it stand-ins,
//! shown in Preferences and never read.

use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use smithay::reexports::calloop;
use tracing::info;

use crate::{power::is_internal, state::{AnvilState, Backend}};

/// The light's fade: a step of brightness at a time.
const STEP: f32 = 0.01;
const RAMP: Duration = Duration::from_millis(30);

/// A window kept across a turn, and its frame before it.
type Frame = smithay::utils::Rectangle<i32, smithay::utils::Logical>;

/// The windows on a display as they were before it turned from landscape
/// to portrait or back: each one's frame then, and how many times it had
/// been moved by hand (`WindowMeta::moves_by_hand`).
#[derive(Debug)]
pub struct Kept {
    /// The display's name.
    output: String,
    /// Whether it was in landscape.
    landscape: bool,
    frames: Vec<(crate::shell::WindowElement, Frame, u32)>,
}

/// The sensors this computer has, and what they're doing.
#[derive(Default, Debug)]
pub struct Sensors {
    /// The accelerometer, where there's a tablet switch too and the
    /// sensor is the built-in display's (`olo_system::tilt::sensor`).
    pub tilt: Option<PathBuf>,
    /// The light sensor.
    pub light: Option<PathBuf>,
    /// Folded back into tablet mode.
    pub tablet: bool,
    /// The rotation the accelerometer set for the built-in display, in
    /// tablet mode (None: the person's own).
    pub turned: Option<u16>,
    /// For each display that turned from landscape to portrait or back
    /// (the accelerometer's turn or the person's, in Preferences), its
    /// windows with their frames from before. Turned back, each goes back
    /// to its frame, unless it was moved or resized on purpose in between
    /// (by hand, a shortcut or an agent: `WindowMeta::moves_by_hand`) (the
    /// PX13's owner, 2026-12-12: "when I went into portrait mode and came
    /// back to landscape, my windows were all still in portrait mode").
    /// Where a window is now is no sign: Olo moves a window as its app
    /// draws at a size other than the one asked (`keep_on_screen`), and
    /// Helium's stayed in portrait by that.
    kept: Vec<Kept>,
    /// The light, lux, while it's read.
    pub lux: Option<f32>,
    /// The light's fade under way: the level it's at, and the one it's
    /// going to.
    fading: Option<(f32, f32)>,
    /// The fade's timer: one at a time, removed as the person sets the
    /// brightness, so it never runs beside the next fade.
    fade_timer: Option<calloop::RegistrationToken>,
    /// A brightness the person chose before the light was first read:
    /// the first reading makes their bias from it, so the display stays
    /// where they put it.
    chosen_unread: Option<f32>,
    tilt_stop: Option<Arc<AtomicBool>>,
    light_stop: Option<Arc<AtomicBool>>,
    /// Where the readers tell the loop (the session's).
    turns: Option<calloop::channel::Sender<olo_system::tilt::Up>>,
    lights: Option<calloop::channel::Sender<f32>>,
}

/// Whether a device in `/proc/bus/input/devices` has a tablet switch
/// (`SW_TABLET_MODE`, bit 1 of its switches).
fn tablet_switch(devices: &str) -> bool {
    devices.lines().filter_map(|l| l.strip_prefix("B: SW=")).any(|bits| u64::from_str_radix(bits.split_whitespace().last().unwrap_or("0"), 16).is_ok_and(|b| b & 2 != 0))
}

impl Sensors {
    /// A test's desktop: an accelerometer and a light sensor where
    /// `OLO_SENSORS` is set, so Preferences shows their check boxes,
    /// never read; or a light sensor's IIO folder a test writes
    /// (`OLO_LIGHT_SENSOR`), read as the session reads its own
    /// ([`Sensors::reads`]).
    pub fn stand_in() -> Sensors {
        let on = std::env::var_os("OLO_SENSORS").is_some_and(|v| !v.is_empty());
        let light = std::env::var_os("OLO_LIGHT_SENSOR").filter(|v| !v.is_empty()).map(PathBuf::from);
        Sensors { tilt: on.then(|| PathBuf::from("stand-in")), light: light.or_else(|| on.then(|| PathBuf::from("stand-in"))), ..Default::default() }
    }

    /// Whether a test's desktop has a sensor to read.
    pub fn reads(&self) -> bool {
        self.light.as_ref().is_some_and(|p| p.is_dir())
    }

    /// What this computer has.
    pub fn find() -> Sensors {
        let switch = std::fs::read_to_string("/proc/bus/input/devices").is_ok_and(|d| tablet_switch(&d));
        let s = Sensors { tilt: olo_system::tilt::sensor().filter(|_| switch), light: olo_system::light::sensor(), ..Default::default() };
        if s.tilt.is_some() || s.light.is_some() {
            info!(tilt = ?s.tilt, light = ?s.light, "the built-in display's sensors");
        }
        s
    }
}

impl<B: Backend> AnvilState<B> {
    /// Its readers' channels on the loop (the session's).
    pub fn listen_to_sensors(&mut self) {
        let (tx, rx) = calloop::channel::channel::<olo_system::tilt::Up>();
        self.sensors.turns = Some(tx);
        let _ = self.handle.insert_source(rx, |event, _, state| {
            if let calloop::channel::Event::Msg(up) = event {
                state.turned(up);
            }
        });
        let (tx, rx) = calloop::channel::channel::<f32>();
        self.sensors.lights = Some(tx);
        let _ = self.handle.insert_source(rx, |event, _, state| {
            if let calloop::channel::Event::Msg(lux) = event {
                state.lit(lux);
            }
        });
    }

    /// The tablet switch, as libinput says it.
    pub fn tablet_mode(&mut self, on: bool) {
        if self.sensors.tablet != on {
            info!(on, "tablet mode");
            self.sensors.tablet = on;
            self.follow_sensors();
        }
    }

    /// The display the sensors are in: the built-in one, where there is
    /// exactly one. With two built-in panels (a laptop with a second
    /// screen), which one the sensors turn with and light can't be told,
    /// so neither follows them (Ben's review, 2026-12-12).
    pub fn sensor_panel(&self) -> Option<smithay::output::Output> {
        let mut panels = self.space.outputs().filter(|o| is_internal(&o.name()));
        let panel = panels.next()?;
        panels.next().is_none().then(|| panel.clone())
    }

    fn internal_key(&self) -> Option<(String, String)> {
        self.sensor_panel().map(|o| (crate::desktop::display_key(&o), o.name()))
    }

    /// Each reader started or stopped as what's wanted of it now.
    pub fn follow_sensors(&mut self) {
        use std::sync::atomic::Ordering;
        let internal = self.internal_key();
        let d = &self.settings.display;
        let rotates = internal.as_ref().is_some_and(|(k, n)| d.auto_rotate_for(k, n));
        let follows = internal.as_ref().is_some_and(|(k, n)| d.auto_brightness_for(k, n).0);
        let lit = self.power.lit();
        // (Asleep or switched off, nobody sees which way it's turned: the
        // accelerometer rests until the display wakes, and the rotation
        // it gave is kept meanwhile. Ben's review of #52, 2026-12-13.)
        let awake = self.power.awake();
        let turning = self.sensors.tablet && rotates && self.sensors.turns.is_some();

        let want_tilt = turning && awake;
        match (&self.sensors.tilt, want_tilt, self.sensors.tilt_stop.is_some()) {
            (Some(sensor), true, false) => {
                let stop = Arc::new(AtomicBool::new(false));
                let tx = self.sensors.turns.clone().expect("listened");
                if olo_system::tilt::watch(sensor.clone(), stop.clone(), move |up| tx.send(up).is_ok()).is_ok() {
                    self.sensors.tilt_stop = Some(stop);
                }
            }
            (_, false, true) => {
                if let Some(stop) = self.sensors.tilt_stop.take() {
                    stop.store(true, Ordering::Relaxed);
                }
                // (Back to the person's own rotation, and the windows'
                // frames as they were in it; not while it only rests.)
                if !turning && self.sensors.turned.take().is_some() {
                    self.turn_panel();
                }
            }
            _ => {}
        }

        let want_light = follows && lit && self.sensors.lights.is_some();
        match (&self.sensors.light, want_light, self.sensors.light_stop.is_some()) {
            (Some(sensor), true, false) => {
                let stop = Arc::new(AtomicBool::new(false));
                let tx = self.sensors.lights.clone().expect("listened");
                if olo_system::light::watch(sensor.clone(), stop.clone(), move |lux| tx.send(lux).is_ok()).is_ok() {
                    self.sensors.light_stop = Some(stop);
                }
            }
            (_, false, true) => {
                if let Some(stop) = self.sensors.light_stop.take() {
                    stop.store(true, Ordering::Relaxed);
                }
                // (Read afresh when it's followed again: the light may
                // have changed meanwhile.)
                self.sensors.lux = None;
                self.end_fade();
            }
            _ => {}
        }
    }

    /// The accelerometer says another edge is up.
    fn turned(&mut self, up: olo_system::tilt::Up) {
        if self.sensors.tilt_stop.is_none() {
            return;
        }
        info!(?up, "the computer turned");
        self.sensors.turned = Some(up.rotation());
        self.turn_panel();
    }

    /// The built-in display given the rotation it's to have now (the
    /// accelerometer's in tablet mode, else the person's), and everything
    /// on it fitted again, as a rotation chosen in Preferences is.
    fn turn_panel(&mut self) {
        let Some(output) = self.sensor_panel() else { return };
        let before = self.space.output_geometry(&output);
        self.apply_output_settings(&output);
        self.backend_data.reset_buffers(&output);
        self.space.map_output(&output, before.map(|g| g.loc).unwrap_or_default());
        self.refit_turned(&output, before);
    }

    /// `output`, mapped again after a change of its size (`before`, its
    /// place and size until then), and everything on it fitted again
    /// (`outputs_resized`). A turn between landscape and portrait keeps
    /// the frames of the windows the arrangement doesn't fit
    /// (`arranged`), and the turn back gives them back, to those the
    /// person hasn't moved or resized.
    pub fn refit_turned(&mut self, output: &smithay::output::Output, before: Option<Frame>) {
        let landscape = |g: Option<Frame>| g.is_none_or(|g| g.size.w >= g.size.h);
        let (was, now) = (landscape(before), landscape(self.space.output_geometry(output)));
        if was == now {
            self.outputs_resized();
            return;
        }
        let name = output.name();
        let at = self.sensors.kept.iter().position(|k| k.output == name);
        let back = at.filter(|&i| self.sensors.kept[i].landscape == now).map(|i| self.sensors.kept.remove(i));
        if back.is_none() {
            // (Kept as they are before the turn moves them.)
            let on = |r: Frame| before.is_some_and(|g| g.overlaps(r));
            let frames = self
                .space
                .elements()
                .filter(|w| !self.arranged(w))
                .filter_map(|w| self.space.element_geometry(w).filter(|r| on(*r)).map(|r| (w.clone(), r, w.meta().moves_by_hand.get())))
                .collect();
            self.sensors.kept.retain(|k| k.output != name);
            self.sensors.kept.push(Kept { output: name, landscape: was, frames });
        }
        self.outputs_resized();
        // (Each only where it still fits the display: its size or place
        // may have changed since the turn.)
        let area = self.space.output_geometry(output);
        let fits = |f: &Frame| area.is_some_and(|g| g.contains_rect(*f));
        for (w, frame, moves) in back.map(|k| k.frames).unwrap_or_default() {
            if fits(&frame) && self.space.elements().any(|e| *e == w) && !self.arranged(&w) && w.meta().moves_by_hand.get() == moves {
                self.set_frame(&w, frame, false);
            }
        }
    }

    /// `output` gone: the frames kept for its turn back with it.
    pub fn forget_turn(&mut self, output: &smithay::output::Output) {
        let name = output.name();
        self.sensors.kept.retain(|k| k.output != name);
    }

    /// `window` closed: its frame kept for a turn back with it.
    pub fn forget_kept_frame(&mut self, window: &crate::shell::WindowElement) {
        for k in &mut self.sensors.kept {
            k.frames.retain(|(w, ..)| w != window);
        }
        self.sensors.kept.retain(|k| !k.frames.is_empty());
    }

    /// The light, as it changed.
    fn lit(&mut self, lux: f32) {
        if self.sensors.light_stop.is_none() {
            return;
        }
        self.sensors.lux = Some(lux);
        let Some((key, name)) = self.internal_key() else { return };
        if let Some(level) = self.sensors.chosen_unread.take() {
            self.keep_bias(&key, &name, level, lux);
        }
        let (_, bias) = self.settings.display.auto_brightness_for(&key, &name);
        let to = olo_system::light::level(lux, bias);
        match &mut self.sensors.fading {
            Some((_, going)) => *going = to,
            None => {
                let Some(at) = self.sensor_panel().and_then(|o| self.level_of(&o)) else { return };
                if (to - at).abs() < STEP {
                    return;
                }
                self.sensors.fading = Some((at, to));
                self.end_fade_timer();
                self.sensors.fade_timer = self.handle.insert_source(calloop::timer::Timer::from_duration(RAMP), |_, _, state| state.fade_step()).ok();
            }
        }
    }

    /// A step of the light's fade (its own count of where it is: in HDR
    /// the level is SDR's white, not the backlight's).
    fn fade_step(&mut self) -> calloop::timer::TimeoutAction {
        let Some((at, to)) = self.sensors.fading else {
            self.sensors.fade_timer = None;
            return calloop::timer::TimeoutAction::Drop;
        };
        let next = if (to - at).abs() <= STEP { to } else { at + STEP * (to - at).signum() };
        self.sensors.fading = (next != to).then_some((next, to));
        // (The sensors' panel only, whichever display the brightness keys
        // move: Ben's review, 2026-12-12.)
        match self.sensor_panel() {
            Some(panel) => {
                let _ = self.set_output_brightness_by(&panel.name(), next, false);
            }
            None => self.sensors.fading = None,
        }
        if self.sensors.fading.is_none() {
            self.sensors.fade_timer = None;
            return calloop::timer::TimeoutAction::Drop;
        }
        calloop::timer::TimeoutAction::ToDuration(RAMP)
    }

    /// The fade ended, its timer with it.
    fn end_fade(&mut self) {
        self.sensors.fading = None;
        self.end_fade_timer();
    }

    fn end_fade_timer(&mut self) {
        if let Some(timer) = self.sensors.fade_timer.take() {
            self.handle.remove(timer);
        }
    }

    /// The person's bias kept: `level`, what they chose, against what
    /// `lux` gives.
    fn keep_bias(&mut self, key: &str, name: &str, level: f32, lux: f32) {
        let bias = olo_system::light::bias_for(level, lux);
        crate::desktop::update_entry(self.settings.display.config_mut(key, name), &olo_protocol::OutputConfig { light_bias: Some(bias), ..Default::default() });
    }

    /// The person set `connector`'s brightness themselves: where it's the
    /// sensors' panel and follows the light, how far from the light's
    /// level they like it is kept, and a fade under way ends.
    pub fn brightness_chosen(&mut self, connector: &str, level: f32) {
        let Some((key, name)) = self.internal_key().filter(|(_, n)| n == connector) else { return };
        self.end_fade();
        match self.sensors.lux {
            Some(lux) => self.keep_bias(&key, &name, level, lux),
            // (Before the first reading: that reading makes the bias.)
            None if self.sensors.light_stop.is_some() => self.sensors.chosen_unread = Some(level),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    /// A PX13's devices: the tablet switch found by its switch bits (the
    /// lid's alone isn't one).
    #[test]
    fn a_tablet_switch_is_found() {
        let px13 = "I: Bus=0019 Vendor=0000 Product=0005 Version=0000\nN: Name=\"Lid Switch\"\nB: EV=21\nB: SW=1\n\nN: Name=\"AMD SFH tablet mode switch\"\nB: EV=21\nB: SW=2\n";
        assert!(super::tablet_switch(px13));
        assert!(!super::tablet_switch("N: Name=\"Lid Switch\"\nB: EV=21\nB: SW=1\n"));
    }
}
