//! Tuning each GPU: cooler and quieter, or faster and hotter. What each
//! allows ([`Caps`]: read without root), the tuning kept for each
//! (`/etc/olo/gpus.json`, [`Tuning`]: the computer's, as the hardware
//! is) and applying it ([`apply`]: root, by `olo-gpu-tune`, which
//! Preferences ▸ Power runs through polkit and udev runs as each GPU
//! appears, at every start).
//!
//! - Intel's xe: each GT's lowest and highest clock (`freq0/min_freq`,
//!   `max_freq`, within `rpn_freq`..`rp0_freq`) and its power profile
//!   (`power_profile`: base or power_saving).
//! What each power mode, and running on battery, puts each GPU (and the
//! processors, `cpu_tuning`) on is the [`Plan`] (Preferences ▸ Power),
//! which `olo-gpu-tune follow` applies as the mode or the supply changes.
//!
//! - NVIDIA's, through NVML (its library, in process): the power limit
//!   (within its constraints), the highest GPU clock it may run at
//!   (locked clocks: lowest to that), and persistence (the driver kept
//!   ready: it then never sleeps). Asking NVIDIA's library wakes the GPU,
//!   so its [`Caps`] are read only when asked for ([`caps`] with
//!   `wake`), and kept ([`Caps::load_cached`]).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Where the tuning is kept (root's: it's the computer's).
pub const FILE: &str = "/etc/olo/gpus.json";

/// The follower (`olo-gpu-tune follow`, the root service that puts the
/// processors and GPUs on the plan as the power mode and the supply
/// change): its program, where only root can change it, its service and
/// the udev rule that tunes each GPU as it appears (`olo-gpu-tune set`
/// installs them; Olo Doctor too, `power_modes`).
pub const FOLLOWER_PROGRAM: &str = "/usr/local/libexec/olo-gpu-tune";
pub const FOLLOWER_SERVICE: &str = "olo-gpu-follow.service";
pub const FOLLOWER_UNIT_PATH: &str = "/etc/systemd/system/olo-gpu-follow.service";
pub const FOLLOWER_UNIT: &str = "# Olo: the processors and each GPU on their presets as the power mode or the power supply changes (Preferences ▸ Power).
[Unit]
Description=Olo: the processors and GPUs follow the power mode and the power supply
After=dbus.service power-profiles-daemon.service tuned-ppd.service

[Service]
ExecStart=/usr/local/libexec/olo-gpu-tune follow
Restart=on-failure
RestartSec=10

[Install]
WantedBy=multi-user.target
";
pub const FOLLOWER_RULE_PATH: &str = "/etc/udev/rules.d/73-olo-gpu-tune.rules";
pub const FOLLOWER_RULE: &str = "# Olo: each GPU's tuning (Preferences ▸ Power), set again as it appears.\nACTION==\"add\", SUBSYSTEM==\"drm\", KERNEL==\"card[0-9]*\", TAG+=\"systemd\", ENV{SYSTEMD_WANTS}+=\"olo-gpu-follow.service\"\n";

/// Fedora maps Performance to a server-throughput profile. An Olo install
/// can substitute a laptop profile without changing unrelated PPD mappings.
pub const TUNED_PPD: &str = "/etc/tuned/ppd.conf";
pub const TUNED_LATENCY: &str = "/etc/tuned/profiles/olo-low-latency/tuned.conf";
pub const LATENCY_PROFILE: &str = "[main]\nsummary=Olo foreground latency on a laptop\ninclude=balanced\n\n[cpu]\ngovernor=schedutil|powersave\nmin_perf_pct=0\nenergy_performance_preference=performance\nboost=1\n\n[acpi]\nplatform_profile=performance\n";

pub fn laptop_mapping(conf: &str) -> Option<String> {
    let mut out = String::with_capacity(conf.len());
    let mut profiles = false;
    let mut changed = false;
    for line in conf.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            profiles = trimmed == "[profiles]";
        }
        if profiles
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "performance"
            && value.trim() == "throughput-performance"
        {
            out.push_str(&line.replace("throughput-performance", "olo-low-latency"));
            changed = true;
        } else {
            out.push_str(line);
        }
    }
    changed.then_some(out)
}

/// What the follower does, as a number raised whenever that changes
/// (not with every build): a follower that says an older one is out of
/// date (Olo Doctor, Preferences ▸ Power). 2: the processors' top speed
/// (Balanced's 75%) and Balanced leaning to saving on battery. 3: NVMe
/// drives' power states, and set again after a resume. 4: SATA SSDs'
/// link power (`sata_power`), kept per drive. 5: a change of supply
/// counts once it has held two seconds, and a supply that keeps changing
/// is planned for as the battery (`Supply`, gpu_tune.rs). 7: xe's
/// patience with a job that hasn't started at its most (`xe_patience`).
/// 8: the person's top speed for the processors holds when the cooling
/// changes (`gpu_tune.rs`, `top_for`).
pub const FOLLOWER_VERSION: u32 = 8;

/// What the follower last did, written by it after each change to
/// `/run/olo-gpu-follow.json` (readable by all): which version it is,
/// the mode and supply it followed, the processors' preset and top speed
/// it set, what failed, and the processors as they were just after
/// (something changing them since shows against it).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Followed {
    /// Last successful GPU requests and devices waiting for first use.
    pub gpus: Vec<GpuTune>,
    pub deferred: Vec<String>,
    /// Original runtime-PM delay on devices for which Low Latency supplied
    /// a longer idle tail. Other power managers can change it independently.
    pub autosuspend_ms: std::collections::BTreeMap<String, i32>,
    pub version: u32,
    /// The mode's id ("balanced").
    pub mode: String,
    pub on_battery: bool,
    /// The processors' preset's id, and their top speed in percent.
    pub cpu: String,
    pub top: u8,
    /// What couldn't be set, as each write said.
    pub failed: Vec<String>,
    pub cpu_after: Option<crate::cpu_tuning::CpuCaps>,
    /// Each NVMe drive: its power states and the one it's on.
    pub drives: Vec<crate::nvme_power::DriveState>,
    /// The drives the follower put on a lower state (by serial): back on
    /// PS0 when the plan says Auto again.
    pub limited: Vec<String>,
    /// Each SATA SSD's link policy as the follower found it before it
    /// first changed it (by serial): put back when the plan says Auto
    /// again (`crate::sata_power`).
    pub sata_found: std::collections::BTreeMap<String, String>,
}

impl Followed {
    /// Where it's written, under the file system's root `root`.
    pub fn path(root: &Path) -> PathBuf {
        root.join("run/olo-gpu-follow.json")
    }

    pub fn load(root: &Path) -> Option<Followed> {
        serde_json::from_slice(&std::fs::read(Followed::path(root)).ok()?).ok()
    }

    /// Written whole, then put in place (root).
    pub fn save(&self) -> std::io::Result<()> {
        let path = Followed::path(Path::new("/"));
        let new = path.with_extension("json.new");
        std::fs::write(&new, serde_json::to_vec_pretty(self).unwrap_or_default())?;
        std::fs::rename(new, path)
    }
}

/// A tuning chosen at once: each GPU's knobs set for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Preset {
    /// Slower, cooler and quieter, the battery lasting longer.
    Cooler,
    /// As it came: the driver's own.
    #[default]
    Balanced,
    /// As fast as it goes, hotter and louder.
    Fastest,
    /// Knobs set by hand.
    Custom,
}

impl Preset {
    pub const CHOSEN: [Preset; 3] = [Preset::Cooler, Preset::Balanced, Preset::Fastest];
    pub const ALL: [Preset; 4] = [Preset::Cooler, Preset::Balanced, Preset::Fastest, Preset::Custom];

    pub fn name(self) -> &'static str {
        match self {
            Preset::Cooler => "Cooler and Quieter",
            Preset::Balanced => "Balanced",
            Preset::Fastest => "Fastest",
            Preset::Custom => "Custom",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Preset::Cooler => "cooler",
            Preset::Balanced => "balanced",
            Preset::Fastest => "fastest",
            Preset::Custom => "custom",
        }
    }

    pub fn parse(s: &str) -> Option<Preset> {
        Preset::ALL.into_iter().find(|p| p.id() == s)
    }
}

/// One GPU's tuning: None for a knob left as the driver has it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuTune {
    /// Its PCI address: the same from one start to the next.
    pub pci: String,
    pub preset: Preset,
    /// xe: the render GT's lowest and highest clock (MHz).
    pub min_mhz: Option<u32>,
    pub max_mhz: Option<u32>,
    /// xe: every GT's power profile is power_saving.
    pub power_saving: Option<bool>,
    /// NVIDIA: its power limit (W).
    pub power_limit_w: Option<u32>,
    /// NVIDIA: the highest GPU clock (MHz), lowest to it locked.
    pub max_gpu_mhz: Option<u32>,
    /// NVIDIA: its driver kept ready (never sleeps).
    pub persistent: Option<bool>,
}

impl GpuTune {
    /// Nothing changed from the driver's own.
    pub fn is_default(&self) -> bool {
        GpuTune { pci: self.pci.clone(), preset: self.preset, ..Default::default() } == *self
    }
}

/// Every GPU's tuning.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Tuning {
    pub gpus: Vec<GpuTune>,
    /// Each GPU's limits as its driver had them, noted before it was
    /// first tuned (`olo-gpu-tune set`): what Balanced puts back. (xe
    /// keeps what's written to it, and its own lowest clock isn't one it
    /// says: not its efficient clock, which moves.)
    pub driver: Vec<DriverLimits>,
    /// What each power mode, and running on battery, put the processors
    /// and each GPU on (Preferences ▸ Power).
    pub plan: Plan,
    /// Each GPU's knobs set by hand: what its Custom preset is.
    pub custom: Vec<GpuTune>,
}

