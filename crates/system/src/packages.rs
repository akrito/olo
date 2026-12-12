//! The system's packages, through PackageKit (`org.freedesktop.PackageKit`
//! on the system bus): what's installed, what's available and what
//! updates there are; installing and updating them, and installing a
//! package file. PackageKit does the work with the system's own package
//! manager (dnf on Fedora) and asks polkit; nothing is shelled out to.
//! Each call is one transaction, waited on (call it off the UI thread),
//! telling how it goes as it goes ([`Progress`]).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use zvariant::{DynamicType, OwnedObjectPath, OwnedValue};

use crate::{Result, bus};

const DEST: &str = "org.freedesktop.PackageKit";
const PATH: &str = "/org/freedesktop/PackageKit";
const IFACE: &str = "org.freedesktop.PackageKit";
const TRANSACTION: &str = "org.freedesktop.PackageKit.Transaction";

/// Filters (a bit for each of PackageKit's `PkFilterEnum`).
const FILTER_NONE: u64 = 1 << 1;
const FILTER_INSTALLED: u64 = 1 << 2;
const FILTER_NOT_INSTALLED: u64 = 1 << 3;
const FILTER_NEWEST: u64 = 1 << 16;
/// Only packages from trusted (signed) sources.
const ONLY_TRUSTED: u64 = 1 << 1;
/// `PkInfoEnum`: installed.
const INFO_INSTALLED: u32 = 1;

/// A package: PackageKit's id ("name;version;arch;repository").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub id: String,
    pub installed: bool,
    pub summary: String,
}

impl Package {
    pub fn name(&self) -> &str {
        self.id.split(';').next().unwrap_or_default()
    }

    pub fn version(&self) -> &str {
        self.id.split(';').nth(1).unwrap_or_default()
    }
}

/// How a transaction is going.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    /// Done so far, of 100.
    Percent(u32),
    /// What it's doing ("Downloading", "Installing").
    Status(&'static str),
    /// The package it's on.
    Package(String),
}

/// PackageKit's `PkStatusEnum`, said plainly (those worth saying).
fn status(n: u32) -> Option<&'static str> {
    Some(match n {
        2 => "Waiting",
        3 => "Setting up",
        5 => "Removing",
        6 => "Refreshing the package lists",
        8 => "Downloading",
        9 => "Installing",
        10 => "Updating",
        11 => "Cleaning up",
        13 => "Resolving dependencies",
        14 => "Checking signatures",
        16 => "Testing the changes",
        17 => "Committing the changes",
        24 => "Waiting for another package job",
        25 => "Waiting for the package manager",
        30 => "Loading the package lists",
        _ => return None,
    })
}

/// Run `method` on a new transaction and wait for it to finish: the
/// packages it told of, or what went wrong.
fn transaction<B>(method: &str, body: &B, progress: &mut dyn FnMut(Progress)) -> Result<Vec<Package>>
where
    B: serde::Serialize + DynamicType,
{
    let conn = bus::system()?;
    let path: OwnedObjectPath = bus::call(conn, DEST, PATH, IFACE, "CreateTransaction", &())?;
    // (Listening before it starts: its signals are only for its path.)
    let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).sender(DEST)?.path(path.as_str())?.build();
    let signals = zbus::blocking::MessageIterator::for_match_rule(rule, conn, Some(1024))?;
    // A person may be asked (polkit) for an untrusted package.
    let _ = bus::call::<_, ()>(conn, DEST, path.as_str(), TRANSACTION, "SetHints", &(vec!["interactive=true".to_string()],));
    bus::call::<_, ()>(conn, DEST, path.as_str(), TRANSACTION, method, body)?;
    let mut packages = Vec::new();
    let mut error = None;
    for m in signals {
        let m = m?;
        let header = m.header();
        let Some(member) = header.member() else { continue };
        match member.as_str() {
            "Package" => {
                if let Ok((info, id, summary)) = m.body().deserialize::<(u32, String, String)>() {
                    progress(Progress::Package(id.split(';').next().unwrap_or_default().to_owned()));
                    packages.push(Package { id, installed: info == INFO_INSTALLED, summary });
                }
            }
            "ErrorCode" => {
                if let Ok((_, details)) = m.body().deserialize::<(u32, String)>() {
                    error = Some(details);
                }
            }
            "PropertiesChanged" => {
                if let Ok((_, changed, _)) = m.body().deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>() {
                    if let Some(p) = changed.get("Percentage").and_then(|v| u32::try_from(v.clone()).ok()).filter(|p| *p <= 100) {
                        progress(Progress::Percent(p));
                    }
                    if let Some(s) = changed.get("Status").and_then(|v| u32::try_from(v.clone()).ok()).and_then(status) {
                        progress(Progress::Status(s));
                    }
                }
            }
            "Finished" | "Destroy" => break,
            _ => {}
        }
    }
    match error {
        Some(e) => Err(zbus::Error::Failure(e)),
        None => Ok(packages),
    }
}

