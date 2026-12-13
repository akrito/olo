//! `olo-diskbackup --set-up-drive ID SECRET` against a Google of our own:
//! the consent page's address said, the browser's answer taken at the
//! loopback address, the folder made, a backup made there; then the
//! service backs up to it. All in a sandbox (its own HOME, settings, state,
//! key and sign-in: `OLO_DISKBACKUP_*`), no browser opened.

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[path = "../../../crates/diskbackup/tests/support/google.rs"]
mod google;

fn sandboxed(cmd: &mut Command, base: &Path, api: &str) {
    cmd.env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", base.join("home"))
        .env("XDG_CONFIG_HOME", base.join("config"))
        .env("XDG_CACHE_HOME", base.join("cache"))
        .env("XDG_STATE_HOME", base.join("state"))
        .env("XDG_RUNTIME_DIR", base.join("run"))
        .env("OLO_DISKBACKUP_DIR", base.join("run"))
        .env("OLO_DISKBACKUP_KEY", "11".repeat(32))
        .env("OLO_DISKBACKUP_GOOGLE_API", api)
        .env("OLO_DISKBACKUP_GOOGLE", r#"{"client":{"id":"123.apps.googleusercontent.com","secret":"GOCSPX-secret"},"refresh_token":"the-refresh"}"#);
}

/// A program the test started, ended however the test ends, a failed
/// assert too (a service left running outlived its test by hours,
/// 2026-11-18: an assert before its `kill`).
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for_state(base: &Path, ready: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
    const HANG_GUARD: Duration = Duration::from_secs(75);
    let path = base.join("run/olo-diskbackup.json");
    let (changed, events) = std::sync::mpsc::channel();
    let _watch = olo_kit_base::watch::watch([path.clone()], move |_| {
        let _ = changed.send(());
    })
    .unwrap();
    let until = Instant::now() + HANG_GUARD;
    loop {
        let state = serde_json::from_slice(&std::fs::read(&path).unwrap_or_default()).unwrap_or_default();
        if ready(&state) {
            return state;
        }
        let left = until.checked_duration_since(Instant::now()).expect("service did not publish its state");
        events.recv_timeout(left).unwrap_or_else(|e| panic!("service state {state}: {e}"));
    }
}

#[test]
fn set_up_then_back_up() {
    let scratch = test_dir::with_limit("db-", 107 - "/run/olo-diskbackup.sock".len());
    let base = scratch.path();
    for d in ["home/docs", "config", "cache", "state", "run"] {
        std::fs::create_dir_all(base.join(d)).unwrap();
    }
    std::fs::write(base.join("home/docs/note.txt"), "to Drive").unwrap();
    let g = Arc::new(Mutex::new(google::Google::default()));
    let api = google::serve(g.clone());
    let exe = env!("CARGO_BIN_EXE_olo-diskbackup");

    let mut cmd = Command::new(exe);
    cmd.args(["--set-up-drive", "123.apps.googleusercontent.com", "GOCSPX-secret"]).stdout(Stdio::piped()).stderr(Stdio::null());
    sandboxed(&mut cmd, base, &api);
    let mut child = Running(cmd.spawn().unwrap());
    let mut out = BufReader::new(child.0.stdout.take().unwrap());
    // The consent page's address, said.
    let url = loop {
        let mut line = String::new();
        assert!(out.read_line(&mut line).unwrap() > 0, "no address said");
        if let Some(u) = line.trim().strip_prefix(&format!("{api}/auth?")) {
            break u.to_owned();
        }
    };
    let param = |k: &str| google::unescape(url.split(&format!("{k}=")).nth(1).unwrap().split('&').next().unwrap());
    let (state, redirect) = (param("state"), param("redirect_uri"));
    // The browser, sent back.
    let mut s = TcpStream::connect(redirect.trim_start_matches("http://")).unwrap();
    s.write_all(format!("GET /?state={state}&code=the-code HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).unwrap();
    let mut page = String::new();
    s.read_to_string(&mut page).unwrap();
    assert!(page.contains("Signed in"), "{page}");
    let mut rest = String::new();
    out.read_to_string(&mut rest).unwrap();
    assert!(child.0.wait().unwrap().success(), "{rest}");
    assert!(rest.contains("Backing up to Google Drive (me@example.com)"), "{rest}");
    let settings: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(base.join("run/diskbackup-settings.json")).unwrap()).unwrap();
    assert_eq!(settings["target"]["kind"], "google-drive");
    assert_eq!(settings["target"]["account"], "me@example.com");
    assert!(g.lock().unwrap().files.values().any(|f| f.0 == "config"), "the backup made in Drive");

    // The service backs up to it.
    let mut cmd = Command::new(exe);
    cmd.arg("--service").stdout(Stdio::null()).stderr(Stdio::null());
    sandboxed(&mut cmd, base, &api);
    let service = Running(cmd.spawn().unwrap());
    let state = wait_for_state(base, |st| st["last_ok"].is_number());
    drop(service);
    assert!(state["last_ok"].is_number(), "{state}");
    assert!(state["target"].as_str().unwrap_or("").contains("Google Drive"), "{state}");
    assert!(g.lock().unwrap().files.values().any(|f| f.0.starts_with("snapshots/")), "a snapshot in Drive");

    // Paused, and the service started again (as an upgrade re-executes
    // it): the backups are still listed, read with nothing moved (they
    // vanished from DiskBackup's window, 2026-11-18: a paused service
    // never read them).
    let path = base.join("run/diskbackup-settings.json");
    let mut s: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    s["enabled"] = false.into();
    std::fs::write(&path, s.to_string()).unwrap();
    let uploads = g.lock().unwrap().files.len();
    let mut cmd = Command::new(exe);
    cmd.arg("--service").stdout(Stdio::null()).stderr(Stdio::null());
    sandboxed(&mut cmd, base, &api);
    let service = Running(cmd.spawn().unwrap());
    let state = wait_for_state(base, |st| st["why"] == "turned off" && st["read"].is_number() && st["pid"] == service.0.id());
    assert!(state["read"].is_number(), "read while paused: {state}");
    let mut sock = std::os::unix::net::UnixStream::connect(base.join("run/olo-diskbackup.sock")).unwrap();
    sock.write_all(b"{\"type\":\"snapshots\"}\n").unwrap();
    let mut line = String::new();
    BufReader::new(&sock).read_line(&mut line).unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    drop(service);
    assert_eq!((reply["read"].as_bool(), reply["snapshots"].as_array().map(Vec::len)), (Some(true), Some(1)), "{reply}");
    assert_eq!(g.lock().unwrap().files.len(), uploads, "nothing written while paused");
}

/// A Google of our own for trying the app's setup window by hand (headless):
/// served for `OLO_FAKE_GOOGLE_SECONDS` (120), its address written to
/// `OLO_FAKE_GOOGLE_AT`, each request answered after
/// `OLO_FAKE_GOOGLE_LATENCY_MS`.
#[test]
#[ignore]
fn serve_google() {
    // (`OLO_FAKE_GOOGLE_LATENCY_MS`: each request that slow, as Google's.)
    let latency = std::env::var("OLO_FAKE_GOOGLE_LATENCY_MS").ok().and_then(|m| m.parse().ok()).map(Duration::from_millis).unwrap_or_default();
    let api = google::serve(Arc::new(Mutex::new(google::Google { latency, ..Default::default() })));
    let scratch = test_dir::new("google-");
    let address = std::env::var_os("OLO_FAKE_GOOGLE_AT").map(PathBuf::from).unwrap_or_else(|| scratch.path().join("address"));
    std::fs::write(&address, &api).unwrap();
    eprintln!("Google test server address in {}", address.display());
    let secs = std::env::var("OLO_FAKE_GOOGLE_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(120);
    std::thread::sleep(Duration::from_secs(secs));
}

/// Backing up to the Drive of a Google account connected to Olo
/// (`--set-up-drive-account`, what the Google grid's DiskBackup tick and
/// the Back Up to Google Drive window do): signed in through the
/// account's own app (Olo's list of accounts and its sign-in, here a
/// test's own), the folder made, a backup made there, the account ticked
/// for DiskBackup; one that isn't connected refused, saying where to
/// connect it; then `--disconnect-drive`: no target, unticked, the
/// backups in Drive left as they are.
#[test]
fn set_up_drive_account_then_disconnect() {
    let scratch = test_dir::with_limit("db-", 107 - "/run/olo-diskbackup.sock".len());
    let base = scratch.path();
    for d in ["home/docs", "config", "cache", "state", "run", "google"] {
        std::fs::create_dir_all(base.join(d)).unwrap();
    }
    let list = base.join("google/accounts.json");
    std::fs::write(&list, r#"[{"address":"me@example.com","services":["mail"],"scopes":["https://mail.google.com/","https://www.googleapis.com/auth/drive.file"]}]"#).unwrap();
    std::fs::write(base.join("google/me@example.com.json"), r#"{"client":{"id":"123.apps.googleusercontent.com","secret":"GOCSPX-secret"},"refresh_token":"the-refresh"}"#).unwrap();
    let g = Arc::new(Mutex::new(google::Google::default()));
    let api = google::serve(g.clone());
    let run = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_olo-diskbackup"));
        cmd.args(args);
        sandboxed(&mut cmd, base, &api);
        // (Olo's own list and sign-ins, not DiskBackup's from before.)
        cmd.env_remove("OLO_DISKBACKUP_GOOGLE").env("OLO_GOOGLE_ACCOUNTS", &list).env("OLO_GOOGLE_SECRETS", base.join("google"));
        cmd.output().unwrap()
    };
    let out = run(&["--set-up-drive-account", "ME@example.com"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said}{}", String::from_utf8_lossy(&out.stderr));
    assert!(said.contains("Backing up to Google Drive (me@example.com)"), "{said}");
    let settings = || -> serde_json::Value { serde_json::from_str(&std::fs::read_to_string(base.join("run/diskbackup-settings.json")).unwrap()).unwrap() };
    assert_eq!((settings()["target"]["kind"].as_str(), settings()["target"]["account"].as_str()), (Some("google-drive"), Some("me@example.com")));
    assert!(g.lock().unwrap().files.values().any(|f| f.0 == "config"), "the backup made in Drive");
    let services = || -> serde_json::Value { serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&list).unwrap()).unwrap()[0]["services"].clone() };
    assert_eq!(services(), serde_json::json!(["mail", "diskbackup"]));
    // One that isn't connected: refused, nothing changed.
    let out = run(&["--set-up-drive-account", "someone@example.org"]);
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("isn't connected to Olo"), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(settings()["target"]["account"].as_str(), Some("me@example.com"));
    // Disconnected: no target, unticked; what's in Drive stays.
    let out = run(&["--disconnect-drive"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("no longer backs up to me@example.com’s Google Drive"));
    assert_eq!(settings()["target"]["kind"].as_str(), Some("none"));
    assert_eq!(services(), serde_json::json!(["mail"]));
    assert!(g.lock().unwrap().files.values().any(|f| f.0 == "config"), "the backups there stay");
}
