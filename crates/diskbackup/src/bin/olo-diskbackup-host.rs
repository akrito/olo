//! `olo-diskbackup-host`: headless backup service for Rex hosts.
//!
//! Runs directly on the Rex host (`olo-backup.service`) and backs up directly
//! to the cloud destination (Google Drive, etc.) using `olo-diskbackup`, with
//! zero backup traffic routed through the desktop. Olo Rex Client manages it
//! over SSH via `ctl` (JSON request on stdin, JSON reply on stdout) and
//! `watch` (JSON-line `host::View` stream on state changes).

use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use olo_diskbackup::{
    Id, Key, Kind, Limit, LocalStore, Options, Progress, Repo, Snapshot, Store, Throttled, TreeReader, backup,
    exclude::Excludes,
    host::{self, Ask, ProbeStatus, RestoreEntry, RestoreProgress, VERSION, View, Where},
    keep, oauth, prune,
};
use olo_protocol::diskbackup::{Check, Doing, Keep, Last, Priority, Settings, SnapshotInfo, Stage, State, Target, Tidied, Unfinished};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

fn main() -> ExitCode {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_writer(io::stderr).try_init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version" | "-V" | "version") => {
            println!("olo-diskbackup-host {VERSION}");
            ExitCode::SUCCESS
        }
        Some("serve") => serve(),
        Some("ctl") => ctl(),
        Some("watch") => watch(),
        Some("keep") => {
            keep_only_self();
            ExitCode::SUCCESS
        }
        Some("status") => status_cli(),
        _ => {
            eprintln!("usage: olo-diskbackup-host --version | serve | ctl | watch | keep | status");
            ExitCode::FAILURE
        }
    }
}

// ---- credentials, settings, kept state ---------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GoogleCred {
    client: oauth::Client,
    refresh_token: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Credentials {
    key_hex: Option<String>,
    google: Option<GoogleCred>,
}

fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    Ok(())
}

/// Write `bytes` atomically to `path` with mode `0o600` (set before writing).
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        ensure_private_dir(dir)?;
    }
    let tmp = path.with_extension(format!("part.{}", std::process::id()));
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&tmp, path)
}

fn credentials_path() -> PathBuf {
    host::data_dir().join("credentials.json")
}

fn settings_path() -> PathBuf {
    host::data_dir().join("settings.json")
}

fn kept_path() -> PathBuf {
    host::data_dir().join("kept.json")
}

fn load_credentials() -> Credentials {
    fs::read(credentials_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_credentials(c: &Credentials) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(c).map_err(|e| e.to_string())?;
    write_private(&credentials_path(), &bytes).map_err(|e| e.to_string())
}

fn load_settings() -> Settings {
    fs::read(settings_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| Settings { on_battery: true, wired_only: false, in_deskbar: false, ..Settings::default() })
}

fn save_settings(s: &Settings) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?;
    write_private(&settings_path(), &bytes).map_err(|e| e.to_string())
}

fn endpoints() -> oauth::Endpoints {
    match std::env::var("OLO_DISKBACKUP_GOOGLE_API") {
        Ok(base) if !base.is_empty() => oauth::Endpoints { auth: format!("{base}/auth"), token: format!("{base}/token"), api: base },
        _ => oauth::Endpoints::default(),
    }
}

struct Limits {
    up: Arc<Limit>,
    down: Arc<Limit>,
    stop: Option<Arc<AtomicBool>>,
}

impl Limits {
    fn new(stop: Option<Arc<AtomicBool>>) -> Self {
        Self { up: Arc::new(Limit::default()), down: Arc::new(Limit::default()), stop }
    }

    fn follow(&self, s: &Settings) {
        self.up.set(s.upload_kbs * 1000);
        self.down.set(s.download_kbs * 1000);
    }
}

fn load_key() -> Result<Key, String> {
    let c = load_credentials();
    let hex = c.key_hex.as_deref().ok_or_else(|| "the backup encryption key isn't set on this host".to_string())?;
    Key::from_hex(hex).ok_or_else(|| "the backup encryption key on this host is damaged".to_string())
}

fn load_google() -> Result<GoogleCred, String> {
    let c = load_credentials();
    let g = c.google.ok_or_else(|| "Google Drive isn't connected on this host".to_string())?;
    if g.refresh_token.is_empty() {
        return Err("Google Drive is disconnected on this host".into());
    }
    Ok(g)
}

fn make_store(target: &Target, limits: &Limits) -> Result<Arc<dyn Store>, String> {
    match target {
        Target::None => Err("not set up yet".into()),
        Target::Folder { path } => {
            let p = host::expand(path, &host::home_dir());
            if !p.is_dir() {
                return Err(format!("{} isn't there", p.display()));
            }
            Ok(Arc::new(Throttled { inner: LocalStore::new(p), up: limits.up.clone(), down: limits.down.clone() }))
        }
        Target::GoogleDrive { account, folder } => {
            let g = load_google()?;
            Ok(Arc::new(
                olo_diskbackup::drive::Drive::new(g.client, g.refresh_token, account.clone(), folder.clone(), limits.up.clone(), limits.down.clone(), endpoints()).stopped_by(limits.stop.clone()),
            ))
        }
    }
}

fn look_at(target: &Target) -> Result<Where, String> {
    match target {
        Target::None => Err("not set up yet".into()),
        Target::Folder { path } => {
            let p = host::expand(path, &host::home_dir());
            if !p.is_dir() {
                return Err(format!("{} isn't there", p.display()));
            }
            let c = std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
            // SAFETY: valid C path string and zeroed statvfs buffer.
            let mut v: libc::statvfs = unsafe { std::mem::zeroed() };
            if unsafe { libc::statvfs(c.as_ptr(), &mut v) } != 0 {
                return Err(io::Error::last_os_error().to_string());
            }
            let unit = v.f_frsize as u64;
            Ok(Where::Disk { free: (v.f_bavail as u64).saturating_mul(unit), total: (v.f_blocks as u64).saturating_mul(unit) })
        }
        Target::GoogleDrive { account, folder } => {
            let g = load_google()?;
            let d = olo_diskbackup::drive::Drive::new(g.client, g.refresh_token, account.clone(), folder.clone(), Arc::default(), Arc::default(), endpoints());
            d.about().map(Where::Drive).map_err(|e| e.to_string())
        }
    }
}