/// Whether a package is for this computer: its architecture, a level of
/// it (CachyOS's `x86_64_v3`, `x86_64_v4`, as PackageKit names them), or
/// none (Fedora's `noarch`, Arch's `any`); not another's (`i686`).
fn native(p: &Package) -> bool {
    let arch = p.id.split(';').nth(2).unwrap_or("");
    let here = std::env::consts::ARCH;
    arch == here || arch == "noarch" || arch == "any" || arch.strip_prefix(here).is_some_and(|level| level.starts_with("_v"))
}

/// Packages of which every Linux system has at least one installed:
/// asked of PackageKit only when a resolve or updates query returns
/// nothing at all, to tell a genuine empty answer from PackageKit's
/// DNF5 backend sitting with an unloaded sack after a failed start
/// (Fedora's `libpk_backend_dnf5` catches `load_repos()`'s error in
/// `pk_backend_initialize`, skips connecting `updates-changed`, and
/// answers every later query with success and zero packages).
const SACK_PROBES: &[&str] = &["glibc", "libc6", "bash", "coreutils", "systemd", "filesystem", "base-files"];

const EMPTY_SACK_MESSAGE: &str = "PackageKit's package list isn't loaded (restarting packagekit.service clears it)";

fn empty_sack() -> zbus::Error {
    zbus::Error::Failure(EMPTY_SACK_MESSAGE.into())
}

/// PackageKit operations at the D-Bus boundary, so empty-sack detection
/// and refresh-and-retry are tested without touching the host's daemon.
trait Client {
    fn resolve(&mut self, filter: u64, names: Vec<String>) -> Result<Vec<Package>>;
    fn refresh(&mut self, progress: &mut dyn FnMut(Progress)) -> Result<()>;
    fn install_packages(&mut self, ids: Vec<String>, progress: &mut dyn FnMut(Progress)) -> Result<()>;
    fn remove_packages(&mut self, ids: Vec<String>, progress: &mut dyn FnMut(Progress)) -> Result<()>;
    fn get_updates(&mut self) -> Result<Vec<Package>>;
}

struct SystemClient;

impl Client for SystemClient {
    fn resolve(&mut self, filter: u64, names: Vec<String>) -> Result<Vec<Package>> {
        transaction("Resolve", &(filter, names), &mut |_| {})
    }

    fn refresh(&mut self, progress: &mut dyn FnMut(Progress)) -> Result<()> {
        transaction("RefreshCache", &(false,), progress).map(|_| ())
    }

    fn install_packages(&mut self, ids: Vec<String>, progress: &mut dyn FnMut(Progress)) -> Result<()> {
        transaction("InstallPackages", &(ONLY_TRUSTED, ids), progress).map(|_| ())
    }

