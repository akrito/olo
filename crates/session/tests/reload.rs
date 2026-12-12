//! A services request must reach the session even while its main thread
//! is waiting for the old window server to exit.
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    process::{Command, Stdio},
    sync::{Mutex, mpsc},
    time::Duration,
};

use olo_protocol::services::{Ask, Said, socket_path};

#[path = "../../../tools/dev/test_dir.rs"]
pub mod test_dir;

const HANG_GUARD: Duration = Duration::from_secs(75);

// A sibling test that forks while we write an executable gives its
// child a copy of the writer until exec. Even after we close ours,
// starting that program can then fail with ETXTBSY.
static EXECUTABLES: Mutex<()> = Mutex::new(());

struct Session {
    pid: i32,
    home: std::path::PathBuf,
    display: String,
    server: i32,
    gate: std::process::ChildStdin,
    lines: std::io::Lines<BufReader<std::process::ChildStdout>>,
}

impl Session {
    fn signal(&self, sig: i32) {
        // Address our child's main thread so even the version with
        // unmasked workers reaches reload before the first SIGIO.
        // SAFETY: the child is ours and has not been reaped.
        unsafe { assert_eq!(libc::syscall(libc::SYS_tgkill, self.pid, self.pid, sig), 0) }
    }

    fn connect(&self) -> UnixStream {
        UnixStream::connect(socket_path(&self.home, &self.display)).unwrap()
    }

    fn line(&mut self) -> String {
        self.lines.next().expect("session or server stopped").unwrap()
    }

    fn stop_server(&mut self) {
        assert_eq!(self.line(), "stopping");
        writeln!(self.gate, "go").unwrap();
    }

    fn replacement(&mut self) {
        self.stop_server();
        self.started();
    }

    fn started(&mut self) {
        let line = self.line();
        let (display, server) = line.split_once(' ').unwrap();
        assert_eq!(display, self.display);
        let next = server.parse().unwrap();
        assert_ne!(self.server, next);
        self.server = next;
        // The session passes only Wayland and IPC. The test runner can
        // pass its own socket through both execs. Skip it only when the
        // descriptor and socket inode both match ours.
        let mut sockets = 0;
        for entry in fs::read_dir(format!("/proc/{next}/fd")).unwrap() {
            let entry = entry.unwrap();
            let Ok(target) = fs::read_link(entry.path()) else { continue };
            if target.as_os_str().as_encoded_bytes().starts_with(b"socket:") {
                let ours = std::path::Path::new("/proc/self/fd").join(entry.file_name());
                if !fs::read_link(ours).is_ok_and(|p| p == target) {
                    sockets += 1;
                }
            }
        }
        assert_eq!(sockets, 2, "a session socket leaked to the window server");
    }

