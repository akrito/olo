//! The processors' power: the three operating modes control each
//! processor's governor and energy preference (cpufreq's
//! `scaling_governor` and `energy_performance_preference`), turbo
//! (intel_pstate's `no_turbo`, else cpufreq's `boost`) and the firmware's
//! platform profile (its power limits and fans). Read without root
//! ([`caps`]); applied by `olo-gpu-tune` (root) as the power mode or the
//! power supply changes ([`apply`]).
//!
//! The governor adapts to the frequency driver. The global Intel HWP floor
//! is released before applying the ceiling. Low Latency enables HWP's
//! short I/O-wakeup boost; the CPU can idle between bursts. A driver with
//! no energy preference (apple-cpufreq, acpi-cpufreq) has Fastest's
//! speed from the performance governor instead.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The processors' preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CpuPreset {
    /// Slower, favouring energy: no turbo, the firmware's low-power limits.
    Saving,
    /// Fast when there's work, frugal when there isn't.
    #[default]
    Balanced,
    /// As fast as they go.
    Fastest,
}

impl CpuPreset {
    pub const ALL: [CpuPreset; 3] = [CpuPreset::Saving, CpuPreset::Balanced, CpuPreset::Fastest];

    pub fn name(self) -> &'static str {
        match self {
            CpuPreset::Saving => "Saving Power",
            CpuPreset::Balanced => "Balanced",
            CpuPreset::Fastest => "Fastest",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            CpuPreset::Saving => "saving",
            CpuPreset::Balanced => "balanced",
            CpuPreset::Fastest => "fastest",
        }
    }

    pub fn parse(s: &str) -> Option<CpuPreset> {
        CpuPreset::ALL.into_iter().find(|p| p.id() == s)
    }

    fn governor(self, driver: &str, offered: &str, has_energy_preferences: bool) -> Option<&'static str> {
        let choices: &[&str] = if matches!(driver, "intel_pstate" | "amd-pstate-epp") {
            &["powersave"]
        } else if self == CpuPreset::Fastest && !has_energy_preferences {
            // No energy preference to ask for speed with: each core at its
            // top clock while it runs (it still idles between), or Fastest
            // would be Balanced (as it was on a MacBook Pro 14", M1 Pro,
            // 2026-12-11). tuned's throughput-performance does the same.
            &["performance", "schedutil", "ondemand", "conservative"]
        } else {
            // Generic powersave fixes a CPU at its lowest frequency.
            &["schedutil", "ondemand", "conservative"]
        };
        choices.iter().copied().find(|c| offered.split_whitespace().any(|g| g == *c))
    }

    /// The energy preferences it asks for, best first (the first the
    /// processors offer is taken).
    fn energy(self) -> &'static [&'static str] {
        match self {
            CpuPreset::Saving => &["power", "balance_power"],
            CpuPreset::Balanced => &["balance_performance", "default"],
            CpuPreset::Fastest => &["performance"],
        }
    }

    /// The energy preferences it asks for on battery: Balanced's leans
    /// to saving, as the daemon's own Balanced does then (tuned's
    /// balanced-battery).
    fn energy_on(self, on_battery: bool) -> &'static [&'static str] {
        match self {
            CpuPreset::Balanced if on_battery => &["balance_power", "balance_performance", "default"],
            p => p.energy(),
        }
    }

    fn turbo(self) -> bool {
        self != CpuPreset::Saving
    }

    /// All three policies permit their full operating range within the thermal budget.
    pub fn top(self) -> u8 {
        100
    }

    /// The firmware's platform profile it asks for.
    fn platform(self) -> &'static [&'static str] {
        match self {
            CpuPreset::Saving => &["low-power", "quiet", "cool"],
            CpuPreset::Balanced => &["balanced"],
            CpuPreset::Fastest => &["performance"],
        }
    }
}

