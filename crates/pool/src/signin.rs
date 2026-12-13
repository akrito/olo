//! A separate sign-in, run and waited for. The official client's own
//! sign-in runs in Terminal, started there by Token Pool's own program as
//! `olo-pool-sign-in DIR` ([`run`], a link in the sign-in's directory),
//! which sets its environment natively (no `/usr/bin/env`, nothing of it
//! in Terminal's argv: Astra's review, 2026-11-28), says who it is, and
//! becomes the client (it's executed in its place: what ends the one ends
//! the other, with nothing between to pass a signal on). It's waited for
//! here on the directory's changes (Linux inotify, watched before Terminal
//! starts) and that program's life (a pidfd), never by looking every two
//! seconds: nothing runs while nothing changes. A file the client wrote
//! whole (closed, or renamed into place) that isn't a sign-in ends the
//! wait at once, as one still being written never does; a program that
//! ended first, or never began, ends it too; and one cancelled, or timed
//! out, has its program ended (made to, if asking isn't enough), so no
//! sign-in is written after its directory went: where it can't be, its
//! directory is kept.

use std::{
    ffi::OsString,
    os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{
    import::{self, Found},
    model::Provider,
};

/// Token Pool's program in a sign-in's `bin`, as Terminal starts it
/// ([`run`]): a link to it, which started by that name does only that.
pub const LAUNCHER: &str = "olo-pool-sign-in";

/// What the launcher runs, written by the pool in the sign-in's directory
/// ([`Spec`]).
pub(crate) const SPEC: &str = "launch.json";

/// Where the launcher says who it is (its pid and when it started),
/// written whole (renamed into place), so the pool can follow it.
const LAUNCHED: &str = ".launched";

/// Where the launcher says why the client couldn't begin, if it couldn't
/// (written whole): what the pool says, at once, rather than wait out the
/// sign-in's time for a program gone before it was followed (Astra's
/// review, 2026-11-28, #14; Neon's, #3).
const ENDED: &str = ".ended";

/// Where the pool says a sign-in is given up (cancelled, timed out) before
/// it decides what of it to end and remove: a launcher that hasn't begun
/// the client yet looks for it after saying who it is, and never begins
/// it then (Astra's second review, 2026-11-28, #29: a launcher not yet
/// followed had its directory removed under it, and began the client
/// anyway).
const CANCELLED: &str = ".cancelled";

/// Who follows a sign-in from now, of two copies of the pool as one hands
/// over to the other: made by whichever takes it first, never by both
/// ([`take`]), one for each hand-over (its own name).
const TAKEN: &str = ".taken-";

/// Sign-in `dir` taken to follow by this copy of the pool, as it's handed
/// over from the copy before in hand-over `id`: whether it was (none had);
/// the other copy, which made it first, follows it otherwise. What decides
/// which of two copies follows a sign-in across an upgrade, never both, and
/// never neither: one the new copy didn't take (a copy from before that
/// ignores them) is ended by the one that handed it over (Astra's second
/// review, 2026-11-28, #31).
pub fn take(dir: &Path, id: &str) -> bool {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(dir.join(format!("{TAKEN}{id}"))).is_ok()
}

/// How long a sign-in's program, asked to end (cancelled, timed out), is
/// waited for.
pub const ENDING: Duration = Duration::from_secs(5);

/// How long a program that nothing can be read of (neither its command
/// nor its environment: [`launched_for`]) is looked at again before it's
/// said that it can't be told whose it is. Becoming another program takes
/// under a millisecond, and ending not much more: this is for a computer
/// with everything else to do.
const BETWEEN: Duration = Duration::from_secs(2);

/// What a separate sign-in's launcher runs: the client, its arguments, and
/// what's the pool's own of the environment (its proxy's address, its
/// authority's certificates), which agy is never given. The rest of the
/// environment is the launcher's own, as Terminal gives it: the person's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spec {
    pub provider: Provider,
    pub program: String,
    pub args: Vec<String>,
    /// Values that are the pool's, not the person's.
    #[serde(default)]
    pub pools: Vec<String>,
    /// Antigravity's: the person's own `PERSON` as the pool has them (the
    /// session's; Terminal's own has its own `BROWSER`), given back to the
    /// browser by the opener (`import::OPENER_ENV`). Nothing secret.
    #[serde(default)]
    pub person: Vec<(String, Option<String>)>,
}

/// The program a separate sign-in runs in Terminal, as the person sees it
/// there.
pub fn program(p: Provider) -> &'static str {
    match p {
        Provider::Claude => "claude",
        Provider::Codex => "codex",
        Provider::Antigravity => "agy",
    }
}

/// What `p`'s sign-in runs (`agy`: where the person has it, found before
/// its home changes), what of the environment is the pool's own on this
/// computer (its proxy, `proxy_port`, and its certificates), and,
/// Antigravity's, the person's own `PERSON`, as `pools_env` (the pool's
/// environment, the session's) has them: one that isn't text can't go back
/// whole, and isn't changed to be, so the sign-in isn't begun. (Claude
/// Code's and Codex's never ask for them: Astra's review, 2026-11-28, they
/// had come to fail on a `BROWSER` that isn't text, which neither uses.)
pub fn spec(p: Provider, agy: Option<&Path>, proxy_port: u16, pools_env: &dyn Fn(&str) -> Option<OsString>) -> Result<Spec, String> {
    let _work = crate::ownership::admit(p)?;
    let (program, args): (String, Vec<String>) = match p {
        Provider::Claude => ("claude".into(), vec!["auth".into(), "login".into()]),
        Provider::Codex => ("codex".into(), vec!["-c".into(), "cli_auth_credentials_store=\"file\"".into(), "login".into()]),
        Provider::Antigravity => (agy.and_then(Path::to_str).ok_or("Antigravity’s agy isn’t installed here.")?.to_owned(), Vec::new()),
    };
    let person = match p {
        Provider::Antigravity => import::PERSON
            .iter()
            .map(|&k| match pools_env(k) {
                None => Ok((k.to_owned(), None)),
                Some(v) => v.into_string().map(|v| (k.to_owned(), Some(v))).map_err(|_| format!("Your {k} isn’t text, so a sign-in couldn’t give it back to your browser.")),
            })
            .collect::<Result<_, _>>()?,
        Provider::Claude | Provider::Codex => Vec::new(),
    };
    let config = olo_xdg::config_dir();
    let mut pools = vec![crate::intercept::url(proxy_port)];
    pools.extend(["pool-ca.pem", "pool-agy-ca.pem", "pool-ca-bundle.pem"].map(|f| config.join(f).display().to_string()));
    Ok(Spec { provider: p, program, args, pools, person })
}

/// What a separate Antigravity sign-in is never given of the environment:
/// the keyring's (`GNOME_KEYRING_CONTROL`), and every way agy signs in
/// without one: an API key, or Application Default Credentials
/// (`AGY_ADC_AUTH`, and the file `GOOGLE_APPLICATION_CREDENTIALS` names).
const AGY_NEVER: &[&str] = &["GNOME_KEYRING_CONTROL", "GEMINI_API_KEY", "GOOGLE_API_KEY", "AGY_ADC_AUTH", "GOOGLE_APPLICATION_CREDENTIALS"];

/// What it isn't given where it's the pool's own ("Antigravity uses the
/// pool" gives agy `HTTPS_PROXY`, `AGY_CA_CERT` and the rest), and is
/// where it's the person's: a company's proxy and certificates, without
/// which agy, and the browser its page opens in, can't reach Google
/// (Astra's review, 2026-11-28: every one was taken away).
const AGY_UNLESS_THEIRS: &[&str] = &["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY", "https_proxy", "http_proxy", "all_proxy", "SSL_CERT_FILE", "AGY_CA_CERT", "NODE_EXTRA_CA_CERTS"];