    // The replacement tells us it reached exec. It cannot run the
    // session's resume code until we write to a separate pipe.
    fn install(&self, marker: &str, mode: u32) {
        let session = self.home.join("olo-session");
        fs::rename(&session, self.home.join("next")).unwrap();
        let pipe = std::ffi::CString::new(self.home.join("go").as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a terminated path in our private runtime folder.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        let _writing = EXECUTABLES.lock().unwrap_or_else(|e| e.into_inner());
        fs::write(&session, format!("#!/bin/sh\n# {marker}\necho replacing\nread -r go < \"$HOME/go\"\nexec \"$HOME/next\" \"$@\"\n")).unwrap();
        fs::set_permissions(session, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn resume(&mut self) {
        fs::write(self.home.join("go"), "resume\n").unwrap();
        self.replacement();
    }
}

fn answer(reader: &mut BufReader<UnixStream>) -> Said {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    serde_json::from_str(&line).expect("a complete services reply")
}

fn server(reader: &mut BufReader<UnixStream>) -> i32 {
    let Said::Services { services } = answer(reader) else { panic!("expected services") };
    services.iter().find(|s| s.window_server).unwrap().pid
}

fn with_session(check: impl FnOnce(&mut Session) + Send + 'static) {
    let dir = test_dir::with_limit("reload-", 107 - "/olo-session-wayland-256.sock".len());
    let home = dir.path();
    // Give the real session a stand-in for its sibling olo-app-server.
    // It tells us when reload has sent TERM, then waits for our line.
    let session = home.join("olo-session");
    let exe = env!("CARGO_BIN_EXE_olo-session");
    let preparing = EXECUTABLES.lock().unwrap_or_else(|e| e.into_inner());
    if fs::hard_link(exe, &session).is_err() {
        fs::copy(exe, &session).unwrap();
    }
    let server = home.join("olo-app-server");
    fs::write(&server, "#!/bin/sh\ntrap 'echo stopping; read -r go; exit 0' TERM\necho \"$WAYLAND_DISPLAY $$\"\nread -r end\n").unwrap();
    fs::set_permissions(server, fs::Permissions::from_mode(0o700)).unwrap();
    // The priority lookup starts D-Bus workers even if the bus is down.
    let bus = format!("unix:path={}/bus", home.display());
    let mut child = Command::new(session)
        .args(["--headless", "1280x800", "--no-shell"])
        .env_clear()
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("XDG_RUNTIME_DIR", home)
        .env("DBUS_SYSTEM_BUS_ADDRESS", &bus)
        .env("DBUS_SESSION_BUS_ADDRESS", &bus)
        .env("OLO_NO_WAYLAND_PROXY", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    drop(preparing);
    let pid = child.id() as i32;
    let gate = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let (tx, rx) = mpsc::channel();
    let home = home.to_owned();
    let worker = std::thread::spawn(move || {
        let line = lines.by_ref().map(Result::unwrap).find(|s| s.starts_with("wayland-")).expect("the first server");
        let (display, old) = line.split_once(' ').unwrap();
        let mut s = Session { pid, home, display: display.to_owned(), server: old.parse().unwrap(), gate, lines };
        check(&mut s);
        s.signal(libc::SIGTERM);
        s.stop_server();
        assert!(s.lines.next().is_none());
        tx.send(()).unwrap();
    });
    let done = rx.recv_timeout(HANG_GUARD);
    if done.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    assert_ne!(done, Err(mpsc::RecvTimeoutError::Timeout), "session stalled");
    worker.join().unwrap();
    assert!(status.success(), "session ended with {status}");
}

#[test]
fn services_during_reload_report_the_replacement_server() {
    with_session(|s| {
        s.signal(libc::SIGHUP);
        assert_eq!(s.line(), "stopping");
        let exposed = exposed_threads(s.pid);
        let mut request = s.connect();
        let sent = writeln!(request, "{}", serde_json::to_string(&Ask::List).unwrap());
        writeln!(s.gate, "go").unwrap();
        s.started();
        assert!(exposed.is_empty(), "session threads left signals unblocked: {exposed:?}");
        sent.unwrap();
        assert_eq!(server(&mut BufReader::new(request)), s.server);
    });
}

const LISTENER: &str = "olo-session/services-listener/1";

#[test]
fn a_request_between_exec_and_resume_reaches_the_new_server() {
    with_session(|s| {
        s.install(LISTENER, 0o700);
        s.signal(libc::SIGHUP);
        assert_eq!(s.line(), "replacing");
        let mut during = s.connect();
        during.write_all(b"{\"do\":\"list\"}\n").unwrap();
        s.resume();
        assert_eq!(server(&mut BufReader::new(during)), s.server);
    });
}

#[test]
fn a_failed_exec_keeps_the_listener_private_and_working() {
    with_session(|s| {
        let mut watch = BufReader::new(s.connect());
        watch.get_mut().write_all(b"{\"do\":\"watch\"}\n").unwrap();
        assert_eq!(server(&mut watch), s.server);
        s.install(CLIENTS, 0o600);
        s.signal(libc::SIGHUP);
        s.replacement();
        assert_eq!(server(&mut watch), s.server);
        let mut after = s.connect();
        after.write_all(b"{\"do\":\"list\"}\n").unwrap();
        assert_eq!(server(&mut BufReader::new(after)), s.server);
    });
}

#[test]
fn an_older_replacement_binds_without_inheriting_a_stale_socket() {
    with_session(|s| {
        s.install("", 0o700);
        s.signal(libc::SIGHUP);
        assert_eq!(s.line(), "replacing");
        assert!(UnixStream::connect(socket_path(&s.home, &s.display)).is_err());
        s.resume();
        let mut after = s.connect();
        after.write_all(b"{\"do\":\"list\"}\n").unwrap();
        assert_eq!(server(&mut BufReader::new(after)), s.server);
    });
}

const CLIENTS: &str = "olo-session/services-listener/1 olo-session/services-clients/1";

#[test]
fn restarting_the_server_answers_the_batch_and_keeps_the_watch_and_partial_line() {
    with_session(|s| {
        let mut watch = BufReader::new(s.connect());
        watch.get_mut().write_all(b"{\"do\":\"watch\"}\n{\"do\":\"li").unwrap();
        assert_eq!(server(&mut watch), s.server);

        s.install(CLIENTS, 0o700);
        let mut batch = BufReader::new(s.connect());
        batch.get_mut().write_all(b"{\"do\":\"restart\",\"program\":\"olo-app-server\"}\n{\"do\":\"list\"}\n").unwrap();
        assert_eq!(s.line(), "replacing");
        s.resume();
        assert_eq!(server(&mut batch), s.server);
        assert_eq!(server(&mut batch), s.server);
        assert_eq!(batch.read_line(&mut String::new()).unwrap(), 0, "duplicate reply");
        assert_eq!(server(&mut watch), s.server);
        watch.get_mut().write_all(b"st\"}\n").unwrap();
        assert_eq!(server(&mut watch), s.server);
    });
}

#[test]
fn a_damaged_record_drops_the_old_clients_but_keeps_the_session() {
    with_session(|s| {
        let mut watch = BufReader::new(s.connect());
        watch.get_mut().write_all(b"{\"do\":\"watch\"}\n").unwrap();
        assert_eq!(server(&mut watch), s.server);
        s.install(CLIENTS, 0o700);
        s.signal(libc::SIGHUP);
        assert_eq!(s.line(), "replacing");
        let state = fs::read_dir(format!("/proc/{}/fd", s.pid))
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| fs::read_link(p).is_ok_and(|l| l.to_string_lossy().starts_with("/memfd:olo-services ")))
            .expect("client handoff");
        fs::OpenOptions::new().write(true).open(state).unwrap().set_len(1).unwrap();
        s.resume();
        assert_eq!(watch.read_line(&mut String::new()).unwrap(), 0);
        let mut after = s.connect();
        after.write_all(b"{\"do\":\"list\"}\n").unwrap();
        assert_eq!(server(&mut BufReader::new(after)), s.server);
    });
}

// The listener is armed. Outside sigtimedwait even the main
// thread must block the signals it takes there.
fn exposed_threads(pid: i32) -> Vec<String> {
    let signals = [libc::SIGCHLD, libc::SIGHUP, libc::SIGUSR1, libc::SIGUSR2, libc::SIGTERM, libc::SIGINT, libc::SIGIO];
    let required = signals.iter().fold(0_u64, |mask, sig| mask | (1 << (sig - 1)));
    let mut exposed = Vec::new();
    for task in fs::read_dir(format!("/proc/{pid}/task")).unwrap() {
        let task = task.unwrap();
        let status = match fs::read_to_string(task.path().join("status")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue, // thread exited
            result => result.unwrap(),
        };
        let blocked = status.lines().find_map(|s| s.strip_prefix("SigBlk:")).unwrap();
        if u64::from_str_radix(blocked.trim(), 16).unwrap() & required != required {
            exposed.push(format!("{:?} {} {blocked}", task.file_name(), status.lines().next().unwrap()));
        }
    }
    exposed
}
