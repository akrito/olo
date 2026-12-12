//! Olo's own login screen in another's place (GDM's on Fedora), as root
//! steps: what Olo Setup's "Olo's login screen" installs, and what Olo
//! Doctor offers (Ben, 2026-11-07: "the login screen should come up in
//! olo doctor as something it can do for me"), as tools/install-login.sh
//! --switch does. Its system files (PAM services, the unit, the login
//! screen's user and folders) are this build's own, carried in the
//! program, so an install keeps none of them in the home folder. The
//! programs it runs are copies the login screen's user can run, in
//! /usr/local/libexec/olo: an upgrade replaces the person's
//! (~/.local/bin), not these, so Doctor also says when they're older.

use std::path::{Path, PathBuf};

use crate::fix::{Step, UnitAction};

/// Its PAM services (/etc/pam.d), by name.
pub const PAM: &[(&str, &str)] = &[("olo-login", include_str!("../../../data/pam/olo-login")), ("olo-login-greeter", include_str!("../../../data/pam/olo-login-greeter"))];
/// Its PAM services no longer: the login screen logs in by the password
/// alone (it opens the keyring; a face or a fingerprint left it locked).
pub const PAM_GONE: &[&str] = &["olo-login-face", "olo-login-fingerprint"];
pub const UNIT: &str = include_str!("../../../data/systemd/olo-login.service");
pub const SYSUSERS: &str = include_str!("../../../data/sysusers/olo-greeter.conf");
pub const TMPFILES: &str = include_str!("../../../data/tmpfiles/olo-greeter.conf");

/// Where the login screen's programs are copied, and which.
pub const LIBEXEC: &str = "/usr/local/libexec/olo";
pub const PROGRAMS: [&str; 5] = ["olo-login", "olo-greeter", "olo-session", "olo-app-server", "olo-wlproxy"];
/// Olo's data the login screen draws with (icons, its look).
const SHARE: &str = "/usr/local/share/olo";
const SHARED: [&str; 5] = ["icons", "brand", "fonts", "wallpapers", "themes"];
/// SELinux's labels for Olo's login screen, as GDM's are: its program
/// runs as a display manager (`xdm_t`, from which the person's session
/// may start: as `bin_t` it was `unconfined_service_t`, which may not),
/// its folders the display manager's own (tools/install-login.sh: the
/// same).
pub const SELINUX_LABELS: &[(&str, &str)] = &[("/usr/local/libexec/olo/olo-login", "xdm_exec_t"), ("/run/olo-login(/.*)?", "xdm_var_run_t"), ("/var/lib/olo-greeter(/.*)?", "xdm_var_lib_t")];
/// The unit that makes it the login screen (`Alias=display-manager.service`).
pub const SERVICE: &str = "olo-login.service";

/// The steps that make Olo's login screen the login screen (or bring its
/// copies up to date: every step can be done again), from the programs
/// in `bin` (and `pam_olo_keyring.so` there) and Olo's data in `share`;
/// `instead` is the display manager it takes the place of (its unit,
/// disabled: `gdm.service`), if there is one.
/// Whether the computer under `fs` is set to start to something other
/// than `graphical.target` (its `default.target` link).
pub fn starts_to_console(fs: &Path) -> bool {
    std::fs::read_link(fs.join("etc/systemd/system/default.target")).is_ok_and(|t| t.file_name().is_some_and(|n| n != "graphical.target"))
}

/// The package with SELinux's `semanage`.
pub const SEMANAGE_PACKAGE: &str = "policycoreutils-python-utils";

