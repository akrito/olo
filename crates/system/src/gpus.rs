//! The computer's GPUs, as the kernel's DRM devices show them: each one's
//! PCI address, its maker and model (named from the PCI ID database,
//! hwdata's pci.ids), its driver, whether the computer started on it,
//! its card and render nodes, and the display connectors wired to it.
//! A device on no PCI bus (an Apple silicon Mac's GPU and its display
//! controller, two cards) is named from its device tree's `compatible`.
//! Read from sysfs only: a GPU asleep stays asleep.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Gpu {
    /// Its PCI address ("0000:01:00.0"): the same from one start to the
    /// next, how a choice of GPU is kept. A device on no PCI bus: its
    /// platform name ("406400000.gpu").
    pub pci: String,
    /// Its PCI ids; 0 on no PCI bus.
    pub vendor: u16,
    pub device: u16,
    pub driver: String,
    /// "Intel Graphics", "NVIDIA RTX PRO 2000 Blackwell Generation Laptop
    /// GPU"; "Apple GPU", "Apple display controller".
    pub name: String,
    /// "Intel", "NVIDIA", "Apple"; "GPU" where nothing says.
    pub maker: &'static str,
    /// The one the computer started on (`olo_boot_gpu`).
    pub boot: bool,
    /// Its nodes: "/dev/dri/card1", "/dev/dri/renderD129".
    pub card: Option<PathBuf>,
    pub render: Option<PathBuf>,
    /// The device is Apple's separate display controller.
    pub scanout_only: bool,
    /// The display connectors wired to it ("eDP-1", "HDMI-A-2").
    pub connectors: Vec<String>,
    /// Its folder in sysfs.
    pub sysfs: PathBuf,
}

impl Gpu {
    pub fn maker(&self) -> &'static str {
        self.maker
    }
}

fn maker(vendor: u16) -> &'static str {
    match vendor {
        0x10de => "NVIDIA",
        0x8086 => "Intel",
        0x1002 => "AMD",
        0x106b => "Apple",
        _ => "GPU",
    }
}

fn read(p: impl AsRef<Path>) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn hex(p: impl AsRef<Path>) -> u16 {
    u16::from_str_radix(read(p).trim().trim_start_matches("0x"), 16).unwrap_or(0)
}

/// Every GPU with a DRM card, with the preferred renderer first.
pub fn list() -> Vec<Gpu> {
    list_in(Path::new("/sys"))
}

fn list_in(sys: &Path) -> Vec<Gpu> {
    list_with(sys, pci_name)
}

fn list_with(sys: &Path, name_for: impl Fn(u16, u16) -> Option<String>) -> Vec<Gpu> {
    let inventory = olo_boot_gpu::Inventory::read(sys);
    let mut out: Vec<Gpu> = Vec::new();
    for card in inventory.cards {
        let device = card.device;
        let Some(pci) = device.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        if out.iter().any(|g| g.pci == pci) {
            continue;
        }
        let (vendor, product) = (hex(device.join("vendor")), hex(device.join("device")));
        let driver = std::fs::read_link(device.join("driver")).ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
        let card_name = card.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let connectors = inventory.connectors.iter().filter_map(|p| p.file_name()?.to_str()?.strip_prefix(&format!("{card_name}-")).map(str::to_owned)).collect();
        let render = std::fs::read_dir(device.join("drm")).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).find(|n| n.starts_with("renderD"));
        let (m, name, scanout_only) = if vendor == 0 && product == 0 {
            let compatible = read(device.join("of_node/compatible"));
            let apple_display = compatible.split('\0').any(|id| id == "apple,display-subsystem");
            let (m, name) = if apple_display {
                ("Apple", "Apple display controller")
            } else if compatible.split('\0').any(|id| id.starts_with("apple,")) {
                ("Apple", "Apple GPU")
            } else {
                ("GPU", "GPU")
            };
            (m, name.to_owned(), apple_display)
        } else {
            let m = maker(vendor);
            let name = match name_for(vendor, product) {
                Some(model) if model.starts_with(m) => model,
                Some(model) => format!("{m} {model}"),
                None => format!("{m} GPU"),
            };
            (m, name, false)
        };
        out.push(Gpu {
            pci,
            vendor,
            device: product,
            driver,
            name,
            maker: m,
            boot: inventory.choice.as_ref().is_some_and(|c| c.boot.is_some() && c.gpu.device == device),
            card: Some(PathBuf::from("/dev/dri").join(&card_name)),
            render: render.map(|r| PathBuf::from("/dev/dri").join(r)),
            scanout_only,
            connectors,
            sysfs: device,
        });
    }
    out.sort_by_key(|g| !(g.boot || (!g.scanout_only && inventory.choice.as_ref().is_some_and(|c| c.gpu.device == g.sysfs))));
    out
}

