//! Wait for a child within the same hang guard as the rest of a test.

use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    process::{Child, ExitStatus},
    time::Instant,
};

pub fn wait(child: &mut Child, deadline: Instant) -> ExitStatus {
    if let Some(status) = child.try_wait().unwrap() {
        return status;
    }
    // SAFETY: the child has not been reaped. A successful pidfd_open
    // returns a new descriptor owned by this function.
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id(), 0) } as i32;
    if raw >= 0 {
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mut poll = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            // SAFETY: poll has one writable entry and fd stays open.
            let n = unsafe { libc::poll(&mut poll, 1, left.as_millis().try_into().unwrap_or(i32::MAX)) };
            if n > 0 && poll.revents & libc::POLLIN != 0 {
                return child.wait().unwrap();
            }
            if n >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                break;
            }
        }
    }
    let _ = child.kill();
    let status = child.wait().unwrap();
    if !std::thread::panicking() {
        panic!("could not reap the child within the test's hang guard");
    }
    status
}