pub fn steps(bin: &Path, share: &Path, instead: Option<&str>) -> Vec<Step> {
    let libexec = PathBuf::from(LIBEXEC);
    let mut steps = Vec::new();
    for name in PROGRAMS {
        let from = bin.join(name);
        if from.is_file() {
            steps.push(Step::CopyFile { from, to: libexec.join(name), mode: 0o755 });
        }
    }
    for d in SHARED {
        if share.join(d).is_dir() {
            steps.push(Step::CopyTree { from: share.join(d), to: PathBuf::from(SHARE).join(d), mode: 0o644 });
        }
    }
    for (name, text) in PAM {
        steps.push(Step::WriteFile { path: PathBuf::from("/etc/pam.d").join(name), content: (*text).to_owned(), mode: 0o644 });
    }
    for name in PAM_GONE {
        steps.push(Step::RemoveFile { path: PathBuf::from("/etc/pam.d").join(name) });
    }
    // The login password opens Olo's keyring (olo-login's PAM names it).
    if let Some(from) = pam_module(bin) {
        steps.push(Step::CopyFile { from, to: PathBuf::from(PAM_MODULE), mode: 0o755 });
    }
    steps.push(Step::WriteFile { path: "/etc/sysusers.d/olo-greeter.conf".into(), content: SYSUSERS.to_owned(), mode: 0o644 });
    steps.push(Step::WriteFile { path: "/etc/tmpfiles.d/olo-greeter.conf".into(), content: TMPFILES.to_owned(), mode: 0o644 });
    // The login screen's user, made by systemd's own program; its folders
    // made here (systemd won't start its tmpfiles service again by hand,
    // and its sysusers service runs only after an update).
    steps.push(Step::MakeSystemUsers { config: "/etc/sysusers.d/olo-greeter.conf".into() });
    steps.extend(folders(TMPFILES));
    // (SELinux's labels are set with its own semanage, which a minimal
    // Fedora doesn't have: installed first where SELinux is on and it
    // isn't, 2026-11-15.)
    if Path::new("/sys/fs/selinux/enforce").exists() && !Path::new("/usr/sbin/semanage").exists() {
        steps.push(Step::InstallPackages { names: vec![SEMANAGE_PACKAGE.into()] });
    }
    steps.push(Step::SelinuxLabels {
        rules: SELINUX_LABELS.iter().map(|(r, t)| ((*r).to_owned(), (*t).to_owned())).collect(),
        restore: [LIBEXEC, "/run/olo-login", "/var/lib/olo-greeter"].map(PathBuf::from).to_vec(),
    });
    steps.push(Step::WriteFile { path: PathBuf::from("/etc/systemd/system").join(SERVICE), content: UNIT.to_owned(), mode: 0o644 });
    steps.push(Step::Unit { name: SERVICE.into(), action: UnitAction::Reload });
    if let Some(other) = instead.filter(|u| *u != SERVICE) {
        steps.push(Step::Unit { name: other.into(), action: UnitAction::Disable });
    }
    // (A computer that starts to its console, a minimal Fedora's
    // multi-user.target, never starts a login screen.)
    if starts_to_console(Path::new("/")) {
        steps.push(Step::Unit { name: "graphical.target".into(), action: UnitAction::MakeDefault });
    }
    steps.push(Step::Unit { name: SERVICE.into(), action: UnitAction::Enable });
    steps
}

/// Where PAM loads the module that opens Olo's keyring.
pub const PAM_MODULE: &str = "/usr/lib64/security/pam_olo_keyring.so";

/// The PAM module that opens Olo's keyring, as it comes with the
/// programs in `bin`: beside them in a release's bundle, or in the
/// install's `lib/olo` (an upgrade copies it there from the build).
pub fn pam_module(bin: &Path) -> Option<PathBuf> {
    let beside = bin.join("pam_olo_keyring.so");
    let lib = bin.parent().map(|p| p.join("lib/olo/pam_olo_keyring.so"));
    [Some(beside), lib].into_iter().flatten().find(|p| p.is_file())
}

/// The folders a tmpfiles.d file's `d` lines ask for (`d PATH MODE USER
/// GROUP -`), as steps.
pub fn folders(tmpfiles: &str) -> Vec<Step> {
    tmpfiles
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() >= 4 && f[0] == "d").then(|| Step::MakeDir {
                path: PathBuf::from(f[1]),
                mode: u32::from_str_radix(f[2], 8).unwrap_or(0o755),
                owner: (f[3] != "root" && f[3] != "-").then(|| f[3].to_owned()),
            })
        })
        .collect()
}

