//! Pointing Claude Code, Codex, and Antigravity at the pool, and back. They run
//! just as on their own subscription, signed in as they are: only the way they
//! reach their hosts changes, through the pool's proxy (`intercept`), trusting
//! the pool's certificate (`authority`) for those hosts alone.
//! Claude Code's `settings.json` `env` gets `HTTPS_PROXY` and
//! `NODE_EXTRA_CA_CERTS`; Codex's `.env` (which Codex reads itself as it
//! starts) gets `HTTPS_PROXY` and `SSL_CERT_FILE` (the system's roots and
//! the pool's, as Codex's setting replaces the roots); Antigravity gets
//! `pool-agy.env` (`HTTPS_PROXY`, `AGY_CA_CERT`, `NO_PROXY`) plus a shell
//! wrapper (`pool-agy.sh` sourced from `.bashrc`/`.zshrc` and optional
//! `fish/conf.d/olo-pool-agy.fish`) so proxy settings reach only `agy`.
//! Their files are edited in place (other settings untouched), and what was
//! there before is kept in `pool-clients.json`, so putting it back (`put_back`)
//! restores it exactly. Turning a client off in the pool only pauses it:
//! still pointed at the proxy, its requests pass straight through on its
//! own sign-in (`Shared::route`, request by request), so turning it off
//! and on again needs no restart of it (nor of Codex's service), and cuts
//! nothing under way. A client pointed at the pool the old way (Claude Code's
//! `ANTHROPIC_BASE_URL`, Codex's `olo_pool` provider: an API endpoint of
//! its own) is put back first, and `migrate` moves it over.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use toml_edit::{DocumentMut, Item};

use crate::model::Provider;

/// Codex's provider for the pool when it was an endpoint of its own (and,
/// before the rename, Tabula's).
const PROVIDER_ID: &str = "olo_pool";
const OLD_PROVIDER_ID: &str = "tabula_pool";

/// What the clients' traffic to these needn't go through the proxy for.
const NO_PROXY: &str = "localhost,127.0.0.1,::1";

const AGY_BEGIN: &str = "# >>> olo-pool-agy >>>";
const AGY_END: &str = "# <<< olo-pool-agy <<<";
const MANAGED_TAG: &str = "Managed by Olo Token Pool";

/// Explicit filesystem roots for client configuration so unit tests run with
/// private temporary directories and never mutate process-global env vars.
#[derive(Clone, Debug)]
struct Paths {
    home: PathBuf,
    xdg_config: PathBuf,
    olo_config: PathBuf,
    claude_dir: PathBuf,
    codex_dir: PathBuf,
}

impl Paths {
    fn from_env() -> Self {
        let h = home();
        let xdg_config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| h.join(".config"));
        let olo_config = olo_xdg::config_dir();
        let claude = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| h.join(".claude"));
        let codex = std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| h.join(".codex"));
        Self { home: h, xdg_config, olo_config, claude_dir: claude, codex_dir: codex }
    }

    fn agy_env_path(&self) -> PathBuf {
        self.olo_config.join("pool-agy.env")
    }

    fn agy_sh_path(&self) -> PathBuf {
        self.olo_config.join("pool-agy.sh")
    }

    fn agy_fish_dir(&self) -> PathBuf {
        self.xdg_config.join("fish")
    }

    fn agy_fish_path(&self) -> PathBuf {
        self.agy_fish_dir().join("conf.d/olo-pool-agy.fish")
    }

    fn manifest_path(&self) -> PathBuf {
        self.olo_config.join("pool-clients.json")
    }

    fn cert_path(&self) -> PathBuf {
        self.olo_config.join("pool-ca.pem")
    }

    fn bundle_path(&self) -> PathBuf {
        self.olo_config.join("pool-ca-bundle.pem")
    }

    fn agy_cert_path(&self) -> PathBuf {
        crate::authority::agy_cert_path_in(&self.olo_config)
    }

    fn lock_path(&self) -> PathBuf {
        self.olo_config.join("pool-clients.lock")
    }
}

pub(crate) fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// Claude Code's directory (`CLAUDE_CONFIG_DIR` or ~/.claude).
pub fn claude_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| home().join(".claude"))
}

/// Codex's directory (`CODEX_HOME` or ~/.codex).
pub fn codex_dir() -> PathBuf {
    std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".codex"))
}

/// Antigravity's directory (`$HOME/.gemini/antigravity-cli`).
pub fn agy_dir() -> PathBuf {
    home().join(".gemini/antigravity-cli")
}

/// Where the pool writes Antigravity's proxy environment variables.
pub fn agy_env_path() -> PathBuf {
    olo_xdg::config_dir().join("pool-agy.env")
}

/// Where the pool writes the POSIX shell wrapper function for `agy`.
pub fn agy_sh_path() -> PathBuf {
    olo_xdg::config_dir().join("pool-agy.sh")
}

pub(crate) fn manifest_path() -> PathBuf {
    olo_xdg::config_dir().join("pool-clients.json")
}

/// Prior state of one shell rc file before Token Pool added its `agy` block.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct AgyRcState {
    #[serde(default)]
    existed: bool,
    #[serde(default)]
    had_trailing_newline: bool,
    #[serde(default)]
    added_blank_line: bool,
}

/// What turning Antigravity on created or updated, for byte-exact `put_back`.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct AgyManifest {
    #[serde(default)]
    rc_files: BTreeMap<String, AgyRcState>,
    #[serde(default)]
    fish_created: bool,
}

/// What turning a client on replaced: each setting's earlier value (None:
/// it wasn't set). Claude Code's are its `env`'s; Codex's `.env`'s are
/// `env:NAME`, its `config.toml`'s by their key; Antigravity's are its
/// managed shell rc blocks and optional fish conf.d file.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Manifest {
    #[serde(default)]
    claude: Option<BTreeMap<String, Option<String>>>,
    #[serde(default)]
    codex: Option<BTreeMap<String, Option<String>>>,
    #[serde(default)]
    agy: Option<AgyManifest>,
    /// The clients turned off: still pointed at the proxy, passed
    /// through.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    paused: std::collections::BTreeSet<String>,
    /// The pool turned off whole ([`set_off`]): every client passed
    /// through, whatever each is set to, until it's turned on again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    off: bool,
    /// A missing ownership record is a fault after the first change.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    accounts_required: bool,
}

pub(crate) fn accounts_required() -> Result<bool, Unread> {
    manifest_as_it_is(&Paths::from_env()).map(|m| m.accounts_required)
}

pub(crate) fn require_accounts(required: bool) -> Result<(), String> {
    let paths = Paths::from_env();
    let _lock = lock_clients_in(&paths)?;
    let mut m = manifest_as_it_is(&paths).map_err(|e| e.to_string())?;
    if m.accounts_required != required {
        m.accounts_required = required;
        write_manifest_in(&paths, &m)?;
        std::fs::File::open(&paths.olo_config).and_then(|f| f.sync_all()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn key(provider: Provider) -> &'static str {
    provider.key()
}

/// Whether the pool is turned off whole ([`set_off`]). (While the record
/// can't be read, as when there is none: on.)
pub fn off() -> bool {
    read_manifest_in(&Paths::from_env()).off
}

/// The pool turned off whole, or on again: off, every client's requests
/// pass straight through on its own sign-in, its settings left as they are
/// (nothing restarted, nothing under way cut), and each client's own
/// switch is kept for when it's on again. Kept across restarts. Blocks on
/// the disk.
pub fn set_off(off: bool) -> Result<(), String> {
    set_off_in(&Paths::from_env(), off)
}

fn set_off_in(paths: &Paths, off: bool) -> Result<(), String> {
    let _lock = lock_clients_in(paths)?;
    let mut manifest = manifest_as_it_is(paths).map_err(|u| u.to_string())?;
    if manifest.off == off {
        return Ok(());
    }
    manifest.off = off;
    write_manifest_in(paths, &manifest)
}

/// Whether `provider`'s client is turned off in the pool (still pointed at
/// its proxy, its requests passed through).
pub fn paused(provider: Provider) -> bool {
    paused_in(&Paths::from_env(), provider)
}

fn paused_in(paths: &Paths, provider: Provider) -> bool {
    read_manifest_in(paths).paused.contains(key(provider))
}

/// The record for a reader that changes nothing: one that can't be read is
/// taken as none (no client paused, the pool on), as it was taken before
/// it was ever written. Every writer reads it with [`manifest_as_it_is`].
fn read_manifest_in(paths: &Paths) -> Manifest {
    manifest_as_it_is(paths).unwrap_or_default()
}

/// Why the record (`pool-clients.json`) can't be read: where its fault is,
/// never what it holds (the clients' settings from before the pool, which
/// can carry a proxy's password; serde's own message quotes the value it
/// met, so it is never kept).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// It couldn't be read: a permission, a folder in its place, the disk.
    Io(std::io::ErrorKind),
    NotText { line: usize, column: usize },
    CutOff { line: usize, column: usize },
    NotJson { line: usize, column: usize },
    /// JSON, but not a record the Token Pool keeps.
    OtherShape { line: usize, column: usize },
}

/// The record that can't be read: until it can, nothing writes it, and no
/// client's settings are changed or put back by the pool ([`record`],
/// [`set_record_aside`]; found-8, 2026-12-09: until then one that didn't
/// read was taken as none and written over, and what the clients had
/// before the pool was lost with it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    pub path: PathBuf,
    pub fault: Fault,
}

impl std::fmt::Display for Unread {
    /// In English, for `olo-pool-host`'s answers and the logs (a host's
    /// answers have no words layer); the window says it in the person's
    /// language from [`Unread::fault`].
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let path = self.path.display();
        match self.fault {
            Fault::Io(std::io::ErrorKind::PermissionDenied) => write!(f, "The Token Pool can’t read its record of your clients’ settings, {path}: permission denied")?,
            Fault::Io(std::io::ErrorKind::IsADirectory) => write!(f, "The Token Pool can’t read its record of your clients’ settings, {path}: it’s a folder")?,
            Fault::Io(_) => write!(f, "The Token Pool can’t read its record of your clients’ settings, {path}")?,
            Fault::NotText { line, column } => write!(f, "The Token Pool’s record of your clients’ settings, {path}, isn’t text at line {line} column {column}")?,
            Fault::CutOff { line, column } => write!(f, "The Token Pool’s record of your clients’ settings, {path}, is cut off at line {line} column {column}")?,
            Fault::NotJson { line, column } => write!(f, "The Token Pool’s record of your clients’ settings, {path}, isn’t JSON at line {line} column {column}")?,
            Fault::OtherShape { line, column } => write!(f, "The Token Pool’s record of your clients’ settings, {path}, isn’t a record the Token Pool keeps, at line {line} column {column}")?,
        }
        f.write_str(". Until it can be read, the pool changes no client’s settings and puts none back: mend it, or set it aside in the Token Pool window.")
    }
}

/// The record as it is: none there, or nothing but blanks, is none; one
/// that can't be read is [`Unread`].
fn manifest_as_it_is(paths: &Paths) -> Result<Manifest, Unread> {
    let path = paths.manifest_path();
    let unread = |fault| Unread { path: path.clone(), fault };
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Manifest::default()),
        Err(e) => return Err(unread(Fault::Io(e.kind()))),
    };
    if let Err(e) = std::str::from_utf8(&bytes) {
        let (line, column) = line_and_column(&bytes, e.valid_up_to());
        return Err(unread(Fault::NotText { line, column }));
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Manifest::default());
    }
    serde_json::from_slice(&bytes).map_err(|e| {
        let (line, column) = (e.line(), e.column());
        unread(match e.classify() {
            serde_json::error::Category::Eof => Fault::CutOff { line, column },
            serde_json::error::Category::Data => Fault::OtherShape { line, column },
            serde_json::error::Category::Syntax | serde_json::error::Category::Io => Fault::NotJson { line, column },
        })
    })
}