    fn remove_packages(&mut self, ids: Vec<String>, progress: &mut dyn FnMut(Progress)) -> Result<()> {
        // (No transaction flags; not what depends on them; what only they
        // needed goes too.)
        transaction("RemovePackages", &(0u64, ids, false, true), progress).map(|_| ())
    }

    fn get_updates(&mut self) -> Result<Vec<Package>> {
        transaction("GetUpdates", &(FILTER_NONE,), &mut |_| {})
    }
}

#[derive(Debug)]
enum ResolveError {
    EmptySack,
    Dbus(zbus::Error),
}

impl ResolveError {
    fn into_dbus(self) -> zbus::Error {
        match self {
            ResolveError::EmptySack => empty_sack(),
            ResolveError::Dbus(e) => e,
        }
    }
}

/// Whether PackageKit has loaded the installed-packages sack at all.
/// Called only on empty results so healthy lookups pay zero extra calls.
fn sack_loaded(pk: &mut impl Client) -> Result<bool> {
    let probes: Vec<String> = SACK_PROBES.iter().map(|n| (*n).to_owned()).collect();
    Ok(!pk.resolve(FILTER_INSTALLED, probes)?.is_empty())
}

fn resolve_with(pk: &mut impl Client, names: &[&str]) -> std::result::Result<Vec<Package>, ResolveError> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    let mut out: Vec<Package> = pk.resolve(FILTER_INSTALLED, names.clone()).map_err(ResolveError::Dbus)?.into_iter().filter(native).collect();
    let rest: Vec<String> = names.into_iter().filter(|n| !out.iter().any(|p| p.name() == n)).collect();
    if !rest.is_empty() {
        for p in pk.resolve(FILTER_NEWEST | FILTER_NOT_INSTALLED, rest).map_err(ResolveError::Dbus)?.into_iter().filter(native) {
            if !out.iter().any(|q| q.name() == p.name()) {
                out.push(p);
            }
        }
    }
    if out.is_empty() && !sack_loaded(pk).map_err(ResolveError::Dbus)? {
        return Err(ResolveError::EmptySack);
    }
    Ok(out)
}

fn install_with(pk: &mut impl Client, names: &[&str], progress: &mut dyn FnMut(Progress)) -> Result<()> {
    let found = match resolve_with(pk, names) {
        Ok(found) => found,
        Err(ResolveError::EmptySack) => {
            // PackageKit's DNF5 backend can sit with an unloaded sack after
            // a mid-transaction start; RefreshCache(false) re-runs
            // dnf5_setup_base and reloads it without expiring metadata.
            pk.refresh(progress)?;
            resolve_with(pk, names).map_err(ResolveError::into_dbus)?
        }
        Err(ResolveError::Dbus(e)) => return Err(e),
    };
    let missing: Vec<&str> = names.iter().copied().filter(|n| !found.iter().any(|p| p.name() == *n)).collect();
    if !missing.is_empty() {
        return Err(zbus::Error::Failure(format!("not in any repository: {}", missing.join(", "))));
    }
    let ids: Vec<String> = found.into_iter().filter(|p| !p.installed).map(|p| p.id).collect();
    if ids.is_empty() {
        return Ok(());
    }
    pk.install_packages(ids, progress)
}

fn remove_with<C: Client>(pk: &mut C, names: &[&str], progress: &mut dyn FnMut(Progress)) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let wanted: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    let installed_ids = |pk: &mut C| -> Result<Vec<String>> { Ok(pk.resolve(FILTER_INSTALLED, wanted.clone())?.into_iter().filter(native).filter(|p| p.installed).map(|p| p.id).collect()) };
    let mut ids = installed_ids(pk)?;
    if ids.is_empty() && !sack_loaded(pk)? {
        pk.refresh(progress)?;
        ids = installed_ids(pk)?;
        if ids.is_empty() && !sack_loaded(pk)? {
            return Err(empty_sack());
        }
    }
    if ids.is_empty() {
        return Ok(());
    }
    pk.remove_packages(ids, progress)
}

