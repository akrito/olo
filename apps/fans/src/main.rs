//! olo-fans: the fans of a ThinkPad run ahead of the heat, so the
//! computer isn't slowed down for it. The firmware's own curve (`auto`)
//! waits for the processor to be hot before the fans speed up, and they
//! fall behind: the board's own sensors pass the temperature at which the
//! firmware throttles the processor (their zones' passive trip, 65 °C on
//! a P1) and it is slowed until they cool. This raises the fans earlier,
//! by three things: how near each sensor is to where it would be
//! throttled, how fast it is rising (looking a few seconds ahead), and
//! how much power the processor is drawing (heat that hasn't reached a
//! sensor yet).
//!
//! It runs as root (systemd's `olo-fans.service`), as the fans are
//! root's to set: `/proc/acpi/ibm/fan` of thinkpad_acpi, loaded with
//! `fan_control=1`. `/etc/olo/fans` holds the profile, one word:
//!
//! - `auto`: the firmware's own curve. Nothing is read or written:
//!   asleep until the file changes.
//! - `cool-1`, `cool-2`, `cool-3` (Cool, Cooler, Coolest; Ben,
//!   2026-11-18: "default is Auto, but then have Cool, Very Cool,
//!   Coolest … +10% … +20% … +30%"; "maybe we use
//!   Auto/Cool/Cooler/Coolest"): the firmware's curve while everything
//!   is cool, the fans raised early as anything warms, up to full
//!   speed; each a step earlier than the one before, a step a tenth of
//!   a sensor's room between a warm idle and its limit ([`span`]), and
//!   the processor's power asking sooner ([`level_for_power`]).
//!   `cool`, the one profile there was before, is `cool-2`: its curve
//!   is the same.
//!
//! Every sensor the computer has is watched (`sensors`): each core and
//! the package (coretemp), the firmware's own (thinkpad: CPU, the
//! discrete GPU, the board's), every thermal zone with a trip point (the
//! board's SEN zones, whose passive trip is the throttling), the SSD and
//! the memory. Each has where the fans start for it and where they are
//! at full speed (`Sensor::span`), set from its own limit; the worst one
//! sets the level.
//!
//! Safe by the firmware's own watchdog: while it holds a level it says
//! so every few seconds, and if it stops (killed, hung) the firmware
//! takes the fans back to `auto` within [`WATCHDOG`] seconds. Ending, it
//! hands them back itself.
//!
//! It never ends for something it can't do. Where the driver doesn't
//! take levels (loaded without `fan_control=1`: every write is refused,
//! "Invalid argument"), the fans stay the firmware's, it says so, and it
//! puts the file that turns levels on where the driver's next loading
//! reads it (`/etc/modprobe.d/olo-fans.conf`), so the computer's next
//! start has them; it looks again once a minute, for a driver loaded
//! again by hand. A level the fans didn't take is said and tried again
//! half a minute later. (Ben's P1, 2026-11-12: levels had been turned on
//! by loading the driver again by hand, which a restart undid. The
//! service ended at its first write, twice, came up a third time into a
//! cool moment, and sat there, running and useless, its status never
//! written: Activity Monitor said it wasn't running.)
//!
//! On supported ASUS laptops, the firmware controls fan speed using
//! eight points per fan for each power mode. Cool, Cooler and Coolest
//! ask the driver for the current mode's curves and raise fan speed
//! earlier. The service then waits for a profile change, a power mode
//! change or a wake. On Auto and at shutdown it only tries to restore
//! curves Olo set. A reset can affect both fans, so [`olo_system::fans::Keeper`]
//! defers it when another program controls either fan or a read fails.
//!
//! `olo-fans --status` prints what it reads and would do, changing
//! nothing (as anyone). `/run/olo-fans/status` says what the service is
//! doing, a line of `key=value`: there from its start to its end,
//! written again when the level or the profile changes.

