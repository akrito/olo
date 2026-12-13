//! The computer's accelerometer, for the built-in display's rotation in
//! tablet mode (Preferences ▸ Displays, "Rotate automatically"). An ASUS
//! ProArt PX13's is on AMD's Sensor Fusion Hub: an IIO device named
//! "accel_3d", whose `in_accel_{x,y,z}_raw` anyone may read. A read asks
//! the hub, so it's read on a thread of its own, every [`EVERY`], and
//! only in tablet mode (folded back: the screen upright is the laptop's
//! own way up otherwise).
//!
//! Which way is up comes from where gravity points in the screen's
//! plane, as iio-sensor-proxy finds it: x along the screen's width, y
//! along its height; a screen turned 35° or more toward another way, and
//! clearly more that way than any other, is turned
//! (a 45° hold keeps the way it was). Lying flat, it keeps it too.
//! Where the driver says how the sensor sits in the screen
//! (`in_accel_mount_matrix`, or `mount_matrix`), its readings are turned
//! to the screen's axes first, as iio-sensor-proxy does; the PX13's says
//! nothing, its axes being the screen's already.

use std::path::{Path, PathBuf};

/// How often it's read in tablet mode.
pub const EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// Which edge of the screen is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Up {
    /// The top, as in laptop mode.
    Top,
    /// Turned a quarter clockwise: its left edge up.
    Left,
    /// Upside down.
    Bottom,
    /// Turned a quarter counter-clockwise: its right edge up.
    Right,
}

impl Up {
    /// The picture's turn for it, clockwise degrees (Preferences'
    /// rotation): turned with the screen, it stays upright.
    pub fn rotation(self) -> u16 {
        match self {
            Up::Top => 0,
            Up::Left => 90,
            Up::Bottom => 180,
            Up::Right => 270,
        }
    }
}

/// The built-in display's accelerometer's IIO folder, where one can be
/// told: the one accelerometer that isn't said to be in the base, or the
/// one said to be in the display. A convertible with one in the base and
/// one in the lid says which is which (the kernel's `label`,
/// "accel-base" and "accel-display", or `location`, "base" and "lid"); a
/// PX13's one says nothing. With two that don't say, which one turns
/// with the screen can't be told, and none is used (Ben's review,
/// 2026-12-12: "one panel and one matching sensor").
pub fn sensor() -> Option<PathBuf> {
    sensor_under(Path::new("/sys/bus/iio/devices"))
}

fn sensor_under(dir: &Path) -> Option<PathBuf> {
    let says = |p: &Path, file: &str| std::fs::read_to_string(p.join(file)).map(|t| t.trim().to_owned()).unwrap_or_default();
    let accels: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| says(p, "name") == "accel_3d" && p.join("in_accel_x_raw").exists())
        .filter(|p| says(p, "label") != "accel-base" && says(p, "location") != "base")
        .collect();
    let display: Vec<&PathBuf> = accels.iter().filter(|&p| says(p, "label") == "accel-display" || matches!(says(p, "location").as_str(), "lid" | "display")).collect();
    match (display.as_slice(), accels.as_slice()) {
        ([one], _) => Some((*one).clone()),
        ([], [one]) => Some(one.clone()),
        _ => None,
    }
}

/// Gravity on the screen's three axes now (raw: only their ratios
/// matter), turned by the sensor's mounting matrix where it has one.
pub fn read(sensor: &Path) -> Option<[f32; 3]> {
    let num = |a: char| std::fs::read_to_string(sensor.join(format!("in_accel_{a}_raw"))).ok()?.trim().parse::<f32>().ok();
    let g = [num('x')?, num('y')?, num('z')?];
    let matrix = ["in_accel_mount_matrix", "mount_matrix"].iter().find_map(|f| std::fs::read_to_string(sensor.join(f)).ok().and_then(|m| mount_matrix(&m)));
    Some(matrix.map_or(g, |m| m.map(|row| row[0] * g[0] + row[1] * g[1] + row[2] * g[2])))
}

/// The kernel's mounting matrix ("x1, y1, z1; x2, y2, z2; x3, y3, z3":
/// the screen's x, y and z from the sensor's).
fn mount_matrix(text: &str) -> Option<[[f32; 3]; 3]> {
    let rows: Vec<Vec<f32>> = text.trim().split(';').map(|r| r.split(',').map(|v| v.trim().parse::<f32>()).collect::<Result<_, _>>()).collect::<Result<_, _>>().ok()?;
    let row = |i: usize| -> Option<[f32; 3]> { rows.get(i).filter(|r| r.len() == 3).map(|r| [r[0], r[1], r[2]]) };
    if rows.len() != 3 {
        return None;
    }
    Some([row(0)?, row(1)?, row(2)?])
}