/// A database may cover only some devices. Keep looking for this ID.
fn lookup(roots: &[PathBuf], vendor: u16, device: u16) -> Option<String> {
    for base in roots {
        for file in ["hwdata/pci.ids", "misc/pci.ids", "pci.ids"] {
            if let Some(db) = olo_xdg::reference::read_text(&base.join(file), 16 * 1024 * 1024)
                && let Some(name) = model_in(&db, vendor, device)
                && !name.is_empty()
            {
                return Some(name);
            }
        }
    }
    None
}

type Model = std::sync::OnceLock<Option<String>>;
type Id = (u16, u16, bool);

/// Each device has a result slot. Only the index needs a lock. A reader
/// on the compositor thread uses get(), which never waits for a lookup.
#[derive(Default)]
struct Names(std::sync::Mutex<Vec<(Id, std::sync::Arc<Model>)>>);

static NAMES: Names = Names(std::sync::Mutex::new(Vec::new()));

impl Names {
    fn slot(&self, id: Id) -> (std::sync::Arc<Model>, bool) {
        let mut names = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, slot)) = names.iter().find(|(key, _)| *key == id) {
            return (slot.clone(), false);
        }
        let slot = std::sync::Arc::new(Model::new());
        names.push((id, slot.clone()));
        (slot, true)
    }

    fn cached(&self, id: Id, read: impl FnOnce() -> Option<String> + Send + 'static) -> Option<String> {
        let (slot, first) = self.slot(id);
        if first {
            let worker = slot.clone();
            let _ = std::thread::Builder::new().name("gpu-names".into()).spawn(move || {
                worker.get_or_init(read);
            });
        }
        slot.get().cloned().flatten()
    }
}

/// A PCI device's marketing name, looked up once per process and device.
/// The GPU tuning helper must never reuse an unprivileged lookup.
pub fn pci_name(vendor: u16, device: u16) -> Option<String> {
    let (slot, _) = NAMES.slot((vendor, device, olo_xdg::reference::privileged()));
    slot.get_or_init(|| lookup(&olo_xdg::reference::directories(), vendor, device)).clone()
}

/// The compositor can reply while the startup worker is reading the
/// database. A card first seen here starts its own lookup.
pub fn list_cached() -> Vec<Gpu> {
    let privileged = olo_xdg::reference::privileged();
    cached_in(Path::new("/sys"), &NAMES, privileged, |v, d| lookup(&olo_xdg::reference::directories(), v, d))
}

fn cached_in(sys: &Path, names: &Names, privileged: bool, read: impl Fn(u16, u16) -> Option<String> + Copy + Send + 'static) -> Vec<Gpu> {
    list_with(sys, |v, d| names.cached((v, d, privileged), move || read(v, d)).or_else(|| Some(format!("GPU ({v:04x}:{d:04x})"))))
}

