//! The fans' keeper, as anyone may read it: whether this computer's
//! fans can be set at all (a ThinkPad's `/proc/acpi/ibm/fan`, or an ASUS
//! laptop's firmware curves, asus-wmi's `asus_custom_fan_curve`), the
//! profile chosen (`/etc/olo/fans`: `auto`, the firmware's own curve, or
//! Olo's `olo-fans` running them ahead of the heat at one of three
//! strengths, `cool-1`, `cool-2`, `cool-3`: Cool, Cooler, Coolest), whether
//! the service is installed, and what it says it's doing
//! (`/run/olo-fans/status`). Nothing here changes anything: the profile
//! is root's to write (Olo Doctor's helper: `olo-doctor --fans`).
//!
//! `OLO_FANS_ROOT=DIR` puts all of it under DIR (tests: a made-up
//! ThinkPad in a scratch folder, which Doctor's steps then write to as
//! the person, with nothing of systemd's asked).

use std::path::{Path, PathBuf};

/// Which curve the fans follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// The firmware's own.
    Auto,
    /// Olo's, at three strengths (Ben, 2026-11-18: "Auto/Cool/Cooler/
    /// Coolest"): the fans raised early as anything warms, each a step
    /// earlier than the one before. Cool: a little ahead of the heat.
    Cool,
    /// The curve Olo had before there were three (it was called Cool).
    Cooler,
    /// The earliest and the loudest.
    Coolest,
}

impl Profile {
    pub const ALL: [Profile; 4] = [Profile::Auto, Profile::Cool, Profile::Cooler, Profile::Coolest];

    /// As `/etc/olo/fans` and the command line say it.
    pub fn word(self) -> &'static str {
        match self {
            Profile::Auto => "auto",
            Profile::Cool => "cool-1",
            Profile::Cooler => "cool-2",
            Profile::Coolest => "cool-3",
        }
    }

    /// The profile `word` names. ("cool", the one word there was for
    /// Olo's curve before the three, is that curve still: Cooler.)
    pub fn parse(word: &str) -> Option<Profile> {
        match word.trim() {
            "cool" => Some(Profile::Cooler),
            word => Profile::ALL.into_iter().find(|p| p.word() == word),
        }
    }

    /// Olo's own curve (`olo-fans` runs the fans), not the firmware's.
    pub fn ours(self) -> bool {
        self != Profile::Auto
    }

    /// As a menu names it: the same names as an SSD's power in the same
    /// place (Auto, Cooler, Coolest), with Cool before them.
    pub fn label(self) -> &'static str {
        match self {
            Profile::Auto => "Auto",
            Profile::Cool => "Cool",
            Profile::Cooler => "Cooler",
            Profile::Coolest => "Coolest",
        }
    }

    pub fn about(self) -> &'static str {
        match self {
            Profile::Auto => "The computer's own: quiet, and slow to speed the fans up. Under long, heavy work the processor is slowed down for the heat.",
            Profile::Cool => "The fans speed up a little ahead of the heat: cooler under work, and a little louder.",
            Profile::Cooler => "The fans speed up well ahead of the heat, so the processor isn't slowed down for it: cooler, and louder under work.",
            Profile::Coolest => "The fans speed up at the first sign of work: the coolest, and the loudest.",
        }
    }
}

/// Where the fans' things are: the system's own places, or a test's
/// tree (`OLO_FANS_ROOT`).
#[derive(Debug, Clone, PartialEq)]
pub struct Places {
    root: PathBuf,
    stand_in: bool,
}

impl Places {
    /// The system's, or `OLO_FANS_ROOT`'s.
    pub fn here() -> Places {
        match std::env::var_os("OLO_FANS_ROOT").filter(|r| !r.is_empty()) {
            Some(root) => Places::under(Path::new(&root)),
            None => Self::system(),
        }
    }

    /// The privileged service always uses the system paths.
    pub fn system() -> Places {
        Places { root: "/".into(), stand_in: false }
    }

    pub fn available(&self) -> bool {
        self.fan().exists() || self.curves().is_some()
    }

    /// A test's tree.
    pub fn under(root: &Path) -> Places {
        Places { root: root.to_owned(), stand_in: true }
    }

    /// A made-up tree: nothing of the real system's is touched or asked.
    pub fn stand_in(&self) -> bool {
        self.stand_in
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path.trim_start_matches('/'))
    }

    /// thinkpad_acpi's fan file: read for the speed, written for a level.
    pub fn fan(&self) -> PathBuf {
        self.at("/proc/acpi/ibm/fan")
    }

    /// The profile chosen, one word.
    pub fn profile(&self) -> PathBuf {
        self.at("/etc/olo/fans")
    }

    /// What the service says it's doing.
    pub fn status(&self) -> PathBuf {
        self.at("/run/olo-fans/status")
    }

    /// The service's program, root's copy.
    pub fn program(&self) -> PathBuf {
        self.at("/usr/local/libexec/olo/olo-fans")
    }

    pub fn unit(&self) -> PathBuf {
        self.at("/etc/systemd/system/olo-fans.service")
    }

    /// Whether thinkpad_acpi takes levels at all (`Y`).
    pub fn fan_control(&self) -> PathBuf {
        self.at("/sys/module/thinkpad_acpi/parameters/fan_control")
    }

    pub fn hwmon(&self) -> PathBuf {
        self.at("/sys/class/hwmon")
    }

    /// asus-wmi's fan curves (an ASUS laptop's: eight points a fan, which
    /// its firmware follows), if this computer has them.
    pub fn curves(&self) -> Option<PathBuf> {
        std::fs::read_dir(self.hwmon()).ok()?.flatten().map(|e| e.path()).find(|p| std::fs::read_to_string(p.join("name")).is_ok_and(|n| n.trim() == "asus_custom_fan_curve"))
    }

    /// The firmware's power mode (quiet, balanced, performance): an ASUS
    /// laptop's own curves are the mode's.
    pub fn platform_profile(&self) -> PathBuf {
        self.at("/sys/firmware/acpi/platform_profile")
    }

    /// Where it's told to, from the next start of the computer.
    pub fn modprobe(&self) -> PathBuf {
        self.at("/etc/modprobe.d/olo-fans.conf")
    }

    /// The old ThinkPad unit removed this folder on stop. The current
    /// unit keeps it to recover outstanding curves after a restart.
    pub fn running(&self) -> PathBuf {
        self.at("/run/olo-fans")
    }

    /// The running service's process id, written as it starts and
    /// removed as it ends.
    pub fn pid(&self) -> PathBuf {
        self.at("/run/olo-fans/pid")
    }

    /// Outstanding fans and the eight points Olo intended for each.
    pub fn marker(&self) -> PathBuf {
        self.at("/run/olo-fans/curves")
    }

    /// `/proc`, where the process the pid names is looked for.
    fn proc(&self) -> PathBuf {
        self.at("/proc")
    }
}

/// What tells thinkpad_acpi to take levels at its next loading
/// (`Places::modprobe`). Olo Doctor's helper writes it, and so does
/// `olo-fans` itself when it finds the driver doesn't.
pub const CONF: &str = "# Olo's fan profile (Preferences > Power): the fans' level may be set.\noptions thinkpad_acpi fan_control=1\n";