/// Whether `value` (of a proxy's or a certificate's variable) is the
/// pool's own: one of `pools` ([`Spec::pools`]), or an authority's
/// certificate of a pool of Olo's under Olo's settings anywhere (a moved
/// home's old path's).
fn pools_own(value: &str, pools: &[String]) -> bool {
    let v = value.trim();
    pools.iter().any(|p| p.trim_end_matches('/') == v.trim_end_matches('/')) || ["/olo/pool-ca.pem", "/olo/pool-ca-bundle.pem", "/olo/pool-agy-ca.pem"].iter().any(|f| v.ends_with(f))
}

/// What the launcher changes of its own environment (`own`, as Terminal
/// gives it: the person's) for `spec`'s sign-in kept in `dir`: each name
/// set, or taken away (None). Claude Code and Codex are told where to keep
/// it, and open their pages as the person does. Antigravity has no setting
/// for where it keeps its sign-in, so it's given a home of its own (and
/// XDG directories: agy keeps its plugins' secrets in the config one), a
/// session bus that isn't there ([`import::no_bus_address`]), so no
/// keyring is found, none of `AGY_NEVER` nor the pool's own of
/// `AGY_UNLESS_THEIRS` (the person's own kept), and, first on its PATH and
/// as its `BROWSER`, the `xdg-open` it opens its sign-in page with, Token
/// Pool ([`import::prepare_sign_in`]), which opens it with the person's own
/// `PERSON` ([`Spec::person`], in [`import::OPENER_ENV`]; their own proxy
/// and certificates the browser has from agy, as it's given them). Its
/// PATH is the opener's, then the person's. The display's
/// (`WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR`) it keeps.
pub fn environment(spec: &Spec, dir: &Path, own: &dyn Fn(&str) -> Option<OsString>) -> Result<Vec<(String, Option<String>)>, String> {
    let d = dir.to_str().ok_or_else(|| format!("{} isn’t text.", dir.display()))?;
    Ok(match spec.provider {
        Provider::Claude => vec![("CLAUDE_CONFIG_DIR".into(), Some(d.into()))],
        Provider::Codex => vec![("CODEX_HOME".into(), Some(d.into()))],
        Provider::Antigravity => {
            let bin = format!("{d}/{}", import::OPENER_DIR);
            if bin.contains(':') {
                return Err(format!("{bin} can’t go on a PATH."));
            }
            let theirs: Map<String, Value> = spec.person.iter().map(|(k, v)| (k.clone(), v.clone().map_or(Value::Null, Value::String))).collect();
            let path = theirs.get("PATH").and_then(Value::as_str).filter(|p| !p.is_empty()).unwrap_or("/usr/local/bin:/usr/bin:/bin").to_owned();
            let mut out: Vec<(String, Option<String>)> = AGY_NEVER.iter().map(|k| ((*k).to_owned(), None)).collect();
            // (The pool's own values are text; one that isn't is the
            // person's, kept byte for byte: Astra's review, #35.)
            for &k in AGY_UNLESS_THEIRS {
                if own(k).is_some_and(|v| v.to_str().is_some_and(|v| pools_own(v, &spec.pools))) {
                    out.push((k.to_owned(), None));
                }
            }
            out.extend([
                ("HOME".into(), Some(d.into())),
                ("XDG_CONFIG_HOME".into(), Some(format!("{d}/.config"))),
                ("XDG_DATA_HOME".into(), Some(format!("{d}/.local/share"))),
                ("XDG_CACHE_HOME".into(), Some(format!("{d}/.cache"))),
                ("XDG_STATE_HOME".into(), Some(format!("{d}/.local/state"))),
                ("DBUS_SESSION_BUS_ADDRESS".into(), Some(import::no_bus_address(dir))),
                ("PATH".into(), Some(format!("{bin}:{path}"))),
                ("BROWSER".into(), Some(format!("{bin}/xdg-open"))),
                (import::OPENER_ENV.into(), Some(Value::Object(theirs).to_string())),
            ]);
            out
        }
    })
}

/// The sign-in's directory, as the launcher is given it, if it's one Token
/// Pool made: absolute, named as it names them, a folder (not a link)
/// this user owns that no one else may enter.
fn private(dir: &Path) -> Result<&Path, String> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let named = dir.is_absolute() && dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with(import::SEPARATE_PREFIX));
    let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // SAFETY: geteuid has no preconditions.
    let mine = meta.uid() == unsafe { libc::geteuid() };
    if !named || !meta.is_dir() || !mine || meta.permissions().mode() & 0o077 != 0 {
        return Err(format!("{} isn’t a sign-in Token Pool began.", dir.display()));
    }
    Ok(dir)
}

/// What `dir`'s `name` holds, no more than `most` bytes of it: read as a
/// separate sign-in's files are (beneath `dir`, through no link, a plain
/// file opened without waiting).
fn small(dir: &Path, name: &str, most: usize) -> Option<Vec<u8>> {
    import::read_beneath(dir, &dir.join(name), most)
}

/// Token Pool's program as `olo-pool-sign-in DIR`, in Terminal: the
/// sign-in prepared in DIR run as its spec says, its environment changed as
/// [`environment`] says, this program become the client (executed in its
/// place: its pid, its end, its exit status are the client's; a request to
/// end, the pool's Cancel or Terminal's window closed, reaches it as it
/// would the client, at any moment, Astra's review, 2026-11-28, #13). 127
/// where it couldn't be begun, said in Terminal and, for the pool, in the
/// sign-in's directory ([`ENDED`]).
pub fn run(args: &[OsString]) -> i32 {
    crate::ownership::start();
    let Some(dir) = args.first().map(PathBuf::from) else {
        eprintln!("Token Pool: {LAUNCHER} runs a sign-in Token Pool began.");
        return 2;
    };
    let e = launch(&dir);
    eprintln!("Token Pool: {e}");
    // (Said where the pool waits, in a directory of its own alone, and
    // never made again where it's gone.)
    if private(&dir).is_ok() {
        let _ = mark(&dir, ENDED, e.as_bytes());
    }
    127
}