/// When a preset is chosen for: a power mode, or running on battery
/// (whatever the mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Mode(crate::power_profile::Mode),
    Battery,
}

impl When {
    pub const ALL: [When; 4] =
        [When::Mode(crate::power_profile::Mode::PowerSaver), When::Mode(crate::power_profile::Mode::Balanced), When::Mode(crate::power_profile::Mode::Performance), When::Battery];

    fn key(self) -> &'static str {
        match self {
            When::Mode(m) => m.id(),
            When::Battery => "battery",
        }
    }
}

/// What the power mode and the power supply put the processors and each
/// GPU on. Old installations and backups can contain "MODE/cpu",
/// "MODE/PCI" and "battery/PCI" overrides in `chosen`. The follower
/// uses Olo's operating modes for processors, graphics and fans. It
/// still honors explicit storage choices.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Plan {
    pub chosen: std::collections::BTreeMap<String, String>,
}

/// The processors' preset a power mode is, as the daemon has it.
pub fn cpu_for_mode(mode: crate::power_profile::Mode) -> crate::cpu_tuning::CpuPreset {
    use crate::{cpu_tuning::CpuPreset, power_profile::Mode};
    match mode {
        Mode::PowerSaver => CpuPreset::Saving,
        Mode::Balanced => CpuPreset::Balanced,
        Mode::Performance => CpuPreset::Fastest,
    }
}

/// The lowest a top speed can be chosen, in percent (Ben, 2026-11-20:
/// "100% default but i can tune it down in 10% increments to a min of
/// 50%").
pub const LEAST_TOP: u8 = 50;

/// `tune` with its highest clock held to `top` percent of the card's own
/// highest (100: as the preset has it; a preset's own lower ceiling
/// stays). A ceiling only (Ben: "the min clock speed should stay
/// whatever it is by default, don't also pin the min at the max"): the
/// lowest clock is never raised to meet it, and where a preset's lowest
/// would sit above the new ceiling it is left to the driver.
pub fn with_top(mut tune: GpuTune, caps: &Caps, top: u8) -> GpuTune {
    if top >= 100 {
        return tune;
    }
    let share = |mhz: u32| (u64::from(mhz) * u64::from(top) / 100) as u32;
    match caps {
        Caps::Xe(x) => {
            let ceiling = round50(share(x.highest)).max(x.lowest);
            tune.max_mhz = Some(tune.max_mhz.map_or(ceiling, |m| m.min(ceiling)));
            if tune.min_mhz.is_some_and(|m| m > ceiling) {
                tune.min_mhz = None;
            }
        }
        Caps::Nvidia(n) if n.max_gpu_mhz > 0 => {
            let ceiling = round15(share(n.max_gpu_mhz)).max(n.min_gpu_mhz);
            tune.max_gpu_mhz = Some(tune.max_gpu_mhz.map_or(ceiling, |m| m.min(ceiling)));
        }
        _ => {}
    }
    tune
}

/// The fans' profile a power mode comes with.
pub fn fans_for_mode(mode: crate::power_profile::Mode) -> crate::fans::Profile {
    use crate::{fans::Profile, power_profile::Mode};
    match mode {
        Mode::PowerSaver => Profile::Auto,
        Mode::Balanced => Profile::Cool,
        Mode::Performance => Profile::Cooler,
    }
}

/// What a power mode does to the processors, the GPUs and the fans,
/// each as the mode comes unless the person chose otherwise for that
/// mode (Preferences ▸ Power, the mode's own column; Ben, 2026-11-20:
/// "let me customize all the things that the mode does"). The choices
/// are `chosen`'s "MODE/…" entries; one equal to what the mode does
/// anyway isn't kept, so a mode that was never changed follows Olo's
/// own as that changes. This is what the follower reads.
impl Plan {
    fn explicit(&self, mode: crate::power_profile::Mode, what: &str) -> Option<&str> {
        self.chosen.get(&format!("{}/{what}", mode.id())).map(String::as_str)
    }

    /// `mode`'s `what` chosen as `value`, or back to as the mode comes
    /// (None).
    pub fn set_mode(&mut self, mode: crate::power_profile::Mode, what: &str, value: Option<String>) {
        let key = format!("{}/{what}", mode.id());
        match value {
            Some(value) => self.chosen.insert(key, value),
            None => self.chosen.remove(&key),
        };
    }

    /// Whether anything of `mode` was chosen.
    pub fn customized(&self, mode: crate::power_profile::Mode) -> bool {
        let prefix = format!("{}/", mode.id());
        self.chosen.keys().any(|k| k.starts_with(&prefix))
    }

    /// `mode` as it comes again, all of it.
    pub fn revert(&mut self, mode: crate::power_profile::Mode) {
        let prefix = format!("{}/", mode.id());
        self.chosen.retain(|k, _| !k.starts_with(&prefix));
    }

    /// The processors' preset in `mode`.
    pub fn mode_cpu(&self, mode: crate::power_profile::Mode) -> crate::cpu_tuning::CpuPreset {
        self.explicit(mode, "cpu").and_then(crate::cpu_tuning::CpuPreset::parse).unwrap_or_else(|| cpu_for_mode(mode))
    }

    /// The processors' top speed in `mode`, in percent of their fastest
    /// (as the modes come: all of it; never under `LEAST_TOP`). A
    /// ceiling only: their lowest speed stays the driver's.
    pub fn mode_cpu_top(&self, mode: crate::power_profile::Mode) -> u8 {
        self.explicit(mode, "cpu-top").and_then(|pct| pct.parse::<u8>().ok()).map_or(100, |pct| pct.clamp(LEAST_TOP, 100))
    }

    /// GPU `pci`'s top clock in `mode`, in percent of its highest (as the
    /// modes come: what its preset says; never under `LEAST_TOP`). A
    /// ceiling only ([`with_top`]).
    pub fn mode_gpu_top(&self, mode: crate::power_profile::Mode, pci: &str) -> u8 {
        self.explicit(mode, &format!("{pci}:top")).and_then(|pct| pct.parse::<u8>().ok()).map_or(100, |pct| pct.clamp(LEAST_TOP, 100))
    }

    /// What GPU `pci` comes on in `mode`: the mode's own, an NVIDIA card
    /// cooler on the battery in the middle mode.
    pub fn gpu_as_it_comes(mode: crate::power_profile::Mode, nvidia: bool, on_battery: bool) -> Preset {
        if on_battery && nvidia && mode == crate::power_profile::Mode::Balanced { Preset::Cooler } else { for_mode(mode) }
    }

    /// GPU `pci`'s preset in `mode`.
    pub fn mode_gpu(&self, mode: crate::power_profile::Mode, pci: &str, nvidia: bool, on_battery: bool) -> Preset {
        self.explicit(mode, pci).and_then(Preset::parse).unwrap_or_else(|| Self::gpu_as_it_comes(mode, nvidia, on_battery))
    }

    /// Whether `mode` keeps the GPUs ready across short gaps in the work
    /// (as the modes come: the fastest one does).
    pub fn mode_gpu_ready(&self, mode: crate::power_profile::Mode) -> bool {
        self.explicit(mode, "gpu-ready").map_or(mode == crate::power_profile::Mode::Performance, |v| v == "on")
    }

    /// Whether NVIDIA's driver is told to power its card down while
    /// nothing uses it ([`NVIDIA_IDLE_OPTION`]): the computer's, in every
    /// mode, since it is an option of the driver's module (so no mode's
    /// `customized` or `revert` knows it). As it comes: not told, the
    /// driver deciding. (Ben, 2026-12-01: "an option/checkbox in power
    /// prefs adaptive performance box for choosing whether or not to
    /// force nvidia driver to power down when idle".)
    pub fn nvidia_sleeps(&self) -> bool {
        self.chosen.get("nvidia-idle").is_some_and(|v| v == "sleep")
    }

    pub fn set_nvidia_sleeps(&mut self, on: bool) {
        if on {
            self.chosen.insert("nvidia-idle".into(), "sleep".into());
        } else {
            self.chosen.remove("nvidia-idle");
        }
    }

    /// The fans' profile in `mode`.
    pub fn mode_fans(&self, mode: crate::power_profile::Mode) -> crate::fans::Profile {
        self.explicit(mode, "fans").and_then(crate::fans::Profile::parse).unwrap_or_else(|| fans_for_mode(mode))
    }
}

impl Plan {
    /// The processors' preset `when` (on battery, None: the mode's).
    pub fn cpu(&self, when: When) -> Option<crate::cpu_tuning::CpuPreset> {
        match self.chosen.get(&format!("{}/cpu", when.key())) {
            Some(id) => crate::cpu_tuning::CpuPreset::parse(id),
            None => match when {
                When::Mode(m) => Some(cpu_for_mode(m)),
                When::Battery => None,
            },
        }
    }

    /// GPU `pci`'s preset `when` (on battery, None: the mode's).
    pub fn gpu(&self, when: When, pci: &str, nvidia: bool) -> Option<Preset> {
        match self.chosen.get(&format!("{}/{pci}", when.key())) {
            Some(id) => Preset::parse(id),
            None => Self::gpu_default(when, nvidia),
        }
    }

    fn gpu_default(when: When, nvidia: bool) -> Option<Preset> {
        match when {
            When::Mode(m) => Some(for_mode(m)),
            When::Battery => nvidia.then_some(Preset::Cooler),
        }
    }

    /// The processors' top speed `when`, in percent of their fastest (on
    /// battery, None: the mode's). Unless chosen, its preset's own
    /// (Balanced's 75%).
    pub fn cpu_top(&self, when: When) -> Option<u8> {
        match self.chosen.get(&format!("{}/cpu-top", when.key())) {
            Some(pct) => pct.parse().ok(),
            None => self.cpu(when).map(|p| p.top()),
        }
    }