/// The line and column (from 1; the column in characters) of byte `at` of
/// `bytes`, which are text up to there.
fn line_and_column(bytes: &[u8], at: usize) -> (usize, usize) {
    let before = &bytes[..at.min(bytes.len())];
    let start = before.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let column = std::str::from_utf8(&before[start..]).map_or(before.len() - start, |s| s.chars().count());
    (before.iter().filter(|&&b| b == b'\n').count() + 1, column + 1)
}

/// The record, if it can't be read (the window's alert). Blocks on the
/// disk.
pub fn record() -> Option<Unread> {
    manifest_as_it_is(&Paths::from_env()).err()
}

/// The record that can't be read set aside, as the person asked: renamed
/// beside itself (`pool-clients.json.unreadable-TIME-PID-N`), never over
/// another, kept as it is (never copied, never removed), and the pool
/// starts a new one. One that reads again by now is left where it is
/// (None). What the pool set in the clients' settings stays; what it
/// replaced there can then be put back only by hand (HACKING, "Token
/// Pool"). Blocks on the disk.
pub fn set_record_aside() -> Result<Option<PathBuf>, String> {
    set_record_aside_in(&Paths::from_env())
}

fn set_record_aside_in(paths: &Paths) -> Result<Option<PathBuf>, String> {
    let _lock = lock_clients_in(paths)?;
    if manifest_as_it_is(paths).is_ok() {
        return Ok(None);
    }
    crate::store::set_aside(&paths.manifest_path()).map(Some)
}

fn write_manifest_in(paths: &Paths, m: &Manifest) -> Result<(), String> {
    let p = paths.manifest_path();
    let bytes = serde_json::to_vec_pretty(m).map_err(|e| e.to_string())?;
    crate::store::write_private(&p, &bytes).map_err(|e| format!("Couldn’t save {}: {e}", p.display()))
}

/// Claude Code's settings for the pool, as environment variables in its
/// settings.json.
fn claude_env_in(paths: &Paths, port: u16) -> Vec<(&'static str, String)> {
    vec![("HTTPS_PROXY", crate::intercept::url(port)), ("NODE_EXTRA_CA_CERTS", paths.cert_path().display().to_string()), ("NO_PROXY", NO_PROXY.to_owned())]
}

/// Codex's, in its `.env`.
pub(crate) fn codex_env(port: u16) -> Vec<(&'static str, String)> {
    codex_env_in(&Paths::from_env(), port)
}

fn codex_env_in(paths: &Paths, port: u16) -> Vec<(&'static str, String)> {
    vec![("HTTPS_PROXY", crate::intercept::url(port)), ("SSL_CERT_FILE", paths.bundle_path().display().to_string()), ("NO_PROXY", NO_PROXY.to_owned())]
}

/// Antigravity's, in `pool-agy.env` (sourced only for `agy` invocations).
pub fn agy_env(port: u16) -> Vec<(&'static str, String)> {
    agy_env_in(&Paths::from_env(), port)
}

fn agy_env_in(paths: &Paths, port: u16) -> Vec<(&'static str, String)> {
    vec![("HTTPS_PROXY", crate::intercept::url(port)), ("AGY_CA_CERT", paths.agy_cert_path().display().to_string()), ("NO_PROXY", NO_PROXY.to_owned())]
}

fn read_json(path: &Path) -> Result<Value, String> {
    match std::fs::read(path) {
        Ok(b) if b.iter().all(u8::is_ascii_whitespace) => Ok(json!({})),
        Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("{} isn’t valid JSON ({e}); fix it and try again.", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(format!("Couldn’t read {}: {e}", path.display())),
    }
}

/// Exclusive cross-process lock serializing client setting mutations and
/// `pool-clients.json` updates across UI workers and CLI invocations.
struct ClientsLock(std::fs::File);

impl Drop for ClientsLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: valid file descriptor held by `self.0`.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn lock_clients_in(paths: &Paths) -> Result<ClientsLock, String> {
    use std::os::fd::AsRawFd;
    std::fs::create_dir_all(&paths.olo_config).map_err(|e| format!("Couldn’t prepare {}: {e}", paths.olo_config.display()))?;
    let path = paths.lock_path();
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).map_err(|e| format!("Couldn’t open {}: {e}", path.display()))?;
    // SAFETY: valid open fd.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc == 0 { Ok(ClientsLock(file)) } else { Err(format!("Couldn’t lock {}: {}", path.display(), std::io::Error::last_os_error())) }
}

/// Resolve symlinks so editing a symlinked rc file (e.g. `~/.bashrc` -> dotfiles)
/// writes atomically to its resolved target instead of replacing the symlink with
/// a regular file. Refuses dangling symlinks.
fn resolve_write_target(path: &Path) -> Result<PathBuf, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(path).map_err(|e| format!("{} is a broken symlink ({e}); fix it and try again.", path.display())),
        Ok(_) => Ok(path.to_path_buf()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(e) => Err(format!("Couldn’t inspect {}: {e}", path.display())),
    }
}

/// Refuse to overwrite a symlink, non-regular file, or pre-existing unmanaged
/// file for files exclusively owned by Token Pool (`pool-agy.env`, `pool-agy.sh`,
/// `olo-pool-agy.fish`).
fn check_managed_file(path: &Path, is_managed: impl FnOnce(&str) -> bool) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!("{} is a symlink; move it aside and try again.", path.display())),
        Ok(meta) if !meta.is_file() => Err(format!("{} isn’t a regular file; move it aside and try again.", path.display())),
        Ok(_) => {
            let existing = std::fs::read_to_string(path).map_err(|e| format!("Couldn’t read {}: {e}", path.display()))?;
            if !is_managed(&existing) {
                return Err(format!("{} already exists and isn’t managed by Olo Token Pool; move it aside and try again.", path.display()));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Couldn’t inspect {}: {e}", path.display())),
    }
}

fn is_managed_agy_env(text: &str) -> bool {
    if text.contains(MANAGED_TAG) {
        return true;
    }
    text.lines().all(|raw| {
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') {
            return true;
        }
        let l = l.strip_prefix("export ").unwrap_or(l).trim();
        l.split_once('=').is_some_and(|(k, _)| matches!(k.trim(), "HTTPS_PROXY" | "AGY_CA_CERT" | "NO_PROXY"))
    })
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let target = resolve_write_target(path)?;
    let mode = std::fs::metadata(&target).map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions())).ok();
    crate::store::write_private(&target, bytes).map_err(|e| format!("Couldn’t write {}: {e}", target.display()))?;
    // Keep the file's own permissions if it had them.
    if let Some(m) = mode {
        let _ = std::fs::set_permissions(&target, std::os::unix::fs::PermissionsExt::from_mode(m));
    }
    Ok(())
}

/// Whether `provider`'s client goes through the pool now (the proxy on
/// `port` and not turned off, or the old way).
pub fn enabled(provider: Provider, port: u16) -> bool {
    enabled_in(&Paths::from_env(), provider, port)
}

fn enabled_in(paths: &Paths, provider: Provider, port: u16) -> bool {
    (through_proxy_in(paths, provider, port) && !paused_in(paths, provider)) || the_old_way_in(paths, provider)
}

/// Whether `provider`'s client is pointed at the pool's proxy on `port`
/// (turned off or not), with this home's certificate: settings that name
/// another home's (an account moved to a host where its home has another
/// path) keep the proxy's address but not a certificate that is there.
pub fn pointed(provider: Provider, port: u16) -> bool {
    pointed_in(&Paths::from_env(), provider, port)
}

fn pointed_in(paths: &Paths, provider: Provider, port: u16) -> bool {
    through_proxy_in(paths, provider, port) && our_certificate_in(paths, provider)
}

/// Repair a hosted client's proxy settings at startup. Someone may have
/// paused it while the host was waiting for the certificate.
pub fn point_on_start(provider: Provider, port: u16) -> Result<(), String> {
    let _work = crate::ownership::admit(provider)?;
    let paths = Paths::from_env();
    let _lock = lock_clients_in(&paths)?;
    if !provider.is_served() || pointed_in(&paths, provider, port) {
        return Ok(());
    }
    let mut manifest = manifest_as_it_is(&paths).map_err(|u| u.to_string())?;
    if manifest.paused.contains(key(provider)) {
        return repair_paused_in(&paths, provider, &manifest, port);
    }
    point_in(&paths, provider, &mut manifest, port)?;
    write_manifest_in(&paths, &manifest)
}