fn model_in(db: &str, vendor: u16, device: u16) -> Option<String> {
    let (vendor, device) = (format!("{vendor:04x}"), format!("{device:04x}"));
    let mut in_vendor = false;
    for line in db.lines() {
        if !line.starts_with('\t') && !line.starts_with('#') && !line.is_empty() {
            in_vendor = line.starts_with(&vendor);
        } else if in_vendor
            && let Some(rest) = line.strip_prefix('\t')
            && !rest.starts_with('\t')
            && let Some(model) = rest.strip_prefix(&device)
        {
            let model = model.trim();
            let model = match (model.find('['), model.rfind(']')) {
                (Some(a), Some(b)) if b > a => &model[a + 1..b],
                _ => model,
            };
            return Some(model.to_owned());
        }
    }
    None
}

/// The GPU at PCI address `pci`, if there is one.
pub fn by_pci(pci: &str) -> Option<Gpu> {
    list().into_iter().find(|g| g.pci == pci)
}

/// xe's queue priorities, as its config query says them.
pub const XE_NORMAL: u8 = 1;
pub const XE_HIGH: u8 = 2;

/// `struct drm_xe_device_query` (the kernel's xe_drm.h).
#[repr(C)]
#[derive(Default)]
struct XeQuery {
    extensions: u64,
    query: u32,
    size: u32,
    data: u64,
    reserved: [u64; 2],
}

/// `DRM_IOCTL_XE_DEVICE_QUERY`: `_IOWR('d', DRM_COMMAND_BASE + 0, struct
/// drm_xe_device_query)`.
const XE_DEVICE_QUERY: libc::c_ulong = (3 << 30) | ((std::mem::size_of::<XeQuery>() as libc::c_ulong) << 16) | ((b'd' as libc::c_ulong) << 8) | 0x40;
/// `DRM_XE_DEVICE_QUERY_CONFIG`, and in its answer
/// `DRM_XE_QUERY_CONFIG_MAX_EXEC_QUEUE_PRIORITY`.
const XE_CONFIG: u32 = 2;
const XE_CONFIG_MAX_PRIORITY: usize = 4;

/// The highest priority Intel's xe would give work of the calling
/// thread's on the GPU `device` is an open node of (0 low, [`XE_NORMAL`],
/// [`XE_HIGH`]): the driver's own word, by its config query, and the
/// test it makes whenever a queue is made
/// (`xe_exec_queue_device_get_max_priority`: high for a thread that
/// may set priorities, CAP_SYS_NICE, as the kernel and its security
/// module see it). What EGL says of a context's priority isn't this:
/// Mesa asks the kernel for no more than the driver allows and reports
/// what the program asked (HACKING, "The GPU has priorities too").
/// None: not xe's device (the number means something else to another
/// driver, so it is never sent to one), or it wouldn't say. Two system
/// calls on a node the caller holds open; it opens nothing, so a GPU
/// asleep stays asleep.
pub fn xe_highest_priority(device: std::os::fd::BorrowedFd<'_>) -> Option<u8> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::MetadataExt as _;
    let node = std::fs::File::from(device.try_clone_to_owned().ok()?).metadata().ok()?.rdev();
    let (major, minor) = (libc::major(node), libc::minor(node));
    let driver = std::fs::read_link(format!("/sys/dev/char/{major}:{minor}/device/driver")).ok()?;
    if driver.file_name()? != "xe" {
        return None;
    }
    let mut query = XeQuery { query: XE_CONFIG, ..Default::default() };
    // SAFETY: the kernel's structure, ours; with no room given it says
    // how much the answer takes.
    if unsafe { libc::ioctl(device.as_raw_fd(), XE_DEVICE_QUERY, &mut query as *mut XeQuery) } != 0 {
        return None;
    }
    let mut answer = vec![0u64; (query.size as usize).div_ceil(8)];
    query.data = answer.as_mut_ptr() as u64;
    // SAFETY: `answer` is at least the `size` bytes the kernel asked for.
    if unsafe { libc::ioctl(device.as_raw_fd(), XE_DEVICE_QUERY, &mut query as *mut XeQuery) } != 0 {
        return None;
    }
    xe_max_priority_in(&answer)
}