fn lock_to_read(repo: &Repo, cancel: &AtomicBool, waiting: impl Fn(&str)) -> Result<olo_diskbackup::Lock, olo_diskbackup::Error> {
    loop {
        match repo.lock(false) {
            Err(olo_diskbackup::Error::Busy(why)) => {
                waiting(&why);
                for _ in 0..20 {
                    if cancel.load(Relaxed) {
                        return Err(olo_diskbackup::Error::Cancelled);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            r => return r,
        }
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn host_name() -> String {
    olo_diskbackup::lock::host()
}

fn policy(k: Keep) -> keep::Policy {
    keep::Policy { hourly: k.hourly, daily: k.daily, weekly: k.weekly, monthly: k.monthly }
}

// ---- shared daemon state & watchers ------------------------------------

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Resume {
    back_up: bool,
    tidy: bool,
    validate: Vec<String>,
    validate_full: bool,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    last: Option<Last>,
    last_ok: Option<i64>,
    tidied: Option<Tidied>,
    size: Option<u64>,
    snapshots: u32,
    forgotten: u32,
    checks: BTreeMap<String, Check>,
    repair: Vec<String>,
    target: Option<Target>,
    resume: Option<Resume>,
}

struct Lookup {
    reader: TreeReader,
    /// This host's snapshots, oldest first.
    snapshots: Vec<(Id, Snapshot)>,
    unfinished: Option<Unfinished>,
}

struct Opened {
    target: Target,
    repo: Repo,
    parent: Option<(Id, Snapshot)>,
    leftover: Option<Unfinished>,
}

enum Event {
    Settings,
    Now,
    Tidy,
    Delete(Vec<Id>, bool),
    Erase,
    Validate(Vec<Id>, bool),
    Disconnect,
    Upgrade,
    StopService,
    Network,
}

#[derive(Default)]
struct Asked {
    now: bool,
    tidy: bool,
    delete: Vec<Id>,
    delete_unfinished: bool,
    erase: bool,
    validate: Vec<Id>,
    validate_full: bool,
    disconnect: bool,
    upgrade: bool,
    stop_service: bool,
}

impl Asked {
    fn note(&mut self, e: Result<Event, mpsc::RecvTimeoutError>) -> bool {
        match e {
            Ok(Event::Now) => self.now = true,
            Ok(Event::Tidy) => self.tidy = true,
            Ok(Event::Delete(ids, unfinished)) => {
                self.delete.extend(ids);
                self.delete_unfinished |= unfinished;
            }
            Ok(Event::Erase) => self.erase = true,
            Ok(Event::Validate(ids, full)) => {
                self.validate.extend(ids);
                self.validate_full |= full;
            }
            Ok(Event::Disconnect) => self.disconnect = true,
            Ok(Event::Upgrade) => self.upgrade = true,
            Ok(Event::StopService) => self.stop_service = true,
            Ok(Event::Settings | Event::Network) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return false,
        }
        true
    }
}

struct Shared {
    settings: Mutex<Settings>,
    state: Mutex<State>,
    checks: Mutex<BTreeMap<String, Check>>,
    repair: Mutex<Vec<Id>>,
    lookup: Mutex<Option<Arc<Lookup>>>,
    restore: Mutex<Option<RestoreProgress>>,
    restore_cancel: Mutex<Option<Arc<AtomicBool>>>,
    watchers: Mutex<Vec<mpsc::SyncSender<String>>>,
    resume: Mutex<Option<Resume>>,
    sending: Mutex<Option<Arc<std::sync::atomic::AtomicU64>>>,
    up: Arc<Limit>,
    cancel: Arc<AtomicBool>,
    upgrade: AtomicBool,
    erasing: AtomicBool,
    stop_service: AtomicBool,
    stopped: (Mutex<bool>, std::sync::Condvar),
    shutdown_replies: RwLock<()>,
}

impl Shared {
    fn new(settings: Settings, state: State, checks: BTreeMap<String, Check>, repair: Vec<Id>, up: Arc<Limit>, cancel: Arc<AtomicBool>) -> Arc<Self> {
        Arc::new(Self {
            settings: Mutex::new(settings),
            state: Mutex::new(state),
            checks: Mutex::new(checks),
            repair: Mutex::new(repair),
            lookup: Mutex::new(None),
            restore: Mutex::new(None),
            restore_cancel: Mutex::new(None),
            watchers: Mutex::new(Vec::new()),
            resume: Mutex::new(None),
            sending: Mutex::new(None),
            up,
            cancel,
            upgrade: AtomicBool::new(false),
            erasing: AtomicBool::new(false),
            stop_service: AtomicBool::new(false),
            stopped: (Mutex::new(false), std::sync::Condvar::new()),
            shutdown_replies: RwLock::new(()),
        })
    }

    fn snapshot_list(&self) -> (Vec<SnapshotInfo>, bool) {
        let lookup = self.lookup.lock().ok().and_then(|l| l.clone());
        let target_none = self.settings.lock().map(|s| s.target == Target::None).unwrap_or(true);
        let read = lookup.is_some() || target_none;
        let checks = self.checks.lock().map(|c| c.clone()).unwrap_or_default();
        let snapshots = lookup
            .map(|l| {
                l.snapshots
                    .iter()
                    .rev()
                    .map(|(id, s)| SnapshotInfo {
                        id: id.hex(),
                        time: s.time,
                        files: s.summary.files,
                        bytes: s.summary.bytes,
                        new_files: s.summary.new_files,
                        changed_files: s.summary.changed_files,
                        new_bytes: s.summary.new_bytes,
                        stored_bytes: s.summary.stored_bytes,
                        seconds: s.summary.seconds,
                        unreadable: s.summary.errors.len() as u64,
                        check: checks.get(&id.hex()).cloned(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        (snapshots, read)
    }

    fn view(&self) -> View {
        let settings = self.settings.lock().map(|s| s.clone()).unwrap_or_default();
        let state = self.state.lock().map(|s| s.clone()).unwrap_or_default();
        let (snapshots, snapshots_read) = self.snapshot_list();
        let restore = self.restore.lock().ok().and_then(|r| r.clone());
        View { version: VERSION, host: host_name(), home: host::home_dir().display().to_string(), settings, state, snapshots, snapshots_read, restore }
    }

    fn probe_status(&self) -> ProbeStatus {
        let settings = self.settings.lock().map(|s| s.clone()).unwrap_or_default();
        let state = self.state.lock().map(|s| s.clone()).unwrap_or_default();
        let progress_pct = state.progress.as_ref().and_then(|p| match (&state.doing, p.stage) {
            (Doing::BackingUp, Stage::Reading) if p.total_bytes > 0 => Some(((p.how_far(now()).0 * 100.0).round() as u8).min(100)),
            (Doing::BackingUp, Stage::Saving | Stage::Checking) => Some(100),
            (Doing::Validating, _) if p.total_bytes > 0 => Some(((p.bytes as f64 / p.total_bytes as f64 * 100.0).round() as u8).min(100)),
            (Doing::Pruning | Doing::Deleting { .. } | Doing::Erasing, _) if p.total_files > 0 => Some(((p.files as f64 / p.total_files as f64 * 100.0).round() as u8).min(100)),
            _ => None,
        });
        let (last_error, last_stopped, damaged) = match &state.last {
            Some(l) => (l.error.clone().filter(|_| !l.stopped()), l.stopped(), l.check.as_ref().is_some_and(|c| !c.problems.is_empty())),
            None => (None, false, false),
        };
        ProbeStatus {
            version: VERSION,
            pid: state.pid,
            host: host_name(),
            home: host::home_dir().display().to_string(),
            enabled: settings.enabled,
            target: settings.target,
            doing: state.doing,
            last_ok: state.last_ok,
            last_error,
            last_stopped,
            damaged,
            progress_pct,
            snapshots: state.snapshots,
            key_in_passwords: settings.key_in_passwords,
        }
    }

    fn set_state(&self, st: &State) {
        if let Ok(mut guard) = self.state.lock() {
            *guard = st.clone();
        }
        self.notify_watchers();
    }

    fn notify_watchers(&self) {
        let Ok(line) = serde_json::to_string(&self.view()) else { return };
        if let Ok(mut ws) = self.watchers.lock() {
            ws.retain(|tx| match tx.try_send(line.clone()) {
                Ok(()) => true,
                Err(mpsc::TrySendError::Full(_)) => true,
                Err(mpsc::TrySendError::Disconnected(_)) => false,
            });
        }
    }

    fn publish(&self, o: &Opened) {
        let host = host_name();
        let snapshots: Vec<(Id, Snapshot)> = match o.repo.snapshots() {
            Ok(all) => all.into_iter().filter(|(_, s)| s.host == host).collect(),
            Err(e) => {
                tracing::warn!("diskbackup-host: snapshots for lookup: {e}");
                return;
            }
        };
        let unfinished = o
            .repo
            .unfinished()
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, s)| s.host == host)
            .max_by_key(|(_, s)| (s.summary.files, s.time))
            .map(|(_, s)| Unfinished { time: s.time, files: s.summary.files, bytes: s.summary.bytes, new_bytes: s.summary.new_bytes, sent: s.summary.stored_bytes, seconds: s.summary.seconds })
            .or_else(|| o.leftover.clone());
        if let Ok(mut c) = self.checks.lock() {
            c.retain(|id, _| snapshots.iter().any(|(s, _)| s.hex() == *id));
        }
        if let Ok(mut l) = self.lookup.lock() {
            *l = Some(Arc::new(Lookup { reader: o.repo.tree_reader(), snapshots, unfinished }));
        }
        self.notify_watchers();
    }

    fn unfinished(&self) -> Option<Unfinished> {
        self.lookup.lock().ok().and_then(|l| l.as_ref().and_then(|l| l.unfinished.clone()))
    }

    fn note_check(&self, id: &Id, check: &Check, bad: &[Id]) {
        if let Ok(mut c) = self.checks.lock() {
            c.insert(id.hex(), check.clone());
        }
        if !bad.is_empty()
            && let Ok(mut r) = self.repair.lock()
        {
            for b in bad {
                if !r.contains(b) {
                    r.push(*b);
                }
            }
        }
    }

    fn to_repair(&self) -> Vec<Id> {
        self.repair.lock().map(|r| r.clone()).unwrap_or_default()
    }

    fn mark_resume(&self, f: impl FnOnce(&mut Resume)) {
        if let Ok(mut r) = self.resume.lock() {
            f(r.get_or_insert_with(Resume::default));
        }
    }

    fn mark_stopped(&self) {
        let (lock, cv) = &self.stopped;
        if let Ok(mut done) = lock.lock() {
            *done = true;
            cv.notify_all();
        }
    }

    fn wait_stopped(&self, timeout: Duration) -> bool {
        let (lock, cv) = &self.stopped;
        let Ok(guard) = lock.lock() else { return false };
        let (guard, _) = cv.wait_timeout_while(guard, timeout, |done| !*done).unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

fn check_of(c: &olo_diskbackup::Checked, full: bool) -> Check {
    Check {
        time: now(),
        full,
        problems: c.problems.clone(),
        files: c.files.clone(),
        files_affected: c.files_affected,
        bytes_read: c.bytes_read,
        by_checksum: c.by_checksum,
        sampled: c.sampled,
        seconds: c.seconds,
        error: None,
    }
}

fn set_priority(p: Priority) {
    let (policy, nice, io_prio) = match p {
        Priority::Idle => (libc::SCHED_IDLE, None, 3 << 13),
        Priority::Low => (libc::SCHED_BATCH, Some(19), (2 << 13) | 7),
        Priority::Normal => (libc::SCHED_OTHER, Some(0), (2 << 13) | 4),
    };
    let tids: Vec<i32> = fs::read_dir("/proc/self/task").map(|rd| rd.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect()).unwrap_or_default();
    for tid in tids {
        // SAFETY: setting scheduling/I/O priority of our own threads.
        unsafe {
            let mut param: libc::sched_param = std::mem::zeroed();
            param.sched_priority = 0;
            let _ = libc::sched_setscheduler(tid, policy, &param);
            if let Some(n) = nice {
                let _ = libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, n);
            }
            let _ = libc::syscall(libc::SYS_ioprio_set, 1, tid, io_prio);
        }
    }
}

// ---- `serve` main loop -------------------------------------------------

static ACTIVE_LIMITS: OnceLock<Arc<Limits>> = OnceLock::new();

fn serve() -> ExitCode {
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 16 << 20);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 32 << 20);
    }

    if let Err(e) = ensure_private_dir(&host::data_dir()) {
        eprintln!("olo-diskbackup-host: {}: {e}", host::data_dir().display());
        return ExitCode::FAILURE;
    }

    let settings = load_settings();
    set_priority(settings.priority);

    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let limits = Arc::new(Limits::new(Some(cancel.clone())));
    limits.follow(&settings);
    let _ = ACTIVE_LIMITS.set(limits.clone());

    let k: Kept = fs::read_to_string(kept_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let mut forgotten = k.forgotten;
    let repair: Vec<Id> = k.repair.iter().filter_map(|h| Id::from_hex(h)).collect();
    let mut st = State { pid: std::process::id(), last: k.last, last_ok: k.last_ok, tidied: k.tidied, size: k.size, snapshots: k.snapshots, target: settings.target.describe(), ..State::default() };
    let mut kept_target = k.target.clone();

    let shared = Shared::new(settings, st.clone(), k.checks, repair, limits.up.clone(), cancel.clone());
    if !listen(shared.clone(), tx.clone(), limits.clone()) {
        return ExitCode::FAILURE;
    }

    // Wake immediately when the host's network comes back online.
    {
        let tx = Mutex::new(tx.clone());
        olo_net::on_change(move || {
            let _ = tx.lock().map(|t| t.send(Event::Network));
        });
    }

    let mut open: Option<Opened> = None;
    let mut asked = Asked::default();
    if let Some(r) = &k.resume {
        tracing::info!("diskbackup-host: resuming after upgrade: {r:?}");
        asked.now = r.back_up;
        asked.tidy = r.tidy;
        asked.validate = r.validate.iter().filter_map(|h| Id::from_hex(h)).collect();
        asked.validate_full = r.validate_full;
    }
    let mut looked_for_leftovers = false;

    let save_kept = |shared: &Shared, st: &State, forgotten: u32, target: &Option<Target>| {
        let k = Kept {
            last: st.last.clone(),
            last_ok: st.last_ok,
            tidied: st.tidied.clone(),
            size: st.size,
            snapshots: st.snapshots,
            forgotten,
            checks: shared.checks.lock().map(|c| c.clone()).unwrap_or_default(),
            repair: shared.to_repair().iter().map(Id::hex).collect(),
            target: target.clone(),
            resume: shared.resume.lock().ok().and_then(|r| r.clone()),
        };
        let bytes = serde_json::to_vec(&k).unwrap_or_default();
        let _ = write_private(&kept_path(), &bytes);
    };

    if k.resume.is_some() {
        save_kept(&shared, &st, forgotten, &kept_target);
    }

    loop {
        if shared.upgrade.load(Relaxed) || asked.upgrade {
            shared.mark_resume(|r| {
                r.back_up |= asked.now;
                r.tidy |= asked.tidy;
                r.validate.extend(asked.validate.iter().map(Id::hex));
                r.validate_full |= asked.validate_full;
            });
            save_kept(&shared, &st, forgotten, &kept_target);
            tracing::info!("diskbackup-host: stopping cleanly for upgrade handover");
            break;
        }
        if shared.stop_service.load(Relaxed) || asked.stop_service {
            save_kept(&shared, &st, forgotten, &kept_target);
            tracing::info!("diskbackup-host: stopping as requested");
            break;
        }

        let settings = shared.settings.lock().map(|s| s.clone()).unwrap_or_default();
        limits.follow(&settings);
        set_priority(settings.priority);
        st.target = settings.target.describe();

        if std::mem::take(&mut asked.disconnect) {
            open = None;
            if let Ok(mut l) = shared.lookup.lock() {
                *l = None;
            }
            st.unfinished = None;
            st.next = None;
            st.doing = Doing::Waiting { why: "not set up yet".into() };
            shared.set_state(&st);
            save_kept(&shared, &st, forgotten, &kept_target);
            continue;
        }

        if settings.target != Target::None && kept_target.as_ref() != Some(&settings.target) {
            if kept_target.is_some() {
                tracing::info!("diskbackup-host: switched target to {}", st.target);
                (st.last, st.last_ok, st.size, st.snapshots, st.tidied, st.unfinished) = (None, None, None, 0, None, None);
                forgotten = 0;
                looked_for_leftovers = true;
                if let Ok(mut c) = shared.checks.lock() {
                    c.clear();
                }
                if let Ok(mut r) = shared.repair.lock() {
                    r.clear();
                }
            }
            kept_target = Some(settings.target.clone());
            save_kept(&shared, &st, forgotten, &kept_target);
        }

        if settings.target == Target::None && open.is_some() {
            open = None;
            if let Ok(mut l) = shared.lookup.lock() {
                *l = None;
            }
        }

        if settings.target != Target::None && (asked.erase || !asked.delete.is_empty() || asked.delete_unfinished) {
            cancel.store(false, Relaxed);
            if std::mem::take(&mut asked.erase) {
                asked.delete.clear();
                asked.delete_unfinished = false;
                erase_all(&shared, &settings, &mut st, &mut open, &limits, &cancel);
            } else {
                let ids = std::mem::take(&mut asked.delete);
                let unfinished = std::mem::take(&mut asked.delete_unfinished);
                delete_snaps(&shared, &settings, &mut st, &mut open, &limits, &cancel, &ids, unfinished, &mut forgotten);
            }
            st.unfinished = shared.unfinished();
            shared.set_state(&st);
            save_kept(&shared, &st, forgotten, &kept_target);
            continue;
        }

        if let Err(why) = ready(&settings) {
            st.doing = Doing::Waiting { why };
            st.next = None;
            let reachable = match &settings.target {
                Target::None => false,
                Target::GoogleDrive { .. } => olo_diskbackup::oauth::local_google_api().is_some() || olo_net::online(),
                Target::Folder { .. } => true,
            };
            if open.is_none() && reachable {
                match opened(&shared, &settings, &mut open, &limits) {
                    Ok(_) => st.read = Some(now()),
                    Err(e) => tracing::info!("diskbackup-host: can't open backup while waiting: {e}"),
                }
            }
            shared.set_state(&st);
            if !asked.note(rx.recv_timeout(Duration::from_secs(u64::MAX / 4))) {
                break;
            }
            continue;
        }

        if open.is_none() {
            match opened(&shared, &settings, &mut open, &limits) {
                Ok(_) => {
                    st.read = Some(now());
                    shared.set_state(&st);
                }
                Err(e) => tracing::info!("diskbackup-host: can't open backup yet: {e}"),
            }
        }

        if !looked_for_leftovers && let Some(o) = open.as_mut() {
            looked_for_leftovers = true;
            let stopped = st.last.as_ref().is_some_and(|l| l.error.is_some() && st.tidied.as_ref().is_none_or(|t| t.time < l.time));
            if stopped && shared.unfinished().is_none() {
                match olo_diskbackup::unused(&o.repo, &cancel) {
                    Ok(sent) if sent > 0 => {
                        let time = st.last.as_ref().map_or(0, |l| l.time);
                        o.leftover = Some(Unfinished { time, new_bytes: sent, sent, ..Default::default() });
                        shared.publish(o);
                    }
                    _ => {}
                }
            }
        }

        st.unfinished = shared.unfinished();

        if !asked.validate.is_empty() {
            cancel.store(false, Relaxed);
            let ids = std::mem::take(&mut asked.validate);
            let full = std::mem::take(&mut asked.validate_full);
            validate(&shared, &settings, &mut st, &mut open, &limits, &cancel, &ids, full);
            if !shared.to_repair().is_empty() {
                asked.tidy = true;
            }
            save_kept(&shared, &st, forgotten, &kept_target);
            continue;
        }

        if std::mem::take(&mut asked.tidy) {
            cancel.store(false, Relaxed);
            match opened(&shared, &settings, &mut open, &limits) {
                Ok(_) => tidy(&shared, &settings, &mut st, &mut open, &cancel, &mut forgotten, Doing::Pruning),
                Err(e) => tracing::warn!("diskbackup-host: can't tidy: {e}"),
            }
            save_kept(&shared, &st, forgotten, &kept_target);
            continue;
        }

        let t_now = now();
        let due = if asked.now {
            Some(t_now)
        } else if settings.automatic {
            Some(st.last.as_ref().map_or(t_now, |l| l.time + settings.every_minutes.max(1) as i64 * 60))
        } else {
            None
        };
        st.doing = Doing::Idle;
        st.next = due;
        shared.set_state(&st);

        let Some(due) = due else {
            if !asked.note(rx.recv_timeout(Duration::from_secs(u64::MAX / 4))) {
                break;
            }
            continue;
        };
        if due > t_now {
            if !asked.note(rx.recv_timeout(Duration::from_secs((due - t_now) as u64))) {
                break;
            }
            continue;
        }

        asked.now = false;
        cancel.store(false, Relaxed);
        if once(&shared, &settings, &mut st, &mut open, &limits, &cancel, &mut forgotten)
            && (tidy_due(st.tidied.as_ref(), open.as_ref().is_some_and(|o| o.repo.damaged_index_files() > 0)) || !shared.to_repair().is_empty())
        {
            cancel.store(false, Relaxed);
            tidy(&shared, &settings, &mut st, &mut open, &cancel, &mut forgotten, Doing::Pruning);
        }
        save_kept(&shared, &st, forgotten, &kept_target);
    }

    let _ = fs::remove_file(host::socket());
    shared.mark_stopped();
    // Wake the shutdown callers first. They hold the read side until their
    // replies have been flushed or the socket write has failed.
    let _drained = shared.shutdown_replies.write().unwrap_or_else(|e| e.into_inner());
    ExitCode::SUCCESS
}

fn ready(s: &Settings) -> Result<(), String> {
    if s.target == Target::None {
        return Err("not set up yet".into());
    }
    if !s.enabled {
        return Err("turned off".into());
    }
    if matches!(s.target, Target::GoogleDrive { .. }) && olo_diskbackup::oauth::local_google_api().is_none() && !olo_net::online() {
        return Err("no network: it goes on once there’s one".into());
    }
    Ok(())
}

fn reporting<T>(shared: &Shared, st: &mut State, doing: Doing, progress: &Progress, f: impl FnOnce() -> T) -> T {
    st.doing = doing;
    st.next = None;
    let current = st.progress.as_ref().map(|p| p.current.clone()).unwrap_or_default();
    st.progress = Some(olo_protocol::diskbackup::Progress { started: now(), current, ..Default::default() });
    shared.set_state(st);
    let done = AtomicBool::new(false);
    let base = st.clone();
    std::thread::scope(|s| {
        let reporter = s.spawn(|| {
            let mut said = (u8::MAX, u8::MAX, false);
            let mut last = Instant::now();
            let from = shared.up.passed();
            let (mut pack, mut pack_from) = (0u64, 0u64);
            while !done.load(Relaxed) {
                std::thread::park_timeout(Duration::from_millis(250));
                if done.load(Relaxed) {
                    break;
                }
                let stopping = shared.cancel.load(Relaxed);
                let stage = if stopping && matches!(base.doing, Doing::BackingUp) { olo_diskbackup::backup::STOPPING } else { progress.stage.load(Relaxed) };
                let now_at = (stage, progress.step.load(Relaxed), olo_net::waiting() > 0);
                if now_at == said && last.elapsed() < Duration::from_secs(2) {
                    continue;
                }
                said = now_at;
                last = Instant::now();
                let mut cur = base.clone();
                if let Some(p) = cur.progress.as_mut() {
                    p.files = progress.files.load(Relaxed);
                    p.bytes = progress.bytes.load(Relaxed);
                    p.new_bytes = progress.new_bytes.load(Relaxed);
                    p.uploaded = progress.uploaded.load(Relaxed);
                    p.current = progress.current.lock().map(|c| c.clone()).unwrap_or_default();
                    p.total_files = progress.total_files.load(Relaxed);
                    p.total_bytes = progress.total_bytes.load(Relaxed);
                    p.estimated = progress.estimated.load(Relaxed);
                    p.resuming = progress.resuming.load(Relaxed);
                    let now_passed = shared.up.passed();
                    p.uploaded = p.uploaded.max(now_passed - from);
                    let sending = shared.sending.lock().ok().and_then(|s| s.clone()).map_or(0, |s| s.load(Relaxed));
                    if sending != pack {
                        (pack, pack_from) = (sending, now_passed);
                    }
                    p.sending = sending;
                    p.sending_done = if sending > 0 { now_passed - pack_from } else { 0 };
                    p.upload_limit = shared.up.get();
                    p.step = progress.step.load(Relaxed) as u32;
                    p.steps = if p.step > 0 { olo_diskbackup::prune::STEPS as u32 } else { 0 };
                    p.offline = now_at.2;
                    p.stage = match stage {
                        olo_diskbackup::backup::COUNTING => Stage::Counting,
                        olo_diskbackup::backup::SAVING => Stage::Saving,
                        olo_diskbackup::backup::CHECKING => Stage::Checking,
                        olo_diskbackup::backup::STOPPING => Stage::Stopping,
                        _ => Stage::Reading,
                    };
                }
                shared.set_state(&cur);
            }
        });
        let r = f();
        done.store(true, Relaxed);
        reporter.thread().unpark();
        r
    })
}

fn opened<'a>(shared: &Shared, settings: &Settings, open: &'a mut Option<Opened>, limits: &Limits) -> Result<&'a mut Opened, String> {
    if open.as_ref().is_none_or(|o| o.target != settings.target) {
        *open = None;
        let store = make_store(&settings.target, limits)?;
        let key = load_key()?;
        let repo = match Repo::open(store, key, Some(host::cache_dir())) {
            Ok(r) => r,
            Err(olo_diskbackup::Error::NoRepository) => {
                if let Target::GoogleDrive { account, folder } = &settings.target
                    && let Ok(g) = load_google()
                    && let Ok(Some(moved)) = olo_diskbackup::drive::Drive::find_folder(&g.client, &g.refresh_token, &endpoints())
                    && moved != *folder
                {
                    tracing::info!("diskbackup-host: Drive folder was recreated elsewhere; following it");
                    if let Ok(mut s) = shared.settings.lock() {
                        s.target = Target::GoogleDrive { account: account.clone(), folder: moved };
                        let _ = save_settings(&s);
                    }
                    return Err("the backups' folder in Google Drive was made again elsewhere: following it there".into());
                }
                return Err(olo_diskbackup::Error::NoRepository.to_string());
            }
            Err(e) => return Err(e.to_string()),
        };
        let host = host_name();
        let parent = repo.snapshots().map_err(|e| e.to_string())?.into_iter().rfind(|(_, s)| s.host == host);
        *open = Some(Opened { target: settings.target.clone(), repo, parent, leftover: None });
        shared.publish(open.as_ref().expect("opened"));
    }
    Ok(open.as_mut().expect("opened"))
}

fn once(shared: &Shared, settings: &Settings, st: &mut State, open: &mut Option<Opened>, limits: &Limits, cancel: &AtomicBool, forgotten: &mut u32) -> bool {
    let progress = Progress::default();
    let home = host::home_dir();
    let sources = olo_diskbackup::backup::Sources::new(&settings.paths, |p| host::expand(p, &home));
    let result = reporting(shared, st, Doing::BackingUp, &progress, || back_up(shared, settings, open, limits, cancel, &progress, sources));
    if result.is_err() {
        if let Some(o) = open.as_ref() {
            shared.publish(o);
        }
        *open = None;
    }
    st.unfinished = shared.unfinished();
    let time = now();
    let ok = result.is_ok();
    if !ok && shared.upgrade.load(Relaxed) {
        shared.mark_resume(|r| r.back_up = true);
        st.doing = Doing::Idle;
        st.progress = None;
        shared.set_state(st);
        return false;
    }
    st.last = Some(match result {
        Ok((snapshots, summary, gone, check)) => {
            st.snapshots = snapshots;
            st.last_ok = Some(time);
            st.size = st.size.map(|s| s + summary.stored_bytes);
            *forgotten += gone;
            Last {
                time,
                error: None,
                files: summary.files,
                bytes: summary.bytes,
                new_files: summary.new_files,
                changed_files: summary.changed_files,
                new_bytes: summary.new_bytes,
                uploaded: summary.stored_bytes,
                seconds: summary.seconds,
                unreadable: summary.errors.len() as u64,
                check,
            }
        }
        Err(e) => {
            tracing::warn!("diskbackup-host: {e}");
            Last { time, error: Some(e), ..Default::default() }
        }
    });
    st.doing = Doing::Idle;
    st.progress = None;
    shared.set_state(st);
    ok
}

fn back_up(
    shared: &Shared,
    settings: &Settings,
    open: &mut Option<Opened>,
    limits: &Limits,
    cancel: &AtomicBool,
    progress: &Progress,
    sources: olo_diskbackup::backup::Sources,
) -> Result<(u32, olo_diskbackup::Summary, u32, Option<Check>), String> {
    let host = host_name();
    let o = opened(shared, settings, open, limits)?;
    let lock = o.repo.lock(false).map_err(|e| e.to_string())?;
    o.repo.refresh().map_err(|e| e.to_string())?;
    let home = host::home_dir();
    let groups = settings.exclude_groups.clone().unwrap_or_else(olo_diskbackup::exclude::default_groups);
    let mut own = settings.excludes.clone();
    own.push(host::cache_dir().display().to_string());
    if let Target::Folder { path } = &settings.target {
        own.push(host::expand(path, &home).display().to_string());
    }
    let excludes = Excludes::new(&groups, &own, &home);
    let opts = Options { sources, excludes: &excludes, host, one_file_system: settings.one_file_system };
    let parent = o.parent.as_ref().map(|(id, s)| (*id, s));
    match parent {
        Some((_, s)) => {
            progress.total_files.store(s.summary.files, Relaxed);
            progress.total_bytes.store(s.summary.bytes, Relaxed);
            progress.estimated.store(true, Relaxed);
        }
        None => olo_diskbackup::backup::count(&opts, cancel, progress).map_err(|e| e.to_string())?,
    }
    let host = opts.host.clone();
    if let Ok(mut s) = shared.sending.lock() {
        *s = Some(o.repo.sending.clone());
    }
    let made = backup(&mut o.repo, &opts, parent, cancel, progress);
    if let Ok(mut s) = shared.sending.lock() {
        *s = None;
    }
    let (id, snapshot) = made.map_err(|e| e.to_string())?;
    let summary = snapshot.summary.clone();
    progress.stage.store(olo_diskbackup::backup::CHECKING, Relaxed);
    progress.total_files.store(0, Relaxed);
    progress.total_bytes.store(0, Relaxed);
    progress.bytes.store(0, Relaxed);
    progress.files.store(0, Relaxed);
    let check = match olo_diskbackup::check(&o.repo, &snapshot, false, cancel, progress) {
        Ok(c) => {
            let check = check_of(&c, false);
            shared.note_check(&id, &check, &c.bad_packs);
            Some(check)
        }
        Err(olo_diskbackup::Error::Cancelled) => None,
        Err(e) => {
            let check = Check { time: now(), error: Some(e.to_string()), ..Default::default() };
            shared.note_check(&id, &check, &[]);
            Some(check)
        }
    };
    o.parent = Some((id, snapshot));
    o.leftover = None;
    let all = o.repo.snapshots().map_err(|e| e.to_string())?;
    let mine: Vec<(Id, Snapshot)> = all.iter().filter(|(_, s)| s.host == host).cloned().collect();
    #[cfg(test)]
    no_sources::FORGET.set(no_sources::FORGET.get() + 1);
    let forget = keep::to_forget(&mine, policy(settings.keep));
    for f in &forget {
        o.repo.forget(f).map_err(|e| e.to_string())?;
    }
    drop(lock);
    shared.publish(o);
    Ok(((mine.len() - forget.len()) as u32, summary, forget.len() as u32, check))
}

fn tidy_due(t: Option<&Tidied>, damaged: bool) -> bool {
    t.is_none_or(|t| now() - t.time >= if t.error.is_some() || damaged { 3600 } else { 24 * 3600 })
}

fn tidy(shared: &Shared, settings: &Settings, st: &mut State, open: &mut Option<Opened>, cancel: &AtomicBool, forgotten: &mut u32, doing: Doing) {
    let Some(o) = open.as_mut() else { return };
    let lock = match o.repo.lock(true) {
        Ok(l) => l,
        Err(e) => {
            tracing::info!("diskbackup-host: not tidying now: {e}");
            return;
        }
    };
    let progress = Progress::default();
    let result = reporting(shared, st, doing, &progress, || {
        if let Ok(mut c) = progress.current.lock() {
            *c = "Reading the index again".into();
        }
        o.repo.refresh()?;
        if let Ok(mut c) = progress.current.lock() {
            *c = "Letting go of backups past keeping".into();
        }
        let all = o.repo.snapshots()?;
        let host = host_name();
        let mine: Vec<(Id, Snapshot)> = all.iter().filter(|(_, s)| s.host == host).cloned().collect();
        let forget = keep::to_forget(&mine, policy(settings.keep));
        for f in &forget {
            o.repo.forget(f)?;
        }
        *forgotten += forget.len() as u32;
        let damaged: HashSet<Id> = shared.to_repair().into_iter().collect();
        let p = if damaged.is_empty() { prune(&mut o.repo, cancel, &progress) } else { olo_diskbackup::repair(&mut o.repo, &damaged, cancel, &progress) }?;
        if !damaged.is_empty()
            && let Ok(mut r) = shared.repair.lock()
        {
            r.retain(|id| !damaged.contains(id));
        }
        Ok::<_, olo_diskbackup::Error>((p, mine.len() - forget.len()))
    });
    drop(lock);
    if result.is_ok() {
        o.leftover = None;
    }
    shared.publish(o);
    st.unfinished = shared.unfinished();
    if result.is_err() && shared.upgrade.load(Relaxed) {
        shared.mark_resume(|r| r.tidy = true);
        st.doing = Doing::Idle;
        st.progress = None;
        shared.set_state(st);
        return;
    }
    st.tidied = Some(match result {
        Ok((p, snapshots)) => {
            st.snapshots = snapshots as u32;
            let freed = p.bytes_deleted.saturating_sub(p.bytes_written);
            st.size = Some(p.size);
            let t = Tidied { time: now(), error: None, forgotten: *forgotten, freed };
            *forgotten = 0;
            t
        }
        Err(e) => {
            tracing::warn!("diskbackup-host: tidying: {e}");
            *open = None;
            Tidied { time: now(), error: Some(e.to_string()), forgotten: *forgotten, freed: 0 }
        }
    });
    st.doing = Doing::Idle;
    st.progress = None;
    shared.set_state(st);
}

#[allow(clippy::too_many_arguments)]
fn validate(shared: &Shared, settings: &Settings, st: &mut State, open: &mut Option<Opened>, limits: &Limits, cancel: &AtomicBool, ids: &[Id], full: bool) {
    let progress = Progress::default();
    let mut newest = None;
    let started = now();
    let result = reporting(shared, st, Doing::Validating, &progress, || -> Result<usize, String> {
        let o = opened(shared, settings, open, limits)?;
        let _lock = lock_to_read(&o.repo, cancel, |_| {}).map_err(|e| e.to_string())?;
        o.repo.refresh().map_err(|e| e.to_string())?;
        let host = host_name();
        let all = o.repo.snapshots().map_err(|e| e.to_string())?;
        let mut done = 0;
        for (id, s) in all.iter().filter(|(id, s)| s.host == host && ids.contains(id)) {
            match olo_diskbackup::check(&o.repo, s, full, cancel, &progress) {
                Ok(c) => {
                    let check = check_of(&c, full);
                    shared.note_check(id, &check, &c.bad_packs);
                    if o.parent.as_ref().is_some_and(|(p, _)| p == id) {
                        newest = Some(check);
                    }
                    done += 1;
                }
                Err(olo_diskbackup::Error::Cancelled) => {
                    if shared.upgrade.load(Relaxed) {
                        let left: Vec<String> = ids.iter().filter(|i| shared.checks.lock().map_or(true, |c| c.get(&i.hex()).is_none_or(|c| c.time < started))).map(Id::hex).collect();
                        shared.mark_resume(|r| {
                            r.validate = left;
                            r.validate_full = full;
                        });
                    }
                    return Err(olo_protocol::diskbackup::STOPPED.into());
                }
                Err(e) => {
                    shared.note_check(id, &Check { time: now(), full, error: Some(e.to_string()), ..Default::default() }, &[]);
                    return Err(e.to_string());
                }
            }
            progress.bytes.store(0, Relaxed);
            progress.files.store(0, Relaxed);
        }
        Ok(done)
    });
    if let (Some(c), Some(l)) = (newest, st.last.as_mut().filter(|l| l.error.is_none())) {
        l.check = Some(c);
    }
    if result.is_err() {
        *open = None;
    }
    st.doing = Doing::Idle;
    st.progress = None;
    shared.set_state(st);
}

#[allow(clippy::too_many_arguments)]
fn delete_snaps(shared: &Shared, settings: &Settings, st: &mut State, open: &mut Option<Opened>, limits: &Limits, cancel: &AtomicBool, ids: &[Id], unfinished: bool, forgotten: &mut u32) {
    let what = match (ids.len(), unfinished) {
        (0, _) => "the unfinished backup".to_owned(),
        (1, false) => "a backup".to_owned(),
        (n, false) => format!("{n} backups"),
        (1, true) => "a backup and the unfinished one".to_owned(),
        (n, true) => format!("{n} backups and the unfinished one"),
    };
    let deleting = Doing::Deleting { what };
    st.doing = deleting.clone();
    st.next = None;
    st.progress = Some(olo_protocol::diskbackup::Progress { started: now(), current: format!("Opening the backup in {}", settings.target.describe()), ..Default::default() });
    shared.set_state(st);
    let o = match opened(shared, settings, open, limits) {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!("diskbackup-host: can't delete backups: {e}");
            st.doing = Doing::Idle;
            st.progress = None;
            shared.set_state(st);
            return;
        }
    };
    match o.repo.lock(true) {
        Ok(lock) => {
            for id in ids {
                let _ = o.repo.forget(id);
            }
            if unfinished {
                let host = host_name();
                for (id, _) in o.repo.unfinished().unwrap_or_default().into_iter().filter(|(_, s)| s.host == host) {
                    let _ = o.repo.forget_unfinished(&id);
                }
                o.leftover = None;
            }
            if o.parent.as_ref().is_some_and(|(p, _)| ids.contains(p)) {
                let host = host_name();
                o.parent = o.repo.snapshots().ok().and_then(|all| all.into_iter().rfind(|(_, s)| s.host == host));
            }
            drop(lock);
            shared.publish(o);
        }
        Err(e) => {
            tracing::warn!("diskbackup-host: can't lock to delete: {e}");
            st.doing = Doing::Idle;
            st.progress = None;
            shared.set_state(st);
            return;
        }
    }
    tidy(shared, settings, st, open, cancel, forgotten, deleting);
    if st.doing != Doing::Idle {
        st.doing = Doing::Idle;
        st.progress = None;
        shared.set_state(st);
    }
}

fn erase_all(shared: &Shared, settings: &Settings, st: &mut State, open: &mut Option<Opened>, limits: &Limits, cancel: &AtomicBool) {
    shared.erasing.store(true, Relaxed);
    let progress = Progress::default();
    let result = reporting(shared, st, Doing::Erasing, &progress, || -> Result<(), String> {
        let o = opened(shared, settings, open, limits)?;
        let store = o.repo.store().clone();
        let lock = o.repo.lock(true).map_err(|e| e.to_string())?;
        if let Target::GoogleDrive { account, folder } = &settings.target {
            if let Ok(mut c) = progress.current.lock() {
                *c = "Deleting the backups’ folder in Google Drive".into();
            }
            let g = load_google()?;
            let d = olo_diskbackup::drive::Drive::new(g.client.clone(), g.refresh_token.clone(), account.clone(), folder.clone(), Arc::default(), Arc::default(), endpoints());
            d.delete_folder().map_err(|e| e.to_string())?;
            drop(lock);
            if let Ok(mut c) = progress.current.lock() {
                *c = "Making it again, empty".into();
            }
            let new_folder = olo_diskbackup::drive::Drive::folder(&g.client, &g.refresh_token, &endpoints())?;
            let new = Target::GoogleDrive { account: account.clone(), folder: new_folder };
            if let Ok(mut s) = shared.settings.lock() {
                s.target = new.clone();
                save_settings(&s)?;
            }
            *open = None;
            if let Ok(mut l) = shared.lookup.lock() {
                *l = None;
            }
            let _ = fs::remove_dir_all(host::cache_dir());
            Repo::init(make_store(&new, limits)?, load_key()?, Some(host::cache_dir())).map_err(|e| e.to_string())?;
            return Ok(());
        }
        let names: Vec<String> = store.list("").map_err(|e| e.to_string())?.into_iter().map(|(n, _)| n).filter(|n| !n.starts_with("locks/")).collect();
        progress.total_files.store(names.len() as u64, Relaxed);
        let (config, rest): (Vec<String>, Vec<String>) = names.into_iter().partition(|n| n == "config");
        for name in rest.iter().chain(&config) {
            if cancel.load(Relaxed) {
                return Err(olo_protocol::diskbackup::STOPPED.into());
            }
            if let Ok(mut c) = progress.current.lock() {
                *c = name.clone();
            }
            store.delete(name).map_err(|e| format!("{name}: {e}"))?;
            progress.files.fetch_add(1, Relaxed);
        }
        drop(lock);
        *open = None;
        if let Ok(mut l) = shared.lookup.lock() {
            *l = None;
        }
        let _ = fs::remove_dir_all(host::cache_dir());
        Repo::init(store, load_key()?, Some(host::cache_dir())).map_err(|e| e.to_string())?;
        Ok(())
    });
    shared.erasing.store(false, Relaxed);
    match result {
        Ok(()) => {
            st.snapshots = 0;
            st.size = Some(0);
            st.last = None;
            st.last_ok = None;
            st.tidied = None;
            st.unfinished = None;
        }
        Err(e) => {
            *open = None;
            st.last = Some(Last { time: now(), error: Some(format!("erasing every backup didn't finish: {e}")), ..Default::default() });
        }
    }
    st.doing = Doing::Idle;
    st.progress = None;
    shared.set_state(st);
}

// ---- host-side restore & directory browsing ----------------------------

fn open_repo_for_read(shared: &Shared, limits: &Limits) -> Result<Repo, String> {
    let settings = shared.settings.lock().map(|s| s.clone()).unwrap_or_default();
    let store = make_store(&settings.target, limits)?;
    Repo::open(store, load_key()?, Some(host::cache_dir())).map_err(|e| e.to_string())
}

fn list_dir(shared: &Shared, limits: &Limits, snapshot_hex: &str, path: &str) -> Result<Value, String> {
    let home = host::home_dir();
    let wanted = if path.trim().is_empty() { home.clone() } else { host::expand(path, &home) };
    let snap_id = Id::from_hex(snapshot_hex).ok_or_else(|| "invalid snapshot id".to_string())?;

    // Prefer already-loaded lookup (fast, no extra network roundtrip); fall back to opening repo.
    let lookup_arc = shared.lookup.lock().ok().and_then(|l| l.clone());
    let from_lookup = lookup_arc.as_ref().and_then(|l| {
        let (_, snap) = l.snapshots.iter().find(|(id, _)| *id == snap_id)?;
        Some((l.clone(), snap.tree))
    });

    let read_entries =
        |lookup: &dyn Fn(&Id) -> olo_diskbackup::Result<Vec<olo_diskbackup::Node>>, find_fn: &dyn Fn(&Path) -> olo_diskbackup::Result<Option<olo_diskbackup::Node>>| -> Result<Value, String> {
            let mut at = wanted.clone();
            let node = loop {
                match find_fn(&at).map_err(|e| e.to_string())? {
                    Some(n) if n.kind == Kind::Dir => break Some(n),
                    _ if at.parent().is_some() => at = at.parent().map(Path::to_path_buf).unwrap_or_default(),
                    _ => break None,
                }
            };
            let mut nodes = match node.and_then(|n| n.subtree) {
                Some(id) => lookup(&id).map_err(|e| e.to_string())?,
                None => Vec::new(),
            };
            nodes.sort_by(|a, b| (a.kind != Kind::Dir).cmp(&(b.kind != Kind::Dir)).then_with(|| a.name_str().to_lowercase().cmp(&b.name_str().to_lowercase())));
            let entries: Vec<RestoreEntry> = nodes.into_iter().map(|n| RestoreEntry { name: n.name_str().into_owned(), is_dir: n.kind == Kind::Dir, size: n.size, mtime: n.mtime }).collect();
            Ok(json!({ "dir": at.display().to_string(), "entries": entries }))
        };

    if let Some((l, tree_id)) = from_lookup
        && let Ok(v) = read_entries(&|id| l.reader.get(id).map(|t| t.nodes.clone()), &|p| olo_diskbackup::restore::find(&l.reader, &tree_id, p))
    {
        return Ok(v);
    }

    let repo = open_repo_for_read(shared, limits)?;
    let (_, snap) = repo.snapshots().map_err(|e| e.to_string())?.into_iter().find(|(id, _)| *id == snap_id).ok_or_else(|| "snapshot not found".to_string())?;
    read_entries(&|id| repo.tree(id).map(|t| t.nodes), &|p| olo_diskbackup::restore::find(&repo, &snap.tree, p))
}

fn start_restore(shared: Arc<Shared>, limits: Arc<Limits>, snapshot_hex: String, pairs: Vec<(String, String)>) -> Result<Value, String> {
    if pairs.is_empty() {
        return Err("nothing selected to restore".into());
    }
    let snap_id = Id::from_hex(&snapshot_hex).ok_or_else(|| "invalid snapshot id".to_string())?;
    let cancel = {
        let mut cancel_slot = shared.restore_cancel.lock().map_err(|_| "busy".to_string())?;
        if cancel_slot.is_some() {
            return Err("a restore is already running".into());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *cancel_slot = Some(cancel.clone());
        cancel
    };
    if let Ok(mut rp) = shared.restore.lock() {
        *rp = Some(RestoreProgress { active: true, files: 0, bytes: 0, current: "Opening the backup…".into(), result: None });
    }
    shared.notify_watchers();

    let home = host::home_dir();
    let resolved: Vec<(PathBuf, PathBuf)> = pairs.into_iter().map(|(from, to)| (host::expand(&from, &home), host::expand(&to, &home))).collect();

    let _ = std::thread::Builder::new().name("restore".into()).spawn(move || {
        let progress = Progress::default();
        let done = AtomicBool::new(false);
        let outcome = std::thread::scope(|s| {
            let s_rep = &shared;
            let done_ref = &done;
            let progress_ref = &progress;
            s.spawn(move || {
                while !done_ref.load(Relaxed) {
                    std::thread::park_timeout(Duration::from_millis(250));
                    if done_ref.load(Relaxed) {
                        break;
                    }
                    let current = progress_ref.current.lock().map(|c| c.clone()).unwrap_or_default();
                    if let Ok(mut rp) = s_rep.restore.lock() {
                        *rp = Some(RestoreProgress { active: true, files: progress_ref.files.load(Relaxed), bytes: progress_ref.bytes.load(Relaxed), current, result: None });
                    }
                    s_rep.notify_watchers();
                }
            });
            let r = (|| -> Result<String, String> {
                let repo = Arc::new(RwLock::new(open_repo_for_read(&shared, &limits)?));
                let lock = {
                    let r = repo.read().map_err(|_| "stopped".to_string())?;
                    lock_to_read(&r, &cancel, |why| {
                        if let Ok(mut c) = progress.current.lock() {
                            *c = format!("Waiting: {why}.");
                        }
                    })
                    .map_err(|e| e.to_string())?
                };
                repo.write().map_err(|_| "stopped".to_string())?.refresh().map_err(|e| e.to_string())?;
                let r = repo.read().map_err(|_| "stopped".to_string())?;
                let (_, snap) = r.snapshots().map_err(|e| e.to_string())?.into_iter().find(|(id, _)| *id == snap_id).ok_or_else(|| "snapshot not found".to_string())?;
                for (from, to) in &resolved {
                    olo_diskbackup::restore(&r, &snap.tree, from, to, &cancel, &progress).map_err(|e| match e {
                        olo_diskbackup::Error::Cancelled => "Stopped: what was restored so far is there.".to_string(),
                        other => format!("Couldn’t restore: {other}."),
                    })?;
                }
                drop(lock);
                let n = progress.files.load(Relaxed);
                let files = if n == 1 { "1 file".to_owned() } else { format!("{n} files") };
                let place = match resolved.as_slice() {
                    [(_, to)] => format!("as {}", to.display()),
                    _ => format!("into {}", resolved.first().and_then(|(_, t)| t.parent()).map(|p| p.display().to_string()).unwrap_or_default()),
                };
                let summary = format!("Restored {files} ({}), {place}.", olo_protocol::diskbackup::words::size(progress.bytes.load(Relaxed)));
                Ok(summary.replace(&home.display().to_string(), "~"))
            })();
            done.store(true, Relaxed);
            r
        });
        if let Ok(mut slot) = shared.restore_cancel.lock() {
            *slot = None;
        }
        if let Ok(mut rp) = shared.restore.lock() {
            *rp = Some(RestoreProgress { active: false, files: progress.files.load(Relaxed), bytes: progress.bytes.load(Relaxed), current: String::new(), result: Some(outcome) });
        }
        shared.notify_watchers();
    });
    Ok(json!({ "ok": true }))
}

// ---- socket listener ---------------------------------------------------

fn listen(shared: Arc<Shared>, tx: mpsc::Sender<Event>, limits: Arc<Limits>) -> bool {
    let sock = host::socket();
    if let Some(dir) = sock.parent()
        && let Err(e) = ensure_private_dir(dir)
    {
        tracing::error!("diskbackup-host: {}: {e}", dir.display());
        return false;
    }
    let making = sock.with_extension(format!("sock.{}", std::process::id()));
    let _ = fs::remove_file(&making);
    let listener = match UnixListener::bind(&making) {
        Ok(l) => l,
        Err(e) => {
            tracing::error!("diskbackup-host: can't bind {}: {e}", making.display());
            return false;
        }
    };
    if let Err(e) = fs::set_permissions(&making, fs::Permissions::from_mode(0o600)).and_then(|()| fs::rename(&making, &sock)) {
        tracing::error!("diskbackup-host: can't place {}: {e}", sock.display());
        let _ = fs::remove_file(&making);
        return false;
    }

    let _ = std::thread::Builder::new().name("socket".into()).spawn(move || {
        for conn in listener.incoming().flatten() {
            let (shared, tx, limits) = (shared.clone(), tx.clone(), limits.clone());
            let _ = std::thread::Builder::new().name("ctl".into()).spawn(move || handle_conn(conn, shared, tx, limits));
        }
    });
    true
}

fn handle_conn(mut conn: UnixStream, shared: Arc<Shared>, tx: mpsc::Sender<Event>, limits: Arc<Limits>) {
    let mut raw = Vec::new();
    let _ = BufReader::new(&conn).take(host::MOST_SAID as u64 + 1).read_until(b'\n', &mut raw);
    if raw.len() > host::MOST_SAID {
        let _ = writeln!(conn, "{}", json!({ "error": "request too large" }));
        return;
    }
    let ask: Ask = match serde_json::from_slice(&raw) {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(conn, "{}", json!({ "error": format!("bad request: {e}") }));
            return;
        }
    };

    if matches!(ask, Ask::Watch) {
        let (wtx, wrx) = mpsc::sync_channel::<String>(32);
        if let Ok(mut ws) = shared.watchers.lock() {
            ws.push(wtx);
        }
        if let Ok(first) = serde_json::to_string(&shared.view())
            && writeln!(conn, "{first}").is_err()
        {
            return;
        }
        let _ = conn.flush();
        while let Ok(line) = wrx.recv() {
            if writeln!(conn, "{line}").is_err() || conn.flush().is_err() {
                break;
            }
        }
        return;
    }

    // Register before handle_ask can stop the loop. An idle connection or
    // a watcher must never keep the process alive.
    let _reply_guard = if matches!(ask, Ask::Upgrade | Ask::StopService) {
        const SEND_TIMEOUT: Duration = Duration::from_secs(3);
        if conn.set_write_timeout(Some(SEND_TIMEOUT)).is_err() {
            return;
        }
        Some(shared.shutdown_replies.read().unwrap_or_else(|e| e.into_inner()))
    } else {
        None
    };
    let reply = handle_ask(ask, &shared, &tx, &limits);
    let json_reply = match reply {
        Ok(v) => v,
        Err(e) => json!({ "error": e }),
    };
    let _ = writeln!(conn, "{json_reply}");
    let _ = conn.flush();
}

fn handle_ask(ask: Ask, shared: &Arc<Shared>, tx: &mpsc::Sender<Event>, limits: &Arc<Limits>) -> Result<Value, String> {
    match ask {
        Ask::Status => serde_json::to_value(shared.probe_status()).map_err(|e| e.to_string()),
        Ask::View => serde_json::to_value(shared.view()).map_err(|e| e.to_string()),
        Ask::Watch => unreachable!(),
        Ask::SetSettings { settings } => {
            let mut merged = shared.settings.lock().map(|s| s.clone()).unwrap_or_default();
            // Target is changed only via SetGoogleDrive / SetFolder / Disconnect.
            let target = merged.target.clone();
            merged = Settings { target, on_battery: true, wired_only: false, in_deskbar: false, ..settings };
            save_settings(&merged)?;
            if let Ok(mut s) = shared.settings.lock() {
                *s = merged.clone();
            }
            limits.follow(&merged);
            let _ = tx.send(Event::Settings);
            shared.notify_watchers();
            Ok(json!({ "ok": true }))
        }
        Ask::SetGoogleDrive { account, folder, client, refresh_token, key_hex, key_in_passwords } => {
            let key = Key::from_hex(&key_hex).ok_or_else(|| "invalid encryption key".to_string())?;
            let cred = Credentials { key_hex: Some(key.to_hex()), google: Some(GoogleCred { client, refresh_token }) };
            save_credentials(&cred)?;
            let target = Target::GoogleDrive { account, folder };
            // Verify repository can be opened or initialize if empty.
            let store = make_store(&target, limits)?;
            match Repo::open(store.clone(), key.clone(), Some(host::cache_dir())) {
                Ok(_) => {}
                Err(olo_diskbackup::Error::NoRepository) => {
                    Repo::init(store, key, Some(host::cache_dir())).map_err(|e| e.to_string())?;
                }
                Err(e) => return Err(e.to_string()),
            }
            let mut s = shared.settings.lock().map(|s| s.clone()).unwrap_or_default();
            s.target = target;
            s.enabled = true;
            s.key_in_passwords = key_in_passwords;
            save_settings(&s)?;
            if let Ok(mut guard) = shared.settings.lock() {
                *guard = s;
            }
            let _ = tx.send(Event::Settings);
            shared.notify_watchers();
            Ok(json!({ "ok": true }))
        }
        Ask::SetFolder { path, key_hex, key_in_passwords } => {
            let key = Key::from_hex(&key_hex).ok_or_else(|| "invalid encryption key".to_string())?;
            let dir = host::expand(&path, &host::home_dir());
            fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let dir = dir.canonicalize().unwrap_or(dir);
            let mut cred = load_credentials();
            cred.key_hex = Some(key.to_hex());
            save_credentials(&cred)?;
            let target = Target::Folder { path: dir.display().to_string() };
            let store = make_store(&target, limits)?;
            match Repo::open(store.clone(), key.clone(), Some(host::cache_dir())) {
                Ok(_) => {}
                Err(olo_diskbackup::Error::NoRepository) => {
                    Repo::init(store, key, Some(host::cache_dir())).map_err(|e| e.to_string())?;
                }
                Err(e) => return Err(e.to_string()),
            }
            let mut s = shared.settings.lock().map(|s| s.clone()).unwrap_or_default();
            s.target = target;
            s.enabled = true;
            s.key_in_passwords = key_in_passwords;
            save_settings(&s)?;
            if let Ok(mut guard) = shared.settings.lock() {
                *guard = s;
            }
            let _ = tx.send(Event::Settings);
            shared.notify_watchers();
            Ok(json!({ "ok": true }))
        }
        Ask::Disconnect => {
            shared.cancel.store(true, Relaxed);
            olo_net::nudge();
            let mut cred = load_credentials();
            if let Some(g) = cred.google.as_mut() {
                g.refresh_token.clear();
            }
            save_credentials(&cred)?;
            let mut s = shared.settings.lock().map(|s| s.clone()).unwrap_or_default();
            s.target = Target::None;
            save_settings(&s)?;
            if let Ok(mut guard) = shared.settings.lock() {
                *guard = s;
            }
            let _ = tx.send(Event::Disconnect);
            shared.notify_watchers();
            Ok(json!({ "ok": true }))
        }
        Ask::BackUpNow => {
            let _ = tx.send(Event::Now);
            Ok(json!({ "ok": true }))
        }
        Ask::Stop => {
            shared.cancel.store(true, Relaxed);
            olo_net::nudge();
            Ok(json!({ "ok": true }))
        }
        Ask::Tidy => {
            let _ = tx.send(Event::Tidy);
            Ok(json!({ "ok": true }))
        }
        Ask::Validate { snapshots, full } => {
            let ids: Vec<Id> = snapshots.iter().filter_map(|h| Id::from_hex(h)).collect();
            let _ = tx.send(Event::Validate(ids, full));
            Ok(json!({ "ok": true }))
        }
        Ask::Delete { snapshots, unfinished } => {
            let ids: Vec<Id> = snapshots.iter().filter_map(|h| Id::from_hex(h)).collect();
            let _ = tx.send(Event::Delete(ids, unfinished));
            Ok(json!({ "ok": true }))
        }
        Ask::EraseAll => {
            shared.cancel.store(true, Relaxed);
            olo_net::nudge();
            let _ = tx.send(Event::Erase);
            Ok(json!({ "ok": true }))
        }
        Ask::LookAt => {
            let target = shared.settings.lock().map(|s| s.target.clone()).unwrap_or_default();
            let w = look_at(&target)?;
            serde_json::to_value(w).map_err(|e| e.to_string())
        }
        Ask::ExportKey => {
            let key = load_key()?;
            Ok(json!({ "key_hex": key.to_hex() }))
        }
        Ask::ListDir { snapshot, path } => list_dir(shared, limits, &snapshot, &path),
        Ask::CheckExists { paths } => {
            let home = host::home_dir();
            let existing: Vec<String> = paths.into_iter().filter(|p| host::expand(p, &home).symlink_metadata().is_ok()).collect();
            Ok(json!({ "existing": existing }))
        }
        Ask::Restore { snapshot, pairs } => start_restore(shared.clone(), limits.clone(), snapshot, pairs),
        Ask::StopRestore => {
            if let Ok(slot) = shared.restore_cancel.lock()
                && let Some(c) = slot.as_ref()
            {
                c.store(true, Relaxed);
            }
            Ok(json!({ "ok": true }))
        }
        Ask::Upgrade => {
            shared.upgrade.store(true, Relaxed);
            if !shared.erasing.load(Relaxed) {
                shared.cancel.store(true, Relaxed);
                olo_net::nudge();
            }
            let _ = tx.send(Event::Upgrade);
            let _ = shared.wait_stopped(Duration::from_secs(30));
            Ok(json!({ "upgrading": true }))
        }
        Ask::StopService => {
            shared.stop_service.store(true, Relaxed);
            shared.cancel.store(true, Relaxed);
            olo_net::nudge();
            let _ = tx.send(Event::StopService);
            let _ = shared.wait_stopped(Duration::from_secs(10));
            Ok(json!({ "stopped": true }))
        }
    }
}

// ---- `ctl`, `watch`, `status`, `keep` ----------------------------------

fn ctl() -> ExitCode {
    let mut line = String::new();
    if let Err(e) = io::stdin().take(host::MOST_SAID as u64).read_to_string(&mut line) {
        eprintln!("olo-diskbackup-host: {e}");
        return ExitCode::FAILURE;
    }
    let line = line.trim();
    if line.is_empty() {
        eprintln!("olo-diskbackup-host: empty request");
        return ExitCode::FAILURE;
    }
    let mut stream = match UnixStream::connect(host::socket()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("olo-diskbackup-host: service not running: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = writeln!(stream, "{line}") {
        eprintln!("olo-diskbackup-host: {e}");
        return ExitCode::FAILURE;
    }
    match host::read_said(&stream, Duration::from_secs(60)) {
        Ok(reply) if !reply.trim().is_empty() => {
            print!("{reply}");
            ExitCode::SUCCESS
        }
        Ok(_) => {
            eprintln!("olo-diskbackup-host: empty reply");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("olo-diskbackup-host: {e}");
            ExitCode::FAILURE
        }
    }
}

fn watch() -> ExitCode {
    let mut stream = match UnixStream::connect(host::socket()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("olo-diskbackup-host: service not running: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = writeln!(stream, r#"{{"do":"watch"}}"#) {
        eprintln!("olo-diskbackup-host: {e}");
        return ExitCode::FAILURE;
    }
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        if writeln!(out, "{line}").is_err() || out.flush().is_err() {
            break;
        }
    }
    ExitCode::SUCCESS
}

fn status_cli() -> ExitCode {
    let mut stream = match UnixStream::connect(host::socket()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("olo-diskbackup-host: not running ({e})");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = writeln!(stream, r#"{{"do":"status"}}"#) {
        eprintln!("olo-diskbackup-host: {e}");
        return ExitCode::FAILURE;
    }
    match host::read_said(&stream, Duration::from_secs(10)) {
        Ok(reply) => {
            print!("{reply}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("olo-diskbackup-host: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Returns true iff `exe` belongs to an `olo-diskbackup-host` binary (including
/// versioned copies like `olo-diskbackup-host-<hash>` or ` (deleted)`).
fn is_backup_host_exe(exe: &Path) -> bool {
    let Some(name) = exe.file_name().and_then(OsStr::to_str) else { return false };
    let name = name.strip_suffix(" (deleted)").unwrap_or(name);
    name == "olo-diskbackup-host" || name.starts_with("olo-diskbackup-host-")
}

/// Terminate any older `olo-diskbackup-host` processes belonging to this user,
/// strictly filtering by `/proc/<pid>/exe` so unrelated processes are never touched.
fn keep_only_self() {
    let me = std::process::id();
    let Ok(rd) = fs::read_dir("/proc") else { return };
    for entry in rd.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
        if pid == me {
            continue;
        }
        let Ok(exe) = fs::read_link(entry.path().join("exe")) else { continue };
        if is_backup_host_exe(&exe) {
            // SAFETY: signaling another instance of our own binary owned by this user.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/no_sources/mod.rs"]
mod no_sources;

#[cfg(test)]
fn try_backup(settings: &Settings, open: &mut Option<Opened>, sources: olo_diskbackup::backup::Sources) -> Result<(), String> {
    let limits = Limits::new(None);
    let shared = Shared::new(settings.clone(), State::default(), BTreeMap::new(), Vec::new(), limits.up.clone(), Arc::new(AtomicBool::new(false)));
    back_up(&shared, settings, open, &limits, &shared.cancel, &Progress::default(), sources).map(|_| ())
}