    /// The processors' top speed chosen `when` (None on battery: the
    /// mode's; its preset's own is kept as no choice).
    pub fn set_cpu_top(&mut self, when: When, top: Option<u8>) {
        let key = format!("{}/cpu-top", when.key());
        let default = match when {
            When::Battery if self.cpu(When::Battery).is_none() => None,
            w => self.cpu(w).map(|p| p.top()),
        };
        self.choose(key, top == default, &top.map_or("mode".to_owned(), |t| t.to_string()));
    }

    /// The processors' top speed in force in `mode`, on battery or not.
    pub fn cpu_top_now(&self, mode: crate::power_profile::Mode, on_battery: bool) -> u8 {
        on_battery.then(|| self.cpu_top(When::Battery)).flatten().or_else(|| self.cpu_top(When::Mode(mode))).unwrap_or_else(|| cpu_for_mode(mode).top())
    }

    /// NVMe drive `serial`'s preset `when` (on battery, None: the
    /// mode's). Unless chosen, Auto: the drive left alone.
    pub fn nvme(&self, when: When, serial: &str) -> Option<crate::nvme_power::NvmePreset> {
        match self.chosen.get(&format!("{}/nvme:{serial}", when.key())) {
            Some(id) => crate::nvme_power::NvmePreset::parse(id),
            None => match when {
                When::Mode(_) => Some(crate::nvme_power::NvmePreset::AsIs),
                When::Battery => None,
            },
        }
    }

    /// NVMe drive `serial`'s preset chosen `when` (None on battery: the
    /// mode's).
    pub fn set_nvme(&mut self, when: When, serial: &str, preset: Option<crate::nvme_power::NvmePreset>) {
        let key = format!("{}/nvme:{serial}", when.key());
        let default = match when {
            When::Mode(_) => Some(crate::nvme_power::NvmePreset::AsIs),
            When::Battery => None,
        };
        self.choose(key, preset == default, preset.map_or("mode", |p| p.id()));
    }

    /// NVMe drive `serial`'s preset in force in `mode`, on battery or not.
    pub fn nvme_now(&self, mode: crate::power_profile::Mode, on_battery: bool, serial: &str) -> crate::nvme_power::NvmePreset {
        on_battery.then(|| self.nvme(When::Battery, serial)).flatten().or_else(|| self.nvme(When::Mode(mode), serial)).unwrap_or_default()
    }

    /// The fans' profile chosen `when` (Ben, 2026-11-18: "move the fans
    /// option to be another mode row setting in the power modes tab").
    /// None: nothing chosen for it; on battery, the mode's. Unlike the
    /// other rows there's no default kept as "no choice": while no mode
    /// has one, the fans' profile is whatever it was (the one choice
    /// there was before the modes had their own), and the follower
    /// leaves it alone ([`Plan::fans_now`]).
    pub fn fans(&self, when: When) -> Option<crate::fans::Profile> {
        self.chosen.get(&format!("{}/fans", when.key())).and_then(|word| crate::fans::Profile::parse(word))
    }

    /// The fans' profile chosen `when` (None: no choice; on battery, the
    /// mode's).
    pub fn set_fans(&mut self, when: When, profile: Option<crate::fans::Profile>) {
        let key = format!("{}/fans", when.key());
        match profile {
            Some(p) => {
                self.chosen.insert(key, p.word().to_owned());
            }
            None => {
                self.chosen.remove(&key);
            }
        }
    }

    /// The fans' profile in force in `mode`, on battery or not: the
    /// battery's choice there, else the mode's. None: the modes have no
    /// fans of their own (the profile is left as it is).
    pub fn fans_now(&self, mode: crate::power_profile::Mode, on_battery: bool) -> Option<crate::fans::Profile> {
        on_battery.then(|| self.fans(When::Battery)).flatten().or_else(|| self.fans(When::Mode(mode)))
    }

    /// The processors' preset chosen `when` (None on battery: the mode's).
    pub fn set_cpu(&mut self, when: When, preset: Option<crate::cpu_tuning::CpuPreset>) {
        let key = format!("{}/cpu", when.key());
        let default = match when {
            When::Mode(m) => Some(cpu_for_mode(m)),
            When::Battery => None,
        };
        self.choose(key, preset == default, preset.map_or("mode", |p| p.id()));
    }

    /// GPU `pci`'s preset chosen `when` (None on battery: the mode's).
    pub fn set_gpu(&mut self, when: When, pci: &str, nvidia: bool, preset: Option<Preset>) {
        let key = format!("{}/{pci}", when.key());
        self.choose(key, preset == Self::gpu_default(when, nvidia), preset.map_or("mode", |p| p.id()));
    }

    fn choose(&mut self, key: String, default: bool, id: &str) {
        if default {
            self.chosen.remove(&key);
        } else {
            self.chosen.insert(key, id.to_owned());
        }
    }

    /// The processors' preset in force in `mode`, on battery or not.
    pub fn cpu_now(&self, mode: crate::power_profile::Mode, on_battery: bool) -> crate::cpu_tuning::CpuPreset {
        on_battery.then(|| self.cpu(When::Battery)).flatten().or_else(|| self.cpu(When::Mode(mode))).unwrap_or_else(|| cpu_for_mode(mode))
    }

    /// GPU `pci`'s preset in force in `mode`, on battery or not.
    pub fn gpu_now(&self, mode: crate::power_profile::Mode, on_battery: bool, pci: &str, nvidia: bool) -> Preset {
        on_battery.then(|| self.gpu(When::Battery, pci, nvidia)).flatten().or_else(|| self.gpu(When::Mode(mode), pci, nvidia)).unwrap_or_else(|| for_mode(mode))
    }
}

/// A GPU as the plan takes it: its PCI address, what it allows, and
/// whether it's NVIDIA's (its battery default).
pub struct PlanGpu {
    pub pci: String,
    pub caps: Caps,
    pub nvidia: bool,
}

/// `kept` with every GPU on the preset the plan has for `mode` and the
/// power supply (Custom: its knobs as set by hand); None if that changes
/// nothing.
pub fn scenario(kept: &Tuning, gpus: &[PlanGpu], mode: crate::power_profile::Mode, on_battery: bool) -> Option<Tuning> {
    let mut new = kept.clone();
    for g in gpus {
        let tune = match kept.plan.gpu_now(mode, on_battery, &g.pci, g.nvidia) {
            Preset::Custom => GpuTune { preset: Preset::Custom, ..kept.custom_of(&g.pci) },
            p => self::preset(&g.pci, p, &g.caps),
        };
        new.set(tune);
    }
    (new != *kept).then_some(new)
}

