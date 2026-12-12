//! The system Olo Doctor runs on: Fedora, or Arch Linux and the systems
//! made from it (CachyOS, EndeavourOS, Manjaro). Each fix Doctor offers
//! on Fedora it offers on Arch too, made with Arch's own tools and
//! packages (2026-12-11: "we need to maintain feature parity with the
//! original"): the checks name packages by Fedora's names, and
//! [`package`] gives a package's name here.

use std::path::Path;

/// Which system's tools and packages a fix is made with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum System {
    Fedora,
    /// Arch Linux, or a system made from it.
    Arch,
    /// Another: what only a system's own tools can do isn't offered.
    Other,
}

/// The system under `fs` ("/"; a test's folder), by `/etc/os-release`'s
/// ID and ID_LIKE.
pub fn of(fs: &Path) -> System {
    if olo_xdg::apps::is_fedora(fs) {
        System::Fedora
    } else if olo_xdg::apps::is_arch(fs) {
        System::Arch
    } else {
        System::Other
    }
}

/// The running kernel's package on Arch ("linux-zen"), which Arch's
/// kernels write beside their modules (`pkgbase`): its headers are
/// `{pkgbase}-headers`, its start-up image `/boot/initramfs-{pkgbase}.img`.
pub fn kernel_package(fs: &Path) -> Option<String> {
    let release = std::fs::read_to_string(fs.join("proc/sys/kernel/osrelease")).ok()?;
    let name = std::fs::read_to_string(fs.join("usr/lib/modules").join(release.trim()).join("pkgbase")).ok()?;
    Some(name.trim().to_owned()).filter(|n| !n.is_empty())
}

/// The package Fedora names `fedora`, as it's named on the system under
/// `fs`; None where it has none (or needs none: SELinux's tools where
/// there's no SELinux).
pub fn package(fs: &Path, fedora: &str) -> Option<String> {
    if of(fs) != System::Arch {
        return Some(fedora.to_owned());
    }
    let same = |name: &str| Some(name.to_owned());
    match fedora {
        // The kernel's headers, for the kernel running.
        "kernel-devel-matched" | "kernel-devel" => kernel_package(fs).map(|k| format!("{k}-headers")),
        // NVIDIA's open modules: CachyOS builds them for each of its own
        // kernels (`linux-cachyos-nvidia-open`, made with the kernel and
        // updated with it); for any other, DKMS builds them (its headers
        // installed beside it: `packages`).
        "akmod-nvidia" => match kernel_package(fs) {
            Some(k) if k.starts_with("linux-cachyos") => Some(format!("{k}-nvidia-open")),
            _ => same("nvidia-open-dkms"),
        },
        // Plymouth's two-step plugin comes with Plymouth itself.
        "plymouth-plugin-two-step" => same("plymouth"),
        "policycoreutils-python-utils" => None,
        "kernel" | "kernel-core" => kernel_package(fs),
        "alsa-sof-firmware" => same("sof-firmware"),
        "google-noto-sans-cjk-vf-fonts" => same("noto-fonts-cjk"),
        "NetworkManager" => same("networkmanager"),
        "PackageKit" => same("packagekit"),
        // Fedora's own packages, with no counterpart to install.
        "kernel-modules" | "kernel-modules-core" | "kernel-modules-extra" | "linux-firmware-whence" => None,
        other => same(other),
    }
}

/// `names` (Fedora's) as they're named under `fs`, with what each needs
/// beside it there (NVIDIA's modules, the kernel's headers to build
/// with); those with none left out.
pub fn packages(fs: &Path, names: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        let Some(here) = package(fs, name) else { continue };
        if here.ends_with("-dkms")
            && let Some(headers) = package(fs, "kernel-devel-matched")
            && !out.contains(&headers)
        {
            out.push(headers);
        }
        if !out.contains(&here) {
            out.push(here);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fix's packages by the names the system it runs on has: Fedora's
    /// as they are, Arch's own (the running kernel's headers, NVIDIA's
    /// DKMS modules with them), none for what Arch doesn't need.
    #[test]
    fn packages_are_named_as_the_system_names_them() {
        let tmp = tempfile::Builder::new().prefix("olo-doctor-distro-").tempdir_in("/var/tmp").unwrap();
        let fs = tmp.path().to_path_buf();
        let w = |p: &str, t: &str| {
            let p = fs.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        };
        w("etc/os-release", "ID=fedora\n");
        assert_eq!(of(&fs), System::Fedora);
        assert_eq!(packages(&fs, &["akmod-nvidia", "kernel-devel-matched"]), ["akmod-nvidia", "kernel-devel-matched"]);
        w("etc/os-release", "NAME=\"CachyOS Linux\"\nID=cachyos\nID_LIKE=arch\n");
        w("proc/sys/kernel/osrelease", "7.3.6-zen1-1-zen\n");
        w("usr/lib/modules/7.3.6-zen1-1-zen/pkgbase", "linux-zen\n");
        assert_eq!(of(&fs), System::Arch);
        assert_eq!(packages(&fs, &["kernel-devel-matched", "gcc", "make"]), ["linux-zen-headers", "gcc", "make"]);
        assert_eq!(packages(&fs, &["akmod-nvidia"]), ["linux-zen-headers", "nvidia-open-dkms"]);
        assert_eq!(packages(&fs, &["plymouth-plugin-two-step", "policycoreutils-python-utils", "intel-media-driver"]), ["plymouth", "intel-media-driver"]);
        // On CachyOS's own kernel, the modules CachyOS built for it: no
        // DKMS, no headers.
        w("proc/sys/kernel/osrelease", "7.3.8-1-cachyos\n");
        w("usr/lib/modules/7.3.8-1-cachyos/pkgbase", "linux-cachyos-lts\n");
        assert_eq!(packages(&fs, &["akmod-nvidia"]), ["linux-cachyos-lts-nvidia-open"]);
        w("etc/os-release", "ID=debian\n");
        assert_eq!(of(&fs), System::Other);
    }
}