/// Which edge is up for gravity `g` (x, y, z), None where the screen
/// lies too flat, or between two ways, to say.
pub fn up([x, y, z]: [f32; 3]) -> Option<Up> {
    const TURNED: f32 = 35.0;
    let deg = |a: f32, b: f32, c: f32| a.atan2((b * b + c * c).sqrt()).to_degrees();
    let across = deg(x, y, z);
    let along = deg(y, x, z);
    // (One way leads the other by this much, or it's between them.)
    const CLEAR: f32 = 10.0;
    if across.abs() >= TURNED && across.abs() >= along.abs() + CLEAR {
        Some(if across > 0.0 { Up::Right } else { Up::Left })
    } else if along.abs() >= TURNED && along.abs() >= across.abs() + CLEAR {
        Some(if along > 0.0 { Up::Bottom } else { Up::Top })
    } else {
        None
    }
}

/// Reads it every [`EVERY`] on a thread of its own, calling `turned` as
/// the edge that's up changes and two readings in a row agree (a second:
/// a turn half made, or a shake, moves nothing), until `turned` says
/// false or `stop` is set.
pub fn watch(sensor: PathBuf, stop: std::sync::Arc<std::sync::atomic::AtomicBool>, mut turned: impl FnMut(Up) -> bool + Send + 'static) -> std::io::Result<()> {
    use std::sync::atomic::Ordering;
    std::thread::Builder::new().name("tilt".into()).spawn(move || {
        let (mut said, mut seen) = (None, None);
        while !stop.load(Ordering::Relaxed) {
            let now = read(&sensor).and_then(up);
            if now.is_some() && now == seen && now != said {
                said = now;
                if !now.is_some_and(&mut turned) {
                    break;
                }
            }
            seen = now;
            std::thread::sleep(EVERY);
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PX13's readings (2026-12-12, its owner holding it): upright in
    /// laptop mode, each way it was held as a tablet, lying flat, tipped
    /// back on a lap, and halfway through a turn.
    /// The display's accelerometer found where it can be told: a PX13's
    /// one, saying nothing; one said to be the lid's beside the base's;
    /// never one of two that don't say.
    #[test]
    fn the_displays_accelerometer() {
        let root = std::path::PathBuf::from(format!("/var/tmp/olo-system-tilt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let accel = |dir: &str, extra: &[(&str, &str)]| {
            let d = root.join(dir);
            std::fs::create_dir_all(&d).unwrap();
            for (file, text) in [("name", "accel_3d\n"), ("in_accel_x_raw", "0\n")].iter().chain(extra) {
                std::fs::write(d.join(file), text).unwrap();
            }
            d
        };
        let px13 = accel("px13/iio:device3", &[]);
        assert_eq!(sensor_under(&root.join("px13")), Some(px13));
        accel("two/iio:device0", &[("label", "accel-base\n")]);
        let lid = accel("two/iio:device1", &[("location", "lid\n")]);
        assert_eq!(sensor_under(&root.join("two")), Some(lid));
        accel("unsaid/iio:device0", &[]);
        accel("unsaid/iio:device1", &[]);
        assert_eq!(sensor_under(&root.join("unsaid")), None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn which_edge_is_up() {
        assert_eq!(up([0.0, -10.0, -1.0]), Some(Up::Top));
        assert_eq!(up([-9.0, 0.0, -1.0]), Some(Up::Left));
        assert_eq!(up([0.0, 10.0, -1.0]), Some(Up::Bottom));
        assert_eq!(up([9.0, -1.0, -1.0]), Some(Up::Right));
        assert_eq!(up([0.0, 0.0, -10.0]), None);
        assert_eq!(up([1.0, -4.0, -8.0]), None);
        assert_eq!(up([-6.0, -6.0, -2.0]), None);
        assert_eq!([Up::Top, Up::Left, Up::Bottom, Up::Right].map(Up::rotation), [0, 90, 180, 270]);

        let root = PathBuf::from(format!("/var/tmp/olo-system-tilt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (p, v) in [("iio:device3/name", "als"), ("iio:device2/name", "accel_3d"), ("iio:device2/in_accel_x_raw", "0"), ("iio:device2/in_accel_y_raw", "-9"), ("iio:device2/in_accel_z_raw", "-2")] {
            std::fs::create_dir_all(root.join(p).parent().unwrap()).unwrap();
            std::fs::write(root.join(p), format!("{v}\n")).unwrap();
        }
        let s = sensor_under(&root).unwrap();
        assert_eq!(read(&s).and_then(up), Some(Up::Top));
        // A sensor mounted a quarter turned, as its driver says: the
        // screen's axes, not the sensor's, say which edge is up.
        std::fs::write(s.join("in_accel_mount_matrix"), "0, 1, 0; -1, 0, 0; 0, 0, 1\n").unwrap();
        std::fs::write(s.join("in_accel_x_raw"), "9\n").unwrap();
        std::fs::write(s.join("in_accel_y_raw"), "0\n").unwrap();
        assert_eq!(read(&s).and_then(up), Some(Up::Top));
        let _ = std::fs::remove_dir_all(&root);
    }
}