/// The preset a power mode puts every GPU on (the power mode is the
/// computer's one setting for speed against battery: the processors,
/// the firmware and the GPUs, integrated and discrete, all follow it;
/// `olo-gpu-tune follow`): Power Saver's cooler and quieter, Balanced's
/// the driver's own, Performance's fastest.
pub fn for_mode(mode: crate::power_profile::Mode) -> Preset {
    use crate::power_profile::Mode;
    match mode {
        Mode::PowerSaver => Preset::Cooler,
        Mode::Balanced => Preset::Balanced,
        Mode::Performance => Preset::Fastest,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DriverLimits {
    pub pci: String,
    pub min_mhz: Option<u32>,
    pub max_mhz: Option<u32>,
}

impl Tuning {
    /// The tuning kept (none: every GPU as its driver has it).
    pub fn load() -> Tuning {
        Self::load_from(Path::new(FILE))
    }

    pub fn load_from(path: &Path) -> Tuning {
        std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn of(&self, pci: &str) -> GpuTune {
        self.gpus.iter().find(|g| g.pci == pci).cloned().unwrap_or_else(|| GpuTune { pci: pci.to_owned(), ..Default::default() })
    }

    /// GPU `pci`'s knobs as set by hand (its Custom preset).
    pub fn custom_of(&self, pci: &str) -> GpuTune {
        self.custom.iter().find(|g| g.pci == pci).cloned().unwrap_or_else(|| GpuTune { pci: pci.to_owned(), preset: Preset::Custom, ..Default::default() })
    }

    /// GPU `pci`'s Custom knobs set.
    pub fn set_custom(&mut self, tune: GpuTune) {
        self.custom.retain(|g| g.pci != tune.pci);
        self.custom.push(GpuTune { preset: Preset::Custom, ..tune });
        self.custom.sort_by(|a, b| a.pci.cmp(&b.pci));
    }

    pub fn set(&mut self, tune: GpuTune) {
        self.gpus.retain(|g| g.pci != tune.pci);
        if !(tune.is_default() && tune.preset == Preset::Balanced) {
            self.gpus.push(tune);
        }
        self.gpus.sort_by(|a, b| a.pci.cmp(&b.pci));
    }
}

/// What a GPU allows, and how it's set now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Caps {
    Xe(XeCaps),
    Nvidia(NvidiaCaps),
    /// Nothing Olo can tune (yet).
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XeCaps {
    /// The lowest clock it can run at, its efficient one and its highest
    /// (MHz: `rpn`, `rpe`, `rp0`).
    pub lowest: u32,
    pub efficient: u32,
    pub highest: u32,
    /// The render GT's limits now.
    pub min_now: u32,
    pub max_now: u32,
    /// Whether the power profiles can be chosen, and power_saving is now.
    pub profiles: bool,
    pub power_saving_now: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvidiaCaps {
    /// Power limits (W): least, most, the driver's, now.
    pub power: Option<(u32, u32, u32, u32)>,
    /// Its GPU clock at rest and at its highest (MHz).
    pub min_gpu_mhz: u32,
    pub max_gpu_mhz: u32,
    pub persistent_now: Option<bool>,
}

fn read(p: impl AsRef<Path>) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn num(p: impl AsRef<Path>) -> Option<u32> {
    read(p).trim().parse().ok()
}

/// Resolve an attribute inside an Intel GT folder (`xe` under `tile0/gt*/freq0`
/// vs `i915` under `drm/card*/gt/gt*`).
fn gt_file(gt: &Path, xe_name: &str, i915_name: &str) -> PathBuf {
    let p = gt.join(xe_name);
    if p.exists() { p } else { gt.join(i915_name) }
}

/// An Intel (`xe` or `i915`) GPU's GTs' frequency folders (render first).
fn xe_gts(device: &Path) -> Vec<PathBuf> {
    let mut gts: Vec<PathBuf> = std::fs::read_dir(device.join("tile0")).into_iter().flatten().flatten().map(|e| e.path().join("freq0")).filter(|p| p.join("max_freq").exists()).collect();
    if gts.is_empty() {
        gts = std::fs::read_dir(device.join("drm"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("card") && !n.contains('-')))
            .flat_map(|card| std::fs::read_dir(card.path().join("gt")).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>())
            .filter(|p| p.join("rps_max_freq_mhz").exists())
            .collect();
    }
    gts.sort();
    gts
}

fn xe_caps(device: &Path) -> Option<XeCaps> {
    let gt = xe_gts(device).into_iter().next()?;
    let profile = read(gt_file(&gt, "power_profile", "slpc_power_profile"));
    Some(XeCaps {
        lowest: num(gt_file(&gt, "rpn_freq", "rps_RPn_freq_mhz"))?,
        efficient: num(gt_file(&gt, "rpe_freq", "rps_RP1_freq_mhz")).unwrap_or(0),
        highest: num(gt_file(&gt, "rp0_freq", "rps_RP0_freq_mhz"))?,
        min_now: num(gt_file(&gt, "min_freq", "rps_min_freq_mhz"))?,
        max_now: num(gt_file(&gt, "max_freq", "rps_max_freq_mhz"))?,
        profiles: !profile.trim().is_empty(),
        power_saving_now: profile.contains("[power_saving]"),
    })
}

/// NVIDIA's library, loaded once (None without NVIDIA's driver).
/// NVML, opened once and kept open for the life of the process. That is
/// what keeps an NVIDIA GPU's tuning: with persistence off, when the last
/// program holding the GPU closes it the driver shuts the GPU down
/// whole, and a clock lock or power limit set on it goes with it
/// (open-gpu-kernel-modules' `nv_close_device` → `nv_stop_device` →
/// `rm_shutdown_adapter`), so a lock set and let go of lasted only while
/// something else had the GPU open. `olo-gpu-tune follow`, which runs
/// for the whole boot, holds it this way from its first change; the GPU
/// still sleeps (fine-grained runtime D3: held, a 615 driver's laptop
/// GPU suspended 25 s after its last use, video memory off), so holding
/// it costs nothing idle. Never shut down early.
/// NVIDIA's library, started once it starts. A start that failed isn't
/// kept: the driver may answer later (loaded, or back from an error),
/// and Preferences, open for days, asked it once and never again.
pub(crate) fn nvml() -> Result<&'static nvml_wrapper::Nvml, String> {
    if std::env::var_os("OLO_HEADLESS_RENDERER").is_some_and(|v| v == "software") {
        return Err("GPU telemetry is disabled on a software test desktop".into());
    }
    static NVML: std::sync::OnceLock<nvml_wrapper::Nvml> = std::sync::OnceLock::new();
    if let Some(n) = NVML.get() {
        return Ok(n);
    }
    let n = nvml_wrapper::Nvml::init().map_err(|e| format!("NVIDIA's library didn't start ({e})"))?;
    Ok(NVML.get_or_init(|| n))
}

/// Err with what to say where NVIDIA's library mustn't be started or
/// asked for the card at `pci`: it stopped answering (its power
/// management failed), its driver is being unloaded, or it is in the
/// middle of going to sleep or waking (or its state can't be read). One
/// asleep may be asked, by a caller that means to wake it.
fn not_failed(pci: &str) -> Result<(), String> {
    let device = Path::new("/sys/bus/pci/devices").join(pci);
    if crate::gpu_load::failed(&device) {
        return Err("it stopped answering (its power management failed): restarting the computer starts it again".into());
    }
    if crate::gpu_load::unloading(Path::new("/sys")) {
        return Err("its driver is being unloaded".into());
    }
    if !crate::gpu_load::askable(&device) && !crate::gpu_load::asleep(&device) {
        return Err("it is going to sleep or waking just now".into());
    }
    Ok(())
}

/// Its PCI address as NVML has it ("00000000:01:00.0").
fn nvml_bus(pci: &str) -> String {
    format!("0000{pci}")
}

/// What NVIDIA's GPU `pci` allows, or what its driver said instead.
fn nvidia_caps(pci: &str) -> Result<NvidiaCaps, String> {
    use nvml_wrapper::enum_wrappers::device::Clock;
    not_failed(pci)?;
    let d = nvml()?.device_by_pci_bus_id(nvml_bus(pci)).map_err(|e| format!("its driver didn't answer ({e})"))?;
    let power = (|| {
        let c = d.power_management_limit_constraints().ok()?;
        let w = |mw: u32| (mw + 500) / 1000;
        // (A laptop's tells a range but can't be given a limit, the
        // platform's to set: then its limit can't be read either.)
        let now = d.power_management_limit().ok()?;
        Some((w(c.min_limit), w(c.max_limit), w(d.power_management_limit_default().ok()?), w(now)))
    })();
    Ok(NvidiaCaps { power, min_gpu_mhz: nvidia_rest_mhz(&d), max_gpu_mhz: d.max_clock_info(Clock::Graphics).unwrap_or(0), persistent_now: d.is_in_persistent_mode().ok() })
}

/// An NVIDIA GPU's clock at rest (its lowest performance state's; the
/// supported clocks' list is `[0]` on a laptop's).
fn nvidia_rest_mhz(d: &nvml_wrapper::Device) -> u32 {
    use nvml_wrapper::enum_wrappers::device::{Clock, PerformanceState};
    [PerformanceState::Eight, PerformanceState::Twelve, PerformanceState::Five]
        .into_iter()
        .find_map(|p| d.min_max_clock_of_pstate(Clock::Graphics, p).ok().map(|(min, _)| min).filter(|m| *m > 0))
        .unwrap_or(210)
}

/// Whether a GPU is asleep (runtime-suspended): asking NVIDIA's would
/// wake it.
pub fn asleep(gpu: &crate::gpus::Gpu) -> bool {
    read(gpu.sysfs.join("power/runtime_status")).trim() == "suspended"
}

/// What NVIDIA's driver says of powering its card down while nothing
/// uses it ("Runtime D3 status" in `/proc/driver/nvidia/gpus/PCI/power`:
/// "Enabled (fine-grained)", "Disabled by default", "Not supported"),
/// read from that file's text. None where it doesn't say.
pub fn runtime_d3_said(power: &str) -> Option<&str> {
    power.lines().find_map(|l| l.strip_prefix("Runtime D3 status:")).map(str::trim).filter(|s| !s.is_empty())
}

/// The setting NVIDIA's driver runs with for powering its card down
/// ("DynamicPowerManagement: N" in `/proc/driver/nvidia/params`: 3 as it
/// comes, the driver deciding; 2 told to; 0 told never to), read from
/// that file's text.
pub fn dynamic_power_param(params: &str) -> Option<u32> {
    params.lines().find_map(|l| l.strip_prefix("DynamicPowerManagement:")).and_then(|v| v.trim().parse().ok())
}

/// Where NVIDIA's driver is told to power its card down while nothing
/// uses it (Preferences ▸ Power's check box, `Plan::nvidia_sleeps`): an
/// option of its module, read as the module loads, so in force from the
/// next start. Under a root, as Doctor's paths are.
pub const NVIDIA_IDLE_CONF: &str = "etc/modprobe.d/olo-nvidia-idle.conf";
/// What that file holds. `0x02` is the driver's "fine-grained": the card
/// off while idle, on again at its next use. As it comes (`0x03`) the
/// driver chooses, and on some computers chooses not to (620.70.06 on a
/// ThinkPad P1 Gen 9: "Disabled by default").
pub const NVIDIA_IDLE_OPTION: &str = "# Olo (Preferences ▸ Power, \"Power down NVIDIA graphics when idle\"): NVIDIA's driver powers its card\n# down while nothing uses it. Read as the driver loads: in force from the next start. Unchecked there, this file is removed.\noptions nvidia NVreg_DynamicPowerManagement=0x02\n";

/// The driver's option kept as `wanted` says under the root `fs` ("/"):
/// its file written, or taken away. Whether anything changed. (Root.)
pub fn keep_nvidia_idle(fs: &Path, wanted: bool) -> std::io::Result<bool> {
    let file = fs.join(NVIDIA_IDLE_CONF);
    let kept = std::fs::read_to_string(&file).ok();
    match (wanted, kept) {
        (true, Some(kept)) if kept == NVIDIA_IDLE_OPTION => Ok(false),
        (true, _) => {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            // (Whole or not at all: a half-written option is one modprobe
            // reads at the next start.)
            let new = file.with_extension("conf.new");
            std::fs::write(&new, NVIDIA_IDLE_OPTION)?;
            std::fs::rename(&new, &file)?;
            Ok(true)
        }
        (false, Some(_)) => std::fs::remove_file(&file).map(|()| true),
        (false, None) => Ok(false),
    }
}

/// How NVIDIA's card's powering down while idle stands, as its driver
/// says (read from /proc: the card is never asked, and isn't woken).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NvidiaIdle {
    /// The driver's word ([`runtime_d3_said`]): "Enabled (fine-grained)",
    /// "Disabled by default", "Not supported".
    pub said: String,
    /// The running driver was told to (its option in force:
    /// [`dynamic_power_param`] is 2).
    pub told: bool,
}

impl NvidiaIdle {
    /// The driver powers the card down while idle.
    pub fn sleeps(&self) -> bool {
        self.said.starts_with("Enabled")
    }

    /// Read here, for the first card NVIDIA's driver has. None where its
    /// driver isn't loaded, or doesn't say.
    pub fn read() -> Option<NvidiaIdle> {
        let gpu = crate::gpus::list().into_iter().find(|g| g.driver == "nvidia")?;
        let said = std::fs::read_to_string(format!("/proc/driver/nvidia/gpus/{}/power", gpu.pci)).ok().as_deref().and_then(runtime_d3_said)?.to_owned();
        let told = std::fs::read_to_string("/proc/driver/nvidia/params").ok().as_deref().and_then(dynamic_power_param) == Some(2);
        Some(NvidiaIdle { said, told })
    }
}

/// Whether `gpu`'s driver never powers it down while it's idle, by its
/// own word (NVIDIA's alone says: `runtime_d3_said`): awake then for as
/// long as the computer runs, whatever uses it or doesn't. (Ben,
/// 2026-12-01: "and why is nvidia awake". Driver 620.70.06 says
/// "Disabled by default" on the ThinkPad P1 Gen 9 where 615.71.09 slept
/// the card 25 s after its last use; in ten days it never slept.)
pub fn kept_awake_by_driver(gpu: &crate::gpus::Gpu) -> bool {
    std::fs::read_to_string(format!("/proc/driver/nvidia/gpus/{}/power", gpu.pci)).ok().as_deref().and_then(runtime_d3_said).is_some_and(|said| !said.starts_with("Enabled"))
}

/// Whether the kernel has a GPU's power management in an error state
/// (`runtime_status` "error": its driver failed to wake or suspend it,
/// as NVIDIA's did when memory ran out on 2026-11-07). It stays so, its
/// driver not answering, until the computer starts again.
pub fn power_failed(gpu: &crate::gpus::Gpu) -> bool {
    read(gpu.sysfs.join("power/runtime_status")).trim() == "error"
}

/// What `gpu` allows. NVIDIA's only with `wake` or while it's awake
/// (asking wakes it); else what was last read ([`Caps::load_cached`]).
pub fn caps(gpu: &crate::gpus::Gpu, wake: bool) -> Option<Caps> {
    caps_or_why(gpu, wake).0
}

/// [`caps`], and when NVIDIA's driver was asked and didn't answer, what
/// it said ("its driver didn't answer (GPU is lost)"), for the person.
pub fn caps_or_why(gpu: &crate::gpus::Gpu, wake: bool) -> (Option<Caps>, Option<String>) {
    match gpu.driver.as_str() {
        "xe" | "i915" => (xe_caps(&gpu.sysfs).map(Caps::Xe), None),
        "nvidia" if wake || !asleep(gpu) => match nvidia_caps(&gpu.pci) {
            Ok(c) => {
                let c = Caps::Nvidia(c);
                c.cache(&gpu.pci);
                (Some(c), None)
            }
            Err(why) => (None, Some(why)),
        },
        "nvidia" => (Caps::load_cached(&gpu.pci), None),
        _ => (Some(Caps::None), None),
    }
}

impl Caps {
    fn cache_file(pci: &str) -> Option<PathBuf> {
        Some(olo_xdg_cache()?.join("olo/gpus").join(format!("{}.json", pci.replace(':', "_"))))
    }

    fn cache(&self, pci: &str) {
        if let Some(f) = Self::cache_file(pci) {
            let _ = f.parent().map(std::fs::create_dir_all);
            let _ = serde_json::to_vec(self).map(|j| std::fs::write(f, j));
        }
    }

    /// What was read last time the GPU was asked (it sleeps now).
    pub fn load_cached(pci: &str) -> Option<Caps> {
        serde_json::from_slice(&std::fs::read(Self::cache_file(pci)?).ok()?).ok()
    }
}

fn olo_xdg_cache() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
}

/// Rounded to 15 MHz (NVIDIA's clock steps).
pub fn round15(mhz: u32) -> u32 {
    (mhz + 7) / 15 * 15
}

/// Rounded to 50 MHz (xe's steps are 50/3; it rounds what it's given).
fn round50(mhz: u32) -> u32 {
    (mhz + 25) / 50 * 50
}

/// A preset's knobs for a GPU that allows `caps`.
pub fn preset(pci: &str, preset: Preset, caps: &Caps) -> GpuTune {
    let mut t = GpuTune { pci: pci.to_owned(), preset, ..Default::default() };
    match (preset, caps) {
        (Preset::Cooler, Caps::Xe(x)) => {
            // Up to halfway between its efficient clock and its highest,
            // and the power-saving profile.
            t.max_mhz = Some(round50(x.efficient.max(x.lowest) + (x.highest.saturating_sub(x.efficient.max(x.lowest))) / 2));
            t.power_saving = x.profiles.then_some(true);
        }
        (Preset::Fastest, Caps::Xe(x)) => {
            t.max_mhz = Some(x.highest);
            t.power_saving = x.profiles.then_some(false);
        }
        (Preset::Cooler, Caps::Nvidia(n)) => {
            // Its least power, and 70 % of its clock.
            // Its power limit two thirds of the driver's (no lower than
            // it allows), and 70 % of its highest clock.
            t.power_limit_w = n.power.map(|(least, _, default, _)| (default * 2 / 3).max(least));
            if n.max_gpu_mhz > 0 {
                t.max_gpu_mhz = Some(round15(n.max_gpu_mhz * 7 / 10).max(n.min_gpu_mhz));
            }
        }
        _ => {}
    }
    t
}

/// Keep the GPU ready across short gaps in Low Latency using the driver's
/// runtime PM timer. A sleeping device stays asleep. Negative delays and
/// drivers managing their own suspension stay under their own policy.
pub fn runtime_tail(device: &Path, latency: bool, original: Option<i32>) -> std::io::Result<Option<i32>> {
    const HOLD_MS: i32 = 250;
    let path = device.join("power/autosuspend_delay_ms");
    let Some(now) = std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse::<i32>().ok()) else { return Ok(original) };
    if latency && original.is_none() && (0..HOLD_MS).contains(&now) {
        std::fs::write(path, HOLD_MS.to_string())?;
        return Ok(Some(now));
    }
    if !latency {
        if let Some(old) = original
            && now == HOLD_MS
        {
            std::fs::write(path, old.to_string())?;
        }
        return Ok(None);
    }
    Ok(original)
}