// The client connects to the proxy and checks its certificate before
// the proxy can pass a paused request through. Repair only the pair we
// installed. Leave the pause and the saved values for put-back alone.
fn repair_paused_in(paths: &Paths, provider: Provider, manifest: &Manifest, port: u16) -> Result<(), String> {
    let ours = |v: &str| pools_own("HTTPS_PROXY", v);
    match provider {
        Provider::Claude if manifest.claude.is_some() => {
            let (path, mut settings) = claude_settings_in(paths)?;
            let env = &mut settings["env"];
            if env["HTTPS_PROXY"].as_str().is_some_and(ours) && env["NODE_EXTRA_CA_CERTS"].as_str().is_some_and(|v| v.ends_with("/olo/pool-ca.pem")) {
                env["HTTPS_PROXY"] = json!(crate::intercept::url(port));
                env["NODE_EXTRA_CA_CERTS"] = json!(paths.cert_path().display().to_string());
                write_claude(&path, settings)?;
            }
        }
        Provider::Codex if manifest.codex.is_some() => {
            let path = paths.codex_dir.join(".env");
            let env = read_dotenv(&path);
            // A second definition may override ours. Leave both alone.
            let single = |key: &str| {
                let mut values = env.iter().filter(|(k, _)| k == key).map(|(_, v)| v.as_str());
                let value = values.next()?;
                values.next().is_none().then_some(value)
            };
            if single("HTTPS_PROXY").is_some_and(ours) && single("SSL_CERT_FILE").is_some_and(|v| v.ends_with("/olo/pool-ca-bundle.pem")) {
                let changes = [("HTTPS_PROXY".into(), Some(crate::intercept::url(port))), ("SSL_CERT_FILE".into(), Some(paths.bundle_path().display().to_string()))];
                edit_dotenv(&paths.codex_dir, &path, &changes)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn expected_agy_source_line(paths: &Paths) -> String {
    let sh_q = sh_single_quote(&paths.agy_sh_path().display().to_string());
    format!("[ -r {sh_q} ] && . {sh_q}")
}

fn our_certificate_in(paths: &Paths, provider: Provider) -> bool {
    match provider {
        Provider::Claude => {
            let ours = paths.cert_path().display().to_string();
            read_json(&paths.claude_dir.join("settings.json")).is_ok_and(|v| v["env"]["NODE_EXTRA_CA_CERTS"].as_str() == Some(ours.as_str()))
        }
        Provider::Codex => {
            let ours = paths.bundle_path().display().to_string();
            read_dotenv(&paths.codex_dir.join(".env")).iter().any(|(k, v)| k == "SSL_CERT_FILE" && *v == ours)
        }
        Provider::Antigravity => {
            let ours = paths.agy_cert_path().display().to_string();
            let env_ok = read_dotenv(&paths.agy_env_path()).iter().any(|(k, v)| k == "AGY_CA_CERT" && *v == ours);
            if !env_ok || !paths.agy_sh_path().is_file() {
                return false;
            }
            let manifest = read_manifest_in(paths);
            if manifest.agy.is_none() {
                return false;
            }
            let expected_line = expected_agy_source_line(paths);
            let rcs_ok = agy_rc_targets_in(paths)
                .iter()
                .all(|rc| std::fs::read_to_string(rc).ok().and_then(|t| validate_marker_blocks(&t).ok().flatten().map(|(s, e)| t[s..e].contains(&expected_line))).unwrap_or(false));
            if !rcs_ok {
                return false;
            }
            if paths.agy_fish_dir().is_dir() {
                let expected_fish_env = fish_single_quote(&paths.agy_env_path().display().to_string());
                let fish_ok = std::fs::read_to_string(paths.agy_fish_path()).is_ok_and(|t| t.contains(MANAGED_TAG) && t.contains(&expected_fish_env));
                if !fish_ok {
                    return false;
                }
            }
            true
        }
    }
}

fn through_proxy_in(paths: &Paths, provider: Provider, port: u16) -> bool {
    let url = crate::intercept::url(port);
    match provider {
        Provider::Claude => read_json(&paths.claude_dir.join("settings.json")).is_ok_and(|v| v["env"]["HTTPS_PROXY"].as_str() == Some(url.as_str())),
        Provider::Codex => read_dotenv(&paths.codex_dir.join(".env")).iter().any(|(k, v)| k == "HTTPS_PROXY" && *v == url),
        Provider::Antigravity => read_dotenv(&paths.agy_env_path()).iter().any(|(k, v)| k == "HTTPS_PROXY" && *v == url),
    }
}

/// Pointed at the pool as an API endpoint of its own.
fn the_old_way_in(paths: &Paths, provider: Provider) -> bool {
    match provider {
        Provider::Claude => {
            read_json(&paths.claude_dir.join("settings.json")).is_ok_and(|v| v["env"]["ANTHROPIC_BASE_URL"].as_str().is_some_and(|u| u.starts_with("http://127.0.0.1:") && u.ends_with("/claude")))
        }
        Provider::Codex => {
            let Ok(text) = std::fs::read_to_string(paths.codex_dir.join("config.toml")) else { return false };
            text.parse::<DocumentMut>().ok().is_some_and(|d| d.get("model_provider").and_then(Item::as_str).is_some_and(|p| p == PROVIDER_ID || p == OLD_PROVIDER_ID))
        }
        Provider::Antigravity => false,
    }
}

/// Turn `provider`'s client on in the pool (pointing it at the proxy if it
/// isn't), or off (paused: its settings stay, its requests pass straight
/// through). Blocks on the disk.
pub fn set(provider: Provider, on: bool, port: u16) -> Result<(), String> {
    // (The pool serves Claude Code and Codex: an Antigravity client is put
    // back by the retirement, never pointed again.)
    if !provider.is_served() {
        return Err(format!("The Token Pool doesn’t serve {}.", provider.client()));
    }
    set_in(&Paths::from_env(), provider, on, port)
}

fn set_in(paths: &Paths, provider: Provider, on: bool, port: u16) -> Result<(), String> {
    let _work = crate::ownership::admit(provider)?;
    let _lock = lock_clients_in(paths)?;
    set_locked_in(paths, provider, on, port)
}

fn set_locked_in(paths: &Paths, provider: Provider, on: bool, port: u16) -> Result<(), String> {
    let mut manifest = manifest_as_it_is(paths).map_err(|u| u.to_string())?;
    // (On, and pointed already with this home's certificate: only
    // unpaused. Pointed with another's: pointed again.)
    if !on || (pointed_in(paths, provider, port) && !the_old_way_in(paths, provider)) {
        if on {
            manifest.paused.remove(key(provider));
        } else if through_proxy_in(paths, provider, port) || manifest.paused.contains(key(provider)) {
            manifest.paused.insert(key(provider).to_owned());
        } else {
            // Not ours (or the old way): nothing to pause, so put back.
            drop(manifest);
            return put_back_locked_in(paths, provider);
        }
        return write_manifest_in(paths, &manifest);
    }
    manifest.paused.remove(key(provider));
    point_in(paths, provider, &mut manifest, port)?;
    write_manifest_in(paths, &manifest)
}

/// Put `provider`'s client back as it was before the pool (its settings
/// off the proxy): it reaches its host itself, once restarted.
pub fn put_back(provider: Provider) -> Result<(), String> {
    // Keep the location of a broken settings record in put-back’s reply.
    let _work = crate::ownership::admit(provider).map_err(|why| record().map_or(why, |fault| fault.to_string()))?;
    detach(provider)
}

pub(crate) fn detach(provider: Provider) -> Result<(), String> {
    // (Antigravity's own setup is what a retirement puts back: the same,
    // and said in the line it returns.)
    if !provider.is_served() {
        retire_agy_in(&Paths::from_env())?;
        return Ok(());
    }
    put_back_in(&Paths::from_env(), provider)
}

fn put_back_in(paths: &Paths, provider: Provider) -> Result<(), String> {
    let _lock = lock_clients_in(paths)?;
    put_back_locked_in(paths, provider)
}

fn put_back_locked_in(paths: &Paths, provider: Provider) -> Result<(), String> {
    let mut manifest = manifest_as_it_is(paths).map_err(|u| u.to_string())?;
    manifest.paused.remove(key(provider));
    match provider {
        Provider::Claude => {
            if manifest.claude.is_some() || the_old_way_in(paths, provider) {
                claude_off_in(paths, &mut manifest)?;
            }
        }
        Provider::Codex => {
            if manifest.codex.is_some() || the_old_way_in(paths, provider) {
                codex_off_in(paths, &mut manifest)?;
            }
        }
        Provider::Antigravity => {
            if manifest.agy.is_some() || paths.agy_env_path().exists() || paths.agy_sh_path().exists() {
                agy_off_in(paths, &mut manifest)?;
            }
        }
    }
    write_manifest_in(paths, &manifest)
}

/// Point `provider`'s client at the proxy on `port`, what it had before
/// (the old way too) undone first.
fn point_in(paths: &Paths, provider: Provider, manifest: &mut Manifest, port: u16) -> Result<(), String> {
    match provider {
        Provider::Claude => {
            if manifest.claude.is_some() || the_old_way_in(paths, provider) {
                claude_off_in(paths, manifest)?;
            }
            claude_on_in(paths, manifest, port)
        }
        Provider::Codex => {
            if manifest.codex.is_some() || the_old_way_in(paths, provider) {
                codex_off_in(paths, manifest)?;
            }
            codex_on_in(paths, manifest, port)
        }
        Provider::Antigravity => {
            // Preserve prior `AgyManifest` metadata (original `existed`,
            // `had_trailing_newline`, `fish_created`) across repeated `agy_on`
            // calls (e.g. port change or CA path update).
            agy_on_in(paths, manifest, port)
        }
    }
}

/// Clients still pointed at the pool the old way, moved over to the
/// proxy. Blocks on the disk.
pub fn migrate(port: u16) {
    migrate_in(&Paths::from_env(), port);
}

fn migrate_in(paths: &Paths, port: u16) {
    for p in Provider::SERVED {
        if the_old_way_in(paths, p) && !through_proxy_in(paths, p, port) {
            match set_in(paths, p, true, port) {
                Ok(()) => tracing::info!("pool: {} goes through the pool’s proxy now", p.client()),
                Err(e) => tracing::warn!("pool: moving {} to the proxy: {e}", p.client()),
            }
        }
    }
}

fn claude_settings_in(paths: &Paths) -> Result<(PathBuf, Value), String> {
    let path = paths.claude_dir.join("settings.json");
    let mut v = read_json(&path)?;
    if !v.is_object() {
        return Err(format!("{} isn’t a settings object.", path.display()));
    }
    if !v["env"].is_object() {
        v["env"] = json!({});
    }
    Ok((path, v))
}

fn write_claude(path: &Path, mut v: Value) -> Result<(), String> {
    if v["env"].as_object_mut().is_some_and(|e| e.is_empty()) {
        v.as_object_mut().unwrap().shift_remove("env");
    }
    let mut bytes = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    write_file(path, &bytes)
}

/// Whether `value` of setting `key` is one a pool of Olo's put there (its
/// proxy on this computer's loopback, its certificate's file under Olo's
/// settings anywhere, a moved home's old path's too): never kept as what
/// the client had before it, to be put back.
fn pools_own(key: &str, value: &str) -> bool {
    match key {
        "HTTPS_PROXY" => value.strip_prefix("http://127.0.0.1:").is_some_and(|p| p.parse::<u16>().is_ok()),
        "NODE_EXTRA_CA_CERTS" | "SSL_CERT_FILE" | "AGY_CA_CERT" => value.ends_with("/olo/pool-ca.pem") || value.ends_with("/olo/pool-ca-bundle.pem") || value.ends_with("/olo/pool-agy-ca.pem"),
        "NO_PROXY" => value == NO_PROXY,
        _ => false,
    }
}

fn claude_on_in(paths: &Paths, manifest: &mut Manifest, port: u16) -> Result<(), String> {
    let (path, mut v) = claude_settings_in(paths)?;
    let env = v["env"].as_object_mut().unwrap();
    let mut before = BTreeMap::new();
    for (k, val) in claude_env_in(paths, port) {
        before.insert(k.to_owned(), env.get(k).and_then(Value::as_str).filter(|was| !pools_own(k, was)).map(str::to_owned));
        env.insert(k.to_owned(), Value::String(val));
    }
    manifest.claude = Some(before);
    write_claude(&path, v)
}

/// Back as before the pool: every setting it changed (by the record kept,
/// else the ones it sets, the old way's too).
fn claude_off_in(paths: &Paths, manifest: &mut Manifest) -> Result<(), String> {
    let (path, mut v) = claude_settings_in(paths)?;
    let env = v["env"].as_object_mut().unwrap();
    let before = manifest.claude.take().unwrap_or_else(|| {
        // Turned on with no record kept: the old way's keys, unset.
        ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY", "CLAUDE_CODE_MAX_RETRIES"].iter().map(|k| ((*k).to_owned(), None)).collect()
    });
    for (k, old) in before {
        match old {
            Some(old) => {
                env.insert(k, Value::String(old));
            }
            // Keeping the order of the rest (settings.json is the
            // person's, with keys where they put them).
            None => {
                env.shift_remove(&k);
            }
        }
    }
    write_claude(&path, v)
}

/// Unquote a dotenv value, properly decoding POSIX single-quoted `'a'\''b'`
/// escapes as well as plain double-quoted strings.
fn unquote_dotenv(raw: &str) -> String {
    let v = raw.trim();
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        v[1..v.len() - 1].replace(r"'\''", "'")
    } else if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        v[1..v.len() - 1].replace(r#"\""#, "\"").replace(r"\\", r"\")
    } else {
        v.to_owned()
    }
}

/// A dotenv file's settings, in order (comments and blank lines left out).
fn read_dotenv(path: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            let l = l.strip_prefix("export ").unwrap_or(l);
            if l.starts_with('#') {
                return None;
            }
            let (k, v) = l.split_once('=')?;
            Some((k.trim().to_owned(), unquote_dotenv(v)))
        })
        .collect()
}

/// `path` with each of `changes` set (Some) or taken out (None), the rest
/// of its lines as they were.
fn edit_dotenv(codex_dir: &Path, path: &Path, changes: &[(String, Option<String>)]) -> Result<(), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("Couldn’t read {}: {e}", path.display())),
    };
    let key_of = |l: &str| {
        let l = l.trim();
        let l = l.strip_prefix("export ").unwrap_or(l);
        (!l.starts_with('#')).then(|| l.split_once('=').map(|(k, _)| k.trim().to_owned())).flatten()
    };
    let mut lines: Vec<String> = Vec::new();
    let mut done: Vec<&str> = Vec::new();
    for l in text.lines() {
        match key_of(l).and_then(|k| changes.iter().find(|(c, _)| *c == k)) {
            Some((k, Some(v))) if !done.contains(&k.as_str()) => {
                lines.push(format!("{k}={v}"));
                done.push(k);
            }
            // Taken out, or set already.
            Some(_) => {}
            None => lines.push(l.to_owned()),
        }
    }
    for (k, v) in changes {
        if let Some(v) = v.as_ref().filter(|_| !done.contains(&k.as_str())) {
            lines.push(format!("{k}={v}"));
        }
    }
    if lines.iter().all(|l| l.trim().is_empty()) {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("Couldn’t remove {}: {e}", path.display())),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(codex_dir).map_err(|e| e.to_string())?;
    let mut out = lines.join("\n");
    out.push('\n');
    write_file(path, out.as_bytes())
}

