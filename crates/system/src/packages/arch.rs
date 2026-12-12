//! Arch package steps shared by Olo Doctor and the Installer.
//! Only the helper changes packages. A scan reads the existing lists.

use super::{Package, Progress};
use olo_pacman::{
    Config,
    alpm::{self, Action, Heard, Question, Reason, Step, Transaction},
    dep_name, local, repos,
};
use std::path::Path;

pub fn here() -> bool {
    static ARCH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ARCH.get_or_init(|| {
        let root = Path::new("/");
        olo_xdg::apps::is_arch(root) && !olo_xdg::apps::is_fedora(root)
    })
}

fn package(p: &olo_pacman::Package, name: &str, installed: bool) -> Package {
    Package { id: format!("{name};{};{};{}", p.version, p.arch, p.repo), installed, summary: p.desc.clone() }
}

pub(super) fn resolve(root: &Path, names: &[&str]) -> Result<Vec<Package>, String> {
    let config = Config::read(root).map_err(|e| e.to_string())?;
    let have = local(&config.db_path).map_err(|e| e.to_string())?;
    let mut found = Vec::new();
    for &name in names {
        let installed = have.iter().find(|p| p.name == name).or_else(|| have.iter().find(|p| p.provides.iter().any(|d| dep_name(d) == name)));
        if let Some(p) = installed {
            found.push(package(p, name, true));
        }
    }
    // Stop at the first repository with a package. On a complete
    // installation the local answers suffice and no archive is opened.
    let mut missing: Vec<_> = names.iter().copied().filter(|name| !found.iter().any(|p| p.name() == *name)).collect();
    for repo in &config.repos {
        if missing.is_empty() {
            break;
        }
        if !repo.usage.is_empty() && !repo.usage.iter().any(|u| u == "All" || u == "Install") {
            continue;
        }
        let Ok(packages) = olo_pacman::sync(&Config::list_path(&config.db_path, &repo.name), &repo.name) else { continue };
        missing.retain(|&name| {
            if let Some(p) = packages.iter().find(|p| p.name == name && (p.arch == "any" || config.architectures.contains(&p.arch))) {
                found.push(package(p, name, false));
                return false;
            }
            true
        });
    }
    Ok(found)
}

pub(super) fn updates(root: &Path) -> Result<Vec<Package>, String> {
    let config = Config::read(root).map_err(|e| e.to_string())?;
    let have = local(&config.db_path).map_err(|e| e.to_string())?;
    let (lists, _) = repos(&config, &config.db_path);
    Ok(olo_pacman::updates(&config, &have, &lists).into_iter().map(|u| package(&u.new, &u.new.name, false)).collect())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Install,
    Remove,
}

/// Return the requested names that changed, so Undo leaves existing
/// packages and providers alone. Decide under the same lock as the change.
pub fn change(op: Operation, names: &[&str], progress: &mut dyn FnMut(Progress), stopped: &dyn Fn() -> bool) -> Result<Vec<String>, String> {
    change_at(Path::new("/"), op, names, progress, stopped)
}