use std::{
    fs::File,
    io::{Read as _, Seek as _, Write as _},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const FAN: &str = "/proc/acpi/ibm/fan";
const PROFILE: &str = "/etc/olo/fans";
const STATUS: &str = "/run/olo-fans/status";
/// Whether thinkpad_acpi takes levels (`Y`): its `fan_control`, set as
/// it's loaded and not after.
const CONTROL: &str = "/sys/module/thinkpad_acpi/parameters/fan_control";
/// What tells it to, at its next loading (olo_system::fans::CONF and
/// Olo Doctor's helper write the same).
const MODPROBE: &str = "/etc/modprobe.d/olo-fans.conf";
const CONF: &str = "# Olo's fan profile (Preferences > Power): the fans' level may be set.\noptions thinkpad_acpi fan_control=1\n";
/// How long after a level the fans didn't take before another is tried.
const AGAIN: Duration = Duration::from_secs(30);
/// How often a driver that doesn't take levels is looked at again.
const LOOK_AGAIN: Duration = Duration::from_secs(60);
/// Seconds without a word from us after which the firmware takes the
/// fans back.
const WATCHDOG: u32 = 30;
/// How often a held level is said again (the watchdog's food).
const KEEP: Duration = Duration::from_secs(8);
/// A level is held this long before the fans come down a step, and
/// twice as long when they came up again soon after last coming down
/// (hunting between two levels under a steady load: heard as the fans
/// never settling; 286 changes in an hour of builds, at 15 seconds and
/// 3 degrees).
const HOLD: Duration = Duration::from_secs(30);
/// Coming up within this of coming down is hunting.
const SOON: Duration = Duration::from_secs(90);
/// Coming down needs this much room under what brought them up (°C).
const HYSTERESIS: f32 = 6.0;
/// How far ahead a rising temperature is looked (seconds), and the most
/// that adds (°C).
const AHEAD: f32 = 5.0;
const AHEAD_MOST: f32 = 12.0;
/// How often each sensor is read. Reading isn't free: a core's wakes
/// that core if it sleeps, the board's are asked of the embedded
/// controller, the SSD's over NVMe. The package (which is the hottest
/// core, as the processor says it) and the GPU every time round; the
/// cores one by one and the board, which warm slowly, every few
/// seconds; the parts seldom.
const OFTEN: Duration = Duration::from_secs(1);
const SOMETIMES: Duration = Duration::from_secs(3);
const SELDOM: Duration = Duration::from_secs(8);
/// The most looking ahead adds for the processor's own sensors, which
/// jump by ten degrees in a second of work and fall back as fast: its
/// power says what's coming better (`level_for_power`).
const AHEAD_MOST_CPU: f32 = 4.0;

/// A fan level: 0 is the firmware's own (`auto`), 1 to 7 its steps, 8
/// full speed.
type Level = u8;
const AUTO: Level = 0;
const FULL: Level = 8;
/// The lowest step worth setting by hand (below it `auto` does as well).
const FIRST: Level = 3;

fn level_word(l: Level) -> String {
    match l {
        AUTO => "auto".into(),
        FULL => "full-speed".into(),
        n => n.to_string(),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Profile {
    Auto,
    /// Olo's own curve, at a strength: 1 Cool, 2 Cooler, 3 Coolest.
    Cool(u8),
}

/// The profile `word` names (`/etc/olo/fans`'s one word).
fn profile_of(word: &str) -> Profile {
    match word.trim() {
        "cool-1" => Profile::Cool(1),
        // ("cool": the one there was before these three; its curve.)
        "cool" | "cool-2" => Profile::Cool(2),
        "cool-3" => Profile::Cool(3),
        _ => Profile::Auto,
    }
}

fn profile() -> Profile {
    profile_of(&std::fs::read_to_string(PROFILE).unwrap_or_default())
}

/// What kind of thing a sensor is on, which says where the fans start
/// and are at full speed for it.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// The processor (its package, a core, the firmware's reading of
    /// it): hot fast, cool fast, throttled at its limit (100 °C).
    Cpu,
    /// The discrete GPU as the firmware reads it.
    Gpu,
    /// A zone whose passive trip throttles the processor (the board's
    /// sensors): slow to warm and slow to cool, so cooled early.
    Board,
    /// Something with a limit of its own (the SSD, the memory).
    Part,
}

struct Sensor {
    name: String,
    kind: Kind,
    /// Where it is throttled or in trouble (°C).
    limit: f32,
    file: File,
    every: Duration,
    /// What it last read, and when it's next read.
    reading: Option<f32>,
    due: Instant,
    /// The last reading and when, and how fast it was rising (°C/s,
    /// smoothed).
    last: Option<(f32, Instant)>,
    rise: f32,
}

impl Sensor {
    /// Where the fans start for it and where they're at full speed (°C),
    /// at `strength`.
    fn span(&self, strength: u8) -> (f32, f32) {
        span(self.kind, self.limit, strength)
    }

    /// Its temperature now (None: not there now, or nonsense), its rise
    /// brought up to date.
    fn read(&mut self, now: Instant) -> Option<f32> {
        self.due = now + self.every - Duration::from_millis(100);
        self.reading = None;
        let t = read_number(&mut self.file)? / 1000.0;
        if !(5.0..=130.0).contains(&t) {
            return None;
        }
        self.reading = Some(t);
        if let Some((before, at)) = self.last {
            let dt = now.duration_since(at).as_secs_f32();
            if dt > 0.2 {
                let rise = (t - before) / dt;
                self.rise = self.rise * 0.5 + rise * 0.5;
                self.last = Some((t, now));
            }
        } else {
            self.last = Some((t, now));
        }
        Some(t)
    }
}

/// A warm idle (°C): where a sensor's room up to its limit is counted
/// from, for the steps between the strengths.
const IDLE: f32 = 40.0;

/// Where the fans start for a sensor of `kind` whose limit is `limit`,
/// and where they're at full speed, at `strength` (1 Cool, 2 Cooler,
/// 3 Coolest). Cooler's is the curve there was before the three; Cool's
/// is a tenth of the sensor's room (from a warm idle to its limit)
/// later, Coolest's a tenth earlier. Full speed always comes before the
/// limit, whichever.
fn span(kind: Kind, limit: f32, strength: u8) -> (f32, f32) {
    let (start, full, before) = match kind {
        Kind::Cpu => (limit - 45.0, limit - 10.0, 5.0),
        Kind::Gpu => (limit - 32.0, limit - 6.0, 4.0),
        Kind::Board => (limit - 15.0, limit - 4.0, 2.0),
        Kind::Part => (limit - 30.0, limit - 8.0, 4.0),
    };
    let step = 0.10 * (limit - IDLE).max(10.0);
    let later = (2.0 - strength.clamp(1, 3) as f32) * step;
    (start + later, (full + later).min(limit - before))
}

/// The level a temperature asks for, between where the fans start for
/// its sensor and where they're at full speed.
fn level_for(t: f32, (start, full): (f32, f32)) -> Level {
    if t < start {
        return AUTO;
    }
    let f = (t - start) / (full - start).max(1.0);
    let steps = (FULL - FIRST) as f32;
    (FIRST as f32 + (f * steps).floor()).min(FULL as f32) as Level
}

/// The level the processor's power asks for by itself (watts, smoothed):
/// heat on its way that no sensor shows yet. At `strength`: Cooler's
/// are the watts there were before the three; Cool asks at 15% more of
/// them, Coolest at 15% fewer.
fn level_for_power(watts: f32, strength: u8) -> Level {
    let w = watts / [1.15, 1.0, 0.85][(strength.clamp(1, 3) - 1) as usize];
    match w {
        w if w >= 80.0 => 7,
        w if w >= 60.0 => 6,
        w if w >= 45.0 => 5,
        w if w >= 30.0 => 4,
        _ => AUTO,
    }
}

fn read_number(f: &mut File) -> Option<f32> {
    let mut buf = [0u8; 32];
    f.seek(std::io::SeekFrom::Start(0)).ok()?;
    let n = f.read(&mut buf).ok()?;
    std::str::from_utf8(&buf[..n]).ok()?.trim().parse().ok()
}

fn read_trim(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_owned())
}

fn millis(p: &Path) -> Option<f32> {
    read_trim(p)?.parse::<f32>().ok().map(|v| v / 1000.0)
}

fn entries(dir: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.sort();
    v
}

/// Every sensor worth watching, each with its limit.
fn sensors() -> Vec<Sensor> {
    let mut out = Vec::new();
    let now = Instant::now();
    let mut add = |name: String, kind: Kind, limit: f32, path: PathBuf, every: Duration| {
        if let Ok(file) = File::open(&path) {
            out.push(Sensor { name, kind, limit, file, every, reading: None, due: now, last: None, rise: 0.0 });
        }
    };
    for h in entries("/sys/class/hwmon") {
        let Some(chip) = read_trim(&h.join("name")) else { continue };
        for input in entries(h.to_str().unwrap_or_default()) {
            let Some(base) = input.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix("_input")).filter(|n| n.starts_with("temp")) else { continue };
            let label = read_trim(&h.join(format!("{base}_label"))).unwrap_or_default();
            let crit = millis(&h.join(format!("{base}_crit"))).filter(|c| (40.0..=125.0).contains(c));
            let name = if label.is_empty() { format!("{chip} {base}") } else { format!("{chip} {label}") };
            match (chip.as_str(), label.as_str()) {
                ("coretemp", l) => add(name, Kind::Cpu, crit.unwrap_or(100.0), input, if l.starts_with("Package") { OFTEN } else { SOMETIMES }),
                ("thinkpad", "GPU") => add(name, Kind::Gpu, 87.0, input, OFTEN),
                // (Its CPU is the package again, asked of the embedded
                // controller; the board's own are the SEN zones, taken
                // below with their trips.)
                ("thinkpad", _) => {}
                // (Its limit is a zone's, below.)
                ("acpitz", _) => {}
                // Whatever else says where it is in trouble: the SSD, the
                // memory, a GPU with a driver that says.
                (chip, _) => {
                    if let Some(crit) = crit {
                        let gpu = matches!(chip, "amdgpu" | "nouveau" | "nvidia" | "xe" | "i915");
                        add(name, if gpu { Kind::Gpu } else { Kind::Part }, crit, input, if gpu { OFTEN } else { SELDOM });
                    }
                }
            }
        }
    }
    for z in entries("/sys/class/thermal") {
        if !z.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("thermal_zone")) {
            continue;
        }
        let Some(kind_name) = read_trim(&z.join("type")) else { continue };
        // The lowest trip of each kind (°C, real ones only).
        let (mut passive, mut hot) = (None::<f32>, None::<f32>);
        for i in 0..16 {
            let (Some(kind), Some(t)) = (read_trim(&z.join(format!("trip_point_{i}_type"))), millis(&z.join(format!("trip_point_{i}_temp")))) else { break };
            if !(40.0..=125.0).contains(&t) {
                continue;
            }
            let slot = if kind == "passive" { &mut passive } else { &mut hot };
            *slot = Some(slot.map_or(t, |s: f32| s.min(t)));
        }
        let name = format!("zone {kind_name}");
        // (The processor's own zones are its package again, read above.)
        if kind_name.starts_with("TCPU") || kind_name == "x86_pkg_temp" || kind_name == "acpitz" {
            continue;
        }
        match (passive, hot) {
            (Some(p), _) => add(name, Kind::Board, p, z.join("temp"), SOMETIMES),
            (None, Some(h)) => add(name, Kind::Part, h, z.join("temp"), SOMETIMES),
            (None, None) => {}
        }
    }
    out
}