fn codex_on_in(paths: &Paths, manifest: &mut Manifest, port: u16) -> Result<(), String> {
    let path = paths.codex_dir.join(".env");
    let now = read_dotenv(&path);
    let mut before = BTreeMap::new();
    let mut changes = Vec::new();
    for (k, v) in codex_env_in(paths, port) {
        before.insert(format!("env:{k}"), now.iter().find(|(nk, _)| nk == k).map(|(_, v)| v.clone()).filter(|was| !pools_own(k, was)));
        changes.push((k.to_owned(), Some(v)));
    }
    edit_dotenv(&paths.codex_dir, &path, &changes)?;
    manifest.codex = Some(before);
    Ok(())
}

fn codex_off_in(paths: &Paths, manifest: &mut Manifest) -> Result<(), String> {
    let before = manifest.codex.take().unwrap_or_default();
    // Its `.env`.
    let changes: Vec<(String, Option<String>)> = before.iter().filter_map(|(k, v)| Some((k.strip_prefix("env:")?.to_owned(), v.clone()))).collect();
    if !changes.is_empty() {
        edit_dotenv(&paths.codex_dir, &paths.codex_dir.join(".env"), &changes)?;
    }
    // The old way: its provider in config.toml.
    let path = paths.codex_dir.join("config.toml");
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(()) };
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("{} isn’t valid TOML ({e}); fix it and try again.", path.display()))?;
    let ours = |p: &str| p == PROVIDER_ID || p == OLD_PROVIDER_ID;
    let had = doc.get("model_providers").and_then(Item::as_table).is_some_and(|t| t.contains_key(PROVIDER_ID) || t.contains_key(OLD_PROVIDER_ID));
    if !had && !doc.get("model_provider").and_then(Item::as_str).is_some_and(ours) {
        return Ok(());
    }
    if doc.get("model_provider").and_then(Item::as_str).is_some_and(ours) {
        match before.get("model_provider").cloned().flatten() {
            Some(old) if !ours(&old) => {
                doc.insert("model_provider", toml_edit::value(old));
            }
            _ => {
                doc.remove("model_provider");
            }
        }
    }
    if let Some(providers) = doc.get_mut("model_providers").and_then(Item::as_table_mut) {
        providers.remove(PROVIDER_ID);
        providers.remove(OLD_PROVIDER_ID);
        if providers.is_empty() {
            doc.remove("model_providers");
        }
    }
    write_file(&path, doc.to_string().as_bytes())
}

fn sh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn write_agy_env_in(paths: &Paths, port: u16) -> Result<(), String> {
    let mut text = format!("# {MANAGED_TAG} — Antigravity proxy settings.\n");
    for (k, v) in agy_env_in(paths, port) {
        if v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | ':' | '.' | '-' | '_' | ',')) {
            text.push_str(&format!("{k}={v}\n"));
        } else {
            text.push_str(&format!("{k}={}\n", sh_single_quote(&v)));
        }
    }
    write_file(&paths.agy_env_path(), text.as_bytes())
}

fn write_agy_sh_in(paths: &Paths) -> Result<(), String> {
    write_file(&paths.agy_sh_path(), agy_sh_text(&paths.agy_env_path().display().to_string()).as_bytes())
}

/// The wrapper Olo writes, for the env file at `env` (a home that moved
/// leaves the old path in the one already written).
fn agy_sh_text(env: &str) -> String {
    let env_q = sh_single_quote(env);
    format!(
        "# {MANAGED_TAG} — routes only `agy` through the pool proxy.\n\
         agy() {{\n\
             if [ -r {env_q} ]; then\n\
                 (\n\
                     set -a\n\
                     . {env_q}\n\
                     set +a\n\
                     unset -f agy\n\
                     exec agy \"$@\"\n\
                 )\n\
             else\n\
                 command agy \"$@\"\n\
             fi\n\
         }}\n"
    )
}

fn fish_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\\', r"\\").replace('\'', r"\'"))
}

fn write_agy_fish_in(paths: &Paths) -> Result<(), String> {
    write_file(&paths.agy_fish_path(), agy_fish_text(&paths.agy_env_path().display().to_string()).as_bytes())
}

/// The fish function Olo writes, for the env file at `env`.
fn agy_fish_text(env: &str) -> String {
    let env_q = fish_single_quote(env);
    format!(
        "# {MANAGED_TAG} — routes only `agy` through the pool proxy.\n\
         function agy --wraps agy\n\
             set -l env_file {env_q}\n\
             if test -r \"$env_file\"\n\
                 set -l args\n\
                 for line in (string match -rv '^\\s*(#|$)' < \"$env_file\")\n\
                     set -l kv (string split -m 1 '=' -- $line)\n\
                     if test (count $kv) -eq 2\n\
                         set -l val $kv[2]\n\
                         if string match -rq \"^'.*'\\$\" -- $val\n\
                             set val (string sub -s 2 -e -2 -- $val)\n\
                             set val (string replace -a \"'\\\\''\" \"'\" -- $val)\n\
                         else if string match -rq '^\".*\"$' -- $val\n\
                             set val (string sub -s 2 -e -2 -- $val)\n\
                             set val (string replace -a '\\\"' '\"' -- $val)\n\
                             set val (string replace -a '\\\\' '\\' -- $val)\n\
                         end\n\
                         set -a args \"$kv[1]=$val\"\n\
                     end\n\
                 end\n\
                 set -l bin (command -s agy)\n\
                 if test -n \"$bin\"\n\
                     env $args $bin $argv\n\
                 else\n\
                     command agy $argv\n\
                 end\n\
             else\n\
                 command agy $argv\n\
             end\n\
         end\n"
    )
}

fn agy_rc_targets_in(paths: &Paths) -> Vec<PathBuf> {
    let bashrc = paths.home.join(".bashrc");
    let zshrc = paths.home.join(".zshrc");
    let mut out = Vec::new();
    if bashrc.exists() || std::fs::symlink_metadata(&bashrc).is_ok() {
        out.push(bashrc.clone());
    }
    if zshrc.exists() || std::fs::symlink_metadata(&zshrc).is_ok() {
        out.push(zshrc);
    }
    if out.is_empty() {
        out.push(bashrc);
    }
    out
}

/// Home-relative identity for a shell rc file (e.g. `".bashrc"`), resilient
/// across Rex home moves while staying readable from legacy absolute keys.
fn rc_key_in(paths: &Paths, rc: &Path) -> String {
    rc.strip_prefix(&paths.home).ok().map(|p| p.display().to_string()).unwrap_or_else(|| rc.display().to_string())
}

/// Resolve a manifest RC key strictly to a supported shell RC basename
/// (`.bashrc` or `.zshrc`) under the CURRENT `paths.home`, never touching an
/// old home path or arbitrary filesystem location.
fn rc_path_from_key_in(paths: &Paths, k: &str) -> Option<PathBuf> {
    let name = Path::new(k).file_name()?.to_str()?;
    matches!(name, ".bashrc" | ".zshrc").then(|| paths.home.join(name))
}

/// Validate and locate the single well-formed managed marker block in `text`.
/// Rejects unbalanced, nested, or duplicate `# >>> olo-pool-agy >>>` /
/// `# <<< olo-pool-agy <<<` markers so edits never silently corrupt user files.
fn validate_marker_blocks(text: &str) -> Result<Option<(usize, usize)>, String> {
    let mut offset = 0;
    let mut in_block: Option<usize> = None;
    let mut found: Option<(usize, usize)> = None;
    for chunk in text.split_inclusive('\n') {
        let line = chunk.trim_end_matches(['\r', '\n']);
        if line == AGY_BEGIN {
            if in_block.is_some() {
                return Err(format!("nested `{AGY_BEGIN}` marker; clean up the block and try again."));
            }
            if found.is_some() {
                return Err(format!("duplicate `{AGY_BEGIN}` block; remove the extra block and try again."));
            }
            in_block = Some(offset);
        } else if line == AGY_END {
            let Some(start) = in_block.take() else {
                return Err(format!("unmatched `{AGY_END}` marker; clean up the block and try again."));
            };
            found = Some((start, offset + chunk.len()));
        }
        offset += chunk.len();
    }
    if in_block.is_some() {
        return Err(format!("unclosed `{AGY_BEGIN}` marker; add `{AGY_END}` or remove the broken block and try again."));
    }
    Ok(found)
}

/// Strip the managed marker block cleanly:
/// - Matches complete marker lines only (never substrings inside other lines).
/// - Removes a preceding blank line only when `\n\n` precedes the block (never
///   strips a single line terminator so adjacent user statements never fuse).
/// - Returns `(restored, changed, was_at_eof)`.
fn strip_marker_block(text: &str, remove_leading_blank: bool) -> Result<(String, bool, bool), String> {
    let Some((begin, end)) = validate_marker_blocks(text)? else {
        return Ok((text.to_owned(), false, false));
    };
    let was_at_eof = end == text.len();
    let mut start = begin;
    if remove_leading_blank && start >= 2 && text[..start].ends_with("\n\n") {
        start -= 1;
    }
    let mut out = String::with_capacity(text.len() - (end - start));
    out.push_str(&text[..start]);
    out.push_str(&text[end..]);
    Ok((out, true, was_at_eof))
}

fn agy_on_in(paths: &Paths, manifest: &mut Manifest, port: u16) -> Result<(), String> {
    let prev = manifest.agy.clone().unwrap_or_default();
    let targets = agy_rc_targets_in(paths);
    // Preflight all target RC files and managed files BEFORE mutating anything
    // so a broken symlink, invalid UTF-8 file, unbalanced marker, or unmanaged
    // file collision fails cleanly without partial writes.
    check_managed_file(&paths.agy_env_path(), is_managed_agy_env)?;
    check_managed_file(&paths.agy_sh_path(), |t| t.contains(MANAGED_TAG))?;
    let fish_path = paths.agy_fish_path();
    let want_fish = paths.agy_fish_dir().is_dir();
    if want_fish {
        check_managed_file(&fish_path, |t| t.contains(MANAGED_TAG))?;
    }

    let mut preflight: Vec<(PathBuf, String, AgyRcState, String)> = Vec::with_capacity(targets.len());
    let mut rc_files = BTreeMap::new();
    for rc in targets {
        let _ = resolve_write_target(&rc)?;
        let existed = rc.exists();
        let existing = match std::fs::read_to_string(&rc) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("Couldn’t read {}: {e}", rc.display())),
        };
        let key = rc_key_in(paths, &rc);
        let prior = prev.rc_files.get(&key).or_else(|| prev.rc_files.get(&rc.display().to_string())).cloned();
        let remove_blank = prior.as_ref().is_none_or(|s| s.added_blank_line);
        let (clean, had_block, _) = strip_marker_block(&existing, remove_blank).map_err(|e| format!("{}: {e}", rc.display()))?;
        let state = match prior {
            Some(s) if had_block => s,
            _ => AgyRcState { existed, had_trailing_newline: clean.ends_with('\n'), added_blank_line: !clean.is_empty() },
        };
        rc_files.insert(key.clone(), state.clone());
        preflight.push((rc, key, state, clean));
    }

    // Durably persist original RC state to `pool-clients.json` BEFORE mutating
    // the first RC file so a failure mid-way still leaves exact rollback info.
    let fish_created = prev.fish_created || want_fish;
    manifest.agy = Some(AgyManifest { rc_files, fish_created });
    write_manifest_in(paths, manifest)?;

    write_agy_env_in(paths, port)?;
    write_agy_sh_in(paths)?;
    let source_line = expected_agy_source_line(paths);
    let block = format!("{AGY_BEGIN}\n{source_line}\n{AGY_END}\n");
    for (rc, _key, _state, mut next) in preflight {
        if !next.is_empty() {
            if !next.ends_with('\n') {
                next.push('\n');
            }
            next.push('\n');
        }
        next.push_str(&block);
        write_file(&rc, next.as_bytes())?;
    }
    if want_fish {
        write_agy_fish_in(paths)?;
    }
    Ok(())
}

