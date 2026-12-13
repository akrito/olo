//! A replacement keeps the session's signal mask. A detached app starts with none blocked.

use std::{io::Write as _, process::Command};

#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

#[test]
fn a_self_exec_keeps_sigpipe_ignored_and_passes_the_new_environment() {
    const CHILD: &str = "OLO_TEST_SELF_EXEC";
    if std::env::var_os(CHILD).is_some() {
        let refused = olo_xdg::exec_self(Command::new("/dev/null/missing").current_dir("/"));
        assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);
        let err = olo_xdg::exec_self(&Command::new("/dev/null/missing"));
        assert_eq!(err.kind(), std::io::ErrorKind::NotADirectory);
        let (_, mut writer) = std::io::pipe().unwrap();
        assert_eq!(writer.write(b"x").unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);

        // A Rust replacement would set SIGPIPE back to ignored at startup.
        let mut next = Command::new(if cfg!(target_os = "linux") { "sh" } else { "/bin/sh" });
        next.env_remove(CHILD).env("DISPLAY_NAME", "Blue").args(["-c", r#"
            test -z "${OLO_TEST_SELF_EXEC+x}" && test "$DISPLAY_NAME" = "$1" || exit 1
            kill -PIPE $$ && exit 42
        "#, "next", "Blue"]);
        panic!("could not execute the stand-in: {}", olo_xdg::exec_self(&next));
    }
    let status = Command::new(std::env::current_exe().unwrap()).arg("a_self_exec_keeps").env(CHILD, "1").env("DISPLAY_NAME", "Amber").env("PATH", "/bin").status().unwrap();
    // A child that ran no matching test would return zero.
    assert_eq!(status.code(), Some(42), "the upgrade child ended with {status}");
}

#[cfg(target_os = "linux")]
#[test]
fn detached_apps_start_with_no_signals_blocked() {
    use std::{fs, os::unix::net::UnixDatagram, path::PathBuf, time::Duration};

    fn blocked() -> u64 {
        let status = fs::read_to_string("/proc/thread-self/status").unwrap();
        let mask = status.lines().find_map(|line| line.strip_prefix("SigBlk:")).unwrap().trim();
        u64::from_str_radix(mask, 16).unwrap()
    }

    const TEST: &str = "detached_apps_start_with_no_signals_blocked";
    let invoked = PathBuf::from(std::env::args_os().next().unwrap());
    if invoked.ends_with("olo-report-mask") {
        UnixDatagram::unbound().unwrap().send_to(&blocked().to_ne_bytes(), invoked.with_extension("sock")).unwrap();
        return;
    }

    // Only the disposable launching thread takes the login worker's mask.
    std::thread::spawn(|| {
        let signals = [libc::SIGCHLD, libc::SIGHUP, libc::SIGUSR1, libc::SIGUSR2, libc::SIGTERM, libc::SIGINT, libc::SIGIO];
        // SAFETY: a local set, applied to this thread alone.
        unsafe {
            let mut set = std::mem::zeroed();
            assert_eq!(libc::sigemptyset(&mut set), 0);
            for signal in signals {
                assert_eq!(libc::sigaddset(&mut set, signal), 0);
            }
            assert_eq!(libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut()), 0);
        }
        let original = signals.iter().fold(0_u64, |mask, sig| mask | 1 << (sig - 1));
        assert_eq!(blocked(), original);

        // The olo- name keeps the probe out of the systemd scope launcher.
        let dir = test_dir::with_limit("mask-", 107 - "/olo-report-mask.sock".len());
        let probe = dir.path().join("olo-report-mask");
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &probe).unwrap();
        let socket = UnixDatagram::bind(probe.with_extension("sock")).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let report = |route: &str| {
            assert_eq!(blocked(), original, "launcher after {route}");
            let mut bytes = [0; 8];
            assert_eq!(socket.recv(&mut bytes).unwrap(), bytes.len());
            let mask = u64::from_ne_bytes(bytes);
            eprintln!("{route} SigBlk {mask:016x}, launcher {original:016x}");
            mask
        };

        let entry = dir.path().join("probe.desktop");
        let program = probe.to_str().unwrap();
        let quoted = program.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%");
        fs::write(&entry, format!("[Desktop Entry]\nType=Application\nName=Probe\nExec=\"{quoted}\" --exact {TEST}\n")).unwrap();
        let entry = olo_xdg::desktop_entry::parse_file(&entry).unwrap();
        let argv = olo_xdg::open::launch_line(&entry).unwrap();
        assert_eq!(argv[0], probe.as_os_str());
        olo_xdg::open::spawn_app(&argv, &entry.id).unwrap();
        let desktop = report("desktop");

        let quoted = program.replace('\'', "'\\''");
        olo_xdg::spawn_detached(&format!("exec '{quoted}' --exact {TEST}")).unwrap();
        let shell = report("shell");

        let missing = dir.path().join("olo-missing").into_os_string();
        assert_eq!(olo_xdg::open::spawn_app(&[missing], &entry.id).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        assert_eq!(blocked(), original, "launcher after failed exec");
        eprintln!("failed exec, launcher {original:016x}");
        assert_eq!((desktop, shell), (0, 0));
    })
    .join()
    .unwrap();
}

/// The session needs SIGIO blocked even before the new main starts. Pool's
/// keeper takes its five signals from a signalfd. Exercise both sets on the
/// thread that calls exec, with a stand-in that reports its own mask.
#[cfg(target_os = "linux")]
#[test]
fn a_self_exec_preserves_the_same_signal_mask_as_command_exec() {
    use std::os::unix::process::CommandExt as _;

    const CHILD: &str = "OLO_TEST_EXEC_MASK";
    let signals = [libc::SIGHUP, libc::SIGINT, libc::SIGUSR1, libc::SIGUSR2, libc::SIGTERM, libc::SIGCHLD, libc::SIGIO, libc::SIGURG];
    if let Ok(route) = std::env::var(CHILD) {
        // SAFETY: a local signal set, applied only to this test child's calling thread.
        unsafe {
            let mut set = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for sig in signals {
                libc::sigaddset(&mut set, sig);
            }
            assert_eq!(libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut()), 0);
        }
        let mut next = Command::new("/bin/cat");
        next.arg("/proc/self/status");
        let error = if route == "std" { next.exec() } else { olo_xdg::exec_self(&next) };
        panic!("could not run the stand-in: {error}");
    }

    let expected = signals.iter().fold(0_u64, |mask, sig| mask | 1 << (sig - 1));
    for route in ["std", "xdg"] {
        let child = Command::new(std::env::current_exe().unwrap()).arg("a_self_exec_preserves").env(CHILD, route).output().unwrap();
        assert!(child.status.success(), "{route} ended with {}", child.status);
        let status = String::from_utf8(child.stdout).unwrap();
        let mask = status.lines().find_map(|line| line.strip_prefix("SigBlk:")).unwrap().trim();
        eprintln!("{route} SigBlk {mask}");
        assert_eq!(u64::from_str_radix(mask, 16).unwrap(), expected, "{route}");
    }
}