/// The processor's power, from its energy counter (RAPL's package).
struct Power {
    file: Option<File>,
    last: Option<(f64, Instant)>,
    watts: f32,
}

impl Power {
    fn new() -> Power {
        let file = entries("/sys/class/powercap").into_iter().find(|p| read_trim(&p.join("name")).is_some_and(|n| n.starts_with("package"))).and_then(|p| File::open(p.join("energy_uj")).ok());
        Power { file, last: None, watts: 0.0 }
    }

    fn read(&mut self, now: Instant) -> f32 {
        let Some(f) = self.file.as_mut() else { return 0.0 };
        let mut s = String::new();
        if f.seek(std::io::SeekFrom::Start(0)).is_err() || f.read_to_string(&mut s).is_err() {
            return self.watts;
        }
        let Ok(uj) = s.trim().parse::<f64>() else { return self.watts };
        if let Some((before, at)) = self.last {
            let dt = now.duration_since(at).as_secs_f64();
            // (The counter wraps: that sample is skipped.)
            if dt > 0.2 && uj >= before {
                let w = ((uj - before) / 1e6 / dt) as f32;
                self.watts = self.watts * 0.65 + w * 0.35;
            }
        }
        self.last = Some((uj, now));
        self.watts
    }
}

/// What everything read asks of the fans: the level, and what asked for
/// it. `margin` is taken off every temperature's room (coming down
/// needs more room than going up).
fn wanted(sensors: &[Sensor], watts: f32, margin: f32, strength: u8) -> (Level, String) {
    let mut best = (level_for_power(watts + margin * 3.0, strength), format!("{watts:.0} W"));
    for s in sensors {
        let Some(t) = s.reading else { continue };
        let ahead = (s.rise * AHEAD).clamp(0.0, if s.kind == Kind::Cpu { AHEAD_MOST_CPU } else { AHEAD_MOST });
        let l = level_for(t + ahead + margin, s.span(strength));
        if l > best.0 {
            best = (l, format!("{} {t:.0}°{}", s.name, if ahead >= 1.0 { format!(" (+{ahead:.0} rising)") } else { String::new() }));
        }
    }
    best
}

