//! The computer's ambient light sensor, for the built-in display's
//! brightness as the room's light changes (Preferences ▸ Displays,
//! "Adjust brightness automatically"). An ASUS ProArt PX13's is on AMD's
//! Sensor Fusion Hub: an IIO device named "als", whose
//! `in_illuminance_raw` anyone may read (lux, by `in_illuminance_scale`,
//! though not on that hub: [`whole_lux`]).
//! A read asks the hub (5 ms; 170 ms when it was asleep), so it's read
//! on a thread of its own, every [`EVERY`], and only while the setting
//! is on and the display is lit.
//!
//! The level follows the light on a curve a person can move: the curve
//! gives a level for the light ([`base`]), and the person's own
//! brightness, set with the keys or the slider while it follows, is kept
//! as how far above or below the curve they like it ([`bias_for`]).

use std::path::{Path, PathBuf};

/// How often the light is read while it's followed.
pub const EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// The least level the light sets: dim, never off (the panel's bottom,
/// `off_at`, is the person's to choose).
pub const LEAST: f32 = 0.05;

/// The light sensor's IIO folder, if this computer has one.
pub fn sensor() -> Option<PathBuf> {
    sensor_under(Path::new("/sys/bus/iio/devices"))
}

fn sensor_under(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| std::fs::read_to_string(p.join("name")).is_ok_and(|n| n.trim() == "als") && p.join("in_illuminance_raw").exists())
}

/// Whether `sensor` gives whole lux whatever its scale says: one on AMD's
/// Sensor Fusion Hub, a HID device on the kernel's bus 0x20
/// (`0020:1022:…` in its path). The hub's driver (`amd_sfh`, 1.1 on a
/// Ryzen AI 300) sends the firmware's lux rounded, but the HID descriptor
/// it writes gives that a unit exponent of -1, so the scale reads 0.1 and
/// the light ten times too dim (a PX13's 13 lux, read as 1.3, at 3:40 pm
/// in a lit room, 2026-12-12).
fn whole_lux(sensor: &Path) -> bool {
    std::fs::canonicalize(sensor).is_ok_and(|p| p.components().any(|c| c.as_os_str().to_str().is_some_and(|c| c.starts_with("0020:1022:"))))
}

/// The light now, in lux, with `scale` from [`scale`].
fn lux(sensor: &Path, scale: f32) -> Option<f32> {
    let num = |f: &str| std::fs::read_to_string(sensor.join(f)).ok().and_then(|v| v.trim().parse::<f32>().ok());
    let raw = num("in_illuminance_raw")?;
    Some(((raw + num("in_illuminance_offset").unwrap_or(0.0)) * scale).max(0.0))
}

/// What one of `sensor`'s raw readings is in lux.
fn scale(sensor: &Path) -> f32 {
    if whole_lux(sensor) {
        return 1.0;
    }
    std::fs::read_to_string(sensor.join("in_illuminance_scale")).ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|s| *s > 0.0).unwrap_or(1.0)
}

/// The light on a scale that goes as eyes see it: tenfold the lux is one
/// step more.
fn steps(lux: f32) -> f32 {
    (1.0 + lux.max(0.0)).log10()
}

/// The level the curve gives for `lux`: 20% in the dark, 40% at a dim
/// room's 10 lux, 60% at an office's 100, 80% at 1,000 (a bright room
/// by a window), full by daylight's 10,000.
pub fn base(lux: f32) -> f32 {
    0.2 + 0.2 * steps(lux)
}

/// The level for `lux` with the person's `bias`.
pub fn level(lux: f32, bias: f32) -> f32 {
    (base(lux) + bias).clamp(LEAST, 1.0)
}

/// The bias that makes `level` what `lux` gives: the person chose it.
pub fn bias_for(level: f32, lux: f32) -> f32 {
    (level - base(lux)).clamp(-1.0, 1.0)
}