/// What applying went like, a line a knob.
pub type Applied = Vec<Result<String, String>>;

/// Apply `tune` to `gpu` (root). Knobs left as the driver has them are
/// put back to the driver's own (`driver`, as noted before it was first
/// tuned).
pub fn apply(gpu: &crate::gpus::Gpu, tune: &GpuTune, driver: Option<&DriverLimits>) -> Applied {
    match gpu.driver.as_str() {
        "xe" | "i915" => apply_xe(&gpu.sysfs, tune, driver),
        "nvidia" => apply_nvidia(&gpu.pci, tune),
        _ => Vec::new(),
    }
}

fn write(path: &Path, value: &str) -> Result<String, String> {
    std::fs::write(path, value).map(|()| format!("{} = {value}", path.display())).map_err(|e| format!("{}: {e}", path.display()))
}

/// The limits a GPU's driver has now (Intel's render GT's), to note before
/// it's first tuned.
pub fn driver_limits(gpu: &crate::gpus::Gpu) -> DriverLimits {
    let gt = matches!(gpu.driver.as_str(), "xe" | "i915").then(|| xe_gts(&gpu.sysfs).into_iter().next()).flatten();
    DriverLimits {
        pci: gpu.pci.clone(),
        min_mhz: gt.as_ref().and_then(|g| num(gt_file(g, "min_freq", "rps_min_freq_mhz"))),
        max_mhz: gt.as_ref().and_then(|g| num(gt_file(g, "max_freq", "rps_max_freq_mhz"))),
    }
}

fn apply_xe(device: &Path, tune: &GpuTune, driver: Option<&DriverLimits>) -> Applied {
    let mut out = Vec::new();
    let gts = xe_gts(device);
    if let Some(gt) = gts.first() {
        let (lowest, efficient, highest) = (
            num(gt_file(gt, "rpn_freq", "rps_RPn_freq_mhz")).unwrap_or(0),
            num(gt_file(gt, "rpe_freq", "rps_RP1_freq_mhz")).unwrap_or(0),
            num(gt_file(gt, "rp0_freq", "rps_RP0_freq_mhz")).unwrap_or(u32::MAX),
        );
        // The driver's own: as it had them before it was tuned (else
        // from its efficient clock up to its highest).
        let min = tune.min_mhz.or(driver.and_then(|d| d.min_mhz)).unwrap_or(efficient.max(lowest)).clamp(lowest, highest);
        let max = tune.max_mhz.or(driver.and_then(|d| d.max_mhz)).unwrap_or(highest).clamp(min, highest);
        let min_path = gt_file(gt, "min_freq", "rps_min_freq_mhz");
        let max_path = gt_file(gt, "max_freq", "rps_max_freq_mhz");
        // (Each written so that min ≤ max holds between the two writes.)
        let now_max = num(&max_path).unwrap_or(highest);
        if min > now_max {
            out.push(write(&max_path, &max.to_string()));
            out.push(write(&min_path, &min.to_string()));
        } else {
            out.push(write(&min_path, &min.to_string()));
            out.push(write(&max_path, &max.to_string()));
        }
    }
    for gt in &gts {
        let profile_path = gt_file(gt, "power_profile", "slpc_power_profile");
        if profile_path.exists() {
            out.push(write(&profile_path, if tune.power_saving == Some(true) { "power_saving" } else { "base" }));
        }
    }
    out.extend(xe_patience(device));
    out
}

