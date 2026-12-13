//! In tablet mode the accelerometer can turn the built-in display.
//! Automatic brightness is opt-in. The light sensor sets a target and
//! the compositor fades towards it, keeping the offset the user chose.
//! Only the headless backend accepts stand-ins for these devices.

use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use smithay::reexports::calloop;
use tracing::info;

use crate::{
    power::is_internal,
    state::{AnvilState, Backend},
};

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
    /// Windows and their move counts before each display turned.
    /// An app drawing a different size can move a window without a
    /// deliberate move, so comparing positions alone would lose frames.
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
    /// A sensor reading belongs to one panel and one run of its reader.
    panel: Option<smithay::output::Output>,
    tilt_stop: Option<Arc<AtomicBool>>,
    light_stop: Option<Arc<AtomicBool>>,
    /// Carry the stop flag with the sample. A stopped reader may still
    /// have a message in the queue by the time its replacement starts.
    turns: Option<calloop::channel::Sender<(Arc<AtomicBool>, olo_system::tilt::Up)>>,
    lights: Option<calloop::channel::Sender<(Arc<AtomicBool>, f32)>>,
}

/// Whether a device in `/proc/bus/input/devices` has a tablet switch
/// (`SW_TABLET_MODE`, bit 1 of its switches).
fn tablet_switch(devices: &str) -> bool {
    devices.lines().filter_map(|l| l.strip_prefix("B: SW=")).any(|bits| u64::from_str_radix(bits.split_whitespace().last().unwrap_or("0"), 16).is_ok_and(|b| b & 2 != 0))
}

impl Sensors {
    /// Empty paths advertise controls to headless Preferences without
    /// starting a reader. Only an explicit test folder supplies samples.
    pub(crate) fn stand_in() -> Sensors {
        let on = std::env::var_os("OLO_SENSORS").is_some_and(|v| !v.is_empty());
        let light = std::env::var_os("OLO_LIGHT_SENSOR").map(PathBuf::from).filter(|path| path.is_absolute() && path.is_dir());
        Sensors { tilt: on.then(PathBuf::new), light: light.or_else(|| on.then(PathBuf::new)), ..Default::default() }
    }