/// Escalate only on sustained heat. Give background work the first chance
/// to yield, and use hysteresis before releasing the package ceiling.
#[derive(Default)]
struct Heat {
    close_since: Option<Instant>,
    cool_since: Option<Instant>,
    level: u8,
}

impl Heat {
    fn update(&mut self, margin: f32, now: Instant) -> u8 {
        if margin <= 5.0 {
            let since = *self.close_since.get_or_insert(now);
            self.cool_since = None;
            self.level = self.level.max(if now.duration_since(since) >= Duration::from_secs(8) { 2 } else { 1 });
        } else {
            self.close_since = None;
            if margin <= 8.0 {
                self.level = self.level.max(1);
                self.cool_since = None;
            } else if margin >= 12.0 {
                let since = *self.cool_since.get_or_insert(now);
                if now.duration_since(since) >= Duration::from_secs(15) {
                    self.level = 0;
                }
            } else {
                self.cool_since = None;
            }
        }
        self.level
    }
}

const PRESSURE: &str = "/run/olo-fans/pressure";

fn report_heat(level: u8) {
    let part = "/run/olo-fans/pressure.new";
    let word = match level {
        1 => "background",
        2 => "hot",
        _ => "normal",
    };
    if let Err(e) = std::fs::write(part, word).and_then(|()| std::fs::rename(part, PRESSURE)) {
        eprintln!("couldn't publish thermal headroom: {e}");
    }
}

/// The fans, as they were last set.
struct Fans {
    /// thinkpad_acpi's fan file, and where what's being done is said.
    file: PathBuf,
    status: PathBuf,
    instance: String,
    level: Level,
    /// When the level last changed, and was last said.
    changed: Instant,
    said: Instant,
    /// When they last came down a step, and whether they came up again
    /// soon after (held longer, then).
    came_down: Option<Instant>,
    hunting: bool,
    /// When they last didn't take a level, and what was said of it (said
    /// once, not every time it's tried).
    refused: Option<Instant>,
    complaint: String,
}

impl Fans {
    fn new(file: &Path, status: &Path, instance: &str, now: Instant) -> Fans {
        Fans {
            file: file.to_owned(),
            status: status.to_owned(),
            instance: instance.to_owned(),
            level: AUTO,
            changed: now,
            said: now,
            came_down: None,
            hunting: false,
            refused: None,
            complaint: String::new(),
        }
    }

    fn say(&self, command: &str) -> std::io::Result<()> {
        std::fs::OpenOptions::new().write(true).open(&self.file)?.write_all(command.as_bytes())
    }

    /// What the service is doing, for whoever asks (Activity Monitor,
    /// Preferences): the level held and why.
    fn note(&self, why: &str) {
        let _ = std::fs::write(&self.status, format!("level={} why={why}\n{}\n", level_word(self.level), self.instance));
    }

    fn set(&mut self, level: Level, why: &str, now: Instant) -> std::io::Result<()> {
        if level != AUTO && self.level == AUTO {
            self.say(&format!("watchdog {WATCHDOG}"))?;
        }
        self.say(&format!("level {}", level_word(level)))?;
        if level == AUTO {
            self.say("watchdog 0")?;
        }
        if level != self.level {
            if level < self.level {
                self.came_down = Some(now);
            } else {
                self.hunting = self.came_down.is_some_and(|at| now.duration_since(at) < SOON);
            }
            eprintln!("olo-fans: {} → {} ({why})", level_word(self.level), level_word(level));
            self.level = level;
            self.changed = now;
            self.note(why);
        }
        self.said = now;
        self.refused = None;
        self.complaint.clear();
        Ok(())
    }

    /// The fans didn't take a level (`e`): they're the firmware's (handed
    /// back if they can be; its watchdog takes them within [`WATCHDOG`]
    /// seconds if not), which is said, once for each thing that went
    /// wrong, and the service goes on: tried again [`AGAIN`] later.
    fn refuse(&mut self, wanted: Level, e: &std::io::Error, now: Instant) {
        let _ = self.say("level auto");
        let _ = self.say("watchdog 0");
        self.level = AUTO;
        self.changed = now;
        self.refused = Some(now);
        let complaint = format!("the fans didn't take level {}: {e}", level_word(wanted));
        if complaint != self.complaint {
            eprintln!("olo-fans: {complaint}; they're the firmware's, and tried again every {} s", AGAIN.as_secs());
            self.note(&complaint);
            self.complaint = complaint;
        }
    }
}

/// Whether the driver takes levels at all (`control`: its `fan_control`).
fn takes_levels(control: &Path) -> bool {
    read_trim(control).is_some_and(|v| v == "Y" || v == "1")
}

/// Has the driver told to take levels at its next loading (the
/// computer's next start): `conf` written where it isn't as it should
/// be. True if it was written now.
fn keep_levels(conf: &Path) -> std::io::Result<bool> {
    if std::fs::read_to_string(conf).ok().as_deref() == Some(CONF) {
        return Ok(false);
    }
    if let Some(dir) = conf.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // (Whole or not at all: modprobe reads every file there.)
    let tmp = conf.with_extension("conf.olo-new");
    std::fs::write(&tmp, CONF)?;
    std::fs::rename(&tmp, conf)?;
    Ok(true)
}

/// Waits up to `wait` (None: for good): true if the profile's file may
/// have changed, None if the service is to end.
fn wait_for(inotify: i32, signals: i32, wait: Option<Duration>) -> Option<bool> {
    let mut fds = [libc::pollfd { fd: inotify, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: signals, events: libc::POLLIN, revents: 0 }];
    let ms = wait.map_or(-1, |d| d.as_millis() as i32);
    // SAFETY: poll and read on our own descriptors, into our own buffers.
    unsafe {
        let n = libc::poll(fds.as_mut_ptr(), 2, ms);
        if n <= 0 {
            return Some(false);
        }
        if fds[1].revents != 0 {
            return None;
        }
        let mut buf = [0u8; 4096];
        while libc::read(inotify, buf.as_mut_ptr().cast(), buf.len()) > 0 {}
    }
    Some(true)
}