/// Why a chosen Cool isn't in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Amiss {
    /// The driver doesn't take levels, and is told to at its next
    /// loading: in force from the computer's next start.
    NextStart,
    /// The driver doesn't take levels and nothing tells it to.
    Driver,
    /// The service isn't running.
    Stopped,
}

impl Amiss {
    /// For people, after "Cool profile ·" or "Not in force:".
    pub fn words(self) -> &'static str {
        match self {
            Amiss::NextStart => "the fans can't be set until the computer's next start",
            Amiss::Driver => "the fans' driver doesn't let them be set",
            Amiss::Stopped => "the fan service isn't running",
        }
    }
}

/// The fans' keeper as it is now.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    /// The profile in force: `/etc/olo/fans`' while the service is
    /// installed, else the firmware's own.
    pub profile: Profile,
    /// The service's program and unit are there.
    pub installed: bool,
    /// thinkpad_acpi takes levels (`fan_control=1`); if not, a chosen
    /// profile waits for the next start of the computer.
    pub control: bool,
    /// It is told to at its next loading ([`CONF`] is in its place).
    pub control_kept: bool,
    /// The service can be running before it has a level to report.
    pub running: bool,
    /// The level the service holds ("auto", "3" to "7", "full-speed")
    /// and what asked for it; None: it has said nothing.
    pub held: Option<(String, String)>,
}

/// Field 22 of /proc/PID/stat counts ticks since boot. The name in
/// parentheses can contain spaces and closing parentheses.
pub fn instance(dir: &Path, pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
    let ticks = stat.rsplit_once(") ")?.1.split_ascii_whitespace().nth(19)?.parse::<u64>().ok()?;
    Some(format!("{pid} {ticks}"))
}

fn live(places: &Places, id: &str) -> Option<String> {
    let pid = id.split_once(' ')?.0.parse::<u32>().ok()?;
    let dir = places.proc().join(pid.to_string());
    if std::fs::read_to_string(dir.join("comm")).ok()?.trim() != "olo-fans" {
        return None;
    }
    instance(&dir, pid).filter(|actual| actual == id.trim())
}

// An Olo upgrade leaves the installed service in place. The old
// ThinkPad unit created its runtime directory only while it ran.
fn old_service_running(places: &Places) -> bool {
    if !places.running().is_dir() {
        return false;
    }
    let Ok(unit) = std::fs::read_to_string(places.unit()) else { return false };
    let mut runtime = false;
    for (key, value) in unit.lines().filter_map(|line| line.split_once('=')) {
        match key.trim() {
            "RuntimeDirectory" => runtime = value.trim() == "olo-fans",
            "RuntimeDirectoryPreserve" => return false,
            _ => {}
        }
    }
    runtime
}

/// A disappearing controller can still have fans awaiting recovery.
/// Show the warning even when there is no longer a profile to choose.
pub fn look(places: &Places) -> Option<State> {
    let thinkpad = places.fan().exists();
    let curves = !thinkpad && places.curves().is_some();
    let pending = marked(&places.marker());
    if !thinkpad && !curves && pending.as_ref().is_ok_and(Pending::is_empty) {
        return None;
    }
    let installed = places.program().is_file() && places.unit().is_file();
    let chosen = std::fs::read_to_string(places.profile()).ok().and_then(|w| Profile::parse(&w));
    let control = curves || std::fs::read_to_string(places.fan_control()).is_ok_and(|v| matches!(v.trim(), "Y" | "1"));
    let control_kept = std::fs::read_to_string(places.modprobe()).ok().as_deref() == Some(CONF);
    let pid = std::fs::read_to_string(places.pid());
    let legacy = thinkpad && installed && pid.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) && old_service_running(places);
    let id = pid.ok().and_then(|id| live(places, &id));
    let running = legacy || id.is_some();
    let current = if running {
        std::fs::read_to_string(places.status()).ok().and_then(|text| {
            let mut lines = text.lines();
            let record = lines.next()?;
            if lines.next().map(str::trim) == id.as_deref() && lines.next().is_none() { status(record) } else { None }
        })
    } else {
        None
    };
    let warning = |fault: CurveFault| Some((STUCK.to_owned(), fault.word()));
    let held = match pending {
        Err(fault) => warning(fault),
        Ok(fans) if !fans.is_empty() && (!curves || !matches!(current.as_ref().map(|s| s.0.as_str()), Some("curve" | STUCK))) => warning(CurveFault::NotBack(fans.into_keys().collect())),
        _ => current,
    };
    Some(State { profile: if installed { chosen.unwrap_or(Profile::Auto) } else { Profile::Auto }, installed, control, control_kept, running, held })
}

/// `olo-fans`' status line ("level=6 why=coretemp Package id 0 74°"):
/// its level and why.
pub fn status(line: &str) -> Option<(String, String)> {
    let rest = line.trim().strip_prefix("level=")?;
    Some(match rest.split_once(" why=") {
        Some((level, why)) => (level.to_owned(), why.to_owned()),
        None => (rest.to_owned(), String::new()),
    })
}

impl State {
    /// Why Olo's curve, chosen, isn't what the fans are doing (None: it
    /// is, or it isn't chosen).
    pub fn amiss(&self) -> Option<Amiss> {
        if !self.profile.ours() {
            None
        } else if !self.control {
            Some(if self.control_kept { Amiss::NextStart } else { Amiss::Driver })
        } else if !self.running {
            Some(Amiss::Stopped)
        } else {
            None
        }
    }

    /// Pending recovery and uncertain control take precedence over
    /// the selected profile, even after the service stops.
    pub fn level(&self) -> Option<(&str, &str)> {
        if let Some((level, why)) = &self.held
            && level == STUCK
        {
            return Some((level.as_str(), why.as_str()));
        }
        if !self.profile.ours() || self.amiss().is_some() {
            return None;
        }
        Some(self.held.as_ref().map_or(("auto", ""), |(level, why)| (level.as_str(), why.as_str())))
    }

    /// What the fans are doing now, in a line.
    pub fn now(&self) -> String {
        if let Some((STUCK, why)) = self.level() {
            let stopped = if self.running { "" } else { " The fan service is stopped." };
            return match CurveFault::parse(why) {
                Some(CurveFault::NotBack(f) | CurveFault::Deferred(f)) => {
                    let list = f.iter().map(u8::to_string).collect::<Vec<_>>().join(", ");
                    format!("Fan reset pending ({list}).{stopped}")
                }
                Some(CurveFault::Others) => "Another program controls the fans.".to_owned(),
                _ => format!("Fan control is unknown.{stopped}"),
            };
        }
        if self.profile == Profile::Auto {
            return "Now: left to the computer.".to_owned();
        }
        match (self.amiss(), self.level()) {
            (Some(Amiss::NextStart), _) => "Starts with the computer's next start.".to_owned(),
            (Some(amiss), _) => format!("Not in force: {}. Olo Doctor repairs it.", amiss.words()),
            (None, Some(("auto", _))) | (None, None) => "Now: all is cool, the fans left to the computer.".to_owned(),
            (None, Some(("curve", why))) => {
                if why.is_empty() {
                    "Now: the computer follows Olo's curve.".to_owned()
                } else {
                    format!("Now: the computer follows Olo's curve, {why}.")
                }
            }
            (None, Some((level, why))) => {
                let level = if level == "full-speed" { "full speed".to_owned() } else { format!("level {level} of 7") };
                // (What the service couldn't do, said as it says it.)
                if why.is_empty() { format!("Now: {level}.") } else { format!("Now: {level}, for {why}.") }
            }
        }
    }
}