    pub(crate) fn reads(&self) -> bool {
        self.light.as_ref().is_some_and(|path| !path.as_os_str().is_empty())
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
        let (tx, rx) = calloop::channel::channel();
        self.sensors.turns = Some(tx);
        let _ = self.handle.insert_source(rx, |event, _, state| {
            if let calloop::channel::Event::Msg((stop, up)) = event
                && !stop.load(std::sync::atomic::Ordering::Relaxed)
            {
                state.turned(up);
            }
        });
        let (tx, rx) = calloop::channel::channel();
        self.sensors.lights = Some(tx);
        let _ = self.handle.insert_source(rx, |event, _, state| {
            if let calloop::channel::Event::Msg((stop, lux)) = event
                && !stop.load(std::sync::atomic::Ordering::Relaxed)
            {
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

    /// A second built-in panel makes the match ambiguous even if it
    /// mirrors the first. Only a mapped desktop can follow sensors.
    pub fn sensor_panel(&self) -> Option<smithay::output::Output> {
        let mut panels = self.space.outputs().filter(|o| is_internal(&o.name()));
        let panel = panels.next()?;
        let extra = self.mirrors.iter().chain(&self.lid_hidden).any(|o| is_internal(&o.name()));
        (panels.next().is_none() && !extra).then(|| panel.clone())
    }

    fn internal_key(&self) -> Option<(String, String)> {
        self.sensor_panel().map(|o| (crate::desktop::display_key(&o), o.name()))
    }

    /// Reconsider both readers when a display, setting or power state changes.
    pub fn follow_sensors(&mut self) {
        if self.sensors.turns.is_none() && self.sensors.lights.is_none() {
            return;
        }
        let panel = self.sensor_panel();
        if panel != self.sensors.panel {
            self.stop_light();
            self.sensors.chosen_unread = None;
            self.stop_tilt();
            if let Some(old) = self.sensors.panel.take()
                && self.sensors.turned.take().is_some()
            {
                self.turn_panel(&old);
            }
            self.sensors.panel = panel.clone();
        }
        let display = &self.settings.display;
        let internal = panel.as_ref().map(|o| (crate::desktop::display_key(o), o.name()));
        let rotates = internal.as_ref().is_some_and(|(k, n)| display.auto_rotate_for(k, n));
        let follows = internal.as_ref().is_some_and(|(k, n)| display.auto_brightness_for(k, n).0);
        let awake = self.power.awake();
        let turning = self.sensors.tablet && rotates && self.sensors.turns.is_some();
        // Sleep pauses the reader. Unfolding also ends its override,
        // even if the reader stopped before the switch changed.
        if !turning
            && self.sensors.turned.take().is_some()
            && let Some(output) = &panel
        {
            self.turn_panel(output);
        }
        let want_tilt = turning && awake && self.sensors.tilt.as_ref().is_some_and(|p| !p.as_os_str().is_empty());
        match (&self.sensors.tilt, want_tilt, self.sensors.tilt_stop.is_some()) {
            (Some(sensor), true, false) => {
                let stop = Arc::new(AtomicBool::new(false));
                let flag = stop.clone();
                let tx = self.sensors.turns.clone().expect("listened");
                if olo_system::tilt::watch(sensor.clone(), stop.clone(), move |up| tx.send((flag.clone(), up)).is_ok()).is_ok() {
                    self.sensors.tilt_stop = Some(stop);
                }
            }
            (_, false, true) => self.stop_tilt(),
            _ => {}
        }

        if !follows {
            self.sensors.chosen_unread = None;
        }
        let want_light = follows && self.power.lit() && self.sensors.lights.is_some();
        match (&self.sensors.light, want_light, self.sensors.light_stop.is_some()) {
            (Some(sensor), true, false) => {
                let stop = Arc::new(AtomicBool::new(false));
                let flag = stop.clone();
                let tx = self.sensors.lights.clone().expect("listened");
                if olo_system::light::watch(sensor.clone(), stop.clone(), move |lux| tx.send((flag.clone(), lux)).is_ok()).is_ok() {
                    self.sensors.light_stop = Some(stop);
                }
            }
            (_, false, true) => self.stop_light(),
            _ => {}
        }
    }

    fn stop_tilt(&mut self) {
        if let Some(stop) = self.sensors.tilt_stop.take() {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn stop_light(&mut self) {
        if let Some(stop) = self.sensors.light_stop.take() {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.sensors.lux = None;
        self.end_fade();
    }

    /// The accelerometer says another edge is up.
    fn turned(&mut self, up: olo_system::tilt::Up) {
        if self.sensors.tilt_stop.is_none() {
            return;
        }
        info!(?up, "the computer turned");
        self.sensors.turned = Some(up.rotation());
        if let Some(output) = self.sensor_panel() {
            self.turn_panel(&output);
        }
    }

    /// The built-in display given the rotation it's to have now (the
    /// accelerometer's in tablet mode, else the person's), and everything
    /// on it fitted again, as a rotation chosen in Preferences is.
    fn turn_panel(&mut self, output: &smithay::output::Output) {
        let before = self.space.output_geometry(output);
        self.apply_output_settings(output);
        // The lid can hide the panel while it is in portrait. Restore
        // the saved transform without mapping a hidden panel again.
        if let Some(frame) = before {
            self.backend_data.reset_buffers(output);
            self.space.map_output(output, frame.loc);
            self.refit_turned(output, before);
        }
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
            let frames =
                self.space.elements().filter(|w| !self.arranged(w)).filter_map(|w| self.space.element_geometry(w).filter(|r| on(*r)).map(|r| (w.clone(), r, w.meta().moves_by_hand.get()))).collect();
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
            // The slider may already have been saved on a previous tick.
            self.power.save_brightness_later();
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
        // Brightness keys can target a different display.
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
        self.sensors.chosen_unread = None;
        if crate::power::off_at(level) || !self.settings.display.auto_brightness_for(&key, &name).0 {
            return;
        }
        match self.sensors.lux {
            Some(lux) => self.keep_bias(&key, &name, level, lux),
            // (Before the first reading: that reading makes the bias.)
            None if self.sensors.lights.is_some() => self.sensors.chosen_unread = Some(level),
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

    #[cfg(feature = "udev")]
    #[test]
    fn a_dark_desktop_under_the_lid_ignores_both_sensors() {
        crate::test_panels::isolated("sensors::tests::a_dark_desktop_under_the_lid_ignores_both_sensors", || {
            let mut rig = crate::test_panels::Rig::start();
            let state = &mut rig.state;
            state.plug_display("DSI-2", false).unwrap();
            state.sensors.light = Some(std::env::temp_dir());
            state.sensors.tilt = Some(std::env::temp_dir());
            state.listen_to_sensors();
            state.tablet_mode(true);
            state.configure_output("DSI-1", olo_protocol::OutputConfig { auto_brightness: Some(true), ..Default::default() }).unwrap();
            let level = state.level_of(&rig.panels[0]);
            let normal = rig.panels[0].current_transform();
            state.lid_changed(true);
            // Reports already on their way when the panel went dark.
            state.turned(olo_system::tilt::Up::Left);
            state.lit(0.0);
            assert_eq!(rig.panels[0].current_transform(), normal);
            assert_eq!(state.level_of(&rig.panels[0]), level);
            assert!(state.sensors.lux.is_none());
            state.lid_changed(false);
            state.turned(olo_system::tilt::Up::Left);
            state.lit(0.0);
            assert_ne!(rig.panels[0].current_transform(), normal);
            assert_eq!(state.sensors.lux, Some(0.0));
            state.lid_changed(true);
        });
    }
}
