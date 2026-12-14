//! An ASUS laptop's own keyboard ("ASUSTeK Computer Inc. N-KEY Device",
//! hid-asus, USB 0b05): the keys of its top row that Olo would otherwise
//! not know. Read from a ProArt PX13 (HN7306WV) on 2026-12-11, each key
//! pressed with Fn:
//!
//! - F7, the display key, comes as Windows' own shortcut for it: Super,
//!   then P a millisecond later (.622257, .623274), and Super is held
//!   until Fn is let go (twelve seconds later there, every key between
//!   pressed with it). Olo makes it Preferences ▸ Display, as a ThinkPad's
//!   KEY_SWITCHVIDEOMODE, and lets Super go at once, where the person has
//!   turned that on (`KeyboardSettings::asus_display_key`, off to begin
//!   with): the same two keys are what a quick Super+P types, and nothing
//!   else tells them apart. Super to P took 0.8 to 1.0 ms in all 20 of
//!   the PX13's F7 presses and 2.0 ms or more in 22 chords pressed as fast
//!   as a person could (2, 4, 9, 11, 18 ms and up; 2026-12-15).
//! - F12, ASUS's own key, is KEY_PROG1: Preferences ▸ Power, where ASUS's
//!   own program has its power and fan settings.
//!
//! The emoji key (F8, KEY_EMOJI_PICKER) and the rest are any keyboard's
//! and are handled where those are (power.rs). F4, the keyboard's light,
//! sends nothing: the kernel changes the light itself, and Olo follows it
//! (`Backlight::watch_hw_changed`).
//!
//! Each keyboard's keys are tracked apart: the firmware's Super on one
//! keyboard and a P typed on another are never the display key, and a
//! keyboard that goes takes what it held with it.

use std::collections::{BTreeMap, BTreeSet};

/// ASUS's USB vendor id.
const ASUS: u32 = 0x0b05;
/// What hid-asus calls a laptop's own keyboard.
pub const N_KEY: &str = olo_protocol::keyboards::ASUS_LAPTOP;

const KEY_P: u32 = 25;
pub const KEY_LEFTMETA: u32 = 125;
pub const KEY_PROG1: u32 = 148;
/// The firmware's Super and its P come this far apart (0.8 to 1.0 ms in
/// 20 presses); a person's chord never did (2.0 ms at the quickest in
/// 22). Not the same instant: two events at one time, or P before Super,
/// are not the firmware's.
const DISPLAY_KEY_GAP_US: std::ops::RangeInclusive<u64> = 500..=1_500;

/// What a key of the row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Not the row's: as any key.
    Pass,
    /// Taken (a release of a key acted on).
    Swallow,
    /// The display key: Preferences ▸ Display, and `release` (the key
    /// the firmware's Super was passed on as: Super, or Alt where this
    /// keyboard's Alt and Super change places) let go of now, unless it
    /// is `None`: another keyboard holds that key too, and it stays down
    /// for that one.
    Display { release: Option<u32> },
    /// ASUS's own key.
    Control,
}

/// What one keyboard's row is doing.
#[derive(Debug, Default)]
struct Held {
    /// When Super went down, and the key it was passed on as, while it's
    /// down.
    super_down: Option<(u64, u32)>,
    /// The display key's P and Super, to be taken when they're let go.
    taken_p: bool,
    taken_super: bool,
    /// ASUS's own key, to be taken when it's let go.
    taken_prog1: bool,
}

/// The ASUS laptop keyboards there are (by libinput's id for each), and
/// what each one's row is doing.
#[derive(Debug, Default)]
pub struct Keyboards {
    held: BTreeMap<String, Held>,
    /// The Alt and Super keys (as the keyboards sent them) each keyboard
    /// is holding, while an ASUS laptop's keyboard is there to let go of
    /// one early.
    modifiers: BTreeMap<String, BTreeSet<u32>>,
}

/// Whether a device is an ASUS laptop's own keyboard.
pub fn is_asus_keyboard(name: &str, vendor: u32) -> bool {
    vendor == ASUS && name.contains(N_KEY)
}

impl Keyboards {
    pub fn add(&mut self, device: String, name: &str, vendor: u32) -> bool {
        is_asus_keyboard(name, vendor) && self.held.insert(device, Held::default()).is_none()
    }

    /// A keyboard gone: what it held goes with it.
    pub fn remove(&mut self, device: impl FnOnce() -> String) {
        if !self.held.is_empty() {
            let device = device();
            self.held.remove(&device);
            self.modifiers.remove(&device);
        }
    }