/// A fan's curve as an ASUS laptop's firmware follows it: eight points,
/// each a temperature (°C) and a speed (0 to 255), both rising.
pub type Curve = [(u8, u8); 8];

/// A warning about ownership or recovery. The reason names any
/// outstanding fans. Auto alone cannot clear this warning.
pub const STUCK: &str = "stuck";

/// The hottest point a curve Olo reads from the firmware may have (°C):
/// past it the curve read is taken for a fault, not a curve.
pub const HOTTEST_POINT: u8 = 110;

/// Whether `curve`, read from the firmware, is one Olo can make an
/// earlier one from: its temperatures rising, each above 0 °C and none
/// past [`HOTTEST_POINT`], and its speeds never falling. (All eight
/// points are there: `read_curve` reads none without them.)
pub fn valid(curve: &Curve) -> bool {
    curve.iter().all(|&(t, _)| (1..=HOTTEST_POINT).contains(&t)) && curve.windows(2).all(|w| w[1].0 > w[0].0 && w[1].1 >= w[0].1)
}

/// Olo's curve at `strength` (1 Cool, 2 Cooler, 3 Coolest) from the
/// firmware's own for the power mode in force. The first point is the
/// firmware's, so an idle computer is as quiet as it was. Each point
/// after it comes sooner (4, 5 and 6 °C), and its speed is raised toward
/// full (by two thirds, five sixths and all of the way at the last
/// point, less at the ones before): the last point of Coolest is full
/// speed. (A PX13's Balanced, 2026-12-12: 2/255 at 47° to 122/255, 48%,
/// at 70°; Cool has 211 by 66°, Cooler 233 by 65°, Coolest 255 by 64°.)
///
/// The curve the firmware gives is not what it does: on its own the
/// PX13's fans held 6,100 rpm under a full load, past that curve's 48%.
/// Raised by a third, as Cool first was, Olo's curve ran them at 5,700,
/// slower than the firmware's own and the processor 5% slower with it;
/// Cool is now what Cooler was, which held 6,600.
///
/// `firmware` is a [`valid`] curve: the service checks it before it
/// calls this, and takes a fan whose curve isn't for one that failed.
pub fn earlier(firmware: &Curve, strength: u8) -> Curve {
    let strength = usize::from(strength.clamp(1, 3)) - 1;
    let (most, sooner) = ([2.0 / 3.0, 5.0 / 6.0, 1.0][strength], [4, 5, 6][strength]);
    let mut out = *firmware;
    for i in 1..8 {
        let (t, pwm) = firmware[i];
        let reach = most * i as f32 / 7.0;
        let pwm = (f32::from(pwm) + reach * (255.0 - f32::from(pwm))).round() as u8;
        let t = t.saturating_sub(sooner);
        // (Both still rising, as the firmware takes them.)
        out[i] = (t.max(out[i - 1].0.saturating_add(1)), pwm.max(out[i - 1].1));
    }
    out
}

/// The fans an ASUS laptop's curves are for (1, the processor's; 2, the
/// GPU's; 3 on some), in `dir` (`Places::curves`).
pub fn curve_fans(dir: &Path) -> Vec<u8> {
    // A partial set of files still counts. Skipping an unreadable fan
    // could let a reset of its neighbour change its curve.
    (1..=3).filter(|f| ["enable", "auto_point1_temp", "auto_point8_pwm"].iter().any(|field| dir.join(format!("pwm{f}_{field}")).try_exists().unwrap_or(true))).collect()
}

/// Fan `fan`'s curve as `dir` has it now.
pub fn read_curve(dir: &Path, fan: u8) -> Option<Curve> {
    let num = |what: &str, i: usize| std::fs::read_to_string(dir.join(format!("pwm{fan}_auto_point{i}_{what}"))).ok()?.trim().parse::<u8>().ok();
    let mut c = [(0, 0); 8];
    for (i, point) in c.iter_mut().enumerate() {
        *point = (num("temp", i + 1)?, num("pwm", i + 1)?);
    }
    Some(c)
}

/// The firmware's own curve for fan `fan` in the power mode in force:
/// the fan given back to the firmware with its curve read from it again
/// (`enable` 3), then read. Root's.
///
/// `enable` 2 gives the fan back but, where the power modes are the
/// firmware's (asus-wmi's `throttle_thermal_policy`, as on a PX13),
/// keeps the points last written: read after it, Olo's own last curve
/// came back as the firmware's, and each curve given was moved sooner
/// from the one before. Measured on a PX13 (2026-12-12): Coolest given
/// right after Cooler had 87/255 at 48 °C where it should have 69, and
/// Cool given after it ran the processor's fan at 94/255 by 48 °C and
/// full speed by 54 °C. A kernel without 3 refuses it (EINVAL): there
/// the firmware's own curve can't be known or put back, and the error
/// is `Unsupported`, so Olo leaves the fans alone.
pub fn firmware_curve(dir: &Path, fan: u8) -> std::io::Result<Curve> {
    match std::fs::write(dir.join(format!("pwm{fan}_enable")), "3") {
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => return Err(std::io::Error::new(std::io::ErrorKind::Unsupported, e)),
        r => r?,
    }
    read_curve(dir, fan).ok_or_else(|| std::io::Error::other(format!("fan {fan}'s curve can't be read")))
}

/// An ASUS laptop's fan curves as its firmware keeps them: the files in
/// `asus_custom_fan_curve`'s folder, or a test's stand-in.
pub trait Firmware {
    /// The fans it has curves for.
    fn fans(&self) -> Vec<u8>;
    /// The active custom curve, or None for confirmed firmware control.
    fn active(&self, fan: u8) -> std::io::Result<Option<Curve>>;
    /// Fan `fan`'s own curve for the power mode in force, put back and
    /// read (`firmware_curve`).
    fn own(&mut self, fan: u8) -> std::io::Result<Curve>;
    /// `curve` given for fan `fan`, and in force.
    fn give(&mut self, fan: u8, curve: &Curve) -> std::io::Result<()>;
}

/// The firmware through asus-wmi's files in `dir`.
pub struct AsusWmi(pub PathBuf);

impl Firmware for AsusWmi {
    fn fans(&self) -> Vec<u8> {
        // hwmon numbers can be reused after a device leaves.
        if std::fs::read_to_string(self.0.join("name")).is_ok_and(|n| n.trim() == "asus_custom_fan_curve") { curve_fans(&self.0) } else { Vec::new() }
    }
    fn active(&self, fan: u8) -> std::io::Result<Option<Curve>> {
        match std::fs::read_to_string(self.0.join(format!("pwm{fan}_enable")))?.trim() {
            "1" => read_curve(&self.0, fan).map(Some).ok_or_else(|| std::io::ErrorKind::InvalidData.into()),
            "2" => Ok(None),
            _ => Err(std::io::ErrorKind::InvalidData.into()),
        }
    }
    fn own(&mut self, fan: u8) -> std::io::Result<Curve> {
        firmware_curve(&self.0, fan)
    }
    fn give(&mut self, fan: u8, curve: &Curve) -> std::io::Result<()> {
        write_curve(&self.0, fan, curve)
    }
}