fn status() {
    if !Path::new(FAN).exists()
        && let Some(dir) = olo_system::fans::Places::system().curves()
    {
        use olo_system::fans::{curve_fans, earlier, read_curve};
        println!("profile: {:?} ({PROFILE})", profile());
        println!("power mode: {}", read_trim(&olo_system::fans::Places::system().platform_profile()).unwrap_or_default());
        if let Some(said) = read_trim(Path::new(STATUS)) {
            println!("the service: {said}");
        }
        let show = |c: &olo_system::fans::Curve| c.iter().map(|(t, pwm)| format!("{t}°:{}%", (u32::from(*pwm) * 100 + 127) / 255)).collect::<Vec<_>>().join(" ");
        for fan in curve_fans(&dir) {
            let enabled = read_trim(&dir.join(format!("pwm{fan}_enable")));
            let Some(now) = read_curve(&dir, fan) else { continue };
            let kind = match enabled.as_deref() {
                Some("1") => "custom curve",
                Some("2") => "firmware control",
                _ => "unknown control",
            };
            println!("fan {fan}, {kind}: {}", show(&now));
            if enabled.as_deref() == Some("2") && olo_system::fans::valid(&now) {
                for (s, name) in [(1, "Cool"), (2, "Cooler"), (3, "Coolest")] {
                    println!("  {name} would give: {}", show(&earlier(&now, s)));
                }
            }
        }
        return;
    }
    let mut list = sensors();
    let now = Instant::now();
    let mut power = Power::new();
    power.read(now);
    for s in &mut list {
        s.read(now);
    }
    std::thread::sleep(Duration::from_secs(1));
    let now = Instant::now();
    let watts = power.read(now);
    for s in &mut list {
        s.read(now);
    }
    let chosen = profile();
    // (What's shown is for the profile chosen; with the firmware's own,
    // for Cooler, the middle one.)
    let strength = match chosen {
        Profile::Cool(s) => s,
        Profile::Auto => 2,
    };
    println!("profile: {chosen:?} ({PROFILE})");
    println!("fans: {}", std::fs::read_to_string(FAN).unwrap_or_default().lines().take(3).map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(", "));
    if let Some(said) = read_trim(Path::new(STATUS)) {
        println!("the service: {said}");
    }
    println!("processor: {}", if power.file.is_some() { format!("{watts:.0} W") } else { "power not readable (root's)".into() });
    for s in &list {
        let (start, full) = s.span(strength);
        match s.reading {
            Some(t) => {
                println!(
                    "  {:<28} {t:5.1}°  fans from {start:.0}°, full at {full:.0}° (limit {:.0}°), read every {} s: {}",
                    s.name,
                    s.limit,
                    s.every.as_secs(),
                    level_word(level_for(t, s.span(strength)))
                )
            }
            None => println!("  {:<28} not read", s.name),
        }
    }
    for (s, name) in [(1, "Cool"), (2, "Cooler"), (3, "Coolest")] {
        let (level, why) = wanted(&list, watts, 0.0, s);
        println!("{name} would set: {} ({why})", level_word(level));
    }
}

/// The profile's folder watched (inotify) and the signals that end the
/// service (signalfd).
fn watchers() -> (i32, i32) {
    // SAFETY: plain calls with valid arguments; the descriptors are ours.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, s);
        }
        libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        let signals = libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
        let inotify = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
        let _ = std::fs::create_dir_all("/etc/olo");
        let dir = std::ffi::CString::new("/etc/olo").unwrap();
        libc::inotify_add_watch(inotify, dir.as_ptr(), libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_DELETE | libc::IN_CREATE);
        (inotify, signals)
    }
}

/// How long the service waits before trying a fan that failed again,
/// each time: then it waits for the profile, the power mode or a wake
/// from sleep to ask again.
const TRY_AGAIN: [Duration; 3] = [AGAIN, Duration::from_secs(120), Duration::from_secs(480)];

/// Only a new request or a wake starts a new series of attempts.
/// An unrelated change under /etc/olo must leave the deadline alone.
#[derive(Default)]
struct Attempts {
    request: Option<(Profile, String)>,
    due: Option<Instant>,
    tries: usize,
}

impl Attempts {
    fn ready(&mut self, profile: Profile, mode: &str, now: Instant) -> bool {
        if !self.request.as_ref().is_some_and(|(p, m)| *p == profile && m == mode) {
            self.request = Some((profile, mode.into()));
            self.tries = 0;
        } else if self.due.is_none_or(|when| when > now) {
            return false;
        }
        self.due = None;
        true
    }

    fn retry(&mut self, now: Instant) {
        self.due = TRY_AGAIN.get(self.tries).map(|delay| now + *delay);
        self.tries += 1;
    }
}

