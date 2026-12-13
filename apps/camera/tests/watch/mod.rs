//! Camera's tests wait on folders: a stand-in camera marks that it is
//! streaming with a file beside it (`.KEY.streaming`), and a capture is
//! a file. A condition is looked at again each time something in a
//! watched folder changes (inotify), never on a timer. Every wait of a
//! test ends at one deadline, its hang guard ([`guard`]), which only ends
//! a broken test.

#![allow(dead_code)]

use std::{
    cell::RefCell,
    ffi::OsString,
    mem::MaybeUninit,
    os::{fd::OwnedFd, unix::ffi::OsStrExt as _},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags},
    io::Errno,
};

/// The longest a test waits, all its waits together, before it is
/// called broken.
pub const HANG: Duration = Duration::from_secs(75);

/// A test's hang guard, taken as it begins: the deadline of all its waits.
pub fn guard() -> Instant {
    Instant::now() + HANG
}

pub struct Watch {
    fd: OwnedFd,
    /// The names created in the watched folders since the watch began.
    created: RefCell<Vec<OsString>>,
    deadline: Instant,
}

impl Watch {
    /// Watching `folders`, its waits ending at `deadline` ([`guard`]).
    pub fn new(folders: &[&Path], deadline: Instant) -> Watch {
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
        let what = WatchFlags::CREATE | WatchFlags::DELETE | WatchFlags::MODIFY | WatchFlags::CLOSE_WRITE | WatchFlags::MOVED_TO | WatchFlags::MOVED_FROM;
        for folder in folders {
            inotify::add_watch(&fd, *folder, what).unwrap_or_else(|e| panic!("{}: {e}", folder.display()));
        }
        Watch { fd, created: RefCell::default(), deadline }
    }

    /// Waits for `ready`, looking again each time a watched folder
    /// changes, until the test's deadline.
    pub fn until(&self, what: &str, mut ready: impl FnMut() -> bool) {
        while !ready() {
            let left = self.deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "the hang guard ended the wait for {what}");
            let left = Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ };
            match poll(&mut [PollFd::new(&self.fd, PollFlags::IN)], Some(&left)) {
                Ok(_) | Err(Errno::INTR) => {}
                Err(e) => panic!("waiting for {what}: {e}"),
            }
            self.read();
        }
    }

    /// Whether `name` was created in a watched folder since the watch
    /// began (or since [`Self::forget`]).
    pub fn was_created(&self, name: &str) -> bool {
        self.read();
        self.created.borrow().iter().any(|n| n == name)
    }

    pub fn forget(&self) {
        self.read();
        self.created.borrow_mut().clear();
    }

    fn read(&self) {
        let mut buf = [MaybeUninit::<u8>::uninit(); 8192];
        let mut events = inotify::Reader::new(&self.fd, &mut buf);
        while let Ok(event) = events.next() {
            if event.events().intersects(ReadFlags::CREATE | ReadFlags::MOVED_TO)
                && let Some(name) = event.file_name()
            {
                self.created.borrow_mut().push(std::ffi::OsStr::from_bytes(name.to_bytes()).to_owned());
            }
        }
    }
}

/// The file a stand-in camera keeps beside its own while it streams.
pub fn mark(cams: &Path, key: &str) -> PathBuf {
    cams.join(format!(".{key}.streaming"))
}

/// Whether stand-in `key` is streaming.
pub fn on(cams: &Path, key: &str) -> bool {
    mark(cams, key).exists()
}