/// From `struct drm_xe_query_config` as 64-bit words: the count of its
/// values (32 bits, then padding), then the values.
fn xe_max_priority_in(answer: &[u64]) -> Option<u8> {
    let values = (*answer.first()? & 0xffff_ffff) as usize;
    if values <= XE_CONFIG_MAX_PRIORITY {
        return None;
    }
    u8::try_from(*answer.get(1 + XE_CONFIG_MAX_PRIORITY)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pci_ids_in_every_data_directory() {
        use std::fs;
        let tmp = crate::test_dir::new("gpus-");
        let roots = ["home", "profile", "system"].map(|dir| tmp.path().join(dir));
        for root in &roots {
            fs::create_dir_all(root.join("hwdata")).unwrap();
        }
        fs::write(roots[0].join("pci.ids"), "8086  Intel\n\t1234  Local\n").unwrap();
        let store = tmp.path().join("store");
        fs::write(&store, "8086  Intel\n\t1234  Earlier\n\t4567  Profile\n").unwrap();
        std::os::unix::fs::symlink(store, roots[1].join("hwdata/pci.ids")).unwrap();
        fs::write(roots[2].join("pci.ids"), "8086  Intel\n\t4567  System\n").unwrap();
        assert_eq!(lookup(&roots, 0x8086, 0x1234).as_deref(), Some("Local"));
        assert_eq!(lookup(&roots, 0x8086, 0x4567).as_deref(), Some("Profile"));
        assert_eq!(lookup(&roots[2..], 0x8086, 0x4567).as_deref(), Some("System"));
    }

    #[test]
    fn a_gpu_list_answers_while_the_database_is_busy() {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        const HANG_GUARD: Duration = Duration::from_secs(75);
        let tmp = crate::test_dir::new("gpus-");
        let sys = tmp.path();
        let card = sys.join("class/drm/card0");
        let device = sys.join("bus/pci/devices/0000:01:00.0");
        std::fs::create_dir_all(&card).unwrap();
        std::fs::create_dir_all(&device).unwrap();
        std::os::unix::fs::symlink(&device, card.join("device")).unwrap();
        std::fs::write(device.join("class"), "0x030000").unwrap();
        std::fs::write(device.join("vendor"), "0x8086").unwrap();
        std::fs::write(device.join("device"), "0x1234").unwrap();
        std::fs::write(sys.join("pci.ids"), "8086  Intel\n\t1234  Orchard\n").unwrap();
        let names = Names::default();
        let (reading, started) = channel();
        let (release, resume) = channel();
        let root = sys.to_owned();
        let id = (0x8086, 0x1234, false);
        let first = names.cached(id, move || {
            reading.send(()).unwrap();
            resume.recv_timeout(HANG_GUARD).expect("hang guard waiting for the GPU reply before releasing pci.ids");
            lookup(&[root], id.0, id.1)
        });
        assert!(first.is_none());
        started.recv_timeout(HANG_GUARD).expect("hang guard waiting for the database read");
        let reply = || cached_in(sys, &names, false, |_, _| panic!("duplicate database read"));
        let gpu = &reply()[0];
        assert_eq!(gpu.name, "Intel GPU (8086:1234)");
        release.send(()).unwrap();
        let slot = names.slot(id).0;
        let (sent, ready) = channel();
        std::thread::spawn(move || {
            slot.wait();
            sent.send(()).unwrap();
        });
        ready.recv_timeout(HANG_GUARD).expect("hang guard waiting for the completed PCI name");
        assert_eq!(reply()[0].name, "Intel Orchard");
    }

    #[test]
    fn the_drivers_word_on_priority() {
        // Five values, the fifth the highest priority; an older driver's
        // four have none; a short answer has none.
        assert_eq!(xe_max_priority_in(&[5, 0xb0a0, 0x12, 4096, 48, 2]), Some(2));
        assert_eq!(xe_max_priority_in(&[5 | 7 << 32, 0, 0, 0, 0, 1]), Some(1));
        assert_eq!(xe_max_priority_in(&[4, 0, 0, 0, 0]), None);
        assert_eq!(xe_max_priority_in(&[5, 0, 0]), None);
        assert_eq!(xe_max_priority_in(&[]), None);
        assert_eq!(std::mem::size_of::<XeQuery>(), 40);
        assert_eq!(XE_DEVICE_QUERY, 0xc028_6440);
        // A file that is no DRM node is asked nothing.
        let file = std::fs::File::open("/proc/self/status").unwrap();
        assert_eq!(xe_highest_priority(std::os::fd::AsFd::as_fd(&file)), None);
    }

    /// This computer's Intel card, asked for this (ordinary) process:
    /// `cargo test -p olo-system the_drivers_word_here -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore = "asks this computer's own driver"]
    fn the_drivers_word_here() {
        for g in list().into_iter().filter(|g| g.driver == "xe") {
            let node = std::fs::File::open(g.render.as_ref().unwrap()).unwrap();
            let highest = xe_highest_priority(std::os::fd::AsFd::as_fd(&node));
            println!("{}: the highest priority this process may have: {highest:?}; may set priorities: {}", g.pci, crate::caps::held(crate::caps::SYS_NICE));
            assert_eq!(highest, Some(if crate::caps::held(crate::caps::SYS_NICE) { XE_HIGH } else { XE_NORMAL }));
            // What an asking costs (app_server asks once as it takes a GPU
            // up): on a release build.
            let started = std::time::Instant::now();
            const TIMES: u32 = 2000;
            for _ in 0..TIMES {
                std::hint::black_box(xe_highest_priority(std::os::fd::AsFd::as_fd(&node)));
            }
            println!("an asking: {:.1} µs", started.elapsed().as_secs_f64() * 1e6 / f64::from(TIMES));
        }
    }

    #[test]
    fn names_from_the_database() {
        let db = "# comment\n10de  NVIDIA Corporation\n\t2d39  GB206GLM [RTX PRO 2000 Blackwell Generation Laptop GPU]\n\t\t17aa 235c  ThinkPad\n8086  Intel Corporation\n\tb0a0  Panther Lake [Intel Graphics]\n\t1234  Plain Name\n";
        assert_eq!(model_in(db, 0x10de, 0x2d39).as_deref(), Some("RTX PRO 2000 Blackwell Generation Laptop GPU"));
        assert_eq!(model_in(db, 0x8086, 0xb0a0).as_deref(), Some("Intel Graphics"));
        assert_eq!(model_in(db, 0x8086, 0x1234).as_deref(), Some("Plain Name"));
        assert_eq!(model_in(db, 0x8086, 0x9999), None);
    }

    /// An Apple silicon Mac's two cards (a MacBook Pro 14", M1 Pro, as
    /// read on 2026-12-11): the GPU, with a render node and no
    /// connectors, and the display controller, with the connectors and no
    /// render node; neither has PCI ids. Each is named for what it is,
    /// never "GPU GPU" (which both were, in Preferences ▸ Display and
    /// Terminal's summary), and the order stays the directory's.
    #[test]
    fn a_macs_gpu_and_display_controller() {
        let scratch = crate::test_dir::new("gpus-");
        let root = scratch.path();
        let (drm, soc) = (root.join("class/drm"), root.join("devices/platform/soc"));
        let card = |n: &str, dir: &str, compatible: &str, nodes: &[&str], connectors: &[&str]| {
            let device = soc.join(dir);
            std::fs::create_dir_all(device.join("of_node")).unwrap();
            std::fs::write(device.join("of_node/compatible"), compatible).unwrap();
            for node in nodes {
                std::fs::create_dir_all(device.join("drm").join(node)).unwrap();
            }
            std::fs::create_dir_all(drm.join(n)).unwrap();
            std::os::unix::fs::symlink(&device, drm.join(n).join("device")).unwrap();
            for c in connectors {
                std::fs::create_dir_all(drm.join(format!("{n}-{c}"))).unwrap();
            }
        };
        card("card1", "406400000.gpu", "apple,agx-t6000\0apple,agx-g13x\0", &["card1", "renderD128"], &[]);
        card("card2", "soc:display-subsystem", "apple,display-subsystem\0", &["card2", "controlD66"], &["eDP-1", "HDMI-A-1"]);
        card("card3", "0000:00:02.0", "", &[], &["DP-1"]);
        let pci = soc.join("0000:00:02.0");
        std::fs::write(pci.join("vendor"), "0x8086\n").unwrap();
        std::fs::write(pci.join("device"), "0xffff\n").unwrap();
        // The DRM directory cannot be read as a directory for this card.
        std::fs::write(pci.join("drm"), "").unwrap();
        std::fs::write(drm.join("card2/boot_display"), "1").unwrap();
        let gpus = list_in(root);
        assert_eq!(gpus.iter().filter(|g| g.boot).map(|g| (g.scanout_only, g.render.is_none())).collect::<Vec<_>>(), [(true, true)]);
        let seen: Vec<_> = gpus.iter().map(|g| (g.pci.as_str(), g.name.as_str(), g.maker(), g.render.is_some(), g.scanout_only, g.connectors.clone())).collect();
        assert_eq!(
            seen,
            [
                ("soc:display-subsystem", "Apple display controller", "Apple", false, true, vec!["HDMI-A-1".to_owned(), "eDP-1".to_owned()]),
                ("406400000.gpu", "Apple GPU", "Apple", true, false, vec![]),
                ("0000:00:02.0", "Intel GPU", "Intel", false, false, vec!["DP-1".to_owned()]),
            ]
        );
    }

    #[test]
    fn gpu_list_separates_display_order_from_boot_evidence() {
        let scratch = crate::test_dir::new("gpus-");
        let sys = scratch.path();
        let drm = sys.join("class/drm");
        for (name, pci, vendor) in [("card0", "0000:01:00.0", "0x10de"), ("card1", "0000:02:00.0", "0x1002")] {
            let card = drm.join(name);
            let device = sys.join("bus/pci/devices").join(pci);
            std::fs::create_dir_all(&card).unwrap();
            std::fs::create_dir_all(&device).unwrap();
            std::os::unix::fs::symlink(&device, card.join("device")).unwrap();
            std::fs::write(device.join("class"), "0x030000").unwrap();
            std::fs::write(device.join("vendor"), vendor).unwrap();
            if name == "card0" {
                std::fs::write(device.join("boot_vga"), "0").unwrap();
            }
        }

        let gpus = list_in(sys);
        assert_eq!(gpus.iter().map(|gpu| (gpu.vendor, gpu.boot)).collect::<Vec<_>>(), [(0x1002, false), (0x10de, false)]);
        std::fs::write(drm.join("card0/boot_display"), "1").unwrap();
        let gpus = list_in(sys);
        assert_eq!(gpus.iter().map(|gpu| (gpu.vendor, gpu.boot)).collect::<Vec<_>>(), [(0x10de, true), (0x1002, false)]);
    }

    /// This computer's (`cargo test -- --ignored`).
    #[test]
    #[ignore]
    fn live() {
        for g in list() {
            eprintln!("{g:?}");
        }
        // What a list costs whoever asks for one (app_server answers
        // `Request::Gpus` with it on its own loop): on a release build
        // (`cargo test --release -p olo-system gpus::tests::live -- --ignored --nocapture`).
        let started = std::time::Instant::now();
        const TIMES: u32 = 200;
        for _ in 0..TIMES {
            std::hint::black_box(list());
        }
        eprintln!("a list: {:.0} µs", started.elapsed().as_secs_f64() * 1e6 / f64::from(TIMES));
    }
}