/// The firmware follows the curve between changes. Only a failed
/// change needs a timer, and retries stop after the last delay.
fn curves(dir: &Path, instance: &str) {
    use olo_system::fans::{AsusWmi, CurveFault, Keeper};
    let (inotify, signals) = watchers();
    let _ = std::fs::create_dir_all("/run/olo-fans");
    let places = olo_system::fans::Places::system();
    let mode_file = places.platform_profile();
    // SAFETY: an eventfd of ours.
    let woke = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if let Err(e) = olo_system::power::watch_wake(move || {
        let one = 1u64;
        // SAFETY: eight bytes of ours to an eventfd of ours.
        unsafe { libc::write(woke, (&one as *const u64).cast(), 8) };
    }) {
        eprintln!("olo-fans: not told of wakes from sleep ({e}): a curve lost in sleep comes back with the next change of mode");
    }
    let mode = std::fs::File::open(&mode_file).ok();
    eprintln!("olo-fans: an ASUS laptop's fan curves ({}), fans {:?}", dir.display(), olo_system::fans::curve_fans(dir));
    let status = Path::new(STATUS);
    let say = |level: &str, why: &str| {
        let _ = std::fs::write(status, format!("level={level} why={why}\n{instance}\n"));
    };
    let mut firmware = AsusWmi(dir.to_owned());
    let mut keeper = Keeper::marked(places.marker());
    let mut attempts = Attempts::default();
    let mut faulted = false;
    loop {
        let p = profile();
        let now_mode = read_trim(&mode_file).unwrap_or_default();
        if attempts.ready(p, &now_mode, Instant::now()) {
            let strength = match p {
                Profile::Cool(s) => Some(s),
                Profile::Auto => None,
            };
            let result = keeper.follow(&mut firmware, strength);
            faulted = result.is_err();
            match result {
                Ok(given) if strength.is_some() => {
                    let why = given.iter().map(|(fan, c)| format!("fan {fan} {}% by {}°", (u32::from(c[7].1) * 100 + 127) / 255, c[7].0)).collect::<Vec<_>>().join(", ");
                    eprintln!("olo-fans: profile {p:?} in {now_mode}: {why}");
                    say("curve", &why);
                }
                Ok(_) => say("auto", ""),
                Err(fault) => {
                    // Only report firmware control after a confirmed rollback
                    // or when the driver lacks support for custom curves.
                    let level = match fault {
                        CurveFault::Failed(_) | CurveFault::Kernel => "auto",
                        _ => olo_system::fans::STUCK,
                    };
                    eprintln!("olo-fans: profile {p:?} in {now_mode}: {level} ({fault:?})");
                    say(level, &fault.word());
                    // (A fan that failed may take it later, tried a few
                    // times further apart; another program's curves and
                    // an old kernel stay as they are.)
                    if !matches!(fault, CurveFault::Others | CurveFault::Kernel) {
                        attempts.retry(Instant::now());
                    }
                }
            }
        }
        // Asleep until the profile's file, the mode (sysfs_notify:
        // POLLPRI), a wake from sleep or a signal.
        let mut fds = [
            libc::pollfd { fd: inotify, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: signals, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: woke, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: mode.as_ref().map_or(-1, std::os::fd::AsRawFd::as_raw_fd), events: libc::POLLPRI | libc::POLLERR, revents: 0 },
        ];
        // SAFETY: poll and read on our own descriptors, into our own buffers.
        unsafe {
            let n = libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, attempts.due.map_or(-1, |when| when.saturating_duration_since(Instant::now()).as_millis() as i32 + 1));
            if n > 0 && fds[1].revents != 0 {
                break;
            }
            let mut buf = [0u8; 4096];
            while libc::read(inotify, buf.as_mut_ptr().cast(), buf.len()) > 0 {}
            if fds[2].revents != 0 {
                libc::read(woke, buf.as_mut_ptr().cast(), 8);
                // (The firmware may have lost Olo's curve in sleep, or
                // take now what it refused.)
                if keeper.ours() || faulted {
                    attempts = Attempts::default();
                }
            }
            if fds[3].revents != 0
                && let Some(f) = &mode
            {
                // (Read to the end, so the next change wakes it again.)
                let _ = std::os::unix::fs::FileExt::read_at(f, &mut buf, 0);
            }
        }
    }
    if keeper.ours() {
        match keeper.follow(&mut firmware, None) {
            Ok(_) => eprintln!("olo-fans: ending; the fans follow the firmware's own curves again"),
            // (The marker stays: started again, the service gives them
            // back once the firmware takes them.)
            Err(fault) => eprintln!("olo-fans: could not confirm fan recovery ({fault:?})"),
        }
    }
    let _ = std::fs::remove_file(STATUS);
}

/// The service's process id in `/run/olo-fans/pid`, removed as it ends
/// (`olo_system::fans::Places::pid`).
struct Pid {
    path: PathBuf,
    id: String,
}

impl Pid {
    fn write() -> std::io::Result<Pid> {
        let places = olo_system::fans::Places::system();
        std::fs::create_dir_all(places.running())?;
        let path = places.pid();
        let id = olo_system::fans::instance(Path::new("/proc/self"), std::process::id()).ok_or_else(|| std::io::Error::other("cannot read this process’s start time"))?;
        std::fs::write(&path, format!("{id}\n"))?;
        Ok(Pid { path, id })
    }
}