/// `name` written whole (renamed into place) in the sign-in's directory
/// `dir`, which is never made for it: gone (removed as its sign-in was
/// given up), nothing is written, and the error says so (Astra's second
/// review, 2026-11-28, #29: a launcher's marker made the directory again,
/// with the process's own mode, and the client began in it).
fn mark(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&tmp)?;
    if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    drop(f);
    std::fs::rename(&tmp, dir.join(name)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// The client's command for the sign-in prepared in `dir` (its spec), in
/// the environment `own` (the launcher's, as Terminal gives it) changed as
/// [`environment`] says: nothing else of it, and nothing of this process's.
pub fn command(dir: &Path, own: &[(OsString, OsString)]) -> Result<(String, std::process::Command), String> {
    let dir = private(dir)?;
    let spec: Spec = small(dir, SPEC, 64 << 10).and_then(|b| serde_json::from_slice(&b).ok()).ok_or_else(|| format!("{} isn’t a sign-in Token Pool began.", dir.display()))?;
    let _work = crate::ownership::admit(spec.provider)?;
    let changes = environment(&spec, dir, &|k| own.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()))?;
    let mut cmd = std::process::Command::new(&spec.program);
    cmd.args(&spec.args).env_clear().envs(own.iter().map(|(k, v)| (k, v)));
    for (k, v) in &changes {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    Ok((spec.program, cmd))
}

/// The client begun in this program's place: why it couldn't be, if it
/// couldn't (it never returns where it could).
fn launch(dir: &Path) -> String {
    use std::os::unix::process::CommandExt as _;
    // (A launcher a build that served Antigravity left behind: it says the
    // pool doesn't serve it any more, and begins nothing.)
    if let Some(spec) = private(dir).ok().and_then(|d| small(d, SPEC, 64 << 10)).and_then(|b| serde_json::from_slice::<Spec>(&b).ok())
        && !spec.provider.is_served()
    {
        return format!("The Token Pool doesn’t serve {} any more: {} uses its own sign-in again.", spec.provider.client(), spec.provider.client());
    }
    let (program, mut cmd) = match command(dir, &std::env::vars_os().collect::<Vec<_>>()) {
        Ok(c) => c,
        Err(e) => return e,
    };
    // Who it is, for the pool to follow: written whole, before the client
    // begins, in the client's own pid (this program's, which it becomes).
    let me = std::process::id() as i32;
    let Some(started) = crate::drain::started(me) else { return "Couldn’t read when this program started.".to_owned() };
    if let Err(e) = mark(dir, LAUNCHED, format!("{me} {started}\n").as_bytes()) {
        return format!("Couldn’t tell Token Pool this sign-in began: {e}");
    }
    // (Given up as it was said: never begun. Looked for after saying who it
    // is, as the pool says it gave up before looking who began: one of the
    // two always sees the other; #29.)
    if !still_to_begin(dir) {
        return "The sign-in was cancelled.".to_owned();
    }
    let e = cmd.exec();
    format!("Couldn’t start {program}: {e}")
}

/// Whether the sign-in in `dir` is still to begin: not given up, and
/// neither what it was given (its spec) gone nor its directory no longer
/// the pool's. One removed as it was given up loses its spec first
/// (`import::discard_beneath`): never begun in, its `.cancelled` gone with
/// the directory before it was looked for (Neon's third review,
/// 2026-11-29, #8).
fn still_to_begin(dir: &Path) -> bool {
    !dir.join(CANCELLED).exists() && dir.join(SPEC).exists() && private(dir).is_ok()
}

/// Asked to stop waiting for a sign-in (Cancel, or another begun): said at
/// once to the wait, which polls it (an eventfd), whatever it waits on.
pub struct Cancel {
    cancelled: AtomicBool,
    /// Handed to the next copy of the pool (an upgrade): stopped here,
    /// its program left running and its directory kept, for that copy.
    handed: AtomicBool,
    /// Its program couldn't be ended as the wait ended: its directory is
    /// kept, never removed under it (`left_running`).
    running: AtomicBool,
    wake: Option<OwnedFd>,
}

impl Default for Cancel {
    fn default() -> Cancel {
        // SAFETY: eventfd with valid flags; the descriptor owned once.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        // SAFETY: as above.
        Cancel { cancelled: AtomicBool::new(false), handed: AtomicBool::new(false), running: AtomicBool::new(false), wake: (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) }) }
    }
}

impl Cancel {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(fd) = &self.wake {
            let one: u64 = 1;
            // SAFETY: an 8-byte write of our own to our eventfd.
            unsafe { libc::write(fd.as_raw_fd(), (&one as *const u64).cast(), 8) };
        }
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Whether a wait can be woken by it at once (its eventfd was made):
    /// one that can't is never begun (`Watch::wait` would have nothing to
    /// wake it but the clock; Astra's second review, 2026-11-28, #44).
    pub fn wakes(&self) -> bool {
        self.wake.is_some()
    }

    /// What becomes readable as it is cancelled, for a wait of another
    /// kind to poll beside what it waits on (`websignin`).
    pub(crate) fn wake_fd(&self) -> Option<std::os::fd::RawFd> {
        self.wake.as_ref().map(|fd| fd.as_raw_fd())
    }

    /// The wait handed to the next copy of the pool: stopped here as
    /// [`Cancel::cancel`] stops it, but its program goes on in Terminal
    /// and its directory is kept, for that copy to follow (`wait` there).
    pub fn hand_over(&self) {
        self.handed.store(true, Ordering::SeqCst);
        self.cancel();
    }

    pub fn handed(&self) -> bool {
        self.handed.load(Ordering::SeqCst)
    }

    /// The wait ended with its program still running (it couldn't be
    /// ended): its directory is left as it is (Astra's review, #13: what
    /// it wrote after would land in one removed).
    pub fn left_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

/// A sign-in's directory and the folders down to its sign-in's file,
/// watched (inotify) for what's written there.
struct Watched {
    fd: OwnedFd,
    /// Each folder watched, by its watch.
    folders: Vec<(i32, PathBuf)>,
}

impl Watched {
    fn new() -> Option<Watched> {
        // SAFETY: inotify_init1 with valid flags; the descriptor owned once.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        // SAFETY: as above.
        (fd >= 0).then(|| Watched { fd: unsafe { OwnedFd::from_raw_fd(fd) }, folders: Vec::new() })
    }

    /// Each of `folders` (the sign-in's directory, then those down to its
    /// file's) there now watched (again: one made since, or put back; a
    /// folder watched already keeps its watch). The directory itself must
    /// be (gone, or past the system's limit of watches, the sign-in can't
    /// be followed: said, never slept on till it times out; Astra's review,
    /// 2026-11-28, #16); one below not made yet is watched once it is,
    /// from the one above.
    fn arm(&mut self, folders: &[PathBuf]) -> Result<(), String> {
        use std::os::unix::ffi::OsStrExt as _;
        let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_ONLYDIR | libc::IN_DONT_FOLLOW;
        for (i, f) in folders.iter().enumerate() {
            let c = std::ffi::CString::new(f.as_os_str().as_bytes()).map_err(|_| format!("{} can’t be watched.", f.display()))?;
            // SAFETY: our inotify descriptor and a NUL-terminated path.
            let wd = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), c.as_ptr(), mask) };
            if wd >= 0 {
                if !self.folders.iter().any(|(w, _)| *w == wd) {
                    self.folders.push((wd, f.clone()));
                }
                continue;
            }
            let e = std::io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::ENOENT | libc::ENOTDIR) if i > 0 => break,
                Some(libc::ENOENT | libc::ENOTDIR) => return Err("The sign-in’s folder is gone: sign in again.".to_owned()),
                Some(libc::ENOSPC) => return Err("Token Pool couldn’t follow the sign-in: the system’s limit of watched folders is reached (fs.inotify.max_user_watches).".to_owned()),
                _ => return Err(format!("Token Pool couldn’t follow the sign-in: {e}")),
            }
        }
        Ok(())
    }

    /// What happened since last asked, as much as one turn reads (a few
    /// buffers: a directory busy without end can't hold the wait from its
    /// Cancel and its time, Astra's review, #18; what's left is read the
    /// next turn), folded into what the wait does with it.
    fn events(&mut self, dir: &Path, file_dir: &Path, file: &str) -> Seen {
        let mut seen = Seen::default();
        let mut buf = [0u8; 4096];
        let hdr = std::mem::size_of::<libc::inotify_event>();
        for _ in 0..4 {
            // SAFETY: a read into our buffer from our own non-blocking descriptor.
            let n = unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            let mut off = 0usize;
            while off + hdr <= n as usize {
                // SAFETY: the kernel wrote an inotify_event there.
                let ev = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off).cast::<libc::inotify_event>()) };
                let start = off + hdr;
                let end = (start + ev.len as usize).min(n as usize);
                let raw = &buf[start..end];
                let name = &raw[..raw.iter().position(|&b| b == 0).unwrap_or(raw.len())];
                let folder = self.folders.iter().find(|(w, _)| *w == ev.wd).map(|(_, f)| f.as_path());
                let m = ev.mask;
                seen.lost |= m & libc::IN_Q_OVERFLOW != 0;
                seen.rearm |= m & (libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0 || (m & libc::IN_ISDIR != 0 && m & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0);
                if folder == Some(dir) && (name == LAUNCHED.as_bytes() || name == ENDED.as_bytes()) && m & (libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO) != 0 {
                    seen.launcher = true;
                }
                // (Written whole: closed after writing, or renamed into
                // place. One made, or half written, is still being written.)
                if folder == Some(file_dir) && name == file.as_bytes() && m & (libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO) != 0 {
                    seen.whole = true;
                }
                if m & libc::IN_IGNORED != 0 {
                    self.folders.retain(|(w, _)| *w != ev.wd);
                }
                off = start + ev.len as usize;
            }
        }
        seen
    }
}