/// What the processors allow, and how they're set now.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CpuCaps {
    /// cpufreq's driver ("intel_pstate", "amd-pstate-epp").
    pub driver: String,
    pub governor: String,
    /// The energy preferences offered (none: no energy preference).
    pub preferences: Vec<String>,
    pub preference: String,
    /// Turbo can be switched, and whether it's on.
    pub turbo_switch: bool,
    pub turbo: bool,
    /// The firmware's platform profiles offered, and the one now.
    pub platforms: Vec<String>,
    pub platform: String,
    /// Their top speed now, in percent of the fastest they go (None:
    /// it can't be set here).
    #[serde(default)]
    pub top: Option<u8>,
    /// Global Intel HWP floor, read separately from the cpufreq policy floor.
    #[serde(default)]
    pub floor: Option<u8>,
}

/// The top speeds offered, in percent.
pub const TOPS: [u8; 6] = [100, 90, 80, 75, 60, 50];

/// Where the processors' and firmware's knobs are (sysfs's), for tests.
pub struct Sys {
    pub cpu: PathBuf,
    pub firmware: PathBuf,
}

impl Default for Sys {
    fn default() -> Sys {
        Sys { cpu: PathBuf::from("/sys/devices/system/cpu"), firmware: PathBuf::from("/sys/firmware/acpi") }
    }
}

fn read(p: impl AsRef<Path>) -> String {
    std::fs::read_to_string(p).map(|s| s.trim().to_owned()).unwrap_or_default()
}

impl Sys {
    /// Each processor's cpufreq folder.
    fn policies(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(self.cpu.join("cpufreq"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("policy")))
            .collect();
        v.sort();
        v
    }

    fn turbo_file(&self) -> Option<(PathBuf, bool)> {
        // (intel_pstate's says "no turbo"; cpufreq's says "boost".)
        let no_turbo = self.cpu.join("intel_pstate/no_turbo");
        if no_turbo.exists() {
            return Some((no_turbo, true));
        }
        let boost = self.cpu.join("cpufreq/boost");
        boost.exists().then_some((boost, false))
    }

    /// intel_pstate's cap on every processor, in percent of its fastest
    /// (turbo's), if it's the driver.
    fn max_perf(&self) -> Option<PathBuf> {
        let f = self.cpu.join("intel_pstate/max_perf_pct");
        f.exists().then_some(f)
    }

    /// The top speed now: intel_pstate's cap, else the first processor's
    /// highest clock allowed against its highest.
    fn top(&self, first: &Path) -> Option<u8> {
        if let Some(f) = self.max_perf() {
            return read(f).parse().ok();
        }
        let (now, max) = (read(first.join("scaling_max_freq")).parse::<u64>().ok()?, read(first.join("cpuinfo_max_freq")).parse::<u64>().ok()?);
        (max > 0).then(|| ((now * 100 + max / 2) / max).min(100) as u8)
    }

    /// What they allow (None: no cpufreq here).
    pub fn caps(&self) -> Option<CpuCaps> {
        self.policies().first().map(|first| self.caps_for(first))
    }

    fn caps_for(&self, first: &Path) -> CpuCaps {
        let (turbo_switch, turbo) = match self.turbo_file() {
            Some((f, inverted)) => (true, (read(&f) == "1") != inverted),
            None => (false, true),
        };
        let words = |p: PathBuf| read(p).split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        CpuCaps {
            driver: read(first.join("scaling_driver")),
            governor: read(first.join("scaling_governor")),
            preferences: words(first.join("energy_performance_available_preferences")),
            preference: read(first.join("energy_performance_preference")),
            turbo_switch,
            turbo,
            platforms: words(self.firmware.join("platform_profile_choices")),
            platform: read(self.firmware.join("platform_profile")),
            top: self.top(first),
            floor: read(self.cpu.join("intel_pstate/min_perf_pct")).parse().ok(),
        }
    }