impl Drop for Pid {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn main() -> std::process::ExitCode {
    olo_crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--status") {
        status();
        return std::process::ExitCode::SUCCESS;
    }
    if !args.is_empty() {
        println!("usage: olo-fans [--status]\n  (none)    run the service (root; systemd's olo-fans.service)\n  --status  what it reads and would do, changing nothing");
        return std::process::ExitCode::SUCCESS;
    }
    // (While this runs: Preferences, Activity and Olo Doctor tell a
    // running service from a stopped one by it, the folder being kept.)
    let pid = match Pid::write() {
        Ok(pid) => pid,
        Err(e) => {
            eprintln!("olo-fans: cannot record the service process ({e})");
            return std::process::ExitCode::FAILURE;
        }
    };
    if !Path::new(FAN).exists() {
        if let Some(dir) = olo_system::fans::Places::system().curves() {
            curves(&dir, &pid.id);
            return std::process::ExitCode::SUCCESS;
        }
        eprintln!("olo-fans: no {FAN} and no ASUS fan curves: not a ThinkPad, or thinkpad_acpi isn't loaded");
        return std::process::ExitCode::SUCCESS;
    }
    let (inotify, signals) = watchers();
    let _ = std::fs::create_dir_all("/run/olo-fans");
    let mut list = sensors();
    let mut power = Power::new();
    eprintln!("olo-fans: watching {} sensors{}", list.len(), if power.file.is_some() { " and the processor's power" } else { "" });
    let start = Instant::now();
    let mut fans = Fans::new(Path::new(FAN), Path::new(STATUS), &pid.id, start);
    let mut current = None;
    let mut heat = Heat::default();
    // Whether the driver was last seen not to take levels (said once).
    let mut untaken = false;
    loop {
        let now = Instant::now();
        let p = profile();
        if current != Some(p) {
            eprintln!("olo-fans: profile {p:?}");
            current = Some(p);
            heat = Heat::default();
            report_heat(0);
            untaken = false;
            // (There from the start: a service that says nothing reads
            // as one that isn't running.)
            fans.note("");
            // (What was read under another profile is stale.)
            for s in &mut list {
                s.last = None;
                s.rise = 0.0;
                s.due = now;
            }
            power.last = None;
        }
        let wait = match p {
            Profile::Auto => {
                if fans.level != AUTO
                    && let Err(e) = fans.set(AUTO, "profile auto", now)
                {
                    // (Its watchdog hands them back.)
                    fans.refuse(AUTO, &e, now);
                }
                None
            }
            // The driver doesn't take levels: nothing can be set until it
            // is loaded again told to (the computer's next start, by the
            // file kept here). Said once, and looked at again now and
            // then, for a driver loaded again by hand.
            Profile::Cool(_) if !takes_levels(Path::new(CONTROL)) => {
                if !untaken {
                    heat = Heat::default();
                    report_heat(0);
                    untaken = true;
                    let kept = match keep_levels(Path::new(MODPROBE)) {
                        Ok(true) => format!("{MODPROBE} written: it takes them from the computer's next start"),
                        Ok(false) => "it takes them from the computer's next start".to_owned(),
                        Err(e) => format!("{MODPROBE} couldn't be written ({e}): Olo Doctor repairs it"),
                    };
                    eprintln!("olo-fans: the fans' driver doesn't take levels (thinkpad_acpi's fan_control); {kept}. The fans are the firmware's until then");
                    fans.level = AUTO;
                    fans.note("the fans' driver doesn't take levels until the computer's next start");
                }
                Some(LOOK_AGAIN)
            }
            Profile::Cool(strength) => {
                if untaken {
                    untaken = false;
                    eprintln!("olo-fans: the fans' driver takes levels now");
                    fans.note("");
                    for s in &mut list {
                        s.last = None;
                        s.rise = 0.0;
                        s.due = now;
                    }
                    power.last = None;
                }
                for s in &mut list {
                    if now >= s.due {
                        s.read(now);
                    }
                }
                let margin = list.iter().filter(|s| s.kind != Kind::Part).filter_map(|s| s.reading.map(|v| s.limit - v)).fold(f32::INFINITY, f32::min);
                let previous = heat.level;
                let level = heat.update(margin, now);
                if level != previous {
                    report_heat(level);
                }
                let watts = power.read(now);
                let (up, why) = wanted(&list, watts, 0.0, strength);
                let (down, _) = wanted(&list, watts, HYSTERESIS, strength);
                let mut next = fans.level;
                if up > fans.level {
                    next = up;
                } else if down < fans.level && now.duration_since(fans.changed) >= if fans.hunting { HOLD * 2 } else { HOLD } {
                    // Down a step at a time (from the first step, to the
                    // firmware's own).
                    next = if fans.level <= FIRST { AUTO } else { fans.level - 1 };
                }
                let may = fans.refused.is_none_or(|at| now.duration_since(at) >= AGAIN);
                if may
                    && (next != fans.level || (fans.level != AUTO && now.duration_since(fans.said) >= KEEP))
                    && let Err(e) = fans.set(next, &why, now)
                {
                    fans.refuse(next, &e, now);
                }
                // Looked at every second while anything is warm, every
                // two while all is cool.
                let near = fans.level != AUTO || wanted(&list, watts, 8.0, strength).0 != AUTO;
                Some(Duration::from_secs(if near { 1 } else { 2 }))
            }
        };
        if wait_for(inotify, signals, wait).is_none() {
            break;
        }
    }
    // The fans are the firmware's again.
    let _ = fans.say("level auto");
    let _ = fans.say("watchdog 0");
    let _ = std::fs::remove_file(STATUS);
    let _ = std::fs::remove_file(PRESSURE);
    eprintln!("olo-fans: ending; the fans are the firmware's again");
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrelated_events_leave_the_retry_deadline_and_budget_alone() {
        let mut schedule = Attempts::default();
        let mut now = Instant::now();
        let profile = Profile::Cool(2);
        assert!(schedule.ready(profile, "quiet", now));
        for wait in TRY_AGAIN {
            schedule.retry(now);
            now += wait;
            assert!(!schedule.ready(profile, "quiet", now - Duration::from_secs(1)));
            assert!(schedule.ready(profile, "quiet", now));
        }
        schedule.retry(now);
        assert!(!schedule.ready(profile, "quiet", now + Duration::from_secs(3600)));
        assert!(schedule.ready(profile, "balanced", now));
        schedule.retry(now);
        assert!(schedule.ready(Profile::Auto, "balanced", now));
    }

    #[test]
    fn heat_asks_background_work_first_and_releases_after_recovery() {
        let now = Instant::now();
        let mut heat = Heat::default();
        assert_eq!(heat.update(6.0, now), 1);
        assert_eq!(heat.update(4.0, now), 1);
        assert_eq!(heat.update(4.0, now + Duration::from_secs(9)), 2);
        assert_eq!(heat.update(14.0, now + Duration::from_secs(10)), 2);
        assert_eq!(heat.update(14.0, now + Duration::from_secs(26)), 0);
    }

    /// The fans start where a sensor's span says and reach full speed at
    /// its end, a step at a time between.
    #[test]
    fn levels_rise_across_a_span() {
        let cpu = span(Kind::Cpu, 100.0, 2);
        assert_eq!(cpu, (55.0, 90.0));
        assert_eq!(level_for(54.0, cpu), AUTO);
        assert_eq!(level_for(55.0, cpu), FIRST);
        assert_eq!(level_for(72.5, cpu), 5);
        assert_eq!(level_for(90.0, cpu), FULL);
        assert_eq!(level_for(120.0, cpu), FULL);
        let mut last = AUTO;
        for t in 40..110 {
            let l = level_for(t as f32, cpu);
            assert!(l >= last);
            last = l;
        }
    }