fn updates_with(pk: &mut impl Client) -> Result<Vec<Package>> {
    let out = pk.get_updates()?;
    if out.is_empty() && !sack_loaded(pk)? {
        return Err(empty_sack());
    }
    Ok(out)
}

/// Each package called one of `names`, for this computer's
/// architecture: the one installed if there is one, else the newest the
/// repositories have. (Asked for the newest alone, PackageKit gave an
/// update waiting as not installed, and other architectures' builds:
/// installing what was missing became updating, which asked for a
/// password, Olo Setup 2026-11-07.)
pub fn resolve(names: &[&str]) -> Result<Vec<Package>> {
    resolve_with(&mut SystemClient, names).map_err(ResolveError::into_dbus)
}

/// Read the package lists again (a repository just added).
pub fn refresh(progress: &mut dyn FnMut(Progress)) -> Result<()> {
    SystemClient.refresh(progress)
}

/// Install the packages called `names` (and what they need), from
/// trusted sources. Those already installed are left; none there: an
/// error naming them.
pub fn install(names: &[&str], progress: &mut dyn FnMut(Progress)) -> Result<()> {
    if let Some(pacman) = pacman(Path::new("/")) {
        return pacman_install(&pacman, names, progress);
    }
    install_with(&mut SystemClient, names, progress)
}

/// Arch's pacman, under `root`, where it installs rather than
/// PackageKit (a system with pacman and no dnf). PackageKit's alpm
/// backend reads `Architecture = auto` as the processor's base name
/// alone (`x86_64`), where CachyOS's pacman also takes the levels the
/// processor has (`x86_64_v3`, `x86_64_v4`): every CachyOS build for
/// them, the one asked for and every installed one a change touches,
/// is refused there ("package architecture is not valid"), so nothing
/// installs through it. PackageKit still answers what's installed and
/// what's waiting (`resolve`, `updates`).
fn pacman(root: &Path) -> Option<PathBuf> {
    let has = |p: &str| root.join(p).exists();
    (!has("usr/bin/dnf5") && !has("usr/bin/dnf") && has("usr/bin/pacman")).then(|| root.join("usr/bin/pacman"))
}

/// `names` installed with `pacman` (those installed already left).
fn pacman_install(pacman: &Path, names: &[&str], progress: &mut dyn FnMut(Progress)) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    run_manager(pacman, "installing", &["-S", "--needed", "--noconfirm"], names, progress)
}

/// `names` taken out with `pacman`, with what was installed only for
/// them (`-Rs`); those not installed passed over. Nothing else that
/// needs them goes: pacman refuses then, and says what needs them.
fn pacman_remove(pacman: &Path, names: &[&str], progress: &mut dyn FnMut(Progress)) -> Result<()> {
    let installed: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| std::process::Command::new(pacman).args(["-Q", "--", n]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success()))
        .collect();
    if installed.is_empty() {
        return Ok(());
    }
    run_manager(pacman, "removing", &["-Rs", "--noconfirm"], &installed, progress)
}