fn agy_off_in(paths: &Paths, manifest: &mut Manifest) -> Result<(), String> {
    let state = manifest.agy.take().unwrap_or_default();
    let mut targets: Vec<(PathBuf, Option<AgyRcState>)> = state.rc_files.into_iter().filter_map(|(k, s)| rc_path_from_key_in(paths, &k).map(|p| (p, Some(s)))).collect();
    if targets.is_empty() {
        for rc in [paths.home.join(".bashrc"), paths.home.join(".zshrc")] {
            if rc.exists() {
                targets.push((rc, None));
            }
        }
    }
    for (rc, prior) in targets {
        let existing = match std::fs::read_to_string(&rc) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("Couldn’t read {}: {e}", rc.display())),
        };
        let remove_blank = prior.as_ref().is_none_or(|s| s.added_blank_line);
        let (mut restored, changed, was_at_eof) = strip_marker_block(&existing, remove_blank).map_err(|e| format!("{}: {e}", rc.display()))?;
        if !changed {
            continue;
        }
        if let Some(s) = &prior
            && !s.had_trailing_newline
            && was_at_eof
            && restored.ends_with('\n')
        {
            restored.pop();
        }
        if restored.is_empty() && prior.as_ref().is_some_and(|s| !s.existed) {
            if let Err(e) = std::fs::remove_file(&rc)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(format!("Couldn’t remove {}: {e}", rc.display()));
            }
        } else {
            write_file(&rc, restored.as_bytes())?;
        }
    }
    for path in [paths.agy_env_path(), paths.agy_sh_path()] {
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!("Couldn’t remove {}: {e}", path.display()));
        }
    }
    let fish = paths.agy_fish_path();
    if std::fs::read_to_string(&fish).is_ok_and(|t| t.contains(MANAGED_TAG))
        && let Err(e) = std::fs::remove_file(&fish)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(format!("Couldn’t remove {}: {e}", fish.display()));
    }
    Ok(())
}

/// What a retirement did.
#[derive(Debug, Default, PartialEq)]
pub struct Retired {
    /// Something of Antigravity's was removed (or the manifest's entries
    /// dropped): there is news for the person.
    pub removed: bool,
    /// What was left as it is because the person edited it: their paths,
    /// for the line that says what to remove.
    pub left: Vec<String>,
}

/// Antigravity's own setup put back, as the builds that served it left it
/// pointed at the pool: its helpers removed only where their content is
/// Olo's, the shell rc blocks stripped only where they are Olo's (their
/// files then restored byte for byte from the manifest's record), an
/// edited file or block left as it is and named, and the manifest's
/// Antigravity entries and its Antigravity pause key dropped. Nothing
/// else is touched; a second run writes nothing; and a Codex daemon isn't
/// made to restart by it (the manifest keeps the change time it had,
/// Codex's own entries being as they were). An unreadable manifest is
/// never rewritten: nothing is done until it can be read.
pub fn retire_agy() -> Result<Retired, String> {
    let _work = crate::ownership::admit(Provider::Antigravity)?;
    retire_agy_in(&Paths::from_env())
}

fn retire_agy_in(paths: &Paths) -> Result<Retired, String> {
    let _lock = lock_clients_in(paths)?;
    let manifest_path = paths.manifest_path();
    let before_at = std::fs::metadata(&manifest_path).and_then(|m| m.modified()).ok();
    let mut manifest = manifest_as_it_is(paths).map_err(|u| u.to_string())?;
    let mut retired = Retired::default();
    // (The shell rc files: a block exactly Olo's goes, its file put back as
    // it was before Olo added it.)
    let mut targets: Vec<(PathBuf, Option<AgyRcState>)> = match &manifest.agy {
        Some(state) => state.rc_files.iter().filter_map(|(k, s)| rc_path_from_key_in(paths, k).map(|p| (p, Some(s.clone())))).collect(),
        None => Vec::new(),
    };
    if targets.is_empty() {
        for rc in [paths.home.join(".bashrc"), paths.home.join(".zshrc")] {
            if std::fs::symlink_metadata(&rc).is_ok() {
                targets.push((rc, None));
            }
        }
    }
    let source = expected_agy_source_line(paths);
    let block = format!("{AGY_BEGIN}\n{source}\n{AGY_END}\n");
    let mut done: Vec<String> = Vec::new();
    for (rc, prior) in targets {
        // (A file that is gone, or has no block of Olo's: nothing to put
        // back, and its record goes with the rest.)
        let Some(at_read) = stamp(&rc) else {
            done.push(rc_key_in(paths, &rc));
            continue;
        };
        let text = match std::fs::read_to_string(&rc) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                done.push(rc_key_in(paths, &rc));
                continue;
            }
            Err(_) => {
                retired.left.push(rc.display().to_string());
                continue;
            }
        };
        let found = match validate_marker_blocks(&text) {
            Ok(f) => f,
            Err(_) => {
                // (Markers that don't pair: the person's own edit, or a
                // broken block. Said, never guessed at.)
                retired.left.push(rc.display().to_string());
                continue;
            }
        };
        let Some((begin, end)) = found else {
            done.push(rc_key_in(paths, &rc));
            continue;
        };
        if text[begin..end] != block {
            // (A block that isn't exactly Olo's: the person edited it.)
            retired.left.push(rc.display().to_string());
            continue;
        }
        if !unchanged(&rc, &at_read) {
            retired.left.push(rc.display().to_string());
            continue;
        }
        let remove_blank = prior.as_ref().is_none_or(|s| s.added_blank_line);
        let (mut restored, _, was_at_eof) = strip_marker_block(&text, remove_blank).map_err(|e| format!("{}: {e}", rc.display()))?;
        if let Some(s) = &prior
            && !s.had_trailing_newline
            && was_at_eof
            && restored.ends_with('\n')
        {
            restored.pop();
        }
        let created = prior.as_ref().is_some_and(|s| !s.existed);
        if restored.is_empty() && created {
            if let Err(e) = std::fs::remove_file(&rc)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(format!("Couldn’t remove {}: {e}", rc.display()));
            }
        } else {
            write_file(&rc, restored.as_bytes())?;
        }
        done.push(rc_key_in(paths, &rc));
        retired.removed = true;
    }
    // (The helpers and the fish file: only what Olo wrote.)
    let env = paths.agy_env_path();
    match std::fs::read_to_string(&env) {
        Ok(text) if agy_env_is_ours(&text) => {
            if let Some(at_read) = stamp(&env)
                && unchanged(&env, &at_read)
            {
                remove_if_there(&env)?;
                retired.removed = true;
            } else {
                retired.left.push(env.display().to_string());
            }
        }
        Ok(_) => retired.left.push(env.display().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => retired.left.push(env.display().to_string()),
    }
    let fish = paths.agy_fish_path();
    let mut fish_gone = false;
    for (path, ours) in [(&paths.agy_sh_path(), agy_sh_is_ours as fn(&str) -> bool), (&fish, agy_fish_is_ours as fn(&str) -> bool)] {
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        if !ours(&text) {
            retired.left.push(path.display().to_string());
            continue;
        }
        if let Some(at_read) = stamp(path)
            && unchanged(path, &at_read)
        {
            remove_if_there(path)?;
            retired.removed = true;
            fish_gone |= *path == fish;
        } else {
            retired.left.push(path.display().to_string());
        }
    }
    // (The manifest: its Antigravity record dropped, its pause key too,
    // and every other entry as it was. What couldn't be done stays
    // recorded, for the next start.)
    let mut dropped = manifest.paused.remove(key(Provider::Antigravity));
    if let Some(state) = &mut manifest.agy {
        let had = (state.rc_files.len(), state.fish_created);
        state.rc_files.retain(|k, _| !done.iter().any(|d| d == k) && rc_path_from_key_in(paths, k).is_some());
        // (The fish file is gone, by this run or before it.)
        if fish_gone || std::fs::symlink_metadata(&fish).is_err() {
            state.fish_created = false;
        }
        dropped |= had != (state.rc_files.len(), state.fish_created);
        if state.rc_files.is_empty() && !state.fish_created {
            manifest.agy = None;
            dropped = true;
        }
    }
    // (A manifest with nothing of Antigravity's in it — or none at all — is
    // never written: a person who never used it gets no file and no news.)
    if dropped {
        write_manifest_in(paths, &manifest)?;
        retired.removed = true;
        // (Codex's daemon follows this file's time: an Antigravity-only
        // change isn't one for it, so the time it had is kept.)
        if let Some(at) = before_at
            && let Ok(f) = std::fs::File::options().write(true).open(&manifest_path)
        {
            let _ = f.set_modified(at);
        }
    }
    Ok(retired)
}

/// When a file was last changed, for the guard against one replaced since
/// it was read.
fn stamp(path: &Path) -> Option<(u64, u64, u64, std::time::SystemTime)> {
    use std::os::unix::fs::MetadataExt as _;
    // (Through a link, as the read and the write go: a `.bashrc` kept in
    // the person's dotfiles is the file that changes.)
    let m = std::fs::metadata(path).ok()?;
    Some((m.dev(), m.ino(), m.size(), m.modified().ok()?))
}

fn unchanged(path: &Path, at_read: &(u64, u64, u64, std::time::SystemTime)) -> bool {
    stamp(path).as_ref() == Some(at_read)
}

fn remove_if_there(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Couldn’t remove {}: {e}", path.display())),
    }
}

/// Whether a `pool-agy.env` is what Olo writes: its own first line, then
/// its three settings and nothing else (their values are this home's and
/// this port's, or an older one's). A line of the person's own makes it
/// theirs.
fn agy_env_is_ours(text: &str) -> bool {
    let mut lines = text.lines();
    lines.next().is_some_and(|l| l.starts_with("# ") && l.contains(MANAGED_TAG))
        && lines.all(|l| l.split_once('=').is_some_and(|(k, v)| matches!(k, "HTTPS_PROXY" | "AGY_CA_CERT" | "NO_PROXY") && !v.is_empty()))
}

/// Whether a `pool-agy.sh` is exactly what Olo writes (whatever env file
/// it names: a home that moved leaves the old path in it).
fn agy_sh_is_ours(text: &str) -> bool {
    let Some(env) = text.lines().find_map(|l| l.trim().strip_prefix("if [ -r ").and_then(|r| r.strip_suffix(" ]; then"))) else { return false };
    let Some(env) = unsh_single_quote(env) else { return false };
    text == agy_sh_text(&env)
}

/// Whether an `olo-pool-agy.fish` is exactly what Olo writes.
fn agy_fish_is_ours(text: &str) -> bool {
    let Some(env) = text.lines().find_map(|l| l.trim().strip_prefix("set -l env_file ")) else { return false };
    let Some(env) = unfish_single_quote(env) else { return false };
    text == agy_fish_text(&env)
}

fn unsh_single_quote(s: &str) -> Option<String> {
    let s = s.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(s.replace(r"'\''", "'"))
}