/// What a turn of the wait saw ([`Watched::events`]).
#[derive(Default)]
struct Seen {
    /// A folder watched went, or one was made below: watched again.
    rearm: bool,
    /// The launcher said who it is, or why the client couldn't begin.
    launcher: bool,
    /// The sign-in's file written whole.
    whole: bool,
    /// Events were lost (the queue overflowed).
    lost: bool,
}

/// A sign-in's program, as what it said ([`LAUNCHED`], [`ENDED`]) and its
/// life have it.
enum Launched {
    /// Not begun yet: nothing said of it.
    NotYet,
    /// Running: a pidfd for it, the one that said so, launched for this
    /// sign-in.
    Running(OwnedFd),
    /// Ended, or never began (why, where it said): the wait ends at once,
    /// with what it wrote whole, if it did (Astra's review, #14: one gone
    /// before it was looked for read as one not yet begun, and the wait sat
    /// out its twenty minutes).
    Ended(Option<String>),
    /// Said to run as a process that can't be followed (its pidfd refused)
    /// or that isn't the sign-in's as far as can be told: never taken for
    /// ended, nor signalled, and its directory kept (Astra's second review,
    /// 2026-11-28, #29 and #36).
    Unsure,
}

/// The program that launched a sign-in in `dir`, as it said: running (a
/// pidfd for it, if it's still the one that said so), ended or never
/// begun, or not begun yet.
fn launcher(dir: &Path) -> Launched {
    if let Some(why) = small(dir, ENDED, 4096) {
        return Launched::Ended(Some(String::from_utf8_lossy(&why).trim().to_owned()).filter(|w| !w.is_empty()));
    }
    let Some(said) = small(dir, LAUNCHED, 64) else { return Launched::NotYet };
    let said = std::str::from_utf8(&said).ok().and_then(|s| {
        let (pid, start) = s.trim().split_once(' ')?;
        Some((pid.parse::<i32>().ok()?, start.parse::<u64>().ok()?))
    });
    let Some((pid, start)) = said.filter(|(pid, _)| *pid > 0) else { return Launched::Ended(None) };
    if crate::drain::started(pid) != Some(start) {
        return Launched::Ended(None);
    }
    // SAFETY: pidfd_open on a pid; the descriptor owned once.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as RawFd;
    if fd < 0 {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Launched::Ended(None),
            _ => Launched::Unsure,
        };
    }
    // SAFETY: as above.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // (Still it, once its pidfd is open: not another given its pid since;
    // and one launched for this sign-in, never another program that
    // happens to be as said, Astra's review, #15: one that isn't, as far
    // as can be told, is left alone, its directory kept.)
    if crate::drain::started(pid) != Some(start) {
        return Launched::Ended(None);
    }
    let until = Instant::now() + BETWEEN;
    loop {
        let told = launched_for(pid, dir);
        if told == Some(true) {
            return Launched::Running(fd);
        }
        // (Ended already, a zombie its Terminal hasn't reaped, or gone as it
        // was looked at: its command and environment read empty then.
        // Ended, never "can't tell"; Neon's third review, 2026-11-29, #8:
        // a client that wrote its sign-in and quit at once was given up.)
        if ready(&fd, Duration::ZERO) || crate::drain::started(pid) != Some(start) {
            return Launched::Ended(None);
        }
        // (Nothing to read of it: the launcher in the middle of becoming
        // the client, which is every sign-in's first moment, or a program
        // ending, its memory gone before it's said to have ended. Read
        // once, either was "can't tell", the sign-in given up and its
        // directory kept: the release's suite, 2026-12-02, and one look in
        // four at a program that does nothing but become itself. Its end
        // waited for a moment, and looked at again.)
        if told == Some(false) || Instant::now() >= until {
            return Launched::Unsure;
        }
        if ready(&fd, Duration::from_millis(2)) {
            return Launched::Ended(None);
        }
    }
}

/// Whether process `pid` was launched for the sign-in in `dir`: the
/// launcher given it (its argument), or the client it became (its
/// environment names it: `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, agy's `HOME`).
/// None: nothing can be read of it now, neither a command that is the
/// launcher's nor an environment (empty, or refused: a program between the
/// one it was and the one it becomes has neither for that moment, and one
/// ending has lost both before it is said to have ended), or an environment
/// its program is still taking in ([`whose`]), which says nothing of whose
/// it is.
fn launched_for(pid: i32, dir: &Path) -> Option<bool> {
    use std::{io::Read as _, os::unix::ffi::OsStrExt as _};
    let d = dir.as_os_str().as_bytes();
    // (Each read whole, in one asking: the kernel answers one from one
    // memory. Read in pieces, a program that became another between two of
    // them gave the first words of its environment and no more, which
    // named no directory: "another program's", twice in two hundred looks
    // at one that only becomes itself.)
    let read = |what: &str, most: usize| {
        let mut b = vec![0u8; most];
        let n = std::fs::File::open(format!("/proc/{pid}/{what}")).and_then(|mut f| f.read(&mut b)).unwrap_or(0);
        b.truncate(n);
        b
    };
    // (The launcher itself, as it runs: `olo-pool-sign-in DIR`, nothing
    // else; never Terminal, whose own command names the directory as one
    // of its arguments too: Astra's second review, #36.)
    let cmdline = read("cmdline", 64 << 10);
    let args: Vec<&[u8]> = cmdline.split(|&b| b == 0).filter(|a| !a.is_empty()).collect();
    if args.len() == 2 && args[0].rsplit(|&b| b == b'/').next() == Some(LAUNCHER.as_bytes()) && args[1] == d {
        return Some(true);
    }
    whose(&read("environ", 1 << 20), d)
}

/// What a process's environment as read (`environ`, its entries each ended
/// by a NUL) says of whose it is, for the sign-in in directory `d`: the
/// sign-in's where an entry is `CLAUDE_CONFIG_DIR=`, `CODEX_HOME=` or
/// `HOME=` followed by `d`, whole; nothing yet where it is empty or an entry
/// has no `=`; else another program's. (Bash puts a NUL where each
/// variable's `=` is while it takes the variable in as it starts, and the
/// `=` back after. Read then, the sign-in's own entry was two strings and
/// its program "another's": the sign-in given up, its directory kept, in 2
/// to 25 of 320 runs of the test below, 16 at once.)
fn whose(environ: &[u8], d: &[u8]) -> Option<bool> {
    let entries = || environ.split(|&b| b == 0).filter(|kv| !kv.is_empty());
    if entries().any(|kv| ["CLAUDE_CONFIG_DIR=", "CODEX_HOME=", "HOME="].iter().any(|k| kv.strip_prefix(k.as_bytes()) == Some(d))) {
        return Some(true);
    }
    if environ.is_empty() || entries().any(|kv| !kv.contains(&b'=')) {
        return None;
    }
    Some(false)
}

/// Whether `fd` is ready to read now, or within `wait`.
fn ready(fd: &OwnedFd, wait: Duration) -> bool {
    let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: poll on one descriptor we own.
    unsafe { libc::poll(&mut p, 1, wait.as_millis().min(i32::MAX as u128) as i32) > 0 }
}