/// The reason a curve change or reset could not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CurveFault {
    /// Another program's curves were in force: Olo leaves them.
    Others,
    /// The kernel can't put the firmware's own curve back (`enable` 3):
    /// Olo leaves the fans to it.
    Kernel,
    /// These fans didn't take Olo's curve; every fan was given back to
    /// the firmware.
    Failed(Vec<u8>),
    /// These fans couldn't be given back to the firmware.
    NotBack(Vec<u8>),
    /// Another curve or an unreadable fan prevents a safe reset.
    Deferred(Vec<u8>),
    Unknown,
    Record,
}

impl CurveFault {
    /// As the status line says it.
    pub fn word(&self) -> String {
        let list = |fans: &[u8]| fans.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
        match self {
            CurveFault::Deferred(f) => format!("deferred:{}", list(f)),
            CurveFault::Unknown => "unknown".into(),
            CurveFault::Record => "record".into(),
            CurveFault::Others => "others".into(),
            CurveFault::Kernel => "kernel".into(),
            CurveFault::Failed(f) => format!("failed:{}", list(f)),
            CurveFault::NotBack(f) => format!("not-back:{}", list(f)),
        }
    }

    /// From the status line's `why` (None: not one of these, as a
    /// ThinkPad's service says its own).
    pub fn parse(why: &str) -> Option<CurveFault> {
        let list = |fans: &str| fans.split(',').map(|f| f.parse().ok()).collect::<Option<Vec<u8>>>();
        match why.split_once(':') {
            Some(("deferred", fans)) => list(fans).map(CurveFault::Deferred),
            None if why == "unknown" => Some(CurveFault::Unknown),
            None if why == "record" => Some(CurveFault::Record),
            None if why == "others" => Some(CurveFault::Others),
            None if why == "kernel" => Some(CurveFault::Kernel),
            Some(("failed", fans)) => list(fans).map(CurveFault::Failed),
            Some(("not-back", fans)) => list(fans).map(CurveFault::NotBack),
            _ => None,
        }
    }
}

type Pending = std::collections::BTreeMap<u8, Curve>;

/// An empty or incomplete file tells us nothing about ownership.
fn marked(path: &Path) -> Result<Pending, CurveFault> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Pending::new()),
        Err(_) => return Err(CurveFault::Record),
    };
    let rows: Vec<(u8, Curve)> = serde_json::from_slice(&bytes).map_err(|_| CurveFault::Record)?;
    let mut pending = Pending::new();
    for (fan, curve) in rows {
        if !(1..=3).contains(&fan) || !valid(&curve) || pending.insert(fan, curve).is_some() {
            return Err(CurveFault::Record);
        }
    }
    if pending.is_empty() { Err(CurveFault::Record) } else { Ok(pending) }
}

fn save(path: &Path, pending: &Pending) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if pending.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
    }
    let tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    serde_json::to_writer(&tmp, &pending.iter().collect::<Vec<_>>())?;
    // Activity and Preferences run as the signed-in user.
    tmp.as_file().set_permissions(std::fs::Permissions::from_mode(0o644))?;
    tmp.persist(path)?;
    Ok(())
}

/// A reset on one ASUS fan can disable every custom curve. Before each
/// write check the whole device, including fans we never programmed.
pub struct Keeper {
    marker: Option<PathBuf>,
    given: Pending,
}

impl Keeper {
    #[cfg(test)]
    fn new() -> Keeper {
        Keeper { marker: None, given: Pending::new() }
    }

    pub fn marked(marker: PathBuf) -> Keeper {
        Keeper { marker: Some(marker), given: Pending::new() }
    }

    pub fn ours(&self) -> bool {
        !self.given.is_empty()
    }

    fn record(&self) -> Result<(), CurveFault> {
        if let Some(path) = &self.marker {
            save(path, &self.given).map_err(|_| CurveFault::Record)?;
        }
        Ok(())
    }

    fn pending(&self) -> Vec<u8> {
        self.given.keys().copied().collect()
    }

    fn check(&mut self, firmware: &dyn Firmware, fans: &[u8]) -> Result<(), CurveFault> {
        if let Some(path) = &self.marker
            && marked(path)? != self.given
        {
            return Err(CurveFault::Record);
        }
        let mut other = false;
        let mut unknown = false;
        let mut changed = false;
        for &fan in fans {
            match firmware.active(fan) {
                Ok(Some(curve)) if self.given.get(&fan) == Some(&curve) => {}
                Ok(active) => {
                    // A different custom curve supersedes our claim. A
                    // coupled reset may already have restored this fan.
                    other |= active.is_some();
                    changed |= self.given.remove(&fan).is_some();
                }
                Err(_) => unknown = true,
            }
        }
        if changed {
            self.record()?;
        }
        if unknown || other {
            return Err(if self.ours() {
                CurveFault::Deferred(self.pending())
            } else if unknown {
                CurveFault::Unknown
            } else {
                CurveFault::Others
            });
        }
        Ok(())
    }

    /// Try each outstanding fan once. Failure on one driver need not
    /// prevent a safe reset on another.
    fn restore(&mut self, firmware: &mut dyn Firmware) -> Result<(), CurveFault> {
        for fan in self.pending() {
            let fans = firmware.fans();
            self.check(firmware, &fans)?;
            if fans.contains(&fan) && self.given.contains_key(&fan) && firmware.own(fan).is_ok() && matches!(firmware.active(fan), Ok(None)) {
                self.given.remove(&fan);
                self.record()?;
            }
        }
        if self.ours() { Err(CurveFault::NotBack(self.pending())) } else { Ok(()) }
    }

    // Giving one fan a curve can also change an earlier fan. Keep
    // another program's curves safe during any resulting rollback.
    fn verify(&mut self, firmware: &mut dyn Firmware, fans: &[u8], applied: usize) -> Result<(), CurveFault> {
        if firmware.fans() != fans {
            self.restore(firmware)?;
            return Err(CurveFault::Unknown);
        }
        self.check(firmware, fans)?;
        if self.given.len() != applied {
            self.restore(firmware)?;
            return Err(CurveFault::Unknown);
        }
        Ok(())
    }