fn change_at(root: &Path, op: Operation, names: &[&str], progress: &mut dyn FnMut(Progress), stopped: &dyn Fn() -> bool) -> Result<Vec<String>, String> {
    let mut targets: Vec<String> = Vec::new();
    for &name in names {
        if name.is_empty() || name.len() > 255 || name.starts_with(['-', '.']) || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"@._+-".contains(&b)) {
            return Err(format!("Invalid package name {name:?}."));
        }
        if !targets.iter().any(|t| t == name) {
            targets.push(name.to_owned());
        }
    }
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let mut t = Transaction::open(root, &Config::read(root).map_err(|e| e.to_string())?)?;
    progress(Progress::Status("Resolving dependencies"));
    // The helper has no questions channel. Refuse a choice of providers
    // explicitly. A zero answer would select the first provider.
    let mut hear = |event| {
        match event {
            Heard::Asked(Question::Provider { .. }) => return -1,
            Heard::Asked(_) => return alpm::NO,
            Heard::Step(Step::Package { name, .. } | Step::Downloading(name) | Step::Hook { what: name, .. } | Step::Warning(name)) => progress(Progress::Package(name)),
            Heard::Downloaded { done, total } if total > 0 => progress(Progress::Percent((done.saturating_mul(100) / total).min(100) as u32)),
            _ => {}
        }
        alpm::NO
    };
    let plan = match op {
        Operation::Install => t.install_missing(&targets, &mut hear)?,
        Operation::Remove => t.remove_installed(&targets, &mut hear)?,
    };
    if !plan.ok {
        return Err(plan.problems.join("\n"));
    }
    if op == Operation::Install && plan.changes.iter().any(|c| c.action != Action::Install) {
        return Err("These packages need a system update. Update the system in OS Updates first.".into());
    }
    if plan.changes.is_empty() {
        return Ok(Vec::new());
    }
    if stopped() {
        return Err(alpm::STOPPED.into());
    }
    t.commit(&mut hear).map_err(|e| if e == alpm::NOT_DOWNLOADED { format!("{e} If the lists are stale, update the whole system in OS Updates.") } else { e })?;
    Ok(plan.changes.into_iter().filter(|c| c.reason == Reason::Chosen).map(|c| c.name).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use olo_pacman::fake::{installed, repository};
    use std::fs;

    fn fixture(root: &Path) {
        installed(root, &[("zlib-ng-compat", "1-1", &["opt/compat"]), ("garden", "1-1", &["opt/garden"])]);
        let desc = root.join("var/lib/pacman/local/zlib-ng-compat-1-1/desc");
        fs::write(&desc, fs::read_to_string(&desc).unwrap() + "%PROVIDES%\nzlib=1\n\n").unwrap();
        repository(root, &[("garden", "2-1", "", &["opt/garden"]), ("amber", "2-1", "", &["opt/amber"])]);
        fs::create_dir_all(root.join("var/lib/pacman/sync")).unwrap();
        fs::copy(root.join("repo/core.db"), root.join("var/lib/pacman/sync/core.db")).unwrap();
    }

    #[test]
    fn doctor_finds_an_installed_provider_and_a_waiting_update_without_packagekit() {
        let dir = crate::test_dir::new("doctor-arch-");
        let root = dir.path();
        fixture(root);
        let found = resolve(root, &["zlib", "garden", "amber"]).unwrap();
        let answers: Vec<_> = found.iter().map(|p| (p.name(), p.version(), p.installed)).collect();
        assert_eq!(answers, [("zlib", "1-1", true), ("garden", "1-1", true), ("amber", "2-1", false)]);
        let waiting = updates(root).unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!((waiting[0].name(), waiting[0].version()), ("garden", "2-1"));
    }

    #[test]
    #[ignore = "live: needs libalpm (Arch guest)"]
    fn undo_only_removes_what_doctor_installed() {
        use Operation::*;
        let dir = crate::test_dir::new("doctor-undo-");
        let root = dir.path();
        fixture(root);
        let lock = root.join("var/lib/pacman/db.lck");
        let amber = root.join("opt/amber");
        let apply = |op, names: &[&str]| change_at(root, op, names, &mut |_| {}, &|| false);
        for bad in ["--root", "core/amber", "/file.pkg.tar", "https://example.org", "amber\0extra"] {
            assert!(apply(Install, &["amber", bad]).unwrap_err().contains("Invalid package name"));
            assert!(!amber.exists() && !lock.exists());
        }
        assert!(apply(Install, &["amber", "missing"]).is_err());
        let names = ["zlib", "garden", "amber", "amber"];
        assert_eq!(change_at(root, Install, &names, &mut |_| {}, &|| true).unwrap_err(), alpm::STOPPED);
        assert!(!amber.exists() && !lock.exists());
        fs::write(&lock, "busy").unwrap();
        assert!(apply(Install, &names).is_err());
        assert_eq!(fs::read_to_string(&lock).unwrap(), "busy");
        fs::remove_file(&lock).unwrap();
        let changed = apply(Install, &names).unwrap();
        assert_eq!(changed, ["amber"]);
        assert!(amber.exists());
        assert!(apply(Install, &names).unwrap().is_empty());
        assert_eq!(apply(Remove, &["missing", &changed[0]]).unwrap(), ["amber"]);
        assert!(!amber.exists() && !lock.exists());
        assert_eq!(fs::read_to_string(root.join("opt/garden")).unwrap(), "old\n");
        assert!(root.join("opt/compat").exists());
    }
}