/// The sign-in's program asked to end (SIGTERM), and made to (SIGKILL)
/// where it hasn't a moment later ([`ENDING`]): whether it has (or wasn't
/// running). Seen to end, never taken for it: a sign-in given up on writes
/// nothing after its directory has gone, and one that can't be ended keeps
/// its directory (Astra's review, 2026-11-28, #13).
fn end(launched: &Launched) -> bool {
    let fd = match launched {
        Launched::Running(fd) => fd,
        // (Which program it is, or whether one began, can't be told: never
        // taken for ended, its directory kept.)
        Launched::Unsure => return false,
        Launched::NotYet | Launched::Ended(_) => return true,
    };
    for (signal, within) in [(libc::SIGTERM, ENDING), (libc::SIGKILL, Duration::from_secs(2))] {
        // SAFETY: pidfd_send_signal on our own pidfd, no siginfo.
        let sent = unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), signal, std::ptr::null::<libc::siginfo_t>(), 0) };
        if sent < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return true;
        }
        if ready(fd, within) {
            return true;
        }
    }
    tracing::warn!("pool: a separate sign-in’s program couldn’t be ended: its directory is kept");
    false
}

/// A separate sign-in's directory watched ([`Watched`]), and its program
/// as it said, from before Terminal starts it ([`Watch::new`]): all it
/// writes is seen, and where it can't be watched, Terminal isn't opened
/// for it (Astra's review, 2026-11-28, #16).
pub struct Watch {
    p: Provider,
    dir: PathBuf,
    file_dir: PathBuf,
    file: &'static str,
    folders: Vec<PathBuf>,
    watched: Watched,
    launched: Launched,
    #[cfg(test)]
    checked: Option<std::sync::mpsc::Sender<()>>,
}

impl Watch {
    /// `p`'s sign-in in `dir` watched: the directory and the folders down
    /// to its file's (those not made yet as they are), and its program as
    /// it said so far.
    pub fn new(p: Provider, dir: &Path) -> Result<Watch, String> {
        let (file_dir, file) = import::sign_in_file(p, dir);
        let mut folders = vec![dir.to_path_buf()];
        if let Ok(rest) = file_dir.strip_prefix(dir) {
            let mut at = dir.to_path_buf();
            for part in rest.components() {
                at.push(part);
                folders.push(at.clone());
            }
        }
        // (Never looked for every two seconds instead: nothing runs while
        // nothing changes. Astra's review, #18.)
        let mut watched = Watched::new().ok_or_else(|| format!("Token Pool couldn’t follow the sign-in: {}", std::io::Error::last_os_error()))?;
        watched.arm(&folders)?;
        let launched = launcher(dir);
        Ok(Watch {
            p,
            dir: dir.to_path_buf(),
            file_dir,
            file,
            folders,
            watched,
            launched,
            #[cfg(test)]
            checked: None,
        })
    }