    /// An Alt or Super key of any keyboard going down or up, so that the
    /// display key's early release never lets go of one another keyboard
    /// is still holding (the seat has one Super, however many keyboards).
    pub fn note_modifier(&mut self, device: impl FnOnce() -> String, key: u32, pressed: bool) {
        if self.held.is_empty() || !matches!(key, 56 | 100 | 125 | 126) {
            return;
        }
        if pressed {
            self.modifiers.entry(device()).or_default().insert(key);
        } else if let Some(keys) = self.modifiers.get_mut(&device()) {
            keys.remove(&key);
        }
    }

    /// Whether a keyboard other than `device` holds what `sent` is (the
    /// key itself, or the one that changes places with it).
    fn held_elsewhere(&self, device: &str, sent: u32) -> bool {
        let swapped = crate::keymap::swap_alt_super(sent);
        self.modifiers.iter().any(|(other, keys)| other != device && (keys.contains(&sent) || keys.contains(&swapped)))
    }

    /// A key from `device` at `micros` (the kernel's time): what it is.
    /// `as_sent` gives the key Olo passes a key on as (Alt and Super
    /// swapped, where that keyboard's are); asked only for Super.
    /// `display_key` says whether the display key is Olo's: off, its
    /// Super and P are passed on as typed.
    pub fn route(&mut self, device: impl FnOnce() -> String, key: u32, pressed: bool, micros: u64, display_key: bool, as_sent: impl FnOnce(u32) -> u32) -> Route {
        if self.held.is_empty() {
            return Route::Pass;
        }
        let device = device();
        let Some(held) = self.held.get_mut(&device) else { return Route::Pass };
        match (key, pressed) {
            (KEY_LEFTMETA, true) => {
                held.super_down = Some((micros, as_sent(KEY_LEFTMETA)));
                Route::Pass
            }
            (KEY_LEFTMETA, false) => {
                held.super_down = None;
                if std::mem::take(&mut held.taken_super) { Route::Swallow } else { Route::Pass }
            }
            (KEY_P, true) => match held.super_down {
                Some((at, sent)) if display_key && micros.checked_sub(at).is_some_and(|gap| DISPLAY_KEY_GAP_US.contains(&gap)) => {
                    held.super_down = None;
                    held.taken_p = true;
                    held.taken_super = true;
                    let release = (!self.held_elsewhere(&device, sent)).then_some(sent);
                    Route::Display { release }
                }
                _ => Route::Pass,
            },
            (KEY_P, false) if std::mem::take(&mut held.taken_p) => Route::Swallow,
            (KEY_PROG1, true) => {
                held.taken_prog1 = true;
                Route::Control
            }
            (KEY_PROG1, false) if std::mem::take(&mut held.taken_prog1) => Route::Swallow,
            _ => Route::Pass,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_A: u32 = 30;
    const KEY_LEFTALT: u32 = 56;

    fn px13() -> Keyboards {
        let mut k = Keyboards::default();
        assert!(k.add("event5".into(), "ASUSTeK Computer Inc. N-KEY Device", 0x0b05));
        assert!(!k.add("event26".into(), "Keychron Q6 Max Keyboard", 0x3434));
        k
    }

    /// What reaches the seat from a run of keys: each passed on (as
    /// `as_sent` has it), the display key's release, and what's opened.
    fn typed(k: &mut Keyboards, keys: &[(&str, u32, bool, u64)], as_sent: impl Fn(u32) -> u32) -> (Vec<(u32, bool)>, Vec<&'static str>) {
        typed_with(k, keys, true, as_sent)
    }

    /// [`typed`], with the display key Olo's (`display_key`) or not.
    fn typed_with(k: &mut Keyboards, keys: &[(&str, u32, bool, u64)], display_key: bool, as_sent: impl Fn(u32) -> u32) -> (Vec<(u32, bool)>, Vec<&'static str>) {
        let (mut seat, mut opened) = (Vec::new(), Vec::new());
        for &(dev, key, pressed, t) in keys {
            match k.route(|| dev.to_owned(), key, pressed, t, display_key, &as_sent) {
                Route::Pass => seat.push((as_sent(key), pressed)),
                Route::Swallow => {}
                Route::Display { release } => {
                    seat.extend(release.map(|release| (release, false)));
                    opened.push("display");
                }
                Route::Control => opened.push("power"),
            }
        }
        (seat, opened)
    }

    /// The PX13's F7 as recorded: Super and P a millisecond apart, P let
    /// go, Super held twelve seconds (Fn held through F12). Preferences ▸
    /// Display opens, Super is let go at once, and its late release and
    /// P's are taken; a person's Super+P, or one across two keyboards,
    /// stays Super+P.
    #[test]
    fn the_display_key() {
        let mut k = px13();
        let same = |key| key;
        let (seat, opened) = typed(
            &mut k,
            &[
                ("event5", KEY_LEFTMETA, true, 246_622_257),
                ("event5", KEY_P, true, 246_623_274),
                ("event5", KEY_P, false, 246_827_254),
                ("event5", KEY_PROG1, true, 257_058_360),
                ("event5", KEY_PROG1, false, 257_256_353),
                ("event5", KEY_LEFTMETA, false, 258_553_380),
            ],
            same,
        );
        assert_eq!(seat, [(KEY_LEFTMETA, true), (KEY_LEFTMETA, false)]);
        assert_eq!(opened, ["display", "power"]);

        // A person's Super+P.
        let person = [("event5", KEY_LEFTMETA, true, 300_000_000), ("event5", KEY_P, true, 300_045_000), ("event5", KEY_P, false, 300_120_000), ("event5", KEY_LEFTMETA, false, 300_200_000)];
        assert_eq!(typed(&mut k, &person, same), (vec![(KEY_LEFTMETA, true), (KEY_P, true), (KEY_P, false), (KEY_LEFTMETA, false)], vec![]));

        // Super from the laptop's keyboard and P from another, however
        // quick; and another keyboard's PROG1.
        let (seat, opened) = typed(&mut k, &[("event5", KEY_LEFTMETA, true, 400_000_000), ("event26", KEY_P, true, 400_000_500), ("event26", KEY_PROG1, true, 400_100_000)], same);
        assert_eq!(seat, [(KEY_LEFTMETA, true), (KEY_P, true), (KEY_PROG1, true)]);
        assert!(opened.is_empty());
    }

    /// The display key is Olo's only where the person turned it on, and
    /// then only for the firmware's own gap (1.0 ms at most in 20 presses
    /// of the PX13's F7): the gaps of the quick chords recorded beside
    /// them (2, 4, 9 and 11 ms) are Super+P as typed, as is every F7
    /// while it is off.
    #[test]
    fn the_display_key_is_the_persons_to_turn_on_and_only_for_its_own_gap() {
        let chord = |gap_us: u64| [("event5", KEY_LEFTMETA, true, 5_000_000), ("event5", KEY_P, true, 5_000_000 + gap_us), ("event5", KEY_P, false, 5_150_000), ("event5", KEY_LEFTMETA, false, 5_200_000)];
        let typed_as_is = (vec![(KEY_LEFTMETA, true), (KEY_P, true), (KEY_P, false), (KEY_LEFTMETA, false)], vec![]);
        for gap in [800, 1_000] {
            assert_eq!(typed_with(&mut px13(), &chord(gap), false, |k| k), typed_as_is, "off: F7 ({gap} µs) is Super+P");
            assert_eq!(typed_with(&mut px13(), &chord(gap), true, |k| k).1, ["display"], "on: F7 ({gap} µs)");
        }
        for gap in [2_000, 4_000, 9_000, 11_000] {
            assert_eq!(typed_with(&mut px13(), &chord(gap), true, |k| k), typed_as_is, "on: a chord of {gap} µs is Super+P");
        }
        // Two events at one instant are not the firmware's; nor is a P
        // that comes before the Super (a clock that went back).
        for (super_at, p_at) in [(5_000_000, 5_000_000), (5_000_000, 4_999_000), (5_000_000, 5_000_400)] {
            let keys = [("event5", KEY_LEFTMETA, true, super_at), ("event5", KEY_P, true, p_at), ("event5", KEY_P, false, 5_150_000), ("event5", KEY_LEFTMETA, false, 5_200_000)];
            assert_eq!(typed_with(&mut px13(), &keys, true, |k| k), typed_as_is, "on: Super at {super_at}, P at {p_at}");
        }
    }

    /// With the laptop keyboard's Alt and Super swapped, the firmware's
    /// Super reaches the seat as Alt, so F7 lets go of Alt: typing after
    /// it is plain typing, no Alt held. A keyboard that goes mid-press
    /// leaves nothing behind for the one that comes back.
    #[test]
    fn typing_after_the_display_key_with_alt_and_super_swapped() {
        let mut k = px13();
        let swapped = |key| match key {
            KEY_LEFTMETA => KEY_LEFTALT,
            KEY_LEFTALT => KEY_LEFTMETA,
            key => key,
        };
        let (seat, opened) = typed(
            &mut k,
            &[
                ("event5", KEY_LEFTMETA, true, 10_000_000),
                ("event5", KEY_P, true, 10_001_000),
                ("event5", KEY_P, false, 10_200_000),
                ("event5", KEY_A, true, 10_400_000),
                ("event5", KEY_A, false, 10_450_000),
                ("event5", KEY_LEFTMETA, false, 12_000_000),
            ],
            swapped,
        );
        assert_eq!(opened, ["display"]);
        assert_eq!(seat, [(KEY_LEFTALT, true), (KEY_LEFTALT, false), (KEY_A, true), (KEY_A, false)], "Alt let go before the A, and nothing else held");

        // Gone with Super down, and back: a P soon after isn't F7.
        typed(&mut k, &[("event5", KEY_LEFTMETA, true, 20_000_000)], swapped);
        k.remove(|| "event5".into());
        assert!(k.add("event5".into(), "ASUSTeK Computer Inc. N-KEY Device", 0x0b05));
        assert_eq!(typed(&mut k, &[("event5", KEY_P, true, 20_001_000)], swapped).0, [(KEY_P, true)]);
    }

    /// The seat has one Super however many keyboards hold it: F7 on the
    /// laptop lets go of Super at once, but never one an external
    /// keyboard is still holding, in either order of the two, through the
    /// real keymap; and a keyboard unplugged mid-press stops holding.
    #[test]
    fn f7_never_lets_go_of_a_super_another_keyboard_holds() {
        use crate::keymap::{Focus, Keymap, Options, Out};
        use olo_protocol::shortcuts::CommandKey;
        use std::time::{Duration, Instant};
        const EXTERNAL: &str = "event26";
        struct Rig {
            keys: Keyboards,
            keymap: Keymap,
            down: BTreeSet<u32>,
            now: Instant,
        }
        impl Rig {
            fn new() -> Rig {
                Rig { keys: px13(), keymap: Keymap::default(), down: BTreeSet::new(), now: Instant::now() }
            }
            fn feed(&mut self, key: u32, pressed: bool) {
                self.now += Duration::from_millis(10);
                let opts = Options { command: CommandKey::Command, caps_lock_control: true, frame_tabs: false, palette_on_tap: false, hints: false, double_press: Duration::from_millis(400) };
                for out in self.keymap.feed(key, pressed, self.now, opts, Focus::Olo) {
                    if let Out::Key(k, down) = out {
                        if down { self.down.insert(k) } else { self.down.remove(&k) };
                    }
                }
            }
            /// A key as app_server's input handler takes it.
            fn key(&mut self, device: &str, key: u32, pressed: bool, micros: u64) -> bool {
                self.keys.note_modifier(|| device.to_owned(), key, pressed);
                match self.keys.route(|| device.to_owned(), key, pressed, micros, true, |k| k) {
                    Route::Pass => self.feed(key, pressed),
                    Route::Swallow | Route::Control => {}
                    Route::Display { release } => {
                        if let Some(release) = release {
                            self.feed(release, false);
                        }
                        return true;
                    }
                }
                false
            }
        }

        // The external keyboard's Super is down first, then F7.
        let mut r = Rig::new();
        r.key(EXTERNAL, KEY_LEFTMETA, true, 1_000_000);
        let held = r.down.clone();
        assert!(!held.is_empty(), "Super is held");
        r.key("event5", KEY_LEFTMETA, true, 2_000_000);
        assert!(r.key("event5", KEY_P, true, 2_001_000), "F7 opens Display");
        assert_eq!(r.down, held, "the external Super is still held");
        r.key("event5", KEY_P, false, 2_200_000);
        r.key("event5", KEY_LEFTMETA, false, 3_000_000);
        assert_eq!(r.down, held, "the firmware's late release changes nothing");
        r.key(EXTERNAL, KEY_LEFTMETA, false, 4_000_000);
        assert!(r.down.is_empty(), "and its own release lets go");

        // F7 first, then the external keyboard's Super, held across the
        // firmware's late release.
        let mut r = Rig::new();
        r.key("event5", KEY_LEFTMETA, true, 2_000_000);
        assert!(r.key("event5", KEY_P, true, 2_001_000));
        assert!(r.down.is_empty(), "F7 let go of its own Super");
        r.key(EXTERNAL, KEY_LEFTMETA, true, 2_500_000);
        let held = r.down.clone();
        assert!(!held.is_empty());
        r.key("event5", KEY_LEFTMETA, false, 3_000_000);
        assert_eq!(r.down, held, "the late release is taken, not the external Super");
        r.key(EXTERNAL, KEY_LEFTMETA, false, 4_000_000);
        assert!(r.down.is_empty());

        // The external keyboard is unplugged with Super down: F7 after
        // that is a plain F7 and lets go of its own.
        let mut r = Rig::new();
        r.key(EXTERNAL, KEY_LEFTMETA, true, 1_000_000);
        r.keys.remove(|| EXTERNAL.to_owned());
        r.keys.add("event5".into(), "ASUSTeK Computer Inc. N-KEY Device", 0x0b05);
        r.key("event5", KEY_LEFTMETA, true, 2_000_000);
        assert!(r.key("event5", KEY_P, true, 2_001_000));
        assert_eq!(r.keys.modifiers.keys().collect::<Vec<_>>(), ["event5"], "only the laptop's keyboard still holds anything");
    }
}
