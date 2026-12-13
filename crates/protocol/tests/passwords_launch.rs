//! Use the test executable for the session, both children and a program
//! each starts. Take the launch environment before any test threads run.
use std::{
    env,
    os::fd::{AsFd, AsRawFd},
    process::Command,
};

use olo_protocol::passwords_link::{Link, Message, Role};
use rustix::io::{FdFlags, fcntl_getfd};

const NAME: &str = "OLO_PASSWORDS_FD";

fn wait(link: &Link) {
    const HANG_GUARD_MS: i32 = 75_000;
    let mut fd = libc::pollfd { fd: link.as_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: the pollfd names the live socket.
    assert_eq!(unsafe { libc::poll(&mut fd, 1, HANG_GUARD_MS) }, 1, "hang guard waiting for a private packet");
}

fn main() {
    let exe = env::current_exe().unwrap();
    match env::args().nth(1).as_deref() {
        Some(child @ ("server" | "passwords")) => {
            let launcher = exe.file_name().unwrap().to_str().unwrap();
            // SAFETY: the launcher below passed one socket to this main.
            let link = unsafe { Link::inherited(launcher) }.unwrap();
            let role = if child == "server" { Role::Server } else { Role::Passwords };
            wait(&link);
            let direct = link.accept(role).unwrap();
            let mut helper = Command::new(exe);
            helper.arg("helper");
            let mut private = env::var_os(NAME).is_none();
            for fd in [&link, &direct] {
                private &= fcntl_getfd(fd).unwrap().contains(FdFlags::CLOEXEC);
                helper.arg(std::fs::read_link(format!("/proc/self/fd/{}", fd.as_fd().as_raw_fd())).unwrap());
            }
            let status = helper.status().unwrap();
            assert!(private && status.success(), "{child} passed its connection on");
            if role == Role::Passwords {
                direct.send(Message::Ready).unwrap();
            } else {
                wait(&direct);
                assert!(matches!(direct.receive(), Ok(Message::Ready)));
            }
        }
        Some("helper") => {
            let sockets: Vec<_> = env::args_os().skip(2).map(std::path::PathBuf::from).collect();
            let kept = std::fs::read_dir("/proc/self/fd").unwrap().flatten().any(|f| std::fs::read_link(f.path()).is_ok_and(|path| sockets.contains(&path)));
            assert_eq!((kept, env::var_os(NAME).is_some()), (false, false));
        }
        _ if env::args().any(|a| a == "--ignored") => (),
        _ => {
            let dir = tempfile::tempdir().unwrap();
            let launch = |role: &str| {
                let mut cmd = Command::new(&exe);
                cmd.env_clear()
                    .arg(role)
                    .env("HOME", dir.path())
                    .env("TMPDIR", dir.path())
                    .env("XDG_RUNTIME_DIR", dir.path())
                    .env("WAYLAND_DISPLAY", "sample")
                    .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}/bus", dir.path().display()))
                    .env("DBUS_SYSTEM_BUS_ADDRESS", format!("unix:path={}/none", dir.path().display()));
                Link::spawn(cmd).unwrap()
            };
            let (mut server, a) = launch("server");
            let (mut passwords, b) = launch("passwords");
            Link::introduce(&a, &b, 1).unwrap();
            let results = [server.wait().unwrap(), passwords.wait().unwrap()];
            assert!(results.iter().all(|s| s.success()));
        }
    }
}