/// xe's patience with a job that hasn't started, at its most: each
/// engine class's `job_timeout_ms` up to its `job_timeout_max` (10 s
/// where the driver comes with 5), for queues made from then on. xe
/// resets the whole GPU when a job has waited that long to start, and
/// the firmware gives a queue of its lowest priority nothing while an
/// ordinary one has work: a program that asks for a low queue could
/// bring every program's drawing down with a wait of five seconds
/// (Olo's own did, fifteen times in a day, until nothing of Olo's asked
/// for one: HACKING, "The GPU has priorities too"). Never lowered: a
/// driver or a person that set more keeps it.
fn xe_patience(device: &Path) -> Applied {
    let mut out = Vec::new();
    let mut engines: Vec<PathBuf> = std::fs::read_dir(device.join("tile0"))
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|gt| std::fs::read_dir(gt.path().join("engines")).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>())
        .collect();
    engines.sort();
    for engine in engines {
        if let (Some(now), Some(most)) = (num(engine.join("job_timeout_ms")), num(engine.join("job_timeout_max")))
            && now < most
        {
            out.push(write(&engine.join("job_timeout_ms"), &most.to_string()));
        }
    }
    out
}

fn apply_nvidia(pci: &str, tune: &GpuTune) -> Applied {
    use nvml_wrapper::enums::device::GpuLockedClocksSetting;
    if let Err(e) = not_failed(pci) {
        return vec![Err(e)];
    }
    let nvml = match nvml() {
        Ok(n) => n,
        Err(e) => return vec![Err(e)],
    };
    let mut d = match nvml.device_by_pci_bus_id(nvml_bus(pci)) {
        Ok(d) => d,
        Err(e) => return vec![Err(format!("{pci}: {e}"))],
    };
    let mut out = Vec::new();
    let said = |what: String, r: Result<(), nvml_wrapper::error::NvmlError>| r.map(|()| what.clone()).map_err(|e| format!("{what}: {e}"));
    // (Only where it can be given one: a laptop's can't, `nvidia_caps`.)
    let limit = match tune.power_limit_w {
        Some(w) => Some(w * 1000),
        None => d.power_management_limit_default().ok(),
    };
    if let Some(mw) = limit.filter(|_| d.power_management_limit().is_ok()) {
        out.push(said(format!("power limit {} W", mw / 1000), d.set_power_management_limit(mw)));
    }
    match tune.max_gpu_mhz {
        Some(max) => {
            let min = nvidia_rest_mhz(&d).min(max);
            out.push(said(format!("GPU clock {min}–{max} MHz"), d.set_gpu_locked_clocks(GpuLockedClocksSetting::Numeric { min_clock_mhz: min, max_clock_mhz: max })));
        }
        None => out.push(said("GPU clock as the driver has it".into(), d.reset_gpu_locked_clocks())),
    }
    out.push(said(format!("persistence {}", if tune.persistent == Some(true) { "on" } else { "off" }), d.set_persistent(tune.persistent == Some(true))));
    out
}

/// Apply the tuning kept to every GPU (or the one whose card is `card`,
/// "card1", as udev names it): root, at start and as it's changed. At
/// start (`untuned` false) a GPU nobody tuned is left as its driver
/// started it; as the tuning changes, one no longer tuned is put back to
/// its driver's own.
pub fn apply_kept(card: Option<&str>, untuned: bool) -> Vec<(String, Applied)> {
    let tuning = Tuning::load();
    crate::gpus::list()
        .into_iter()
        .filter(|g| card.is_none_or(|c| g.card.as_ref().and_then(|p| p.file_name()).is_some_and(|n| n == c)))
        .filter_map(|g| {
            let tune = tuning.gpus.iter().find(|t| t.pci == g.pci).cloned();
            let tune = tune.or_else(|| untuned.then(|| tuning.of(&g.pci)))?;
            let driver = tuning.driver.iter().find(|d| d.pci == g.pci);
            Some((g.name.clone(), apply(&g, &tune, driver)))
        })
        .collect()
}