/// `program` (dnf, pacman) run as root with `args` and `names`, what it
/// says going to `progress` line by line; failing, its last error, as
/// what it was `doing` ("installing").
fn run_manager(program: &Path, doing: &str, args: &[&str], names: &[&str], progress: &mut dyn FnMut(Progress)) -> Result<()> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .args(names)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| zbus::Error::Failure(format!("{} couldn't start: {e}", program.display())))?;
    // (Its errors kept to say; what it does said as it goes.)
    let err = child.stderr.take().map(|e| std::thread::spawn(move || std::io::read_to_string(e).unwrap_or_default()));
    if let Some(out) = child.stdout.take() {
        use std::io::BufRead as _;
        for line in std::io::BufReader::new(out).lines().map_while(std::result::Result::ok) {
            let line = line.trim();
            if !line.is_empty() {
                progress(Progress::Package(line.to_owned()));
            }
        }
    }
    let status = child.wait().map_err(|e| zbus::Error::Failure(e.to_string()))?;
    let said = err.and_then(|t| t.join().ok()).unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    // (pacman's own errors begin "error: "; its warnings don't count.)
    let lines: Vec<&str> = said.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let has = |words: &str| lines.iter().any(|l| l.contains(words));
    // Two of pacman's said as what to do: lists older than the mirrors
    // (a package they name is gone from them; syncing them alone, -Sy,
    // would install it against older libraries, which Arch doesn't
    // support), and another program installing.
    let why = if has("failed retrieving file") || has("failed to retrieve some files") {
        "this computer's package lists are older than its mirrors. Bring the system up to date (sudo pacman -Syu), then try again"
    } else if has("unable to lock database") {
        "another program is installing software (pacman, or the software service). Try again once it's done"
    } else {
        lines.iter().rev().find_map(|l| l.strip_prefix("error: ")).or(lines.last().copied()).unwrap_or("it stopped")
    };
    Err(zbus::Error::Failure(format!("{doing} {} didn't work: {why}", names.join(", "))))
}

/// Remove the installed packages called `names`, and what was installed
/// only for them (those not installed are passed over). Nothing else
/// that needs them is taken with them: PackageKit refuses then, and the
/// error says what would go.
pub fn remove(names: &[&str], progress: &mut dyn FnMut(Progress)) -> Result<()> {
    if let Some(pacman) = pacman(Path::new("/")) {
        return pacman_remove(&pacman, names, progress);
    }
    remove_with(&mut SystemClient, names, progress)
}

/// Install a package file (`path`, readable by PackageKit): a
/// repository's release package, which isn't signed by a key the system
/// trusts yet.
pub fn install_file(path: &std::path::Path, progress: &mut dyn FnMut(Progress)) -> Result<()> {
    transaction("InstallFiles", &(0u64, vec![path.to_string_lossy().into_owned()]), progress).map(|_| ())
}

/// The updates waiting.
pub fn updates() -> Result<Vec<Package>> {
    updates_with(&mut SystemClient)
}

/// Update the packages with these ids (from [`updates`]).
pub fn update(ids: Vec<String>, progress: &mut dyn FnMut(Progress)) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    // (Never some packages alone on Arch: a partial upgrade, which Arch
    // doesn't support. Its updates are the whole system's, OS Updates'.)
    if pacman(Path::new("/")).is_some() {
        return Err(zbus::Error::Failure("on Arch, packages are updated with the whole system: update it in OS Updates".into()));
    }
    transaction("UpdatePackages", &(ONLY_TRUSTED, ids), progress).map(|_| ())
}

/// The services Olo installs and updates software through: PackageKit
/// (Olo Setup, Doctor) and dnf's own (OS Updates, `crate::dnf`), each by
/// its package and its name on the system bus.
pub const SERVICES: &[(&str, &str)] = &[("PackageKit", DEST), ("dnf5daemon-server", "org.rpm.dnf.v0")];