/// The display manager the system starts, under the root `fs` (its unit:
/// `gdm.service`, `olo-login.service`), if it says.
pub fn display_manager(fs: &Path) -> Option<String> {
    let link = std::fs::read_link(fs.join("etc/systemd/system/display-manager.service")).ok()?;
    link.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// The login screen's copies older than the programs in `bin` (by when
/// each was written: an upgrade writes `bin`'s after the copies), by name;
/// the PAM module that opens the keyring, missing or older than the
/// install's; its unit, if it isn't this build's (a fix there, such as
/// who takes the seat when it can't show, came with no program newer);
/// and its PAM services, if they aren't this build's (the face's and the
/// fingerprint's, gone: only the password logs in).
pub fn stale(fs: &Path, bin: &Path) -> Vec<&'static str> {
    let written = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut old: Vec<&'static str> = PROGRAMS
        .into_iter()
        .filter(|name| {
            let copy = fs.join(LIBEXEC.trim_start_matches('/')).join(name);
            match (written(&bin.join(name)), written(&copy)) {
                (Some(new), Some(old)) => new > old,
                // (Not copied, though the program is there: a part missing.)
                (Some(_), None) => true,
                _ => false,
            }
        })
        .collect();
    if let Some(ours) = pam_module(bin) {
        match (written(&ours), written(&fs.join(PAM_MODULE.trim_start_matches('/')))) {
            (Some(new), Some(old)) if new <= old => {}
            (Some(_), _) => old.push("pam_olo_keyring.so"),
            _ => {}
        }
    }
    if std::fs::read_to_string(fs.join("etc/systemd/system").join(SERVICE)).is_ok_and(|u| u != UNIT) {
        old.push(SERVICE);
    }
    let pam = fs.join("etc/pam.d");
    if PAM.iter().any(|(name, text)| std::fs::read_to_string(pam.join(name)).is_ok_and(|t| t != *text)) || PAM_GONE.iter().any(|name| pam.join(name).exists()) {
        old.push("its PAM services");
    }
    old
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unit_not_this_builds_is_stale() {
        let scratch = crate::test_dir::new("doctor-unit-");
        let base = scratch.path().to_owned();
        let (fs, bin) = (base.join("fs"), base.join("bin"));
        std::fs::create_dir_all(fs.join("etc/systemd/system")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let unit = fs.join("etc/systemd/system").join(SERVICE);
        std::fs::write(&unit, UNIT).unwrap();
        assert!(stale(&fs, &bin).is_empty());
        // The unit before the hand-over moved to systemd.
        std::fs::write(&unit, UNIT.replace("OnFailure=gdm.service sddm.service", "OnFailure=plymouth-quit.service")).unwrap();
        assert_eq!(stale(&fs, &bin), [SERVICE]);
    }

    /// The module that opens the keyring with the login password, as an
    /// upgrade keeps it (`lib/olo`), and not where PAM loads it: stale,
    /// and the fix copies it there (a person's install never had it, so
    /// their typed password opened nothing, 2026-11-15). The face's and
    /// the fingerprint's services left from before: stale, and removed.
    #[test]
    fn the_keyring_module_and_old_services_are_stale_and_mended() {
        let scratch = crate::test_dir::new("doctor-pam-");
        let base = scratch.path().to_owned();
        let (fs, home) = (base.join("fs"), base.join("home/.local"));
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(home.join("lib/olo")).unwrap();
        std::fs::create_dir_all(fs.join("etc/pam.d")).unwrap();
        for (name, text) in PAM {
            std::fs::write(fs.join("etc/pam.d").join(name), text).unwrap();
        }
        assert!(stale(&fs, &bin).is_empty(), "nothing to install: no module built");
        std::fs::write(home.join("lib/olo/pam_olo_keyring.so"), b"module").unwrap();
        assert_eq!(pam_module(&bin), Some(home.join("lib/olo/pam_olo_keyring.so")));
        assert_eq!(stale(&fs, &bin), ["pam_olo_keyring.so"]);
        let installed = fs.join(PAM_MODULE.trim_start_matches('/'));
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, b"module").unwrap();
        assert!(stale(&fs, &bin).is_empty(), "installed since");
        std::fs::write(fs.join("etc/pam.d/olo-login-face"), b"auth required pam_olo_face.so\n").unwrap();
        assert_eq!(stale(&fs, &bin), ["its PAM services"]);
        let steps = steps(&bin, &base.join("share"), None);
        assert!(steps.iter().any(|s| matches!(s, Step::CopyFile { to, .. } if to == Path::new(PAM_MODULE))));
        assert!(steps.iter().any(|s| matches!(s, Step::RemoveFile { path } if path == Path::new("/etc/pam.d/olo-login-face"))));
    }
}