    /// The board's sensors, throttled at 65°, have the fans at full
    /// speed before they get there.
    #[test]
    fn the_board_is_cooled_before_its_trip() {
        let board = span(Kind::Board, 65.0, 2);
        assert_eq!(level_for(49.0, board), AUTO);
        assert_eq!(level_for(50.0, board), FIRST);
        assert_eq!(level_for(61.0, board), FULL);
    }

    /// A level the fans don't take doesn't end the service: they're the
    /// firmware's, it's said (once), and tried again later; a level
    /// taken after that is as any other.
    #[test]
    fn a_level_not_taken_is_said_and_tried_again() {
        let scratch = test_dir::new("fans-refused-");
        let dir = scratch.path();
        // (A fan file that can't be written: a folder.)
        let now = Instant::now();
        let mut fans = Fans::new(dir, &dir.join("status"), "77 32", now);
        fans.note("");
        assert_eq!(std::fs::read_to_string(dir.join("status")).unwrap(), "level=auto why=\n77 32\n");
        let e = fans.set(5, "19 W", now).unwrap_err();
        fans.refuse(5, &e, now);
        assert_eq!((fans.level, fans.refused), (AUTO, Some(now)));
        let said = std::fs::read_to_string(dir.join("status")).unwrap();
        assert!(said.starts_with("level=auto why=the fans didn't take level 5: "), "{said}");
        // A fan file that takes what's written.
        std::fs::write(dir.join("fan"), "").unwrap();
        fans.file = dir.join("fan");
        fans.set(5, "19 W", now + AGAIN).unwrap();
        assert_eq!((fans.level, fans.refused), (5, None));
        assert_eq!(std::fs::read_to_string(dir.join("status")).unwrap(), "level=5 why=19 W\n77 32\n");
        // (A plain file keeps the tail of the longer "watchdog 30" said first.)
        assert!(std::fs::read_to_string(dir.join("fan")).unwrap().starts_with("level 5"));
    }

    /// The driver is told to take levels at its next loading, once.
    #[test]
    fn the_driver_is_told_to_take_levels() {
        let scratch = test_dir::new("fans-conf-");
        let dir = scratch.path();
        let control = dir.join("fan_control");
        assert!(!takes_levels(&control));
        std::fs::write(&control, "N\n").unwrap();
        assert!(!takes_levels(&control));
        std::fs::write(&control, "Y\n").unwrap();
        assert!(takes_levels(&control));
        let conf = dir.join("modprobe.d/olo-fans.conf");
        assert!(keep_levels(&conf).unwrap());
        assert!(std::fs::read_to_string(&conf).unwrap().contains("options thinkpad_acpi fan_control=1"));
        assert!(!keep_levels(&conf).unwrap());
        std::fs::write(&conf, "options thinkpad_acpi fan_control=0\n").unwrap();
        assert!(keep_levels(&conf).unwrap());
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), CONF);
    }

    #[test]
    fn power_asks_ahead_of_heat() {
        assert_eq!(level_for_power(10.0, 2), AUTO);
        assert_eq!(level_for_power(50.0, 2), 5);
        assert_eq!(level_for_power(110.0, 2), 7);
        // Cool asks at more watts, Coolest at fewer.
        assert_eq!([1, 2, 3].map(|s| level_for_power(32.0, s)), [AUTO, 4, 4]);
        assert_eq!([1, 2, 3].map(|s| level_for_power(27.0, s)), [AUTO, AUTO, 4]);
        assert_eq!([1, 2, 3].map(|s| level_for_power(70.0, s)), [6, 6, 7]);
    }

    /// Cool, Cooler, Coolest: each starts the fans, and has them at full
    /// speed, a step earlier than the one before (a tenth of the
    /// sensor's room from a warm idle to its limit); Cooler's is the
    /// curve there was before the three; full speed always comes before
    /// the limit. And the words that name them, the old one too.
    #[test]
    fn three_strengths_each_a_step_earlier() {
        assert_eq!([1, 2, 3].map(|s| span(Kind::Cpu, 100.0, s)), [(61.0, 95.0), (55.0, 90.0), (49.0, 84.0)]);
        assert_eq!([1, 2, 3].map(|s| span(Kind::Board, 65.0, s)), [(52.5, 63.0), (50.0, 61.0), (47.5, 58.5)]);
        for kind in [Kind::Cpu, Kind::Gpu, Kind::Board, Kind::Part] {
            for limit in [65.0, 85.0, 100.0] {
                let [cool, cooler, coolest] = [1, 2, 3].map(|s| span(kind, limit, s));
                assert!(cool.0 > cooler.0 && cooler.0 > coolest.0, "{kind:?} {limit}: starts");
                assert!(cool.1 >= cooler.1 && cooler.1 > coolest.1 && cool.1 < limit, "{kind:?} {limit}: full speed");
                assert!(cool.0 < cool.1 && coolest.0 < coolest.1);
            }
        }
        // The same heat, each strength: Coolest is never the quietest.
        for t in (45..100).step_by(5) {
            let levels = [1, 2, 3].map(|s| level_for(t as f32, span(Kind::Cpu, 100.0, s)));
            assert!(levels[0] <= levels[1] && levels[1] <= levels[2], "{t}°: {levels:?}");
        }
        assert_eq!(level_for(58.0, span(Kind::Cpu, 100.0, 1)), AUTO);
        assert_eq!(level_for(58.0, span(Kind::Cpu, 100.0, 2)), FIRST);
        assert_eq!(
            ["auto", "cool-1", "cool-2", "cool-3", "cool", "", "nonsense"].map(profile_of),
            [Profile::Auto, Profile::Cool(1), Profile::Cool(2), Profile::Cool(3), Profile::Cool(2), Profile::Auto, Profile::Auto]
        );
    }
}
