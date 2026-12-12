//! Exercise both sides of exec in a child of the test.
//! A child that ran no matching test would return zero. Expect 42 instead.

use std::{io::Write as _, process::Command};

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
    assert_eq!(status.code(), Some(42), "the upgrade child ended with {status}");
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