    /// `preset` set on every processor and the firmware, and their top
    /// speed `top` percent (root), as it should be on battery or not:
    /// what each write did, or why it couldn't.
    pub fn apply(&self, preset: CpuPreset, top: u8, on_battery: bool) -> Vec<Result<String, String>> {
        let mut out = Vec::new();
        let policies = self.policies();
        let Some(first) = policies.first() else {
            return vec![Err("no cpufreq here".into())];
        };
        let caps = self.caps_for(first);
        let write = |path: &Path, value: &str| std::fs::write(path, value).map_err(|e| format!("{}: {e}", path.display()));
        // The governor first: the energy preference can't be written
        // under the performance governor.
        let governors = read(first.join("scaling_available_governors"));
        if let Some(governor) = preset.governor(&caps.driver, &governors, !caps.preferences.is_empty()) {
            let failed: Vec<String> = policies.iter().filter_map(|p| write(&p.join("scaling_governor"), governor).err()).collect();
            out.push(if failed.is_empty() { Ok(format!("governor {governor}")) } else { Err(failed.join("; ")) });
        }
        if let Some(pref) = preset.energy_on(on_battery).iter().find(|e| caps.preferences.iter().any(|p| p == *e)) {
            let failed: Vec<String> = policies.iter().filter_map(|p| write(&p.join("energy_performance_preference"), pref).err()).collect();
            out.push(if failed.is_empty() { Ok(format!("energy preference {pref}")) } else { Err(failed.join("; ")) });
        }
        if let Some((file, inverted)) = self.turbo_file() {
            let on = preset.turbo();
            out.push(write(&file, if on != inverted { "1" } else { "0" }).map(|()| format!("turbo {}", if on { "on" } else { "off" })));
        }
        if let Some(p) = preset.platform().iter().find(|p| caps.platforms.iter().any(|c| c == *p)) {
            out.push(write(&self.firmware.join("platform_profile"), p).map(|()| format!("platform profile {p}")));
        }
        let floor = self.cpu.join("intel_pstate/min_perf_pct");
        if floor.exists() {
            // The kernel clamps zero to the hardware floor. Release TuneD's
            // old minimum before writing the ceiling (each clamps the other).
            out.push(write(&floor, "0").map(|()| format!("minimum performance {}%", read(&floor))));
        }
        let boost = self.cpu.join("intel_pstate/hwp_dynamic_boost");
        if boost.exists() {
            // HWP raises the minimum temporarily after an I/O wakeup.
            out.push(write(&boost, if preset == CpuPreset::Fastest { "1" } else { "0" }).map(|()| "dynamic HWP boost set".into()));
        }
        out.push(self.set_top(&policies, top));
        out
    }

    /// The top speed: intel_pstate's cap (it keeps it at least its
    /// floor, `min_perf_pct`, which the daemon's Performance raises to
    /// 100 and puts back as it leaves), else each processor's highest
    /// clock allowed.
    pub fn limit(&self, top: u8) -> Result<String, String> {
        self.set_top(&self.policies(), top)
    }

    fn set_top(&self, policies: &[PathBuf], top: u8) -> Result<String, String> {
        let top = top.clamp(10, 100);
        let write = |path: &Path, value: &str| std::fs::write(path, value).map_err(|e| format!("{}: {e}", path.display()));
        if let Some(f) = self.max_perf() {
            write(&f, &top.to_string())?;
            let actual = read(&f);
            return if actual == top.to_string() { Ok(format!("top speed {top}%")) } else { Err(format!("requested {top}% ceiling, driver reports {actual}%")) };
        }
        let failed: Vec<String> = policies
            .iter()
            .filter_map(|p| {
                let max: u64 = read(p.join("cpuinfo_max_freq")).parse().ok()?;
                write(&p.join("scaling_max_freq"), &(max * u64::from(top) / 100).to_string()).err()
            })
            .collect();
        if failed.is_empty() { Ok(format!("top speed {top}%")) } else { Err(failed.join("; ")) }
    }
}

/// What the processors allow (None: no cpufreq here).
pub fn caps() -> Option<CpuCaps> {
    Sys::default().caps()
}