    /// Auto and shutdown stop after recovery. For Cool, read every
    /// baseline before applying anything, since each read resets a fan.
    pub fn follow(&mut self, firmware: &mut dyn Firmware, strength: Option<u8>) -> Result<Vec<(u8, Curve)>, CurveFault> {
        if let Some(path) = &self.marker {
            self.given = marked(path)?;
        }
        self.restore(firmware)?;
        let Some(strength) = strength else { return Ok(Vec::new()) };
        let fans = firmware.fans();
        if fans.is_empty() {
            return Err(CurveFault::Unknown);
        }
        let mut curves = Vec::new();
        let mut failed = Vec::new();
        for &fan in &fans {
            if firmware.fans() != fans {
                return Err(CurveFault::Unknown);
            }
            self.check(firmware, &fans)?;
            match firmware.own(fan) {
                Ok(curve) if valid(&curve) && matches!(firmware.active(fan), Ok(None)) => curves.push((fan, earlier(&curve, strength))),
                Err(e) if e.kind() == std::io::ErrorKind::Unsupported => return Err(CurveFault::Kernel),
                _ => failed.push(fan),
            }
        }
        if !failed.is_empty() {
            return Err(CurveFault::Failed(failed));
        }
        for (i, &(fan, curve)) in curves.iter().enumerate() {
            self.verify(firmware, &fans, i)?;
            // A crash after enable must leave a record. A crash before
            // enable leaves an inactive fan, which check() drops.
            self.given.insert(fan, curve);
            if self.record().is_err() {
                self.given.remove(&fan);
                let _ = self.restore(firmware);
                return Err(CurveFault::Record);
            }
            if firmware.fans() != fans {
                self.restore(firmware)?;
                return Err(CurveFault::Unknown);
            }
            if firmware.give(fan, &curve).is_err() || !matches!(firmware.active(fan), Ok(Some(c)) if c == curve) {
                self.restore(firmware)?;
                return Err(CurveFault::Failed(vec![fan]));
            }
        }
        self.verify(firmware, &fans, curves.len())?;
        Ok(curves)
    }
}