/// Whether `name` can be asked on the system bus: running, or started
/// when asked (its activation file there).
fn on_the_bus(name: &str) -> bool {
    let Ok(conn) = bus::system() else { return false };
    let has = |method: &str| -> Vec<String> { bus::call(conn, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", method, &()).unwrap_or_default() };
    has("ListActivatableNames").iter().chain(has("ListNames").iter()).any(|n| n == name)
}

/// Whether dnf is installed (Fedora): only there is dnf's service one
/// of [`SERVICES`] that [`bootstrap`] installs. On another system (Arch),
/// PackageKit uses that system's package manager and needs no other
/// service.
pub fn dnf_installed() -> bool {
    ["/usr/bin/dnf5", "/usr/bin/dnf"].iter().any(|p| std::path::Path::new(p).exists())
}

/// The services of [`SERVICES`] that aren't here, by package.
pub fn missing_services() -> Vec<&'static str> {
    let dnf = dnf_installed();
    SERVICES.iter().filter(|(package, _)| dnf || *package == "PackageKit").filter(|(_, name)| !on_the_bus(name)).map(|(package, _)| *package).collect()
}

/// PackageKit and dnf's service put in place where they aren't (root): a
/// minimal Fedora has neither, and nothing else on the bus installs
/// software, so this one step runs Fedora's own dnf (Ben, 2026-11-15:
/// "just have olo installer and olo doctor install the needed
/// packagekit/dnf stuff", choosing one dnf call over a package manager
/// of Olo's own); on Arch, pacman, this once, the same. Everything
/// after goes through the services. Then the bus is told to read its
/// activation files again, and the services waited for (ten seconds at
/// most). What dnf or pacman says goes to `progress` line by line.
pub fn bootstrap(progress: &mut dyn FnMut(Progress)) -> Result<()> {
    let missing = missing_services();
    if missing.is_empty() {
        return Ok(());
    }
    // Fedora's dnf, else Arch's pacman (whose package is `packagekit`;
    // PackageKit there needs no other service).
    let dnf = ["/usr/bin/dnf5", "/usr/bin/dnf"].into_iter().find(|p| std::path::Path::new(p).exists());
    let (program, args, names): (&str, &[&str], Vec<String>) = match dnf {
        Some(dnf) => (dnf, &["install", "-y", "--setopt=install_weak_deps=False"], missing.iter().map(|n| (*n).to_owned()).collect()),
        None if std::path::Path::new("/usr/bin/pacman").exists() => ("/usr/bin/pacman", &["-S", "--needed", "--noconfirm"], missing.iter().map(|n| n.to_lowercase()).collect()),
        None => return Err(zbus::Error::Failure("neither PackageKit nor a package manager Olo knows (dnf, pacman) is installed: nothing here can install software".into())),
    };
    progress(Progress::Status("Installing the software service"));
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    run_manager(Path::new(program), "installing", args, &names, progress)?;
    if let Ok(conn) = bus::system() {
        let _ = bus::call::<_, ()>(conn, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ReloadConfig", &());
    }
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !missing_services().is_empty() {
        if std::time::Instant::now() >= until {
            return Err(zbus::Error::Failure(format!("{} installed, but not yet on the system bus", missing.join(" and "))));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Ok(())
}

/// Whether a package called `name` is installed (PackageKit's word; None
/// without PackageKit).
pub fn installed(name: &str) -> Option<bool> {
    resolve(&[name]).ok().map(|ps| ps.iter().any(|p| p.name() == name && p.installed))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On Arch, software is installed, removed and updated with pacman,
    /// never PackageKit, which refuses CachyOS's builds for the
    /// processor's level ("package architecture is not valid", every
    /// fix that installs something failing): the names given to pacman
    /// as asked, those not installed not removed, and pacman's own
    /// error said when it fails. Where there's dnf, it's Fedora: no
    /// pacman, though one is there.
    #[test]
    fn arch_installs_with_pacman() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::Builder::new().prefix("olo-pacman-test-").tempdir_in("/var/tmp").unwrap();
        let root = tmp.path().to_path_buf();
        std::fs::create_dir_all(root.join("usr/bin")).unwrap();
        let calls = root.join("calls");
        // (As pacman: `-Q` answers for what's installed, bash; an unknown
        // name is its error, on its errors' stream.)
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> {}\ncase \"$1\" in\n-Q) [ \"$3\" = bash ];;\n*) for a; do [ \"$a\" = nope ] && {{ echo 'warning: something' >&2; echo 'error: target not found: nope' >&2; exit 1; }}; [ \"$a\" = stale ] && {{ echo 'error: failed retrieving file '\\''stale-1-1-x86_64.pkg.tar.zst'\\'' from mirror : The requested URL returned error: 404' >&2; echo 'error: failed to commit transaction (failed to retrieve some files)' >&2; exit 1; }}; done; echo '(1/1) installing just';;\nesac\n",
            calls.display()
        );
        std::fs::write(root.join("usr/bin/pacman"), script).unwrap();
        std::fs::set_permissions(root.join("usr/bin/pacman"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let program = pacman(&root).expect("Arch: pacman and no dnf");
        let mut said = Vec::new();
        pacman_install(&program, &["just", "uv"], &mut |p| said.push(p)).unwrap();
        assert!(said.iter().any(|p| matches!(p, Progress::Package(l) if l == "(1/1) installing just")));
        let e = pacman_install(&program, &["nope"], &mut |_| {}).unwrap_err().to_string();
        assert!(e.contains("target not found: nope") && !e.contains("warning"), "{e}");
        let e = pacman_install(&program, &["stale"], &mut |_| {}).unwrap_err().to_string();
        assert!(e.contains("package lists are older") && e.contains("pacman -Syu"), "{e}");
        pacman_remove(&program, &["bash", "notthere"], &mut |_| {}).unwrap();
        pacman_remove(&program, &["notthere"], &mut |_| {}).unwrap();
        let calls = std::fs::read_to_string(&calls).unwrap();
        assert_eq!(
            calls.lines().filter(|l| !l.starts_with("-Q")).collect::<Vec<_>>(),
            ["-S --needed --noconfirm just uv", "-S --needed --noconfirm nope", "-S --needed --noconfirm stale", "-Rs --noconfirm bash"]
        );
        std::fs::write(root.join("usr/bin/dnf5"), "").unwrap();
        assert!(pacman(&root).is_none(), "Fedora (dnf there) goes through PackageKit");
    }

    #[test]
    fn ids() {
        let p = Package { id: "akmod-nvidia;3:580.95-1.fc45;x86_64;rpmfusion-nonfree".into(), installed: false, summary: String::new() };
        assert_eq!((p.name(), p.version()), ("akmod-nvidia", "3:580.95-1.fc45"));
        assert_eq!(status(8), Some("Downloading"));
    }

    struct FakePk {
        loaded: bool,
        refresh_heals: bool,
        packages: Vec<Package>,
        refreshes: usize,
        installed: Vec<Vec<String>>,
        removed: Vec<Vec<String>>,
    }

    impl FakePk {
        fn pkg(name: &str, installed: bool) -> Package {
            let repo = if installed { "installed:fedora" } else { "fedora" };
            Package { id: format!("{name};1.0-1.fc45;{};{repo}", std::env::consts::ARCH), installed, summary: String::new() }
        }
    }

    impl Client for FakePk {
        fn resolve(&mut self, filter: u64, names: Vec<String>) -> Result<Vec<Package>> {
            if !self.loaded {
                return Ok(Vec::new());
            }
            let want_installed = filter & FILTER_INSTALLED != 0;
            let want_not_installed = filter & FILTER_NOT_INSTALLED != 0;
            Ok(self.packages.iter().filter(|p| names.iter().any(|n| n == p.name())).filter(|p| (!want_installed || p.installed) && (!want_not_installed || !p.installed)).cloned().collect())
        }

        fn refresh(&mut self, _progress: &mut dyn FnMut(Progress)) -> Result<()> {
            self.refreshes += 1;
            if self.refresh_heals {
                self.loaded = true;
            }
            Ok(())
        }

        fn install_packages(&mut self, ids: Vec<String>, _progress: &mut dyn FnMut(Progress)) -> Result<()> {
            self.installed.push(ids);
            Ok(())
        }

        fn remove_packages(&mut self, ids: Vec<String>, _progress: &mut dyn FnMut(Progress)) -> Result<()> {
            self.removed.push(ids);
            Ok(())
        }

        fn get_updates(&mut self) -> Result<Vec<Package>> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn empty_sack_is_reported_and_retried_on_install_and_remove() {
        let pkgs = vec![FakePk::pkg("glibc", true), FakePk::pkg("libwayland-server", true)];

        // Wedged daemon that heals when RefreshCache re-runs dnf5_setup_base.
        let mut pk = FakePk { loaded: false, refresh_heals: true, packages: pkgs.clone(), refreshes: 0, installed: vec![], removed: vec![] };
        assert!(matches!(resolve_with(&mut pk, &["libwayland-server"]), Err(ResolveError::EmptySack)));
        assert_eq!(updates_with(&mut pk).unwrap_err().to_string(), EMPTY_SACK_MESSAGE);

        install_with(&mut pk, &["libwayland-server"], &mut |_| {}).expect("refresh reloads sack and sees package is installed");
        assert_eq!(pk.refreshes, 1);
        assert!(pk.installed.is_empty());

        pk.loaded = false;
        remove_with(&mut pk, &["libwayland-server"], &mut |_| {}).expect("refresh reloads sack before removing");
        assert_eq!(pk.refreshes, 2);
        assert_eq!(pk.removed.len(), 1);

        // Wedged daemon that stays unloaded even after RefreshCache.
        let mut stuck = FakePk { loaded: false, refresh_heals: false, packages: pkgs, refreshes: 0, installed: vec![], removed: vec![] };
        assert_eq!(install_with(&mut stuck, &["libwayland-server"], &mut |_| {}).unwrap_err().to_string(), EMPTY_SACK_MESSAGE);
        assert_eq!(remove_with(&mut stuck, &["libwayland-server"], &mut |_| {}).unwrap_err().to_string(), EMPTY_SACK_MESSAGE);
        assert_eq!(stuck.refreshes, 2);
    }

    #[test]
    fn healthy_empty_resolve_stays_empty() {
        let mut pk = FakePk { loaded: true, refresh_heals: false, packages: vec![FakePk::pkg("glibc", true)], refreshes: 0, installed: vec![], removed: vec![] };
        assert_eq!(resolve_with(&mut pk, &["akmod-nvidia"]).unwrap(), Vec::new());
        assert_eq!(updates_with(&mut pk).unwrap(), Vec::new());
        assert_eq!(install_with(&mut pk, &["akmod-nvidia"], &mut |_| {}).unwrap_err().to_string(), "not in any repository: akmod-nvidia");
        remove_with(&mut pk, &["akmod-nvidia"], &mut |_| {}).unwrap();
        assert_eq!(pk.refreshes, 0);
        assert!(pk.removed.is_empty());
    }

    /// CachyOS's packages through PackageKit (alpm), whose architecture is
    /// a level (`x86_64_v4`) or `any`: those installed left as they are,
    /// the one missing installed, another architecture's passed over.
    #[test]
    fn cachyos_packages_are_this_computer_s() {
        let here = std::env::consts::ARCH;
        let pkg = |id: String, installed| Package { id, installed, summary: String::new() };
        let packages = vec![
            pkg(format!("wayland;1.26.0-1.1;{here}_v4;installed"), true),
            pkg("noto-fonts-cjk;20240730-1;any;installed".into(), true),
            pkg(format!("seatd;0.9.1-1.1;{here}_v4;cachyos-extra-znver4"), false),
            pkg("seatd;0.9.1-1;i686;fedora".into(), false),
        ];
        let mut pk = FakePk { loaded: true, refresh_heals: false, packages, refreshes: 0, installed: vec![], removed: vec![] };
        install_with(&mut pk, &["wayland", "noto-fonts-cjk", "seatd"], &mut |_| {}).expect("all three are this computer's");
        assert_eq!(pk.installed, [[format!("seatd;0.9.1-1.1;{here}_v4;cachyos-extra-znver4")]]);
    }

    /// This machine's PackageKit (`cargo test -- --ignored`).
    #[test]
    #[ignore]
    fn live() {
        eprintln!("{:?}", resolve(&["kernel", "linux-firmware", "akmod-nvidia"]));
        eprintln!("{:?}", updates().map(|u| u.into_iter().map(|p| p.id).collect::<Vec<_>>()));
    }
}