/// Whether the light changed enough to change the level: a fifth of a
/// step of [`steps`] (about 60% more or less light), so a hand passing
/// over the sensor or a lamp's flicker moves nothing.
pub fn changed(was: f32, now: f32) -> bool {
    (steps(now) - steps(was)).abs() >= 0.2
}

/// Reads the light every [`EVERY`] on a thread of its own, calling
/// `seen` with each reading that [`changed`] from the last one given (the
/// first always), until `seen` says false or `stop` is set.
pub fn watch(sensor: PathBuf, stop: std::sync::Arc<std::sync::atomic::AtomicBool>, mut seen: impl FnMut(f32) -> bool + Send + 'static) -> std::io::Result<()> {
    use std::sync::atomic::Ordering;
    std::thread::Builder::new().name("light".into()).spawn(move || {
        let scale = scale(&sensor);
        let mut said: Option<f32> = None;
        while !stop.load(Ordering::Relaxed) {
            if let Some(now) = lux(&sensor, scale)
                && said.is_none_or(|was| changed(was, now))
            {
                said = Some(now);
                if !seen(now) {
                    break;
                }
            }
            std::thread::sleep(EVERY);
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PX13's sensor found and read as sysfs has it, a link to the
    /// device under AMD's hub: its raw 40 is 40 lux, not the 4 its 0.1
    /// scale says, while the same reading on another bus follows its
    /// scale; the person's brightness kept as a bias the curve then
    /// carries to other light; a small change of light moves nothing, and
    /// the light never turns the panel off.
    #[test]
    fn the_light_sets_the_level_the_person_moved() {
        let root = PathBuf::from(format!("/var/tmp/olo-system-light-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let put = |p: &str, v: &str| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, v).unwrap();
        };
        let hub = "devices/0020:1022:0001.0009/HID-SENSOR-200041.6.auto/iio:device3";
        let other = "devices/0003:046D:C52B.0004/HID-SENSOR-200041.1.auto/iio:device5";
        put("devices/accel/iio:device2/name", "accel_3d\n");
        for d in [hub, other] {
            put(&format!("{d}/name"), "als\n");
            put(&format!("{d}/in_illuminance_raw"), "40\n");
            put(&format!("{d}/in_illuminance_scale"), "0.100000000\n");
        }
        let bus = root.join("bus");
        std::fs::create_dir_all(&bus).unwrap();
        std::os::unix::fs::symlink(root.join("devices/accel/iio:device2"), bus.join("iio:device2")).unwrap();
        std::os::unix::fs::symlink(root.join(hub), bus.join("iio:device3")).unwrap();
        let s = sensor_under(&bus).unwrap();
        assert_eq!(s, bus.join("iio:device3"));
        assert!((lux(&s, scale(&s)).unwrap() - 40.0).abs() < 1e-4);
        let o = root.join(other);
        assert!((lux(&o, scale(&o)).unwrap() - 4.0).abs() < 1e-4);

        assert!((level(100.0, 0.0) - 0.6).abs() < 0.01);
        assert!(level(0.0, 0.0) < level(10.0, 0.0) && level(10.0, 0.0) < level(1000.0, 0.0));
        // Dimmer than the curve at 4 lux: still dimmer than it in an
        // office, and brighter there than here.
        let bias = bias_for(0.2, 4.0);
        assert!((level(4.0, bias) - 0.2).abs() < 1e-5);
        assert!(level(100.0, bias) < level(100.0, 0.0) && level(100.0, bias) > 0.2);
        assert_eq!(level(0.0, -1.0), LEAST);
        assert_eq!(level(100_000.0, 0.5), 1.0);
        assert!(!changed(100.0, 130.0) && changed(100.0, 170.0) && changed(100.0, 55.0));
        assert!(!changed(0.0, 0.4) && changed(0.0, 1.0));
        let _ = std::fs::remove_dir_all(&root);
    }
}
