//! The battery and mains power, from sysfs (`/sys/class/power_supply`).
//! Cheap reads, but still file system work: call off the UI thread.
//! [`watch`] reads it again only when UPower says it changed.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Charging,
    Discharging,
    Full,
    /// Plugged in but holding (at a charge limit, or too warm).
    NotCharging,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Battery {
    pub percent: u32,
    pub state: State,
    /// What the hardware estimates, when it does.
    pub time_to_empty: Option<Duration>,
    pub time_to_full: Option<Duration>,
    pub cycle_count: Option<u32>,
    /// Full capacity now as a share of what it was new (0–100).
    pub health: Option<u32>,
    /// Charging stops here (macOS's charge limit), when supported.
    pub charge_limit: Option<u32>,
    /// Watts flowing in or out, when reported.
    pub power_watts: Option<f32>,
}

impl Battery {
    pub fn charging(&self) -> bool {
        matches!(self.state, State::Charging | State::Full)
    }

    /// On power from the wall: charging, full, or held at a charge limit
    /// ("Not charging": a ThinkPad stopped at 80 %).
    pub fn plugged_in(&self) -> bool {
        matches!(self.state, State::Charging | State::Full | State::NotCharging)
    }
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn num(dir: &Path, name: &str) -> Option<u64> {
    read(&dir.join(name))?.parse().ok()
}

fn supplies() -> Vec<PathBuf> {
    std::fs::read_dir("/sys/class/power_supply").map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default()
}

/// The system battery (not a mouse's or a USB device's), if there is one.
pub fn battery() -> Option<Battery> {
    let dir =
        supplies().into_iter().find(|p| read(&p.join("type")).as_deref() == Some("Battery") && read(&p.join("scope")).is_none_or(|s| s == "System") && num(p, "present").is_none_or(|n| n == 1))?;
    from_dir(&dir)
}

fn from_dir(dir: &Path) -> Option<Battery> {
    let percent = num(dir, "capacity")? as u32;
    let state = match read(&dir.join("status")).as_deref() {
        Some("Charging") => State::Charging,
        Some("Discharging") => State::Discharging,
        Some("Full") => State::Full,
        Some("Not charging") => State::NotCharging,
        _ => State::Unknown,
    };
    let secs = |name| num(dir, name).filter(|&s| s > 0).map(Duration::from_secs);
    let health = match (num(dir, "energy_full"), num(dir, "energy_full_design")) {
        (Some(f), Some(d)) if d > 0 => Some(((f * 100 + d / 2) / d).min(100) as u32),
        _ => match (num(dir, "charge_full"), num(dir, "charge_full_design")) {
            (Some(f), Some(d)) if d > 0 => Some(((f * 100 + d / 2) / d).min(100) as u32),
            _ => None,
        },
    };
    Some(Battery {
        percent: percent.min(100),
        state,
        time_to_empty: secs("time_to_empty_now"),
        time_to_full: secs("time_to_full_now"),
        cycle_count: num(dir, "cycle_count").map(|n| n as u32),
        health,
        charge_limit: num(dir, "charge_control_end_threshold").map(|n| n as u32),
        power_watts: num(dir, "power_now").filter(|&p| p > 0).map(|p| p as f32 / 1e6),
    })
}

const UPOWER: &str = "org.freedesktop.UPower";
/// UPower's battery as a whole (what a desktop shows).
const DISPLAY_DEVICE: &str = "/org/freedesktop/UPower/devices/DisplayDevice";

/// Calls `changed` with the battery ([`battery`]) now and whenever it
/// changes, on threads of its own: read again when UPower's display
/// device says something changed (UPower follows the kernel's events
/// and polls what doesn't send them, so nothing here wakes in between).
/// With no UPower, once a minute. Quick runs of changes come together.
pub fn watch(changed: impl Fn(Option<Battery>) + Send + 'static) {
    watch_supply(move |battery, _| changed(battery));
}

pub fn watch_supply(changed: impl Fn(Option<Battery>, bool) + Send + 'static) {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let signals = crate::bus::system().ok().and_then(|c| {
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(UPOWER)
            .ok()?
            .path_namespace("/org/freedesktop/UPower")
            .ok()?
            .interface("org.freedesktop.DBus.Properties")
            .ok()?
            .member("PropertiesChanged")
            .ok()?
            .build();
        zbus::blocking::MessageIterator::for_match_rule(rule, c, Some(64)).ok()
    });
    // Is UPower there to say?
    let upower =
        crate::bus::system().is_ok_and(|c| crate::bus::call::<_, bool>(c, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", &(UPOWER,)).unwrap_or(false));
    match signals {
        Some(signals) if upower => {
            let _ = std::thread::Builder::new().name("battery-signals".into()).spawn(move || {
                for msg in signals.flatten() {
                    let header = msg.header();
                    let path = header.path().map(|p| p.as_str()).unwrap_or_default();
                    if path != DISPLAY_DEVICE && path != "/org/freedesktop/UPower" && !path.starts_with("/org/freedesktop/UPower/devices/line_power") {
                        continue;
                    }
                    if tx.send(()).is_err() {
                        return;
                    }
                }
            });
        }
        _ => {
            let _ = std::thread::Builder::new().name("battery-poll".into()).spawn(move || {
                while tx.send(()).is_ok() {
                    std::thread::sleep(Duration::from_secs(60));
                }
            });
        }
    }
    let _ = std::thread::Builder::new().name("battery".into()).spawn(move || {
        let mut last = (battery(), !on_ac());
        changed(last.0.clone(), last.1);
        while rx.recv().is_ok() {
            // (UPower sends a few properties apart.)
            std::thread::sleep(Duration::from_millis(50));
            while rx.try_recv().is_ok() {}
            let now = (battery(), !on_ac());
            if now != last {
                changed(now.0.clone(), now.1);
                last = now;
            }
        }
    });
}

/// The power supply as the follower acts on it: a change counts once it
/// has held for `SETTLE` (a plug put in twice, a cable moved to another
/// port), and a supply that keeps changing (`UNSTEADY` times within
/// `WINDOW`) is taken as the battery, the careful plan, set once, until it
/// has been steady for `WINDOW`. A ThinkPad P1's controller reported its
/// adapter coming and going 23 times a second for two hours, charger in
/// or out (2026-11-17): every change UPower told of had the whole plan
/// set again, 610 times in the first hour, each waking NVIDIA's GPU and
/// calling the firmware for its profile.
pub struct Supply {
    /// What the plan in force was set for.
    battery: bool,
    /// The last reading.
    seen: bool,
    /// When the reading changed, lately.
    changes: std::collections::VecDeque<Instant>,
    pub unsteady: bool,
}

impl Supply {
    pub const SETTLE: Duration = Duration::from_secs(2);
    pub const WINDOW: Duration = Duration::from_secs(30);
    pub const UNSTEADY: usize = 4;

    pub fn new(battery: bool) -> Self {
        Supply { battery, seen: battery, changes: Default::default(), unsteady: false }
    }

    /// A reading of the supply.
    pub fn observe(&mut self, battery: bool, now: Instant) {
        if battery != self.seen {
            self.seen = battery;
            self.changes.push_back(now);
        }
        while self.changes.len() > Self::UNSTEADY {
            self.changes.pop_front();
        }
        if self.changes.len() == Self::UNSTEADY && self.changes.front().is_some_and(|t| now.duration_since(*t) <= Self::WINDOW) {
            self.unsteady = true;
        }
    }

    /// The supply to plan for at `now`.
    pub fn battery(&mut self, now: Instant) -> bool {
        let since = self.changes.back().map(|t| now.saturating_duration_since(*t));
        if self.unsteady {
            if since.is_some_and(|d| d < Self::WINDOW) {
                self.battery = true;
                return true;
            }
            self.unsteady = false;
            self.changes.clear();
        }
        if self.seen != self.battery && since.is_none_or(|d| d >= Self::SETTLE) {
            self.battery = self.seen;
        }
        self.battery
    }

    /// When to ask again without a reading: a change settling, or an
    /// unsteady supply come to rest.
    pub fn deadline(&self) -> Option<Instant> {
        let last = *self.changes.back()?;
        if self.unsteady {
            Some(last + Self::WINDOW)
        } else if self.seen != self.battery {
            Some(last + Self::SETTLE)
        } else {
            None
        }
    }
}

/// Plugged into mains power (true on machines without a battery).
pub fn on_ac() -> bool {
    let mains: Vec<PathBuf> = supplies().into_iter().filter(|p| read(&p.join("type")).as_deref() == Some("Mains")).collect();
    if mains.is_empty() {
        return battery().is_none_or(|b| b.state != State::Discharging);
    }
    mains.iter().any(|p| num(p, "online") == Some(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_fake_battery() {
        let scratch = crate::test_dir::new("battery-");
        let dir = scratch.path();
        for (k, v) in [
            ("capacity", "57"),
            ("status", "Discharging"),
            ("time_to_empty_now", "5400"),
            ("energy_full", "79036200"),
            ("energy_full_design", "99111600"),
            ("cycle_count", "465"),
            ("power_now", "12500000"),
        ] {
            std::fs::write(dir.join(k), v).unwrap();
        }
        let b = from_dir(dir).unwrap();
        assert_eq!(b.percent, 57);
        assert_eq!(b.state, State::Discharging);
        assert_eq!(b.time_to_empty, Some(Duration::from_secs(5400)));
        assert_eq!(b.time_to_full, None);
        assert_eq!(b.health, Some(80));
        assert_eq!(b.cycle_count, Some(465));
        assert_eq!(b.power_watts, Some(12.5));
    }
}

/// Charging limited to spare the battery (UPower's charge threshold: it
/// stops at `end` % and starts again below `start` %), where the battery
/// supports it (a ThinkPad's does).
#[derive(Debug, Clone, PartialEq)]
pub struct ChargeLimit {
    pub enabled: bool,
    pub start: u32,
    pub end: u32,
    /// UPower's object for the battery.
    pub path: String,
}

/// The system battery UPower can limit, if there is one.
pub fn charge_limit() -> Option<ChargeLimit> {
    let conn = crate::bus::system().ok()?;
    let devices: Vec<zvariant::OwnedObjectPath> = crate::bus::call(conn, UPOWER, "/org/freedesktop/UPower", UPOWER, "EnumerateDevices", &()).ok()?;
    const DEVICE: &str = "org.freedesktop.UPower.Device";
    devices.into_iter().find_map(|p| {
        let path = p.as_str();
        // (2: a battery; and the computer's own, not a mouse's.)
        let kind: u32 = crate::bus::property(conn, UPOWER, path, DEVICE, "Type").ok()?;
        let supply: bool = crate::bus::property(conn, UPOWER, path, DEVICE, "PowerSupply").ok()?;
        let supported: bool = crate::bus::property(conn, UPOWER, path, DEVICE, "ChargeThresholdSupported").unwrap_or(false);
        if kind != 2 || !supply || !supported {
            return None;
        }
        Some(ChargeLimit {
            enabled: crate::bus::property(conn, UPOWER, path, DEVICE, "ChargeThresholdEnabled").unwrap_or(false),
            start: crate::bus::property(conn, UPOWER, path, DEVICE, "ChargeStartThreshold").unwrap_or(0),
            end: crate::bus::property(conn, UPOWER, path, DEVICE, "ChargeEndThreshold").unwrap_or(100),
            path: path.to_owned(),
        })
    })
}

/// Turn the battery's charge limit on or off (polkit allows it to the
/// person at the computer).
pub fn set_charge_limit(limit: &ChargeLimit, on: bool) -> crate::Result<()> {
    crate::bus::call::<_, ()>(crate::bus::system()?, UPOWER, &limit.path, "org.freedesktop.UPower.Device", "EnableChargeThreshold", &(on,))
}

#[cfg(test)]
mod limit_tests {
    /// This computer's (`cargo test -- --ignored`).
    #[test]
    #[ignore]
    fn live_charge_limit() {
        eprintln!("{:?}", super::charge_limit());
    }
}