fn unfish_single_quote(s: &str) -> Option<String> {
    let s = s.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(s.replace(r"\'", "'").replace(r"\\", "\\"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_paths(dir: &Path) -> Paths {
        let home = dir.join("home");
        let xdg_config = dir.join("config");
        let olo_config = xdg_config.join("olo");
        let claude_dir = dir.join("claude");
        let codex_dir = dir.join("codex");
        Paths { home, xdg_config, olo_config, claude_dir, codex_dir }
    }

    /// What a pool of Olo's put in a client's settings is never kept as
    /// what the client had before it (a moved home brings the old one's).
    #[test]
    fn the_pools_own_settings_are_never_put_back() {
        assert!(pools_own("HTTPS_PROXY", "http://127.0.0.1:17891"));
        assert!(!pools_own("HTTPS_PROXY", "http://proxy.corp:3128"));
        assert!(pools_own("NODE_EXTRA_CA_CERTS", "/home/ubuntu/.config/olo/pool-ca.pem"));
        assert!(pools_own("AGY_CA_CERT", "/home/ubuntu/.config/olo/pool-ca.pem"));
        assert!(pools_own("AGY_CA_CERT", "/home/ubuntu/.config/olo/pool-agy-ca.pem"));
        assert!(pools_own("SSL_CERT_FILE", "/home/ubuntu/.config/olo/pool-ca-bundle.pem"));
        assert!(!pools_own("SSL_CERT_FILE", "/etc/ssl/certs/ca-bundle.crt"));
    }

    /// A retirement puts Antigravity's setup back from a home as a build
    /// that served it left it: the helpers and the fish file gone, the
    /// shell rc files byte for byte as they were before Olo, the
    /// manifest's Antigravity entries and pause key dropped with Claude's
    /// and Codex's as they were, its change time kept (Codex's daemon
    /// reads it: never a restart for this), and a second start writing
    /// nothing.
    #[test]
    fn a_retirement_puts_antigravitys_setup_back() {
        let dir = crate::test_dir::new("olo-pool-retire-");
        let p = test_paths(dir.path());
        std::fs::create_dir_all(&p.claude_dir).unwrap();
        std::fs::create_dir_all(&p.codex_dir).unwrap();
        std::fs::write(p.claude_dir.join("settings.json"), "{}\n").unwrap();
        std::fs::write(p.codex_dir.join(".env"), "FOO=1\n").unwrap();
        set_in(&p, Provider::Claude, true, 4100).unwrap();
        set_in(&p, Provider::Codex, true, 4100).unwrap();
        let (claude, codex) = (std::fs::read(p.claude_dir.join("settings.json")).unwrap(), std::fs::read(p.codex_dir.join(".env")).unwrap());
        std::fs::create_dir_all(&p.home).unwrap();
        // (The person's own lines, no trailing newline, and no .zshrc yet.)
        let before = "# mine\nexport PATH=\"$PATH:$HOME/bin\"";
        let zsh_before = "export Z=1\n";
        std::fs::write(p.home.join(".bashrc"), before).unwrap();
        std::fs::write(p.home.join(".zshrc"), zsh_before).unwrap();
        std::fs::create_dir_all(p.agy_fish_dir()).unwrap();
        // The build points Antigravity at the pool: its block in both rc
        // files (one it makes), its helpers, its fish file.
        set_in(&p, Provider::Antigravity, true, 4100).unwrap();
        assert!(p.agy_env_path().exists() && p.agy_sh_path().exists() && p.agy_fish_path().exists());
        assert!(std::fs::read_to_string(p.home.join(".zshrc")).unwrap().contains(AGY_BEGIN));
        let at = std::fs::metadata(p.manifest_path()).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let retired = retire_agy_in(&p).unwrap();
        assert!(retired.removed && retired.left.is_empty(), "{retired:?}");
        assert!(!p.agy_env_path().exists() && !p.agy_sh_path().exists() && !p.agy_fish_path().exists(), "Olo's helpers are gone");
        assert_eq!(std::fs::read(p.home.join(".bashrc")).unwrap(), before.as_bytes(), "byte for byte as before Olo");
        assert_eq!(std::fs::read_to_string(p.home.join(".zshrc")).unwrap(), zsh_before, "and the other as it was");
        let m: Manifest = serde_json::from_slice(&std::fs::read(p.manifest_path()).unwrap()).unwrap();
        assert!(m.agy.is_none() && !m.paused.contains("agy"), "its entries and pause key are dropped");
        assert_eq!(std::fs::read(p.claude_dir.join("settings.json")).unwrap(), claude, "Claude's as it was");
        assert_eq!(std::fs::read(p.codex_dir.join(".env")).unwrap(), codex, "Codex's as it was");
        assert_eq!(std::fs::metadata(p.manifest_path()).unwrap().modified().unwrap(), at, "its change time is kept, so Codex's daemon sees no change");
        // (A clean second start writes nothing.)
        let stamp = |q: &Path| std::fs::metadata(q).and_then(|m| m.modified()).ok();
        let times = (stamp(&p.manifest_path()), stamp(&p.claude_dir.join("settings.json")), stamp(&p.home.join(".bashrc")));
        let again = retire_agy_in(&p).unwrap();
        assert!(!again.removed && again.left.is_empty(), "{again:?}");
        assert_eq!((stamp(&p.manifest_path()), stamp(&p.claude_dir.join("settings.json")), stamp(&p.home.join(".bashrc"))), times, "nothing written");
    }

    /// A shell rc file Olo made (there was none) goes when the retirement
    /// puts Antigravity's setup back.
    #[test]
    fn a_retirement_removes_an_rc_file_olo_made() {
        let dir = crate::test_dir::new("olo-pool-retire-made-");
        let p = test_paths(dir.path());
        std::fs::create_dir_all(&p.home).unwrap();
        set_in(&p, Provider::Antigravity, true, 4100).unwrap();
        assert!(p.home.join(".bashrc").exists(), "Olo made it");
        let retired = retire_agy_in(&p).unwrap();
        assert!(retired.removed && retired.left.is_empty(), "{retired:?}");
        assert!(!p.home.join(".bashrc").exists(), "and the retirement took it away");
    }

    /// A person who never pointed Antigravity at the pool gets nothing from
    /// a retirement: no file made, none changed, and no news.
    #[test]
    fn a_retirement_is_nothing_where_antigravity_was_never_set_up() {
        let dir = crate::test_dir::new("olo-pool-retire-never-");
        let p = test_paths(dir.path());
        std::fs::create_dir_all(&p.home).unwrap();
        std::fs::write(p.home.join(".bashrc"), "export FOO=1\n").unwrap();
        assert_eq!(retire_agy_in(&p).unwrap(), Retired::default(), "no news");
        assert!(!p.manifest_path().exists(), "and no manifest made for it");
        assert_eq!(std::fs::read_to_string(p.home.join(".bashrc")).unwrap(), "export FOO=1\n");
    }

    /// What the person edited is left as it is and named; the rest goes.
    /// An unreadable manifest is never rewritten from a default.
    #[test]
    fn a_retirement_leaves_what_the_person_edited_and_says_it() {
        let dir = crate::test_dir::new("olo-pool-retire-edit-");
        let p = test_paths(dir.path());
        std::fs::create_dir_all(&p.home).unwrap();
        std::fs::write(p.home.join(".bashrc"), "export FOO=1\n").unwrap();
        set_in(&p, Provider::Antigravity, true, 4100).unwrap();
        // (A line of their own inside Olo's block, and a helper of their own.)
        let rc = std::fs::read_to_string(p.home.join(".bashrc")).unwrap();
        let edited = rc.replace(AGY_BEGIN, &format!("{AGY_BEGIN}\n# mine, inside the block"));
        std::fs::write(p.home.join(".bashrc"), &edited).unwrap();
        // (Olo's own file with a line of theirs added: theirs now.)
        let env_edited = format!("{}MY_OWN=1\n", std::fs::read_to_string(p.agy_env_path()).unwrap());
        std::fs::write(p.agy_env_path(), &env_edited).unwrap();
        let retired = retire_agy_in(&p).unwrap();
        assert!(retired.removed, "what was Olo's went");
        assert_eq!(retired.left, vec![p.home.join(".bashrc").display().to_string(), p.agy_env_path().display().to_string()], "and what wasn't is named");
        assert_eq!(std::fs::read_to_string(p.home.join(".bashrc")).unwrap(), edited, "the edited block stays");
        assert_eq!(std::fs::read_to_string(p.agy_env_path()).unwrap(), env_edited, "the edited helper stays");
        assert!(!p.agy_sh_path().exists(), "the one Olo wrote went");
        // (An unreadable manifest: nothing is done, and it isn't rewritten.)
        std::fs::write(p.manifest_path(), b"{ not json").unwrap();
        assert!(retire_agy_in(&p).is_err());
        assert_eq!(std::fs::read(p.manifest_path()).unwrap(), b"{ not json");
    }

    /// A record that can't be read is never taken as none on any road: a
    /// client turned on or off, put back, the pool turned off whole, the
    /// retirement and the migration at start each refuse, in words that
    /// say where its fault is and never what it holds, and change nothing
    /// (the record, Claude Code's and Codex's settings, nothing new beside
    /// the lock); the readers take it as none; Set Aside renames it beside
    /// itself, as it is, and the pool starts afresh. Until 2026-12-09
    /// every road wrote the record over, and put back found nothing to
    /// put back: Claude Code and Codex left pointed at the pool's proxy,
    /// and the proxy they had before (here dana's, with its password)
    /// lost (found-8).
    #[test]
    fn a_record_that_cant_be_read_is_never_written_over() {
        let secret = "http://dana:s3cret-made-up@proxy.example:3128";
        // (A home whose clients the pool points, with what they had before.)
        let home = |name: &str| {
            let dir = crate::test_dir::new(&format!("olo-pool-unread-{name}-"));
            let p = test_paths(dir.path());
            std::fs::create_dir_all(&p.claude_dir).unwrap();
            std::fs::create_dir_all(&p.codex_dir).unwrap();
            std::fs::create_dir_all(&p.home).unwrap();
            std::fs::write(p.claude_dir.join("settings.json"), format!("{{\"env\": {{\"HTTPS_PROXY\": \"{secret}\"}}}}\n")).unwrap();
            std::fs::write(p.codex_dir.join(".env"), format!("HTTPS_PROXY={secret}\n")).unwrap();
            set_in(&p, Provider::Claude, true, 4100).unwrap();
            set_in(&p, Provider::Codex, true, 4100).unwrap();
            let record = std::fs::read(p.manifest_path()).unwrap();
            assert!(String::from_utf8_lossy(&record).contains("s3cret-made-up"), "the record keeps what they had");
            (dir, p, record)
        };
        let files = |p: &Paths| {
            let mut names: Vec<String> = std::fs::read_dir(&p.olo_config).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            (names, std::fs::read(p.claude_dir.join("settings.json")).unwrap(), std::fs::read(p.codex_dir.join(".env")).unwrap())
        };
        let (_, _, record) = home("shape");
        let cut = record[..record.len() - 8].to_vec();
        let mut not_text = record.clone();
        not_text.insert(1, 0xff);
        let mut not_json = record.clone();
        let at = not_json.iter().position(|&b| b == b':').unwrap();
        not_json[at] = b'=';
        let other = format!("{{\"claude\": \"{secret}\"}}").into_bytes();
        let cases: Vec<(&str, Option<Vec<u8>>, &str)> = vec![
            ("not-text", Some(not_text), "isn’t text at line 1 column 2"),
            ("cut", Some(cut), "is cut off at line"),
            ("not-json", Some(not_json), "isn’t JSON at line"),
            ("other-shape", Some(other), "isn’t a record the Token Pool keeps, at line 1 column"),
            ("folder", None, "it’s a folder"),
        ];
        for (name, bytes, why) in cases {
            let (_dir, p, _) = home(name);
            match &bytes {
                Some(b) => std::fs::write(p.manifest_path(), b).unwrap(),
                None => {
                    std::fs::remove_file(p.manifest_path()).unwrap();
                    std::fs::create_dir(p.manifest_path()).unwrap();
                }
            }
            let before = files(&p);
            let unread = manifest_as_it_is(&p).unwrap_err();
            assert_eq!(unread.path, p.manifest_path());
            let refused = |road: &str, r: Result<(), String>| {
                let said = r.expect_err(&format!("{name}: {road} took it as none"));
                assert!(said.contains(why) && said.contains(&p.manifest_path().display().to_string()), "{name}, {road}: {said}");
                assert!(!said.contains("s3cret") && !said.contains("dana"), "{name}, {road}: what it holds is never said: {said}");
                assert!(files(&p) == before, "{name}, {road}: nothing changed");
            };
            refused("on", set_in(&p, Provider::Claude, true, 4100));
            refused("on again elsewhere", set_in(&p, Provider::Codex, true, 4200));
            refused("off", set_in(&p, Provider::Codex, false, 4100));
            refused("put back", put_back_in(&p, Provider::Claude));
            refused("put back", put_back_in(&p, Provider::Codex));
            refused("the pool off", set_off_in(&p, true));
            refused("the retirement", retire_agy_in(&p).map(|_| ()));
            migrate_in(&p, 4200);
            assert!(files(&p) == before, "{name}: the migration changed nothing");
            // (Read only: as none.)
            assert!(!paused_in(&p, Provider::Claude) && !read_manifest_in(&p).off);
            // Set Aside: renamed beside itself, as it was; a new record from then on.
            let aside = set_record_aside_in(&p).unwrap().expect("set aside");
            assert_eq!(aside.parent(), p.manifest_path().parent());
            assert!(aside.file_name().unwrap().to_string_lossy().starts_with("pool-clients.json.unreadable-"), "{aside:?}");
            match &bytes {
                Some(b) => assert_eq!(&std::fs::read(&aside).unwrap(), b, "{name}: kept as it was"),
                None => assert!(aside.is_dir()),
            }
            assert!(manifest_as_it_is(&p).is_ok() && set_in(&p, Provider::Claude, false, 4100).is_ok(), "{name}: a new record");
        }
        // (One the account may not read, a mode of 000: the same.)
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let (_dir, p, record) = home("denied");
            std::fs::set_permissions(p.manifest_path(), std::fs::Permissions::from_mode(0o000)).unwrap();
            let said = put_back_in(&p, Provider::Claude).unwrap_err();
            let left = set_in(&p, Provider::Claude, true, 4100).unwrap_err();
            std::fs::set_permissions(p.manifest_path(), std::fs::Permissions::from_mode(0o600)).unwrap();
            assert!(said.contains("permission denied") && left.contains("permission denied"), "{said}");
            assert_eq!(std::fs::read(p.manifest_path()).unwrap(), record);
        }
        // None there, nothing in it, or blanks: as none, on every road.
        for empty in [None, Some(&b""[..]), Some(&b" \n"[..])] {
            let (_dir, p, _) = home("empty");
            match empty {
                Some(b) => std::fs::write(p.manifest_path(), b).unwrap(),
                None => std::fs::remove_file(p.manifest_path()).unwrap(),
            }
            assert!(set_record_aside_in(&p).unwrap().is_none(), "nothing to set aside");
            retire_agy_in(&p).unwrap();
            set_off_in(&p, true).unwrap();
            set_in(&p, Provider::Claude, false, 4100).unwrap();
            assert!(read_manifest_in(&p).off && paused_in(&p, Provider::Claude));
        }
        // (A record that reads is never set aside.)
        let (_dir, p, record) = home("reads");
        assert!(set_record_aside_in(&p).unwrap().is_none());
        assert_eq!(std::fs::read(p.manifest_path()).unwrap(), record);
    }

    #[test]
    fn on_off_and_the_old_way_moved_over() {
        let dir = crate::test_dir::new("olo-pool-clients-");
        let p = test_paths(dir.path());
        std::fs::create_dir_all(&p.claude_dir).unwrap();
        std::fs::create_dir_all(&p.codex_dir).unwrap();
        let settings = "{\n  \"model\": \"opus\",\n  \"theme\": \"dark\",\n  \"env\": {\n    \"ANTHROPIC_BASE_URL\": \"http://example.invalid\",\n    \"OTHER\": \"1\"\n  }\n}\n";
        std::fs::write(p.claude_dir.join("settings.json"), settings).unwrap();
        let dotenv = "# mine\nFOO=1\nexport NO_PROXY=corp.example\n";
        std::fs::write(p.codex_dir.join(".env"), dotenv).unwrap();

        for prov in [Provider::Claude, Provider::Codex] {
            assert!(!enabled_in(&p, prov, 4000));
            set_in(&p, prov, true, 4000).unwrap();
            set_in(&p, prov, true, 4000).unwrap();
            assert!(enabled_in(&p, prov, 4000));
        }
        let v: Value = serde_json::from_slice(&std::fs::read(p.claude_dir.join("settings.json")).unwrap()).unwrap();
        assert_eq!(v["env"]["HTTPS_PROXY"], "http://127.0.0.1:4000");
        assert_eq!(v["env"]["NODE_EXTRA_CA_CERTS"], p.cert_path().display().to_string());
        // Its own endpoint stays (it isn't ours), with everything else.
        assert_eq!((&v["env"]["ANTHROPIC_BASE_URL"], &v["env"]["OTHER"], &v["model"]), (&json!("http://example.invalid"), &json!("1"), &json!("opus")));
        let t = std::fs::read_to_string(p.codex_dir.join(".env")).unwrap();
        assert!(t.starts_with("# mine\nFOO=1\nNO_PROXY=localhost") && t.contains("HTTPS_PROXY=http://127.0.0.1:4000\n") && t.contains("SSL_CERT_FILE="), "{t}");
        // Off: paused, its settings left as they are (no restart of it).
        let (s1, e1) = (std::fs::read(p.claude_dir.join("settings.json")).unwrap(), std::fs::read(p.codex_dir.join(".env")).unwrap());
        for prov in [Provider::Claude, Provider::Codex] {
            set_in(&p, prov, false, 4000).unwrap();
            assert!(!enabled_in(&p, prov, 4000) && paused_in(&p, prov) && pointed_in(&p, prov, 4000));
        }
        assert_eq!((std::fs::read(p.claude_dir.join("settings.json")).unwrap(), std::fs::read(p.codex_dir.join(".env")).unwrap()), (s1.clone(), e1.clone()));
        // And on again: the same.
        for prov in [Provider::Claude, Provider::Codex] {
            set_in(&p, prov, true, 4000).unwrap();
            assert!(enabled_in(&p, prov, 4000) && !paused_in(&p, prov));
        }
        assert_eq!((std::fs::read(p.claude_dir.join("settings.json")).unwrap(), std::fs::read(p.codex_dir.join(".env")).unwrap()), (s1, e1));
        // Another home's certificate named (an account moved to a host
        // where its home is another path): not pointed, and on again
        // points it at this home's, what was there before the pool kept.
        let claude_set = std::fs::read_to_string(p.claude_dir.join("settings.json")).unwrap();
        let ours = p.cert_path().display().to_string();
        std::fs::write(p.claude_dir.join("settings.json"), claude_set.replace(&ours, "/home/elsewhere/.config/olo/pool-ca.pem")).unwrap();
        let codex_set = std::fs::read_to_string(p.codex_dir.join(".env")).unwrap();
        let bundle = p.bundle_path().display().to_string();
        assert!(codex_set.contains(&bundle), "{codex_set}");
        std::fs::write(p.codex_dir.join(".env"), codex_set.replace(&bundle, "/home/elsewhere/.config/olo/pool-ca-bundle.pem")).unwrap();
        for prov in [Provider::Claude, Provider::Codex] {
            assert!(through_proxy_in(&p, prov, 4000) && !pointed_in(&p, prov, 4000));
            set_in(&p, prov, true, 4000).unwrap();
            assert!(pointed_in(&p, prov, 4000) && enabled_in(&p, prov, 4000));
        }
        assert_eq!((std::fs::read_to_string(p.claude_dir.join("settings.json")).unwrap(), std::fs::read_to_string(p.codex_dir.join(".env")).unwrap()), (claude_set, codex_set));
        // Put back: exactly as it was, key order and all.
        for prov in [Provider::Claude, Provider::Codex] {
            put_back_in(&p, prov).unwrap();
            assert!(!enabled_in(&p, prov, 4000) && !pointed_in(&p, prov, 4000));
        }
        assert_eq!(std::fs::read_to_string(p.claude_dir.join("settings.json")).unwrap(), settings);
        assert_eq!(std::fs::read_to_string(p.codex_dir.join(".env")).unwrap(), "# mine\nFOO=1\nNO_PROXY=corp.example\n");

        // Pointed at the pool the old way (an endpoint of its own): moved
        // over to the proxy, what was there before the old way put back.
        let old = "{\n  \"env\": {\n    \"ANTHROPIC_BASE_URL\": \"http://127.0.0.1:17891/claude\",\n    \"ANTHROPIC_AUTH_TOKEN\": \"olo-pool\",\n    \"ANTHROPIC_API_KEY\": \"\",\n    \"CLAUDE_CODE_MAX_RETRIES\": \"10\",\n    \"OTHER\": \"1\"\n  }\n}\n";
        std::fs::write(p.claude_dir.join("settings.json"), old).unwrap();
        std::fs::remove_file(p.codex_dir.join(".env")).unwrap();
        let toml = "# mine\nmodel = \"gpt-5\"\nmodel_provider = \"olo_pool\"\n\n[model_providers.olo_pool]\nname = \"Olo Token Pool\"\n\n[model_providers.other]\nname = \"x\"\n";
        std::fs::write(p.codex_dir.join("config.toml"), toml).unwrap();
        let before = |pairs: &[(&str, Option<&str>)]| Some(pairs.iter().map(|(k, v)| ((*k).to_owned(), v.map(str::to_owned))).collect());
        write_manifest_in(
            &p,
            &Manifest {
                claude: before(&[("ANTHROPIC_BASE_URL", Some("http://example.invalid")), ("ANTHROPIC_AUTH_TOKEN", None), ("ANTHROPIC_API_KEY", None), ("CLAUDE_CODE_MAX_RETRIES", None)]),
                codex: before(&[("model_provider", Some("openai"))]),
                agy: None,
                paused: Default::default(),
                off: false,
                accounts_required: false,
            },
        )
        .unwrap();
        assert!(enabled_in(&p, Provider::Claude, 4000) && enabled_in(&p, Provider::Codex, 4000));
        migrate_in(&p, 4000);
        let v: Value = serde_json::from_slice(&std::fs::read(p.claude_dir.join("settings.json")).unwrap()).unwrap();
        assert_eq!(v["env"]["ANTHROPIC_BASE_URL"], "http://example.invalid");
        assert!(v["env"].get("ANTHROPIC_AUTH_TOKEN").is_none() && v["env"].get("CLAUDE_CODE_MAX_RETRIES").is_none());
        assert_eq!(v["env"]["HTTPS_PROXY"], "http://127.0.0.1:4000");
        let t = std::fs::read_to_string(p.codex_dir.join("config.toml")).unwrap();
        assert!(t.contains("# mine") && t.contains("model_provider = \"openai\"") && t.contains("[model_providers.other]") && !t.contains("olo_pool"), "{t}");
        assert!(std::fs::read_to_string(p.codex_dir.join(".env")).unwrap().contains("HTTPS_PROXY=http://127.0.0.1:4000"));
        // Put back: to before the old way too.
        put_back_in(&p, Provider::Claude).unwrap();
        let v: Value = serde_json::from_slice(&std::fs::read(p.claude_dir.join("settings.json")).unwrap()).unwrap();
        assert_eq!(v["env"], json!({"ANTHROPIC_BASE_URL": "http://example.invalid", "OTHER": "1"}));
        put_back_in(&p, Provider::Codex).unwrap();
        assert!(!p.codex_dir.join(".env").exists());
    }

    #[test]
    fn antigravity_wrapper_rc_fish_pause_and_byte_exact_put_back() {
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::test_dir::new("olo-pool-agy-clients-");
        let p = test_paths(dir.path());
        let fish_dir = p.agy_fish_dir().join("conf.d");
        std::fs::create_dir_all(&p.home).unwrap();
        std::fs::create_dir_all(&fish_dir).unwrap();

        // `.bashrc` without trailing newline, `.zshrc` with trailing newline.
        let bashrc_orig = "# my bashrc\nexport FOO=bar";
        let zshrc_orig = "# my zshrc\nexport BAZ=qux\n";
        std::fs::write(p.home.join(".bashrc"), bashrc_orig).unwrap();
        std::fs::write(p.home.join(".zshrc"), zshrc_orig).unwrap();

        assert!(!enabled_in(&p, Provider::Antigravity, 4123));
        set_in(&p, Provider::Antigravity, true, 4123).unwrap();
        set_in(&p, Provider::Antigravity, true, 4123).unwrap();
        assert!(enabled_in(&p, Provider::Antigravity, 4123) && pointed_in(&p, Provider::Antigravity, 4123) && !paused_in(&p, Provider::Antigravity));

        // Check generated files: pool-agy.env, pool-agy.sh, fish conf.d, and guarded rc blocks.
        let env_text = std::fs::read_to_string(p.agy_env_path()).unwrap();
        assert!(env_text.contains("HTTPS_PROXY=http://127.0.0.1:4123\n"), "{env_text}");
        assert!(env_text.contains(&format!("AGY_CA_CERT={}\n", p.cert_path().display())), "{env_text}");
        let sh_text = std::fs::read_to_string(p.agy_sh_path()).unwrap();
        assert!(sh_text.contains("unset -f agy\nexec agy \"$@\""), "{sh_text}");
        assert!(fish_dir.join("olo-pool-agy.fish").exists());
        let bashrc_now = std::fs::read_to_string(p.home.join(".bashrc")).unwrap();
        assert!(bashrc_now.contains("# >>> olo-pool-agy >>>") && bashrc_now.contains("# <<< olo-pool-agy <<<"));
        assert_eq!(bashrc_now.matches("# >>> olo-pool-agy >>>").count(), 1, "idempotent rc block");

        // Test actual POSIX shell execution: proxy env reaches ONLY `agy`, NOT other commands!
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let fake_agy = bin_dir.join("agy");
        std::fs::write(&fake_agy, "#!/bin/sh\nprintf 'AGY:%s|%s|%s\\n' \"$HTTPS_PROXY\" \"$AGY_CA_CERT\" \"$*\"\n").unwrap();
        std::fs::set_permissions(&fake_agy, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = std::process::Command::new("/usr/bin/bash")
            .args(["-c", &format!(". '{}'; agy hello world; printf 'OTHER:%s|%s\\n' \"$HTTPS_PROXY\" \"$AGY_CA_CERT\"", p.agy_sh_path().display())])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "bash wrapper failed: {}", String::from_utf8_lossy(&out.stderr));
        assert!(stdout.contains(&format!("AGY:http://127.0.0.1:4123|{}|hello world\n", p.cert_path().display())), "proxy env did not reach agy: {stdout}");
        assert!(stdout.contains("OTHER:|\n"), "proxy env leaked into parent shell: {stdout}");

        // Pause leaves files in place; unpause restores enabled.
        set_in(&p, Provider::Antigravity, false, 4123).unwrap();
        assert!(!enabled_in(&p, Provider::Antigravity, 4123) && paused_in(&p, Provider::Antigravity) && pointed_in(&p, Provider::Antigravity, 4123));
        set_in(&p, Provider::Antigravity, true, 4123).unwrap();
        assert!(enabled_in(&p, Provider::Antigravity, 4123) && !paused_in(&p, Provider::Antigravity));

        // Moved-home CA path detection in pool-agy.env.
        let moved = env_text.replace(&p.cert_path().display().to_string(), "/home/elsewhere/.config/olo/pool-ca.pem");
        std::fs::write(p.agy_env_path(), moved).unwrap();
        assert!(through_proxy_in(&p, Provider::Antigravity, 4123) && !pointed_in(&p, Provider::Antigravity, 4123));
        set_in(&p, Provider::Antigravity, true, 4123).unwrap();
        assert!(pointed_in(&p, Provider::Antigravity, 4123));

        // Put back restores .bashrc and .zshrc byte-for-byte and removes pool-agy files + fish hook.
        put_back_in(&p, Provider::Antigravity).unwrap();
        assert!(!enabled_in(&p, Provider::Antigravity, 4123) && !pointed_in(&p, Provider::Antigravity, 4123));
        assert_eq!(std::fs::read_to_string(p.home.join(".bashrc")).unwrap(), bashrc_orig);
        assert_eq!(std::fs::read_to_string(p.home.join(".zshrc")).unwrap(), zshrc_orig);
        assert!(!p.agy_env_path().exists() && !p.agy_sh_path().exists() && !fish_dir.join("olo-pool-agy.fish").exists());

        // Companion CA on upgraded installs: when pool-agy-ca.pem exists beside a legacy
        // pool-ca.pem, `set_in(Antigravity, true, ...)` points AGY_CA_CERT at
        // pool-agy-ca.pem and `pointed_in()` agrees.
        std::fs::create_dir_all(&p.olo_config).unwrap();
        std::fs::write(p.olo_config.join("pool-ca.pem"), "legacy-primary-ca").unwrap();
        std::fs::write(p.olo_config.join("pool-agy-ca.pem"), "companion-agy-ca").unwrap();
        set_in(&p, Provider::Antigravity, true, 4123).unwrap();
        let env_companion = std::fs::read_to_string(p.agy_env_path()).unwrap();
        assert!(env_companion.contains(&format!("AGY_CA_CERT={}\n", p.olo_config.join("pool-agy-ca.pem").display())), "companion CA should be selected for AGY_CA_CERT: {env_companion}");
        assert!(pointed_in(&p, Provider::Antigravity, 4123) && enabled_in(&p, Provider::Antigravity, 4123));
        assert_eq!(std::fs::read_to_string(p.olo_config.join("pool-ca.pem")).unwrap(), "legacy-primary-ca");
        put_back_in(&p, Provider::Antigravity).unwrap();
    }

    #[test]
    fn antigravity_edge_cases_apostrophe_symlink_unmanaged_fish_and_rc_lines() {
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::test_dir::new("olo-pool-agy-edge-");
        // Spaces AND apostrophe in HOME / XDG_CONFIG_HOME path!
        let home_dir = dir.path().join("O'Brien Home");
        let xdg_config = home_dir.join(".config");
        let p = Paths { home: home_dir.clone(), xdg_config: xdg_config.clone(), olo_config: xdg_config.join("olo"), claude_dir: home_dir.join(".claude"), codex_dir: home_dir.join(".codex") };
        let fish_dir = p.agy_fish_dir().join("conf.d");
        std::fs::create_dir_all(&fish_dir).unwrap();

        // Symlinked .bashrc (e.g. GNU Stow dotfiles) must stay a symlink and preserve adjacent lines.
        let real_bashrc = dir.path().join("dotfiles-bashrc");
        std::fs::write(&real_bashrc, "export FOO=1\nexport BAR=2").unwrap();
        std::os::unix::fs::symlink(&real_bashrc, p.home.join(".bashrc")).unwrap();

        // 1. Pre-existing unmanaged fish file must be refused, leaving .bashrc untouched.
        let fish_file = p.agy_fish_path();
        std::fs::write(&fish_file, "# user custom fish hook\n").unwrap();
        let err = set_in(&p, Provider::Antigravity, true, 4222).unwrap_err();
        assert!(err.contains("olo-pool-agy.fish"), "{err}");
        assert_eq!(std::fs::read_to_string(&real_bashrc).unwrap(), "export FOO=1\nexport BAR=2");
        std::fs::remove_file(&fish_file).unwrap();

        // 2. Pre-existing unmanaged pool-agy.sh and symlinked pool-agy.env must be refused!
        std::fs::create_dir_all(&p.olo_config).unwrap();
        std::fs::write(p.agy_sh_path(), "# my own script\n").unwrap();
        let err = set_in(&p, Provider::Antigravity, true, 4222).unwrap_err();
        assert!(err.contains("pool-agy.sh"), "{err}");
        std::fs::remove_file(p.agy_sh_path()).unwrap();

        let decoy = dir.path().join("decoy");
        std::fs::write(&decoy, "secret").unwrap();
        std::os::unix::fs::symlink(&decoy, p.agy_env_path()).unwrap();
        let err = set_in(&p, Provider::Antigravity, true, 4222).unwrap_err();
        assert!(err.contains("symlink"), "{err}");
        std::fs::remove_file(p.agy_env_path()).unwrap();

        // 3. Unbalanced / duplicate markers in .bashrc must be refused cleanly before mutating!
        std::fs::write(&real_bashrc, "export FOO=1\n# >>> olo-pool-agy >>>\n# orphan\n").unwrap();
        let err = set_in(&p, Provider::Antigravity, true, 4222).unwrap_err();
        assert!(err.contains("unclosed"), "{err}");
        std::fs::write(&real_bashrc, "export FOO=1\nexport BAR=2").unwrap();

        // 4. Enable succeeds, preserves symlink, escapes spaces + apostrophe, writes valid fish syntax!
        set_in(&p, Provider::Antigravity, true, 4222).unwrap();
        assert!(p.home.join(".bashrc").symlink_metadata().unwrap().file_type().is_symlink(), ".bashrc symlink must be preserved");
        assert!(pointed_in(&p, Provider::Antigravity, 4222), "read_dotenv must unescape apostrophe + spaces in AGY_CA_CERT");
        let fish_text = std::fs::read_to_string(&fish_file).unwrap();
        assert!(fish_text.contains("command -s agy") && fish_text.contains(r"O\'Brien Home"), "{fish_text}");
        assert!(fish_text.contains("string sub -s 2 -e -2"), "fish must strip both surrounding quotes: {fish_text}");
        assert!(fish_text.contains(r#"'^".*"$'"#), "fish double-quote regex must not escape $: {fish_text}");

        // Execute bash wrapper with quoted path containing spaces and apostrophe!
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let fake_agy = bin_dir.join("agy");
        std::fs::write(&fake_agy, "#!/bin/sh\nprintf 'AGY:%s|%s\\n' \"$HTTPS_PROXY\" \"$AGY_CA_CERT\"\n").unwrap();
        std::fs::set_permissions(&fake_agy, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bash_out = std::process::Command::new("/usr/bin/bash")
            .args(["-c", &format!(". {}; agy", sh_single_quote(&p.agy_sh_path().display().to_string()))])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()))
            .output()
            .unwrap();
        assert!(bash_out.status.success(), "{}", String::from_utf8_lossy(&bash_out.stderr));
        let expected_ca = p.cert_path().display().to_string();
        assert_eq!(String::from_utf8_lossy(&bash_out.stdout), format!("AGY:http://127.0.0.1:4222|{expected_ca}\n"));

        // If `fish` is installed on the host, execute the generated fish hook too!
        if let Ok(fish_out) = std::process::Command::new("fish")
            .args(["-c", &format!("source {}; agy", fish_single_quote(&fish_file.display().to_string()))])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()))
            .output()
        {
            assert!(fish_out.status.success(), "fish wrapper failed: {}", String::from_utf8_lossy(&fish_out.stderr));
            assert_eq!(String::from_utf8_lossy(&fish_out.stdout), format!("AGY:http://127.0.0.1:4222|{expected_ca}\n"));
        }

        // Repeat agy_on (e.g. port change): must NOT overwrite manifest `had_trailing_newline: false`.
        set_in(&p, Provider::Antigravity, true, 4223).unwrap();

        // 5. Removing fish file while fish dir exists makes `pointed_in` false!
        std::fs::remove_file(&fish_file).unwrap();
        assert!(!pointed_in(&p, Provider::Antigravity, 4223), "missing fish hook must make pointed_in false");
        set_in(&p, Provider::Antigravity, true, 4223).unwrap();
        assert!(pointed_in(&p, Provider::Antigravity, 4223));

        // 6. Stale old-home key in manifest resolves strictly under current `paths.home`.
        assert_eq!(rc_path_from_key_in(&p, "/home/olduser/.bashrc"), Some(p.home.join(".bashrc")));
        assert_eq!(rc_path_from_key_in(&p, "/etc/passwd"), None);

        // 7. User appends a line after our marker block -> put_back keeps user's new line & adjacent original lines!
        let mut after = std::fs::read_to_string(&real_bashrc).unwrap();
        after.push_str("export USER_ADDED=3\n");
        std::fs::write(&real_bashrc, &after).unwrap();
        put_back_in(&p, Provider::Antigravity).unwrap();
        assert_eq!(std::fs::read_to_string(&real_bashrc).unwrap(), "export FOO=1\nexport BAR=2\nexport USER_ADDED=3\n");
        assert!(p.home.join(".bashrc").symlink_metadata().unwrap().file_type().is_symlink());
    }
}