/// `curve` given to the firmware for fan `fan`: its points, then
/// `enable` 1, which sends them. Root's.
pub fn write_curve(dir: &Path, fan: u8, curve: &Curve) -> std::io::Result<()> {
    for (i, (t, pwm)) in curve.iter().enumerate() {
        std::fs::write(dir.join(format!("pwm{fan}_auto_point{}_temp", i + 1)), t.to_string())?;
        std::fs::write(dir.join(format!("pwm{fan}_auto_point{}_pwm", i + 1)), pwm.to_string())?;
    }
    std::fs::write(dir.join(format!("pwm{fan}_enable")), "1")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(name: &str) -> (tempfile::TempDir, Places) {
        let root = crate::test_dir::new(&format!("fans-{name}-"));
        let places = Places::under(root.path());
        (root, places)
    }

    fn put(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// The service running: its pid naming a live olo-fans.
    fn runs(p: &Places) {
        put(p.pid(), "4242 17\n");
        put(p.proc().join("4242/stat"), &format!("4242 (olo-fans) S {}17 0\n", "0 ".repeat(18)));
        put(p.proc().join("4242/comm"), "olo-fans\n");
    }

    /// An ASUS ProArt PX13's curves (Balanced, read 2026-12-12): each
    /// strength keeps the idle point, comes sooner and faster after it,
    /// Coolest reaching full speed; the fans can be set with no driver
    /// option, and the service says what it's doing.
    #[test]
    fn an_asus_laptops_curves() {
        let (root, p) = tree("asus");
        let px13: Curve = [(47, 2), (49, 15), (51, 30), (57, 51), (60, 66), (63, 86), (66, 102), (70, 122)];
        let [cool, cooler, coolest] = [1, 2, 3].map(|s| earlier(&px13, s));
        for c in [cool, cooler, coolest] {
            assert_eq!(c[0], px13[0]);
            assert!(c.windows(2).all(|w| w[1].0 > w[0].0 && w[1].1 >= w[0].1), "{c:?}");
        }
        // Cool at least as fast as the firmware is on its own under a
        // full load (6,100 rpm): what was Cooler, 6,600.
        assert_eq!((cool[7], cooler[7], coolest[7]), ((66, 211), (65, 233), (64, 255)));
        for i in 1..8 {
            assert!(px13[i].1 < cool[i].1 && cool[i].1 < cooler[i].1 && cooler[i].1 < coolest[i].1, "point {i}");
        }
        // Points that crowd stay apart and rising.
        let tight: Curve = [(40, 0), (41, 10), (42, 20), (43, 30), (44, 40), (45, 50), (46, 60), (47, 70)];
        assert!(earlier(&tight, 3).windows(2).all(|w| w[1].0 > w[0].0));

        assert_eq!(look(&p), None);
        let dir = root.path().join("sys/class/hwmon/hwmon8");
        put(dir.join("name"), "asus_custom_fan_curve\n");
        for fan in [1, 2] {
            for (i, (t, pwm)) in px13.iter().enumerate() {
                put(dir.join(format!("pwm{fan}_auto_point{}_temp", i + 1)), &format!("{t}\n"));
                put(dir.join(format!("pwm{fan}_auto_point{}_pwm", i + 1)), &format!("{pwm}\n"));
            }
        }
        assert_eq!((p.curves(), curve_fans(&dir)), (Some(dir.clone()), vec![1, 2]));
        write_curve(&dir, 2, &cool).unwrap();
        assert_eq!((read_curve(&dir, 2), std::fs::read_to_string(dir.join("pwm2_enable")).unwrap()), (Some(cool), "1".to_owned()));
        // The firmware's own asked for with its points read again (3),
        // not only the fan given back (2, which keeps Olo's last curve,
        // so the next one given would be moved sooner from it).
        let enable = |fan: u8| std::fs::read_to_string(dir.join(format!("pwm{fan}_enable"))).unwrap();
        firmware_curve(&dir, 2).unwrap();
        assert_eq!(enable(2), "3");
        put(p.program(), "");
        put(p.unit(), "");
        put(p.profile(), "cool-1\n");
        runs(&p);
        put(p.status(), "level=curve why=\n4242 17\n");
        let s = look(&p).unwrap();
        assert_eq!((s.profile, s.control, s.amiss()), (Profile::Cool, true, None));
        assert_eq!(s.now(), "Now: the computer follows Olo's curve.");
    }

    /// A stand-in for the PX13's firmware: putting one fan's own curve
    /// back turns every fan's given curve off; every write counted.
    struct Px13 {
        enable: [u8; 2],
        given: [Option<Curve>; 2],
        writes: usize,
        refuses: Option<u8>,
        old_kernel: bool,
        mixed: bool,
        coupled_write: bool,
        block_record: Option<PathBuf>,
        /// Its own curves can't be put back (`enable` 3 fails).
        stuck: bool,
        /// The curve it reads back as its own.
        own: Curve,
        /// The fans in its files now (one may go).
        present: Vec<u8>,
    }
    const OWN: Curve = [(47, 2), (49, 15), (51, 30), (57, 51), (60, 66), (63, 86), (66, 102), (70, 122)];
    impl Px13 {
        fn new() -> Px13 {
            Px13 {
                enable: [2, 2],
                given: [None, None],
                writes: 0,
                refuses: None,
                old_kernel: false,
                mixed: false,
                coupled_write: false,
                block_record: None,
                stuck: false,
                own: OWN,
                present: vec![1, 2],
            }
        }
    }
    impl Firmware for Px13 {
        fn fans(&self) -> Vec<u8> {
            self.present.clone()
        }
        fn active(&self, fan: u8) -> std::io::Result<Option<Curve>> {
            let i = usize::from(fan - 1);
            match self.enable[i] {
                1 => self.given[i].map(Some).ok_or_else(|| std::io::ErrorKind::InvalidData.into()),
                2 => Ok(None),
                _ => Err(std::io::ErrorKind::InvalidData.into()),
            }
        }
        fn own(&mut self, fan: u8) -> std::io::Result<Curve> {
            if self.old_kernel || self.mixed && fan == 1 {
                return Err(std::io::ErrorKind::Unsupported.into());
            }
            if self.stuck {
                return Err(std::io::Error::other("EIO"));
            }
            self.writes += 1;
            if self.mixed {
                self.enable[1] = 2;
                self.given[1] = None;
            } else {
                (self.enable, self.given) = ([2, 2], [None, None]);
            }
            if let Some(marker) = self.block_record.take() {
                std::fs::remove_file(&marker).unwrap();
                std::fs::create_dir(marker).unwrap();
            }
            Ok(self.own)
        }
        fn give(&mut self, fan: u8, curve: &Curve) -> std::io::Result<()> {
            if self.refuses == Some(fan) {
                return Err(std::io::Error::other("EIO"));
            }
            self.writes += 1;
            if self.coupled_write && fan == 2 {
                self.enable[0] = 2;
                self.given[0] = None;
            }
            self.enable[usize::from(fan - 1)] = 1;
            self.given[usize::from(fan - 1)] = Some(*curve);
            Ok(())
        }
    }

    #[test]
    fn setting_the_last_fan_must_not_undo_the_first() {
        let (_root, p) = tree("coupled");
        std::fs::create_dir_all(p.running()).unwrap();
        let mut fw = Px13::new();
        fw.coupled_write = true;
        let result = Keeper::marked(p.marker()).follow(&mut fw, Some(1));
        assert_eq!(result, Err(CurveFault::Unknown));
        assert_eq!(fw.enable, [2, 2]);
        assert!(!p.marker().exists());
    }

    #[test]
    fn another_program_can_take_one_fan_while_the_other_is_pending() {
        let (_root, p) = tree("pending");
        std::fs::create_dir_all(p.running()).unwrap();
        let mut fw = Px13::new();
        let mut keeper = Keeper::marked(p.marker());
        keeper.follow(&mut fw, Some(1)).unwrap();
        fw.present = vec![1];
        assert_eq!(keeper.follow(&mut fw, None), Err(CurveFault::NotBack(vec![2])));
        fw.give(1, &OWN).unwrap();
        let before = fw.writes;
        for request in [None, Some(2)] {
            assert!(keeper.follow(&mut fw, request).is_err());
            assert_eq!(fw.writes, before, "resetting either fan would erase the other program's curve");
        }
        fw.present.push(2);
        fw.give(2, &earlier(&OWN, 1)).unwrap();
        let mut restarted = Keeper::marked(p.marker());
        assert!(restarted.follow(&mut fw, None).is_err());
        assert_eq!(fw.given, [Some(OWN), Some(earlier(&OWN, 1))]);
        fw.enable[0] = 2;
        restarted.follow(&mut fw, None).unwrap();
        assert!(!p.marker().exists());
    }

    #[test]
    fn a_different_curve_on_a_recorded_fan_belongs_to_someone_else() {
        let (_root, p) = tree("changed");
        std::fs::create_dir_all(p.running()).unwrap();
        let mut fw = Px13::new();
        Keeper::marked(p.marker()).follow(&mut fw, Some(1)).unwrap();
        fw.give(1, &OWN).unwrap();
        let before = fw.writes;
        assert_eq!(Keeper::marked(p.marker()).follow(&mut fw, None), Err(CurveFault::Deferred(vec![2])));
        assert_eq!(fw.writes, before);
        assert_eq!(look(&p).unwrap().level(), Some((STUCK, "not-back:2")));
    }

    #[test]
    fn unknown_ownership_is_never_permission() {
        let (_root, p) = tree("unknown");
        let mut fw = Px13::new();
        fw.give(1, &OWN).unwrap();
        for text in ["", "1,2", "unknown"] {
            put(p.marker(), text);
            assert!(Keeper::marked(p.marker()).follow(&mut fw, None).is_err());
            assert_eq!(fw.given[0], Some(OWN));
            assert_eq!(std::fs::read_to_string(p.marker()).unwrap(), text);
        }
        std::fs::remove_file(p.marker()).unwrap();
        std::fs::create_dir(p.marker()).unwrap();
        let mut fw = Px13::new();
        assert!(Keeper::marked(p.marker()).follow(&mut fw, Some(2)).is_err());
        assert_eq!(fw.writes, 0);
    }

    #[test]
    fn an_unreadable_fan_blocks_a_coupled_reset() {
        let (_root, p) = tree("read");
        std::fs::create_dir_all(p.running()).unwrap();
        let mut fw = Px13::new();
        let mut keeper = Keeper::marked(p.marker());
        keeper.follow(&mut fw, Some(1)).unwrap();
        fw.enable[1] = 0;
        let writes = fw.writes;
        assert!(keeper.follow(&mut fw, None).is_err());
        assert_eq!(fw.writes, writes);
        fw.enable[1] = 1;
        keeper.follow(&mut fw, None).unwrap();
        assert_eq!(fw.enable, [2, 2]);
    }

    #[test]
    fn a_service_cannot_claim_success_if_it_cannot_save_or_clear_its_record() {
        let (_root, p) = tree("record");
        let mut fw = Px13::new();
        let mut keeper = Keeper::marked(p.marker());
        // No runtime directory. Even the first curve must wait.
        assert!(keeper.follow(&mut fw, Some(1)).is_err());
        assert_eq!(fw.given, [None, None]);
        fw.present = vec![1];
        std::fs::create_dir_all(p.running()).unwrap();
        keeper.follow(&mut fw, Some(1)).unwrap();
        let previous = std::fs::read(p.marker()).unwrap();
        // The marker becomes unwritable during the last hardware reset.
        fw.block_record = Some(p.marker());
        assert!(keeper.follow(&mut fw, None).is_err());
        assert_eq!(fw.enable, [2, 2]);
        std::fs::remove_dir(p.marker()).unwrap();
        std::fs::write(p.marker(), previous).unwrap();
        let before = fw.writes;
        Keeper::marked(p.marker()).follow(&mut fw, None).unwrap();
        assert_eq!(fw.writes, before);
        assert!(!p.marker().exists());
    }

    #[test]
    fn one_unsupported_reset_still_allows_a_safe_return_of_the_other_fan() {
        let (_root, p) = tree("mixed");
        std::fs::create_dir_all(p.running()).unwrap();
        let mut fw = Px13::new();
        let mut keeper = Keeper::marked(p.marker());
        keeper.follow(&mut fw, Some(1)).unwrap();
        fw.mixed = true;
        assert_eq!(keeper.follow(&mut fw, Some(2)), Err(CurveFault::NotBack(vec![1])));
        assert_eq!(fw.enable, [1, 2]);
    }

    #[test]
    fn a_pending_warning_survives_a_missing_status_and_a_missing_device() {
        let (root, p) = asus_tree("hidden");
        let mut fw = Px13::new();
        Keeper::marked(p.marker()).follow(&mut fw, Some(2)).unwrap();
        runs(&p);
        assert_eq!(look(&p).unwrap().level(), Some((STUCK, "not-back:1,2")));
        put(p.status(), "level=curve why=\n4242 16\n");
        assert_eq!(look(&p).unwrap().level(), Some((STUCK, "not-back:1,2")));
        put(p.status(), "level=curve why=\n4242 17\n");
        std::fs::rename(p.hwmon(), root.path().join("gone")).unwrap();
        assert_eq!(look(&p).unwrap().level(), Some((STUCK, "not-back:1,2")));
    }

    #[test]
    fn a_reused_pid_does_not_make_a_stopped_service_look_alive() {
        let (_root, p) = asus_tree("stale");
        runs(&p);
        put(p.status(), "level=curve why=\n4242 17\n");
        assert!(look(&p).unwrap().running);
        put(p.proc().join("4242/stat"), &format!("4242 (olo-fans) S {}99 0\n", "0 ".repeat(18)));
        assert!(!look(&p).unwrap().running);
    }

    /// Installing the service with Auto writes nothing; Cool leaves
    /// another program's curves alone, and a kernel that can't put the
    /// firmware's own back leaves the fans to it.
    #[test]
    fn the_fans_are_left_alone_unless_olo_can_give_them_back() {
        let mut fw = Px13::new();
        assert_eq!(Keeper::new().follow(&mut fw, None), Ok(vec![]));
        assert_eq!(fw.writes, 0);
        fw.enable = [2, 1];
        fw.given[1] = Some(OWN);
        assert_eq!(Keeper::new().follow(&mut fw, Some(1)), Err(CurveFault::Others));
        assert_eq!((fw.writes, fw.enable), (0, [2, 1]));
        let mut fw = Px13 { old_kernel: true, ..Px13::new() };
        assert_eq!(Keeper::new().follow(&mut fw, Some(1)), Err(CurveFault::Kernel));
        assert_eq!((fw.writes, fw.given), (0, [None, None]));
        for fault in [CurveFault::Others, CurveFault::Kernel, CurveFault::Failed(vec![2]), CurveFault::NotBack(vec![1, 2])] {
            assert_eq!(CurveFault::parse(&fault.word()), Some(fault));
        }
    }

    /// Every fan ends on Olo's curve, though the PX13's firmware drops
    /// the first as the second's own is read; one fan refusing puts
    /// every fan back and names it; Auto puts back what Olo gave.
    #[test]
    fn every_fan_on_olos_curve_or_every_fan_back() {
        let mut fw = Px13::new();
        let mut keeper = Keeper::new();
        keeper.follow(&mut fw, Some(1)).unwrap();
        assert_eq!((fw.given, keeper.ours()), ([Some(earlier(&OWN, 1)); 2], true));
        assert_eq!(keeper.follow(&mut fw, None), Ok(vec![]));
        assert_eq!((fw.enable, keeper.ours()), ([2, 2], false));

        let mut fw = Px13 { refuses: Some(2), ..Px13::new() };
        assert_eq!(keeper.follow(&mut fw, Some(2)), Err(CurveFault::Failed(vec![2])));
        assert_eq!((fw.given, fw.enable, keeper.ours()), ([None, None], [2, 2], false));
    }

    /// A fan that can't be given back as the service ends keeps the
    /// marker, so the service started again on Auto knows the curve is
    /// its own (not another program's), gives every fan back once the
    /// firmware takes it, and only then removes the marker.
    #[test]
    fn a_curve_left_at_the_end_is_given_back_after_a_restart() {
        let (root, _) = tree("marker");
        let marker = root.path().join("curves");
        let mut fw = Px13::new();
        let mut keeper = Keeper::marked(marker.clone());
        keeper.follow(&mut fw, Some(1)).unwrap();
        assert!(marker.exists());
        // Ending: the firmware won't take its own curves back.
        fw.stuck = true;
        assert_eq!(keeper.follow(&mut fw, None), Err(CurveFault::NotBack(vec![1, 2])));
        assert!(marker.exists(), "Olo's curve is still on the fans");
        drop(keeper);

        // Started again, on Auto: still refused, then taken.
        let mut keeper = Keeper::marked(marker.clone());
        assert_eq!(keeper.follow(&mut fw, None), Err(CurveFault::NotBack(vec![1, 2])));
        assert!(marker.exists());
        fw.stuck = false;
        assert_eq!(keeper.follow(&mut fw, None), Ok(vec![]));
        assert_eq!((fw.enable, fw.given, marker.exists()), ([2, 2], [None, None], false));
    }

    /// A curve read from the firmware that isn't one (falling, past the
    /// hottest point, or at 255 °C, where adding a degree would overflow)
    /// is a fan that failed: every fan goes back to the firmware.
    #[test]
    fn a_curve_that_isnt_one_puts_every_fan_back() {
        let falling = [(47, 2), (49, 15), (48, 30), (57, 51), (60, 66), (63, 86), (66, 102), (70, 122)];
        let hot = [(47, 2), (49, 15), (51, 30), (57, 51), (60, 66), (63, 86), (66, 102), (255, 122)];
        let slower = [(47, 2), (49, 15), (51, 30), (57, 51), (60, 40), (63, 86), (66, 102), (70, 122)];
        for own in [falling, hot, slower] {
            let mut fw = Px13 { own, ..Px13::new() };
            let mut keeper = Keeper::new();
            assert_eq!(keeper.follow(&mut fw, Some(3)), Err(CurveFault::Failed(vec![1, 2])), "{own:?}");
            assert_eq!((fw.given, fw.enable, keeper.ours()), ([None, None], [2, 2], false));
        }
        assert!(valid(&OWN) && valid(&earlier(&OWN, 3)));
    }

    /// A tree with an ASUS laptop's curves and the service's files, as
    /// `look` reads them.
    fn asus_tree(name: &str) -> (tempfile::TempDir, Places) {
        let (root, places) = tree(name);
        put(root.path().join("sys/class/hwmon/hwmon7/name"), "asus_custom_fan_curve\n");
        put(places.program(), "");
        put(places.unit(), "");
        std::fs::create_dir_all(places.running()).unwrap();
        (root, places)
    }

    /// The service running, stopped cleanly and stopped with a fan it
    /// couldn't give back, as Preferences and Activity read them: the
    /// folder is kept when it stops, so only its pid says it runs, and a
    /// fan left on Olo's curve is named until it's back.
    #[test]
    fn a_stopped_service_is_told_from_a_running_one() {
        let (_root, places) = asus_tree("stopped");
        put(places.profile(), "cool-1\n");
        let mut fw = Px13::new();
        let mut keeper = Keeper::marked(places.marker());
        keeper.follow(&mut fw, Some(1)).unwrap();
        // Running: its pid names a live olo-fans.
        runs(&places);
        put(places.status(), "level=curve why=fan 1 82% by 64°\n4242 17\n");
        let s = look(&places).unwrap();
        assert_eq!((s.running, s.level()), (true, Some(("curve", "fan 1 82% by 64°"))));

        // A failed stop: the firmware won't take its curves back; the
        // status and the pid go, the marker names the fans.
        fw.stuck = true;
        assert_eq!(keeper.follow(&mut fw, None), Err(CurveFault::NotBack(vec![1, 2])));
        std::fs::remove_file(places.status()).unwrap();
        std::fs::remove_file(places.pid()).unwrap();
        let s = look(&places).unwrap();
        assert_eq!((s.running, s.level()), (false, Some((STUCK, "not-back:1,2"))));
        assert!(s.now().contains("1, 2") && s.now().contains("stopped"), "{}", s.now());
        // A pid left by a crash names no live olo-fans: still stopped.
        put(places.pid(), "4243\n");
        assert!(!look(&places).unwrap().running);
        std::fs::remove_file(places.pid()).unwrap();

        // Started again on Auto: the firmware takes it now, and a clean
        // stop leaves nothing said.
        put(places.profile(), "auto\n");
        fw.stuck = false;
        let mut keeper = Keeper::marked(places.marker());
        assert_eq!(keeper.follow(&mut fw, None), Ok(vec![]));
        let s = look(&places).unwrap();
        assert_eq!((s.running, s.level(), places.marker().exists()), (false, None, false));
    }

    /// A fan that goes from the files before it's given back stays
    /// pending, named, until it's back on the firmware's curve; and a
    /// driver that stops putting the firmware's curve back leaves Olo's
    /// fans pending, not the kernel's to keep.
    #[test]
    fn a_fan_that_goes_stays_pending_until_it_is_back() {
        let (_root, places) = tree("gone");
        std::fs::create_dir_all(places.running()).unwrap();
        let mut fw = Px13::new();
        let mut keeper = Keeper::marked(places.marker());
        keeper.follow(&mut fw, Some(1)).unwrap();
        fw.present = vec![1];
        assert_eq!(keeper.follow(&mut fw, None), Err(CurveFault::NotBack(vec![2])));
        assert_eq!(marked(&places.marker()).unwrap(), Pending::from([(2, earlier(&OWN, 1))]));
        // (Nor is Olo's curve given again while it's gone.)
        assert_eq!(keeper.follow(&mut fw, Some(1)), Err(CurveFault::NotBack(vec![2])));
        assert_eq!(fw.enable, [2, 2], "no curve given while fan 2 is gone");
        fw.present = vec![1, 2];
        assert_eq!(keeper.follow(&mut fw, None), Ok(vec![]));
        assert!(!places.marker().exists() && !keeper.ours());

        let mut fw = Px13::new();
        keeper.follow(&mut fw, Some(2)).unwrap();
        fw.old_kernel = true;
        assert_eq!(keeper.follow(&mut fw, Some(3)), Err(CurveFault::NotBack(vec![1, 2])));
        assert_eq!(keeper.follow(&mut fw, None), Err(CurveFault::NotBack(vec![1, 2])));
        assert_eq!(marked(&places.marker()).unwrap().keys().copied().collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn nothing_to_choose_without_a_thinkpads_fan() {
        let scratch = crate::test_dir::new("fans-");
        let places = Places::under(scratch.path());
        assert_eq!(look(&places), None);
    }

    #[test]
    fn the_profile_is_the_firmwares_until_the_service_is_there() {
        let scratch = crate::test_dir::new("fans-");
        let p = Places::under(scratch.path());
        put(p.fan(), "status:\t\tenabled\nspeed:\t\t2880\nlevel:\t\tauto\n");
        put(p.fan_control(), "Y\n");
        // (A word left by an install since removed means nothing.)
        put(p.profile(), "cool\n");
        let s = look(&p).unwrap();
        assert_eq!((s.profile, s.installed, s.control, s.held.clone()), (Profile::Auto, false, true, None));
        assert_eq!((s.now(), s.amiss(), s.level()), ("Now: left to the computer.".to_owned(), None, None));
        put(p.program(), "");
        put(p.unit(), "");
        // Chosen, and its service not running.
        let s = look(&p).unwrap();
        assert_eq!((s.amiss(), s.level()), (Some(Amiss::Stopped), None));
        assert_eq!(s.now(), "Not in force: the fan service isn't running. Olo Doctor repairs it.");
        // Running, and saying nothing yet (an older service until its
        // first change of level): the fans are the firmware's for now,
        // which isn't "not running".
        runs(&p);
        let s = look(&p).unwrap();
        assert_eq!((s.running, s.amiss(), s.level()), (true, None, Some(("auto", ""))));
        assert_eq!(s.now(), "Now: all is cool, the fans left to the computer.");
        put(p.status(), "level=4 why=19 W\n4242 17\n");
        let s = look(&p).unwrap();
        // (Its file says "cool", the word there was before the three.)
        assert_eq!((s.profile, s.installed), (Profile::Cooler, true));
        assert_eq!(s.now(), "Now: level 4 of 7, for 19 W.");
        put(p.status(), "level=auto why=\n4242 17\n");
        assert_eq!(look(&p).unwrap().now(), "Now: all is cool, the fans left to the computer.");
        put(p.status(), "level=full-speed why=SEN1 66°\n4242 17\n");
        assert_eq!(look(&p).unwrap().now(), "Now: full speed, for SEN1 66°.");
        // The driver doesn't take levels (loaded without fan_control=1):
        // whatever the service says, nothing is set. Not until someone
        // tells the driver; from the next start once it's told.
        put(p.fan_control(), "N\n");
        let s = look(&p).unwrap();
        assert_eq!((s.amiss(), s.level()), (Some(Amiss::Driver), None));
        assert_eq!(s.now(), "Not in force: the fans' driver doesn't let them be set. Olo Doctor repairs it.");
        put(p.modprobe(), CONF);
        let s = look(&p).unwrap();
        assert_eq!((s.amiss(), s.control_kept), (Some(Amiss::NextStart), true));
        assert_eq!(s.now(), "Starts with the computer's next start.");
        put(p.profile(), "auto\n");
        assert_eq!(look(&p).unwrap().profile, Profile::Auto);
    }

    /// What a look costs (Activity Monitor takes one with each sample,
    /// Preferences every five seconds): `cargo test --release -p
    /// olo-system look_costs -- --ignored --nocapture`, on a ThinkPad.
    #[test]
    #[ignore]
    fn look_costs() {
        let places = Places::here();
        let n = 20_000;
        let began = std::time::Instant::now();
        let mut found = 0;
        for _ in 0..n {
            found += look(&places).is_some() as u32;
        }
        let each = began.elapsed().as_secs_f64() * 1e6 / n as f64;
        let began = std::time::Instant::now();
        for _ in 0..n {
            found += std::fs::read_to_string(places.fan_control()).is_ok() as u32;
        }
        let one = began.elapsed().as_secs_f64() * 1e6 / n as f64;
        println!("look: {each:.1} µs; the driver's fan_control read alone: {one:.1} µs ({found})");
    }

    #[test]
    fn words() {
        // (The one word there was before the three: its curve, Cooler.)
        assert_eq!(Profile::parse("cool\n"), Some(Profile::Cooler));
        assert_eq!(Profile::parse("full"), None);
        for p in Profile::ALL {
            assert_eq!(Profile::parse(p.word()), Some(p));
        }
        assert_eq!(Profile::ALL.map(|p| (p.label(), p.ours())), [("Auto", false), ("Cool", true), ("Cooler", true), ("Coolest", true)]);
        assert_eq!(status("level=6 why=coretemp Package id 0 74°"), Some(("6".into(), "coretemp Package id 0 74°".into())));
        assert_eq!(status("nothing"), None);
    }
}