/// `preset` set with its top speed `top` percent, as it should be on
/// battery or not (root).
pub fn apply(preset: CpuPreset, top: u8, on_battery: bool) -> Vec<Result<String, String>> {
    Sys::default().apply(preset, top, on_battery)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(root: &Path) -> Sys {
        let w = |p: &str, t: &str| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        };
        for k in 0..2 {
            let d = format!("cpu/cpufreq/policy{k}");
            w(&format!("{d}/scaling_driver"), "intel_pstate\n");
            w(&format!("{d}/scaling_governor"), "performance\n");
            w(&format!("{d}/scaling_available_governors"), "performance powersave\n");
            w(&format!("{d}/energy_performance_preference"), "performance\n");
            w(&format!("{d}/energy_performance_available_preferences"), "default performance balance_performance balance_power power \n");
        }
        w("cpu/intel_pstate/min_perf_pct", "90\n");
        w("cpu/intel_pstate/hwp_dynamic_boost", "0\n");
        w("cpu/intel_pstate/no_turbo", "0\n");
        w("cpu/intel_pstate/max_perf_pct", "100\n");
        w("firmware/platform_profile", "performance\n");
        w("firmware/platform_profile_choices", "low-power balanced performance\n");
        Sys { cpu: root.join("cpu"), firmware: root.join("firmware") }
    }

    #[test]
    fn each_preset_sets_what_the_daemon_s_modes_do() {
        let scratch = crate::test_dir::new("cpu-");
        let sys = fake(scratch.path());
        let c = sys.caps().unwrap();
        assert_eq!((c.driver.as_str(), c.governor.as_str(), c.turbo, c.platform.as_str()), ("intel_pstate", "performance", true, "performance"));
        let all_ok = |r: Vec<Result<String, String>>| r.iter().all(Result::is_ok);
        assert!(all_ok(sys.apply(CpuPreset::Saving, 100, false)));
        let c = sys.caps().unwrap();
        assert_eq!((c.governor.as_str(), c.preference.as_str(), c.turbo, c.platform.as_str(), c.top), ("powersave", "power", false, "low-power", Some(100)));
        assert!(all_ok(sys.apply(CpuPreset::Balanced, CpuPreset::Balanced.top(), false)));
        let c = sys.caps().unwrap();
        assert_eq!((c.governor.as_str(), c.preference.as_str(), c.turbo, c.platform.as_str(), c.top), ("powersave", "balance_performance", true, "balanced", Some(100)));
        // On battery Balanced leans to saving, as tuned's balanced-battery.
        assert!(all_ok(sys.apply(CpuPreset::Balanced, 75, true)));
        assert_eq!(sys.caps().unwrap().preference, "balance_power");
        assert!(all_ok(sys.apply(CpuPreset::Fastest, 100, false)));
        let c = sys.caps().unwrap();
        // (The performance governor holds the preference at performance
        // itself: it's left alone.)
        assert_eq!((c.governor.as_str(), c.turbo, c.platform.as_str(), c.top), ("powersave", true, "performance", Some(100)));
    }

    #[test]
    fn dynamic_profiles_release_the_old_floor_and_select_short_latency_boost() {
        let scratch = crate::test_dir::new("cpu-");
        let sys = fake(scratch.path());
        assert!(sys.apply(CpuPreset::Fastest, 100, false).iter().all(Result::is_ok));
        assert_eq!(sys.caps().unwrap().floor, Some(0)); // Hardware clamps this to its native floor.
        assert_eq!(sys.caps().unwrap().preference, "performance");
        assert_eq!(read(sys.cpu.join("intel_pstate/hwp_dynamic_boost")), "1");
        assert!(sys.apply(CpuPreset::Balanced, 100, true).iter().all(Result::is_ok));
        assert_eq!(read(sys.cpu.join("intel_pstate/hwp_dynamic_boost")), "0");
        assert_eq!(CpuPreset::Balanced.governor("acpi-cpufreq", "performance powersave schedutil", false), Some("schedutil"));
    }
    /// An Apple silicon Mac's processors (a MacBook Pro 14", M1 Pro, as
    /// read on 2026-12-11): apple-cpufreq, one efficiency cluster and two
    /// performance clusters, cpufreq's `boost`, no energy preference and
    /// no platform profile. Each preset sets something of its own: Fastest
    /// wrote what Balanced did (schedutil, boost on) before.
    #[test]
    fn apple_silicons_three_presets_differ() {
        let scratch = crate::test_dir::new("cpu-");
        let root = scratch.path();
        let w = |p: &str, t: &str| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        };
        for (k, max) in [(0, "2064000"), (2, "3036000"), (6, "3036000")] {
            let d = format!("cpu/cpufreq/policy{k}");
            w(&format!("{d}/scaling_driver"), "apple-cpufreq\n");
            w(&format!("{d}/scaling_governor"), "performance\n");
            w(&format!("{d}/scaling_available_governors"), "conservative ondemand userspace powersave performance schedutil\n");
            w(&format!("{d}/cpuinfo_max_freq"), &format!("{max}\n"));
            w(&format!("{d}/scaling_max_freq"), &format!("{max}\n"));
        }
        w("cpu/cpufreq/boost", "0\n");
        std::fs::create_dir_all(root.join("firmware")).unwrap();
        let sys = Sys { cpu: root.join("cpu"), firmware: root.join("firmware") };
        let state = |preset| {
            let ok = sys.apply(preset, 100, false).iter().all(Result::is_ok);
            let c = sys.caps().unwrap();
            let governors: Vec<String> = ["policy0", "policy2", "policy6"].iter().map(|p| read(root.join("cpu/cpufreq").join(p).join("scaling_governor"))).collect();
            (ok, governors.join(" "), c.turbo, c.preference.is_empty())
        };
        assert_eq!(state(CpuPreset::Saving), (true, "schedutil schedutil schedutil".into(), false, true));
        assert_eq!(state(CpuPreset::Fastest), (true, "performance performance performance".into(), true, true));
        assert_eq!(state(CpuPreset::Balanced), (true, "schedutil schedutil schedutil".into(), true, true));
        assert_eq!(read(root.join("cpu/cpufreq/policy2/scaling_max_freq")), "3036000");

        // Generic policies with a preference keep their demand-based
        // governor and request speed through the preference.
        for k in [0, 2, 6] {
            let d = format!("cpu/cpufreq/policy{k}");
            w(&format!("{d}/scaling_driver"), "generic-cpufreq\n");
            w(&format!("{d}/energy_performance_available_preferences"), "balance_performance performance\n");
            w(&format!("{d}/energy_performance_preference"), "balance_performance\n");
        }
        assert_eq!(state(CpuPreset::Fastest), (true, "schedutil schedutil schedutil".into(), true, false));
        for k in [0, 2, 6] {
            assert_eq!(read(root.join(format!("cpu/cpufreq/policy{k}/energy_performance_preference"))), "performance");
        }
    }

    /// Without intel_pstate (amd-pstate, acpi-cpufreq) the top speed is
    /// each processor's highest clock allowed.
    #[test]
    fn a_top_speed_without_intel_pstate() {
        let scratch = crate::test_dir::new("cpu-");
        let root = scratch.path();
        let sys = fake(root);
        std::fs::remove_dir_all(root.join("cpu/intel_pstate")).unwrap();
        for k in 0..2 {
            std::fs::write(root.join(format!("cpu/cpufreq/policy{k}/cpuinfo_max_freq")), "4800000\n").unwrap();
            std::fs::write(root.join(format!("cpu/cpufreq/policy{k}/scaling_max_freq")), "4800000\n").unwrap();
        }
        assert!(sys.apply(CpuPreset::Balanced, 75, false).iter().all(Result::is_ok));
        assert_eq!(read(root.join("cpu/cpufreq/policy1/scaling_max_freq")), "3600000");
        assert_eq!(sys.caps().unwrap().top, Some(75));
    }
}