/// `new` to keep, with each GPU's driver limits as `kept` noted them, or
/// as they are now for a GPU tuned for the first time.
pub fn with_driver_limits(mut new: Tuning, kept: &Tuning) -> Tuning {
    new.driver =
        crate::gpus::list().iter().map(|g| kept.driver.iter().find(|d| d.pci == g.pci).cloned().unwrap_or_else(|| driver_limits(g))).filter(|d| d.min_mhz.is_some() || d.max_mhz.is_some()).collect();
    new
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NVIDIA's driver's word on powering its card down, read from its
    /// file as two drivers wrote it on the same laptop.
    #[test]
    fn nvidias_word_on_sleeping_its_card_is_read() {
        let v620 = "Runtime D3 status:          Disabled by default\nTegra iGPU Rail-Gating:     Disabled\nVideo Memory:               Active\n";
        let v615 = "Runtime D3 status:          Enabled (fine-grained)\nVideo Memory:               Off\n";
        assert_eq!((runtime_d3_said(v620), runtime_d3_said(v615)), (Some("Disabled by default"), Some("Enabled (fine-grained)")));
        assert_eq!(runtime_d3_said("Video Memory: Active\n"), None);
        // And what it runs with: as it comes, or told to.
        assert_eq!(
            (
                dynamic_power_param("EnableS0ixPowerManagement: 0\nDynamicPowerManagement: 3\nDynamicPowerManagementVideoMemoryThreshold: 200\n"),
                dynamic_power_param("DynamicPowerManagement: 2\n"),
                dynamic_power_param("")
            ),
            (Some(3), Some(2), None)
        );
    }

    /// Power's check box for NVIDIA's card is the computer's, not a
    /// mode's (a mode's Restore Defaults leaves it), and what root keeps
    /// for it is the driver's option, whole, in the file modprobe reads
    /// at the next start: written when it is chosen, gone when it isn't,
    /// and nothing touched where it was never chosen.
    #[test]
    fn nvidias_idle_option_is_kept_as_the_plan_says() {
        use crate::power_profile::Mode;
        let scratch = crate::test_dir::new("nvidia-idle-");
        let root = scratch.path();
        let file = root.join(NVIDIA_IDLE_CONF);
        let mut plan = Plan::default();
        assert!(!plan.nvidia_sleeps());
        assert!(!keep_nvidia_idle(root, plan.nvidia_sleeps()).unwrap() && !file.exists(), "written though never chosen");
        plan.set_nvidia_sleeps(true);
        assert!(!plan.customized(Mode::Balanced));
        plan.revert(Mode::Balanced);
        assert!(plan.nvidia_sleeps(), "a mode's Restore Defaults took the computer's choice");
        assert!(keep_nvidia_idle(root, plan.nvidia_sleeps()).unwrap());
        let kept = std::fs::read_to_string(&file).unwrap();
        assert!(kept.lines().any(|l| l == "options nvidia NVreg_DynamicPowerManagement=0x02"), "{kept}");
        assert!(kept.lines().all(|l| l.starts_with('#') || l.starts_with("options nvidia ")), "{kept}");
        assert!(!keep_nvidia_idle(root, true).unwrap(), "written again though it is as chosen");
        // (Through its saved form, as root's file holds the plan.)
        let plan: Plan = serde_json::from_str(&serde_json::to_string(&plan).unwrap()).unwrap();
        assert!(plan.nvidia_sleeps());
        assert!(keep_nvidia_idle(root, false).unwrap() && !file.exists());
    }

    /// A mode is as it comes until something of it is chosen; a choice is
    /// that mode's alone, shows as customized, and is gone on revert.
    #[test]
    fn a_modes_own_choices() {
        use crate::{cpu_tuning::CpuPreset, fans::Profile, power_profile::Mode};
        let mut plan = Plan::default();
        let (intel, nvidia) = ("0000:00:02.0", "0000:01:00.0");
        for mode in Mode::ALL {
            assert!(!plan.customized(mode));
            assert_eq!((plan.mode_cpu(mode), plan.mode_cpu_top(mode), plan.mode_fans(mode)), (cpu_for_mode(mode), 100, fans_for_mode(mode)));
            assert_eq!(plan.mode_gpu(mode, intel, false, true), for_mode(mode));
            assert_eq!(plan.mode_gpu_ready(mode), mode == Mode::Performance);
        }
        // (An NVIDIA card comes cooler on the battery in the middle mode.)
        assert_eq!((plan.mode_gpu(Mode::Balanced, nvidia, true, true), plan.mode_gpu(Mode::Balanced, nvidia, true, false)), (Preset::Cooler, Preset::Balanced));
        plan.set_mode(Mode::Balanced, "cpu", Some(CpuPreset::Fastest.id().into()));
        plan.set_mode(Mode::Balanced, "cpu-top", Some("70".into()));
        plan.set_mode(Mode::Balanced, nvidia, Some(Preset::Fastest.id().into()));
        plan.set_mode(Mode::Balanced, "gpu-ready", Some("on".into()));
        plan.set_mode(Mode::Balanced, "fans", Some(Profile::Coolest.word().into()));
        assert!(plan.customized(Mode::Balanced) && !plan.customized(Mode::PowerSaver) && !plan.customized(Mode::Performance));
        assert_eq!((plan.mode_cpu(Mode::Balanced), plan.mode_cpu_top(Mode::Balanced), plan.mode_fans(Mode::Balanced)), (CpuPreset::Fastest, 70, Profile::Coolest));
        assert_eq!(
            (plan.mode_gpu(Mode::Balanced, nvidia, true, true), plan.mode_gpu(Mode::Balanced, intel, false, true), plan.mode_gpu_ready(Mode::Balanced)),
            (Preset::Fastest, Preset::Balanced, true)
        );
        // The others as they were; a top speed out of range is held in it.
        assert_eq!((plan.mode_cpu(Mode::PowerSaver), plan.mode_cpu(Mode::Performance)), (CpuPreset::Saving, CpuPreset::Fastest));
        plan.set_mode(Mode::PowerSaver, "cpu-top", Some("3".into()));
        assert_eq!(plan.mode_cpu_top(Mode::PowerSaver), LEAST_TOP);
        // A card's top clock: a ceiling of its own for the mode, the
        // lowest clock never raised to it.
        assert_eq!(plan.mode_gpu_top(Mode::Performance, intel), 100);
        plan.set_mode(Mode::Performance, &format!("{intel}:top"), Some("70".into()));
        assert_eq!((plan.mode_gpu_top(Mode::Performance, intel), plan.mode_gpu_top(Mode::Performance, nvidia), plan.mode_gpu_top(Mode::Balanced, intel)), (70, 100, 100));
        let xe = Caps::Xe(XeCaps { lowest: 100, efficient: 700, highest: 2450, min_now: 700, max_now: 2450, profiles: true, power_saving_now: false });
        let fastest = preset(intel, Preset::Fastest, &xe);
        assert_eq!(with_top(fastest.clone(), &xe, 100), fastest);
        let held = with_top(fastest.clone(), &xe, 70);
        assert_eq!((held.max_mhz, held.min_mhz), (Some(1700), None));
        // (A preset's own lower ceiling stays; a lowest clock chosen
        // above the new ceiling goes back to the driver's.)
        let cooler = preset(intel, Preset::Cooler, &xe);
        assert_eq!(with_top(cooler.clone(), &xe, 90).max_mhz, cooler.max_mhz);
        assert_eq!(with_top(GpuTune { min_mhz: Some(2000), ..fastest.clone() }, &xe, 50).min_mhz, None);
        let nv = Caps::Nvidia(NvidiaCaps { power: None, min_gpu_mhz: 210, max_gpu_mhz: 3000, persistent_now: None });
        assert_eq!(with_top(preset(nvidia, Preset::Balanced, &nv), &nv, 50).max_gpu_mhz, Some(1500));
        plan.revert(Mode::Balanced);
        assert!(!plan.customized(Mode::Balanced) && plan.customized(Mode::PowerSaver));
        assert_eq!((plan.mode_cpu(Mode::Balanced), plan.mode_fans(Mode::Balanced)), (CpuPreset::Balanced, Profile::Cool));
    }

    /// Each engine class's patience raised to the most the driver has,
    /// never lowered, and nothing written where there is nothing to raise.
    #[test]
    fn xe_waits_as_long_as_it_can_for_a_job_to_start() {
        let scratch = crate::test_dir::new("gpu-tuning-patience-");
        let dir = scratch.path();
        for (engine, now, most) in [("gt0/engines/rcs", "5000", "10000"), ("gt0/engines/ccs", "10000", "10000"), ("gt1/engines/vcs", "5000", "10000"), ("gt1/engines/odd", "5000", "")] {
            let at = dir.join("tile0").join(engine);
            std::fs::create_dir_all(&at).unwrap();
            std::fs::write(at.join("job_timeout_ms"), now).unwrap();
            if !most.is_empty() {
                std::fs::write(at.join("job_timeout_max"), most).unwrap();
            }
        }
        let done = xe_patience(dir);
        assert_eq!(done.len(), 2, "{done:?}");
        assert!(done.iter().all(Result::is_ok));
        let read = |engine: &str| std::fs::read_to_string(dir.join("tile0").join(engine).join("job_timeout_ms")).unwrap();
        assert_eq!((read("gt0/engines/rcs"), read("gt0/engines/ccs"), read("gt1/engines/vcs"), read("gt1/engines/odd")), ("10000".into(), "10000".into(), "10000".into(), "5000".into()));
        assert!(xe_patience(dir).is_empty());
    }

    fn xe() -> Caps {
        Caps::Xe(XeCaps { lowest: 100, efficient: 700, highest: 2450, min_now: 700, max_now: 2450, profiles: true, power_saving_now: false })
    }

    /// The plan's defaults: each mode's own preset for the processors and
    /// every GPU; on battery the mode's, but NVIDIA's GPU on Cooler and
    /// Quieter. A choice back on its default leaves nothing kept.
    #[test]
    fn fedora_mapping_preserves_unrelated_or_custom_choices() {
        let conf = "[main]\n# keep this\n[profiles]\n performance = throughput-performance\nbalanced=balanced\n[battery]\nperformance=other\n";
        let out = laptop_mapping(conf).unwrap();
        assert_eq!(out, conf.replace("throughput-performance", "olo-low-latency"));
        assert!(laptop_mapping(&out).is_none());
        assert!(laptop_mapping("[profiles]\nperformance=my-profile\n").is_none());
    }

    #[test]
    fn latency_tail_only_extends_short_delays_and_restores_its_own_value() {
        let scratch = crate::test_dir::new("power-tail-");
        let dir = scratch.path();
        std::fs::create_dir_all(dir.join("power")).unwrap();
        let file = dir.join("power/autosuspend_delay_ms");
        for (start, ret) in [("0", Some(0)), ("2000", None), ("-1", None)] {
            std::fs::write(&file, start).unwrap();
            assert_eq!(runtime_tail(dir, true, None).unwrap(), ret);
            assert_eq!(runtime_tail(dir, false, ret).unwrap(), None);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), start);
        }
        std::fs::write(&file, "700").unwrap();
        runtime_tail(dir, false, Some(0)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "700");
    }

    #[test]
    fn the_plan_s_defaults_and_choices() {
        use crate::{cpu_tuning::CpuPreset, power_profile::Mode};
        let mut plan = Plan::default();
        let (intel, nvidia) = ("0000:00:02.0", "0000:01:00.0");
        assert_eq!(plan.cpu(When::Mode(Mode::PowerSaver)), Some(CpuPreset::Saving));
        assert_eq!(plan.cpu(When::Battery), None);
        assert_eq!(plan.gpu(When::Mode(Mode::Performance), intel, false), Some(Preset::Fastest));
        assert_eq!(plan.gpu(When::Battery, intel, false), None);
        assert_eq!(plan.gpu(When::Battery, nvidia, true), Some(Preset::Cooler));
        // In force: Performance on battery leaves the processors and
        // Intel's GPU fastest, NVIDIA's saving power.
        assert_eq!(plan.cpu_now(Mode::Performance, true), CpuPreset::Fastest);
        assert_eq!(plan.gpu_now(Mode::Performance, true, intel, false), Preset::Fastest);
        assert_eq!(plan.gpu_now(Mode::Performance, true, nvidia, true), Preset::Cooler);
        assert_eq!(plan.gpu_now(Mode::Performance, false, nvidia, true), Preset::Fastest);
        // Chosen otherwise: kept; back on the default: gone.
        plan.set_cpu(When::Battery, Some(CpuPreset::Saving));
        plan.set_gpu(When::Battery, nvidia, true, None);
        plan.set_gpu(When::Mode(Mode::Balanced), intel, false, Some(Preset::Cooler));
        assert_eq!(plan.chosen.len(), 3, "{plan:?}");
        assert_eq!(plan.cpu_now(Mode::Performance, true), CpuPreset::Saving);
        assert_eq!(plan.gpu_now(Mode::Performance, true, nvidia, true), Preset::Fastest, "NVIDIA's as the mode on battery");
        assert_eq!(plan.gpu_now(Mode::Balanced, false, intel, false), Preset::Cooler);
        plan.set_cpu(When::Battery, None);
        plan.set_gpu(When::Battery, nvidia, true, Some(Preset::Cooler));
        plan.set_gpu(When::Mode(Mode::Balanced), intel, false, Some(Preset::Balanced));
        assert!(plan.chosen.is_empty(), "{plan:?}");
        // Kept as JSON and read back.
        plan.set_cpu(When::Mode(Mode::PowerSaver), Some(CpuPreset::Balanced));
        let back: Plan = serde_json::from_str(&serde_json::to_string(&plan).unwrap()).unwrap();
        assert_eq!(back, plan);
    }

    /// The processors' top speed: Balanced's 75% unless chosen, the
    /// others' 100%; on battery the mode's; a choice back on its preset's
    /// own leaves nothing kept.
    #[test]
    fn the_plan_s_top_speeds() {
        use crate::{cpu_tuning::CpuPreset, power_profile::Mode};
        let mut plan = Plan::default();
        assert_eq!(plan.cpu_top(When::Mode(Mode::Balanced)), Some(100));
        assert_eq!(plan.cpu_top(When::Mode(Mode::Performance)), Some(100));
        assert_eq!(plan.cpu_top(When::Battery), None);
        assert_eq!((plan.cpu_top_now(Mode::Balanced, false), plan.cpu_top_now(Mode::Balanced, true), plan.cpu_top_now(Mode::PowerSaver, true)), (100, 100, 100));
        // Balanced at 90%; on battery 60%.
        plan.set_cpu_top(When::Mode(Mode::Balanced), Some(90));
        plan.set_cpu_top(When::Battery, Some(60));
        assert_eq!((plan.cpu_top_now(Mode::Balanced, false), plan.cpu_top_now(Mode::Performance, true)), (90, 60));
        // A preset chosen on battery takes its own top unless one's chosen.
        plan.set_cpu_top(When::Battery, None);
        plan.set_cpu(When::Battery, Some(CpuPreset::Balanced));
        assert_eq!(plan.cpu_top_now(Mode::Performance, true), 100);
        plan.set_cpu(When::Battery, None);
        // Back on the defaults: nothing kept.
        plan.set_cpu_top(When::Mode(Mode::Balanced), Some(100));
        assert!(plan.chosen.is_empty(), "{plan:?}");
    }

    /// The fans: nothing chosen, nothing said (the profile is left as it
    /// is); a mode's own; on battery the battery's, else the mode's; a
    /// choice taken back is no choice. Auto is a choice like the others.
    #[test]
    fn the_plan_s_fans() {
        use crate::{fans::Profile, power_profile::Mode};
        let mut plan = Plan::default();
        assert_eq!(plan.fans_now(Mode::Performance, true), None);
        plan.set_fans(When::Mode(Mode::Performance), Some(Profile::Coolest));
        plan.set_fans(When::Mode(Mode::PowerSaver), Some(Profile::Auto));
        assert_eq!(
            (plan.fans_now(Mode::Performance, false), plan.fans_now(Mode::Performance, true), plan.fans_now(Mode::PowerSaver, false), plan.fans_now(Mode::Balanced, false)),
            (Some(Profile::Coolest), Some(Profile::Coolest), Some(Profile::Auto), None)
        );
        plan.set_fans(When::Battery, Some(Profile::Cool));
        assert_eq!((plan.fans_now(Mode::Performance, true), plan.fans_now(Mode::Performance, false)), (Some(Profile::Cool), Some(Profile::Coolest)));
        assert_eq!(plan.chosen.get("battery/fans").map(String::as_str), Some("cool-1"));
        for when in [When::Battery, When::Mode(Mode::Performance), When::Mode(Mode::PowerSaver)] {
            plan.set_fans(when, None);
        }
        assert!(plan.chosen.is_empty(), "{plan:?}");
    }

    /// NVMe drives: left as they are unless chosen; on battery the
    /// mode's; a choice back on Auto leaves nothing kept.
    #[test]
    fn the_plan_s_drives() {
        use crate::{nvme_power::NvmePreset, power_profile::Mode};
        let mut plan = Plan::default();
        assert_eq!(plan.nvme_now(Mode::Performance, true, "S1"), NvmePreset::AsIs);
        plan.set_nvme(When::Mode(Mode::PowerSaver), "S1", Some(NvmePreset::Coolest));
        plan.set_nvme(When::Battery, "S1", Some(NvmePreset::Cooler));
        assert_eq!(
            (plan.nvme_now(Mode::PowerSaver, false, "S1"), plan.nvme_now(Mode::Performance, true, "S1"), plan.nvme_now(Mode::PowerSaver, false, "S2")),
            (NvmePreset::Coolest, NvmePreset::Cooler, NvmePreset::AsIs)
        );
        plan.set_nvme(When::Mode(Mode::PowerSaver), "S1", Some(NvmePreset::AsIs));
        plan.set_nvme(When::Battery, "S1", None);
        assert!(plan.chosen.is_empty(), "{plan:?}");
    }

    /// The plan applied: each GPU on what it says for the mode and the
    /// power supply, Custom its knobs as set by hand.
    #[test]
    fn the_plan_sets_the_gpus() {
        use crate::power_profile::Mode;
        let nv = Caps::Nvidia(NvidiaCaps { power: Some((5, 75, 60, 60)), min_gpu_mhz: 180, max_gpu_mhz: 3090, persistent_now: Some(false) });
        let gpus = vec![PlanGpu { pci: "0000:00:02.0".into(), caps: xe(), nvidia: false }, PlanGpu { pci: "0000:01:00.0".into(), caps: nv, nvidia: true }];
        let kept = Tuning::default();
        let mains = scenario(&kept, &gpus, Mode::Performance, false).unwrap();
        assert!(mains.gpus.iter().all(|g| g.preset == Preset::Fastest), "{mains:?}");
        let battery = scenario(&mains, &gpus, Mode::Performance, true).unwrap();
        assert_eq!((battery.of("0000:00:02.0").preset, battery.of("0000:01:00.0").preset), (Preset::Fastest, Preset::Cooler));
        assert_eq!(scenario(&battery, &gpus, Mode::Performance, true), None, "on it already");
        // Custom: the knobs set by hand.
        let mut custom = battery.clone();
        custom.set_custom(GpuTune { pci: "0000:01:00.0".into(), max_gpu_mhz: Some(1200), ..Default::default() });
        custom.plan.set_gpu(When::Battery, "0000:01:00.0", true, Some(Preset::Custom));
        let set = scenario(&custom, &gpus, Mode::Performance, true).unwrap();
        assert_eq!((set.of("0000:01:00.0").preset, set.of("0000:01:00.0").max_gpu_mhz), (Preset::Custom, Some(1200)));
    }

    #[test]
    fn presets() {
        let c = preset("0000:00:02.0", Preset::Cooler, &xe());
        assert_eq!((c.min_mhz, c.max_mhz, c.power_saving), (None, Some(1600), Some(true)));
        let f = preset("0000:00:02.0", Preset::Fastest, &xe());
        assert_eq!((f.min_mhz, f.max_mhz, f.power_saving), (None, Some(2450), Some(false)));
        assert!(preset("0000:00:02.0", Preset::Balanced, &xe()).is_default());
        // A board with a writable watt limit. The P1's is firmware-owned.
        let n = Caps::Nvidia(NvidiaCaps { power: Some((5, 75, 60, 60)), min_gpu_mhz: 210, max_gpu_mhz: 3090, persistent_now: Some(false) });
        let c = preset("0000:01:00.0", Preset::Cooler, &n);
        assert_eq!((c.power_limit_w, c.max_gpu_mhz), (Some(40), Some(2160)));
        assert_eq!(preset("0000:01:00.0", Preset::Fastest, &n).power_limit_w, None);
    }

    #[test]
    fn kept_only_when_changed() {
        let mut t = Tuning::default();
        t.set(GpuTune { pci: "a".into(), ..Default::default() });
        assert!(t.gpus.is_empty());
        t.set(GpuTune { pci: "a".into(), preset: Preset::Cooler, max_mhz: Some(1600), ..Default::default() });
        assert_eq!(t.of("a").max_mhz, Some(1600));
        assert_eq!(t.of("b").preset, Preset::Balanced);
    }

    /// This computer's GPUs, what they allow (`cargo test -p olo-system
    /// gpu_tuning -- --ignored --nocapture`; wakes NVIDIA's).
    #[test]
    #[ignore]
    fn live_nvidia_detail() {
        use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureThreshold as T};
        let Ok(nvml) = nvml() else { return };
        for g in crate::gpus::list().into_iter().filter(|g| g.driver == "nvidia") {
            let d = nvml.device_by_pci_bus_id(nvml_bus(&g.pci)).unwrap();
            eprintln!(
                "limit {:?} enforced {:?} default {:?} constraints {:?}",
                d.power_management_limit(),
                d.enforced_power_limit(),
                d.power_management_limit_default(),
                d.power_management_limit_constraints()
            );
            eprintln!("mem clocks {:?}", d.supported_memory_clocks());
            eprintln!("max clocks gfx {:?} mem {:?} sm {:?}", d.max_clock_info(Clock::Graphics), d.max_clock_info(Clock::Memory), d.max_clock_info(Clock::SM));
            for t in [T::Shutdown, T::Slowdown, T::GpuMax, T::AcousticMin, T::AcousticCurr, T::AcousticMax] {
                eprintln!("threshold {t:?}: {:?}", d.temperature_threshold(t));
            }
            eprintln!("pstate {:?} persistence {:?}", d.performance_state(), d.is_in_persistent_mode());
        }
    }

    #[test]
    fn i915_guc_slpc_caps_and_apply() {
        let dir = PathBuf::from(format!("/var/tmp/olo-i915-tuning-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let gt = dir.join("drm/card1/gt/gt0");
        std::fs::create_dir_all(&gt).unwrap();
        for (name, val) in [
            ("rps_RPn_freq_mhz", "100\n"),
            ("rps_RP1_freq_mhz", "300\n"),
            ("rps_RP0_freq_mhz", "1500\n"),
            ("rps_min_freq_mhz", "100\n"),
            ("rps_max_freq_mhz", "1500\n"),
            ("slpc_power_profile", "[base]    power_saving\n"),
        ] {
            std::fs::write(gt.join(name), val).unwrap();
        }
        let c = xe_caps(&dir).expect("i915 caps");
        assert_eq!(
            c,
            XeCaps {
                lowest: 100,
                efficient: 300,
                highest: 1500,
                min_now: 100,
                max_now: 1500,
                profiles: true,
                power_saving_now: false,
            }
        );
        let cooler = preset("0000:00:02.0", Preset::Cooler, &Caps::Xe(c));
        assert_eq!((cooler.max_mhz, cooler.power_saving), (Some(900), Some(true)));
        let res = apply_xe(&dir, &cooler, None);
        assert!(res.iter().all(Result::is_ok), "{res:?}");
        assert_eq!(std::fs::read_to_string(gt.join("rps_max_freq_mhz")).unwrap().trim(), "900");
        assert_eq!(std::fs::read_to_string(gt.join("slpc_power_profile")).unwrap().trim(), "power_saving");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore]
    fn live() {
        for g in crate::gpus::list() {
            eprintln!("{} ({}): {:?}", g.name, g.driver, caps(&g, true));
        }
    }
}