    /// The sign-in waited for, until `until`: what it read, why it never
    /// will be (a file there that can't be, or one written whole that isn't
    /// a sign-in), that its program ended in Terminal without one (or never
    /// began, and why), or that it timed out; None once cancelled. Its
    /// program is ended where the wait ends without its sign-in (cancelled,
    /// timed out): where it can't be, `Cancel::left_running`. A sign-in's
    /// file is taken as it is (a sign-in, or not one) only once written
    /// whole, or its program has ended (Astra's review, #17: one made, and
    /// written later on the same descriptor, was read as it was made).
    pub fn wait(mut self, cancel: &Cancel, until: Instant) -> Option<Result<Found, String>> {
        let (p, dir) = (self.p, self.dir.clone());
        // (Its program ended: what it wrote, whole, if it did; else that it
        // ended, or why it never began.)
        let last = |why: Option<String>| {
            let why = why.or_else(|| match launcher(&dir) {
                Launched::Ended(why) => why,
                _ => None,
            });
            match import::read_separate(p, &dir) {
                Ok(found) => Ok(found),
                Err(e) if e.absent() => Err(why.unwrap_or_else(|| format!("{} ended in Terminal before it was signed in.", program(p)))),
                Err(e) => Err(e.text()),
            }
        };
        // Given up (cancelled, timed out, a file that never will be read):
        // said in its directory first, so a launcher that hasn't begun the
        // client yet never does (`CANCELLED`), then what it began ended; or,
        // where that can't be, its directory kept (`left_running`).
        let given_up = |launched: &mut Launched| {
            let _ = mark(&dir, CANCELLED, b"");
            if matches!(launched, Launched::NotYet) {
                *launched = launcher(&dir);
            }
            if !end(launched) {
                cancel.running.store(true, Ordering::SeqCst);
            }
        };
        // (No eventfd to be woken by: never followed by looking every so
        // often instead; Astra's second review, #44.)
        if cancel.wake.is_none() {
            given_up(&mut self.launched);
            return Some(Err(format!("Token Pool couldn’t follow the {} sign-in.", program(p))));
        }
        // What's there already: a sign-in (taken); one that will never be
        // read (not a plain file, a link on its way: said at once, its
        // program ended, Astra's second review, #35); one there that isn't
        // whole, or isn't one, looked at again once it's written whole, or
        // its program ends.
        match import::read_separate(p, &dir) {
            Ok(found) => return Some(Ok(found)),
            Err(e @ import::Unread::File(_)) => {
                given_up(&mut self.launched);
                return Some(Err(e.text()));
            }
            Err(_) => {}
        }
        loop {
            if let Launched::Ended(why) = &self.launched {
                return Some(last(why.clone()));
            }
            // (Said to run as a program that can't be told for the
            // sign-in's: never signalled, its directory kept, and said at
            // once; Astra's second review, #36.)
            if matches!(self.launched, Launched::Unsure) {
                cancel.running.store(true, Ordering::SeqCst);
                return Some(Err(format!("Token Pool couldn’t tell which program the {} sign-in runs as, so it was left as it is.", program(p))));
            }
            if cancel.cancelled() {
                if !cancel.handed() {
                    given_up(&mut self.launched);
                }
                return None;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                given_up(&mut self.launched);
                // (What's there as its time ends, said as it is: a sign-in
                // taken, one that isn't one said so; #35.)
                return Some(match import::read_separate(p, &dir) {
                    Ok(found) => Ok(found),
                    Err(e) if !e.absent() => Err(e.text()),
                    Err(_) => Err(format!("The {} sign-in timed out.", program(p))),
                });
            }
            let mut fds = vec![libc::pollfd { fd: self.watched.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
            fds.extend(cancel.wake.as_ref().map(|w| libc::pollfd { fd: w.as_raw_fd(), events: libc::POLLIN, revents: 0 }));
            let at_launcher = fds.len();
            if let Launched::Running(l) = &self.launched {
                fds.push(libc::pollfd { fd: l.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            }
            // SAFETY: poll on descriptors we own, for as long as is left.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, left.as_millis().clamp(1, i32::MAX as u128) as i32) };
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                // (Never tried again every second for the rest of its time:
                // said, and ended; #44.)
                given_up(&mut self.launched);
                return Some(Err(format!("Token Pool couldn’t follow the {} sign-in: {e}", program(p))));
            }
            if fds[0].revents & libc::POLLIN != 0 {
                let seen = self.watched.events(&dir, &self.file_dir, self.file);
                if (seen.rearm || seen.lost)
                    && let Err(e) = self.watched.arm(&self.folders)
                {
                    given_up(&mut self.launched);
                    return Some(Err(e));
                }
                if (seen.launcher || seen.lost) && matches!(self.launched, Launched::NotYet | Launched::Unsure) {
                    self.launched = launcher(&dir);
                }
                if seen.whole {
                    match import::read_separate(p, &dir) {
                        Ok(found) => return Some(Ok(found)),
                        Err(e) if e.absent() => {}
                        // (Written whole and not a sign-in: its program,
                        // still in Terminal, ended before its directory
                        // goes; Neon's second review, 2026-11-28, #8.)
                        Err(e) => {
                            given_up(&mut self.launched);
                            return Some(Err(e.text()));
                        }
                    }
                } else if seen.rearm || seen.lost {
                    // (What may have been missed meanwhile: a sign-in there
                    // whole now is taken; one that never will be is said,
                    // #35; nothing else is said of one.)
                    match import::read_separate(p, &dir) {
                        Ok(found) => return Some(Ok(found)),
                        Err(e @ import::Unread::File(_)) => {
                            given_up(&mut self.launched);
                            return Some(Err(e.text()));
                        }
                        Err(_) => {}
                    }
                }
                #[cfg(test)]
                if let Some(checked) = self.checked.take() {
                    let _ = checked.send(());
                }
            }
            // Its program ended: what it wrote, if it did, else that it ended.
            if fds.get(at_launcher).is_some_and(|f| f.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0) {
                return Some(last(None));
            }
            if let Some(w) = &cancel.wake
                && fds[1].revents & libc::POLLIN != 0
            {
                let mut n = 0u64;
                // SAFETY: an 8-byte read from our own non-blocking eventfd.
                unsafe { libc::read(w.as_raw_fd(), (&mut n as *mut u64).cast(), 8) };
            }
        }
    }
}

/// `p`'s separate sign-in in `dir` watched ([`Watch::new`]) and waited for
/// ([`Watch::wait`]): where it can't be watched (its directory gone, the
/// system's watches used up), that, its program ended if it's running.
pub fn wait(p: Provider, dir: &Path, cancel: &Cancel, until: Instant) -> Option<Result<Found, String>> {
    match Watch::new(p, dir) {
        Ok(w) => w.wait(cancel, until),
        Err(e) => {
            let _ = mark(dir, CANCELLED, b"");
            if !end(&launcher(dir)) {
                cancel.running.store(true, Ordering::SeqCst);
            }
            Some(Err(e))
        }
    }
}

/// A separate sign-in `dir` given up by a copy of the pool that no longer
/// follows it (an upgrade, or one of Antigravity's, which the pool doesn't
/// serve any more): said cancelled first, its program ended where it began,
/// and its directory removed — as a cancelled sign-in is. One whose program
/// can't be told apart, or can't be ended, keeps its directory (and is
/// said), never removed under it.
pub fn retire(dir: &Path) -> Result<(), String> {
    let _ = mark(dir, CANCELLED, b"");
    if !end(&launcher(dir)) {
        return Err(format!("{}: a sign-in’s program couldn’t be ended, so its folder is kept", dir.display()));
    }
    import::discard(dir);
    Ok(())
}

/// The provider a separate sign-in in `dir` was begun for, if it was one
/// of Token Pool's and says so.
pub fn sign_in_provider(dir: &Path) -> Option<Provider> {
    private(dir).ok().and_then(|d| small(d, SPEC, 64 << 10)).and_then(|b| serde_json::from_slice::<Spec>(&b).ok()).map(|s| s.provider)
}

#[cfg(test)]
mod tests {
    use std::{io::Write as _, sync::Arc};

    use super::*;

    const HANG_GUARD: Duration = Duration::from_secs(75);
    // The app gives a sign-in twenty minutes. A missed write must reach
    // the hang guard before the deadline can trigger a final read.
    const SIGN_IN_WAIT: Duration = Duration::from_secs(20 * 60);

    /// The test owns this sign-in folder and removes it on return.
    fn private_dir(name: &str) -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::DirBuilderExt as _;
        let s = crate::test_dir::new(&format!("olo-pool-signin-test-{name}-"));
        let dir = s.path().join(format!("{}{name}", import::SEPARATE_PREFIX));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        (s, dir)
    }

    /// A launcher begins its client only in a sign-in still to begin:
    /// never one given up, nor one whose spec is gone (removed first as
    /// it's given up, its `.cancelled` maybe gone already), nor a
    /// directory no longer private (Neon's third review, 2026-11-29, #8).
    #[test]
    fn a_launcher_begins_only_a_sign_in_still_to_begin() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_s, dir) = private_dir("to-begin");
        std::fs::write(dir.join(SPEC), "{}").unwrap();
        assert!(still_to_begin(&dir));
        std::fs::remove_file(dir.join(SPEC)).unwrap();
        assert!(!still_to_begin(&dir), "begun with what it was given gone");
        std::fs::write(dir.join(SPEC), "{}").unwrap();
        std::fs::write(dir.join(CANCELLED), "").unwrap();
        assert!(!still_to_begin(&dir), "begun as it was given up");
        std::fs::remove_file(dir.join(CANCELLED)).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!still_to_begin(&dir), "begun in a directory others may enter");
    }

    /// A client that quit at once, a zombie its Terminal hasn't reaped yet
    /// (its command and environment read empty then), is taken for ended,
    /// what it wrote read: never "can't tell", the sign-in given up with
    /// its directory kept (Neon's third review, 2026-11-29, #8).
    #[test]
    fn a_client_that_quit_at_once_is_ended() {
        let (_s, dir) = private_dir("zombie");
        let mut child = std::process::Command::new("/bin/true").env("CLAUDE_CONFIG_DIR", &dir).spawn().unwrap();
        let pid = child.id() as i32;
        // (Ended, not reaped: a zombie, as Terminal leaves it till it waits.)
        // SAFETY: a siginfo_t is plain data; waitid on this test's own
        // child, leaving it to be reaped below.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT) }, 0);
        let start = crate::drain::started(pid).expect("a zombie's start not read");
        std::fs::write(dir.join(LAUNCHED), format!("{pid} {start}\n")).unwrap();
        let said = launcher(&dir);
        let _ = child.wait();
        assert!(matches!(said, Launched::Ended(None)), "a client that quit at once not taken for ended");
    }

    type Answer = Option<Result<Found, String>>;
    type Reply = std::sync::mpsc::Receiver<Answer>;

    fn background(wait: impl FnOnce() -> Answer + Send + 'static) -> Reply {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(wait());
        });
        rx
    }

    fn waiting(dir: &Path, cancel: &Arc<Cancel>, for_: Duration) -> Reply {
        let watch = Watch::new(Provider::Claude, dir).unwrap();
        let cancel = cancel.clone();
        background(move || watch.wait(&cancel, Instant::now() + for_))
    }

    // Arm the watch first, then queue the whole first batch before the
    // worker starts. It acknowledges the batch only if it keeps waiting.
    fn unfinished<T>(dir: &Path, write: impl FnOnce(&Path) -> T, case: &str) -> (Reply, T) {
        let mut watch = Watch::new(Provider::Claude, dir).unwrap();
        let (tx, checked) = std::sync::mpsc::channel();
        watch.checked = Some(tx);
        let file = write(&dir.join(".credentials.json"));
        let rx = background(move || watch.wait(&Cancel::default(), Instant::now() + SIGN_IN_WAIT));
        checked.recv_timeout(HANG_GUARD).expect(case);
        (rx, file)
    }

    const SIGN_IN: &str = r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-a","refreshToken":"sk-ant-ort01-r","subscriptionType":"max"}}"#;

    /// Closing the file must wake the watcher even if the file is
    /// malformed. Creating it or closing an empty file must leave the
    /// watcher ready for the rest of the sign-in.
    #[test]
    fn a_sign_in_is_read_once_written_whole() {
        let (_s, dir) = private_dir("whole");
        let (rx, mut f) = unfinished(
            &dir,
            |path| {
                let mut f = std::fs::File::create(path).unwrap();
                f.write_all(&SIGN_IN.as_bytes()[..20]).unwrap();
                f
            },
            "the watcher should keep waiting after half a sign-in",
        );
        f.write_all(&SIGN_IN.as_bytes()[20..]).unwrap();
        drop(f);
        let found = rx.recv_timeout(HANG_GUARD).expect("the watcher should read the completed sign-in").unwrap().unwrap();
        assert_eq!(found.credential.access, "sk-ant-oat01-a");

        let (_s, dir) = private_dir("malformed");
        let rx = waiting(&dir, &Arc::new(Cancel::default()), SIGN_IN_WAIT);
        std::fs::write(dir.join(".credentials.json"), "Error: the sign-in failed").unwrap();
        let said = rx.recv_timeout(HANG_GUARD).expect("the watcher should report the closed malformed sign-in").unwrap().unwrap_err();
        assert!(said.ends_with("isn’t a sign-in this version understands."), "{said}");

        let (_s, dir) = private_dir("made-first");
        let (rx, f) = unfinished(
            &dir,
            |path| {
                let mut f = std::fs::File::create(path).unwrap();
                f.write_all(b"{}").unwrap();
                std::fs::write(dir.join("unrelated"), b"x").unwrap();
                f
            },
            "closing an unrelated file should leave the sign-in pending",
        );
        drop(f);
        let said = rx.recv_timeout(HANG_GUARD).expect("the watcher should report the closed JSON file").unwrap().unwrap_err();
        assert!(said.contains("API key"), "{said}");

        let (_s, dir) = private_dir("empty");
        let (rx, ()) = unfinished(&dir, |path| std::fs::write(path, b"").unwrap(), "the watcher should keep waiting after an empty file");
        std::fs::write(dir.join(".credentials.json"), SIGN_IN).unwrap();
        let found = rx.recv_timeout(HANG_GUARD).expect("the watcher should read the sign-in after the empty file").unwrap().unwrap();
        assert_eq!(found.credential.access, "sk-ant-oat01-a");
    }

    /// Its directory gone, or the system out of watches: the wait can't
    /// be had, and says so at once, never sleeping out its time (Astra's
    /// review, #16).
    #[test]
    fn a_sign_in_that_cant_be_watched_says_so() {
        let (_s, dir) = private_dir("gone");
        std::fs::remove_dir(&dir).unwrap();
        let e = Watch::new(Provider::Claude, &dir).err().expect("a gone folder watched");
        assert!(e.contains("gone"), "{e}");
        let rx = background(move || wait(Provider::Claude, &dir, &Cancel::default(), Instant::now() + SIGN_IN_WAIT));
        let said = rx.recv_timeout(HANG_GUARD).expect("the missing sign-in folder should end the wait").unwrap().unwrap_err();
        assert!(said.contains("gone"), "{said}");
    }

    /// The program a sign-in ran in Terminal (as it says who it is: here,
    /// one launched for it, its environment naming its directory) followed:
    /// ended without a sign-in, the wait ends then, saying so, whether it
    /// ended before it was looked for or after (Neon's review, #3: one gone
    /// first was waited for twenty minutes); one that couldn't begin says
    /// why; cancelled, or timed out, it's ended too (asked to: SIGTERM), so
    /// nothing is written after its directory has gone; and another program
    /// that happens to be as said is never taken for it, nor signalled
    /// (Astra's review, #15).
    #[test]
    fn its_program_is_followed_and_ended_with_it() {
        let launched = |dir: &Path| {
            let child = std::process::Command::new("/bin/sleep").arg("120").env("CLAUDE_CONFIG_DIR", dir).spawn().unwrap();
            let pid = child.id() as i32;
            crate::store::write_private(&dir.join(LAUNCHED), format!("{pid} {}\n", crate::drain::started(pid).unwrap()).as_bytes()).unwrap();
            child
        };
        let ended = |rx: Reply| rx.recv_timeout(HANG_GUARD).expect("its program's end wasn't seen").unwrap().unwrap_err();
        // Ended in Terminal (the window closed), as it's followed: said at once.
        let (_s, dir) = private_dir("ended");
        let cancel = Arc::new(Cancel::default());
        let rx = waiting(&dir, &cancel, SIGN_IN_WAIT);
        let mut child = launched(&dir);
        // SAFETY: a signal to the child this test started.
        unsafe { libc::kill(child.id() as i32, libc::SIGKILL) };
        let _ = child.wait();
        assert_eq!(ended(rx), "claude ended in Terminal before it was signed in.");
        // Ended before it was looked for: the same.
        let (_s, dir) = private_dir("ended-first");
        let mut child = launched(&dir);
        // SAFETY: as above.
        unsafe { libc::kill(child.id() as i32, libc::SIGKILL) };
        let _ = child.wait();
        assert_eq!(ended(waiting(&dir, &cancel, SIGN_IN_WAIT)), "claude ended in Terminal before it was signed in.");
        // Never began: why.
        let (_s, dir) = private_dir("never");
        let rx = waiting(&dir, &cancel, SIGN_IN_WAIT);
        crate::store::write_private(&dir.join(ENDED), b"Couldn\xe2\x80\x99t start claude: No such file or directory (os error 2)").unwrap();
        assert_eq!(ended(rx), "Couldn’t start claude: No such file or directory (os error 2)");
        // Cancelled: its program asked to end, the wait over.
        let (_s, dir) = private_dir("cancelled");
        let mut child = launched(&dir);
        let cancel = Arc::new(Cancel::default());
        let rx = waiting(&dir, &cancel, SIGN_IN_WAIT);
        cancel.cancel();
        assert!(rx.recv_timeout(HANG_GUARD).expect("Cancel wasn't seen").is_none());
        let status = child.wait().unwrap();
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(libc::SIGTERM), "its program wasn't ended");
        assert!(!cancel.left_running());
        // Timed out: the same, and said so.
        let (_s, dir) = private_dir("timed-out");
        let mut child = launched(&dir);
        let rx = waiting(&dir, &Arc::new(Cancel::default()), Duration::ZERO);
        assert_eq!(rx.recv_timeout(HANG_GUARD).expect("the expired sign-in should time out").unwrap().unwrap_err(), "The claude sign-in timed out.");
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&child.wait().unwrap()), Some(libc::SIGTERM));
        // Another program as said (not launched for this sign-in): never
        // followed, nor ended by its Cancel, and its directory kept (one
        // that can't be told for the sign-in's is never taken for ended:
        // Astra's second review, #36); said at once.
        let (_s, dir) = private_dir("another");
        let mut other = std::process::Command::new("/bin/sleep").arg("120").spawn().unwrap();
        let pid = other.id() as i32;
        crate::store::write_private(&dir.join(LAUNCHED), format!("{pid} {}\n", crate::drain::started(pid).unwrap()).as_bytes()).unwrap();
        let cancel = Arc::new(Cancel::default());
        assert!(ended(waiting(&dir, &cancel, SIGN_IN_WAIT)).contains("couldn’t tell which program"));
        assert!(cancel.left_running(), "its directory would be removed");
        assert!(other.try_wait().unwrap().is_none(), "another program was signalled");
        // Terminal, whose command names the directory too: never taken for
        // the launcher (#36).
        let (_s, dir) = private_dir("terminal");
        let mut term = std::process::Command::new("/bin/sh").arg("-c").arg("sleep 30").arg(&dir).spawn().unwrap();
        // (Looked at until there is something to read of it: begun a
        // moment ago, it may still be becoming the shell.)
        let whose = std::iter::repeat_with(|| launched_for(term.id() as i32, &dir)).take(2000).flatten().next();
        assert_eq!(whose, Some(false), "a program naming the directory among its arguments taken for the launcher");
        let _ = term.kill();
        let _ = term.wait();
        let _ = other.kill();
        let _ = other.wait();
    }

    /// The launcher becomes the client (it's executed in its place), and
    /// for a moment in between nothing can be read of it, neither command
    /// nor environment; the same of a program ending, before it's said to
    /// have ended. Read once, that was "can't tell which program the
    /// sign-in runs as": the sign-in given up, its directory kept (the
    /// release's suite on a busy computer, 2026-12-02). Here, a program
    /// that does nothing but become itself again (a look in four found
    /// nothing to read of it) is the sign-in's at every look.
    #[test]
    fn a_program_becoming_another_is_still_the_sign_ins() {
        let (_s, dir) = private_dir("becoming");
        let again = r#"exec /bin/sh -c "$0" "$0""#;
        // (Ended however the test ends: it would go on for ever.)
        struct Ended(std::process::Child);
        impl Drop for Ended {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let child = Ended(std::process::Command::new("/bin/sh").args(["-c", again, again]).env("CLAUDE_CONFIG_DIR", &dir).spawn().unwrap());
        let pid = child.0.id() as i32;
        crate::store::write_private(&dir.join(LAUNCHED), format!("{pid} {}\n", crate::drain::started(pid).unwrap()).as_bytes()).unwrap();
        let unsure = (0..200).filter(|_| !matches!(launcher(&dir), Launched::Running(_))).count();
        assert_eq!(unsure, 0, "looks of 200 at which the sign-in's own program wasn't taken for it");
    }

    /// An environment read as bash takes it in, its sign-in's entry's `=` a
    /// NUL, says nothing yet and is looked at again; whole, it says the
    /// sign-in's or another program's, and a bare entry that is the
    /// directory never counts. (Read as another program's, the sign-in was
    /// given up.)
    #[test]
    fn an_environment_being_taken_in_is_looked_at_again() {
        let d = b"/run/user/1000/olo-pool-signin-dana".as_slice();
        let env = |entries: &[&[u8]]| entries.iter().flat_map(|e| e.iter().copied().chain([0])).collect::<Vec<u8>>();
        let own = [b"CLAUDE_CONFIG_DIR=".as_slice(), d].concat();
        assert_eq!(whose(&env(&[b"PATH=/usr/bin", &own, b"LANG=C.UTF-8"]), d), Some(true), "the sign-in's own");
        assert_eq!(whose(&env(&[b"PATH=/usr/bin", b"CLAUDE_CONFIG_DIR=/run/user/1000/olo-pool-signin-kim", b"LANG=C.UTF-8"]), d), Some(false), "another sign-in's");
        assert_eq!(whose(&env(&[b"PATH=/usr/bin", b"CLAUDE_CONFIG_DIR", d, b"LANG=C.UTF-8"]), d), None, "one taking its environment in");
    }

    /// The launcher's own program: only a sign-in directory Token Pool
    /// made, of this user's, no one else's to enter, is run.
    #[test]
    fn the_launcher_runs_only_a_sign_in_the_pool_began() {
        let (s, dir) = private_dir("own");
        assert!(private(&dir).is_ok());
        let loose = s.path().join(format!("{}loose", import::SEPARATE_PREFIX));
        std::fs::create_dir(&loose).unwrap();
        std::fs::set_permissions(&loose, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert!(private(&loose).is_err(), "a folder others may enter");
        let other = s.path().join("elsewhere");
        std::fs::create_dir(&other).unwrap();
        assert!(private(&other).is_err(), "a folder not named as Token Pool names them");
        let link = s.path().join(format!("{}link", import::SEPARATE_PREFIX));
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(private(&link).is_err(), "a link");
        assert!(private(Path::new("olo-pool-signin-relative")).is_err());
        // No spec there: nothing run.
        assert!(command(&dir, &[]).unwrap_err().ends_with("isn’t a sign-in Token Pool began."));
    }

    /// Written whole and not a sign-in, with its program still running in
    /// Terminal: its program is ended before the wait says so, never left
    /// running as its directory goes (Neon's second review, 2026-11-28,
    /// #8).
    #[test]
    fn a_file_written_whole_that_isnt_a_sign_in_ends_its_program() {
        let (_s, dir) = private_dir("not-one");
        let mut child = std::process::Command::new("/bin/sleep").arg("120").env("CLAUDE_CONFIG_DIR", &dir).spawn().unwrap();
        let pid = child.id() as i32;
        crate::store::write_private(&dir.join(LAUNCHED), format!("{pid} {}\n", crate::drain::started(pid).unwrap()).as_bytes()).unwrap();
        let cancel = Arc::new(Cancel::default());
        let rx = waiting(&dir, &cancel, SIGN_IN_WAIT);
        std::fs::write(dir.join(".credentials.json"), "{}").unwrap();
        let said = rx.recv_timeout(HANG_GUARD).expect("the malformed sign-in should end its program").unwrap().unwrap_err();
        assert!(said.contains("API key"), "{said}");
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&child.wait().unwrap()), Some(libc::SIGTERM), "its program left running");
    }

    /// A file there that will never be read (a folder where the sign-in's
    /// file goes) is said as the wait begins, never waited on for its
    /// twenty minutes (Astra's second review, 2026-11-28, #35).
    #[test]
    fn a_file_that_can_never_be_read_is_said_at_once() {
        let (_s, dir) = private_dir("never-read");
        std::fs::create_dir(dir.join(".credentials.json")).unwrap();
        let said = waiting(&dir, &Arc::new(Cancel::default()), SIGN_IN_WAIT).recv_timeout(HANG_GUARD).expect("the directory in place of the sign-in file should end the wait").unwrap().unwrap_err();
        assert!(said.ends_with("isn’t a file."), "{said}");
    }

    /// Cancelled before its launcher has begun the client: the launcher
    /// sees so after saying who it is, and never begins it; and what it
    /// says is never written where its directory has gone, which is never
    /// made again for it (Astra's second review, 2026-11-28, #29).
    #[test]
    fn a_sign_in_given_up_before_it_began_never_begins() {
        let (_s, dir) = private_dir("given-up");
        let spec = Spec { provider: Provider::Claude, program: "/nonexistent/olo-pool-test-client".into(), args: vec![], pools: vec![], person: vec![] };
        crate::store::write_private(&dir.join(SPEC), &serde_json::to_vec(&spec).unwrap()).unwrap();
        mark(&dir, CANCELLED, b"").unwrap();
        assert_eq!(launch(&dir), "The sign-in was cancelled.", "begun though it was given up");
        let gone = dir.with_file_name(format!("{}gone", import::SEPARATE_PREFIX));
        assert!(mark(&gone, LAUNCHED, b"1 1\n").is_err());
        assert!(!gone.exists(), "its directory made again");
    }

    /// No eventfd for Cancel to wake the wait by: never followed by looking
    /// once a second instead; said, at once (Astra's second review,
    /// 2026-11-28, #44).
    #[test]
    fn a_wait_nothing_can_wake_is_never_begun() {
        let (_s, dir) = private_dir("no-wake");
        let cancel = Arc::new(Cancel { cancelled: AtomicBool::new(false), handed: AtomicBool::new(false), running: AtomicBool::new(false), wake: None });
        assert!(!cancel.wakes());
        let said = waiting(&dir, &cancel, SIGN_IN_WAIT).recv_timeout(HANG_GUARD).expect("the missing wake descriptor should end the wait").unwrap().unwrap_err();
        assert!(said.contains("couldn’t follow"), "{said}");
    }
}
