//! A private mount table and a check for opens on the stand-in drives.
//! Set the watches after writing the fixture and before starting the walk.

use rustix::fs::inotify::{self, CreateFlags, Reader, WatchFlags};
use std::{os::unix::ffi::OsStrExt, path::Path};

pub fn write(table: &Path, mounts: &[(&Path, &str)]) {
    let mut info = Vec::new();
    for (path, kind) in mounts {
        info.extend_from_slice(b"2 1 0:50 / ");
        for &b in path.as_os_str().as_bytes() {
            match b {
                b' ' | b'\t' | b'\n' | b'\\' => info.extend(format!("\\{b:03o}").bytes()),
                _ => info.push(b),
            }
        }
        info.extend(format!(" rw shared:2 - {kind} drive rw\n").bytes());
    }
    std::fs::write(table, info).unwrap();
}

/// Drain the opens after a walk. Include a local folder so the test
/// checks that the watches worked.
pub fn watch<'a>(paths: &[&'a Path]) -> impl Fn() -> Vec<&'a Path> + use<'a> {
    let fd = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).unwrap();
    let watches: Vec<_> = paths.iter().map(|&p| (inotify::add_watch(&fd, p, WatchFlags::OPEN).unwrap(), p)).collect();
    move || {
        let mut buf = [std::mem::MaybeUninit::uninit(); 4096];
        let mut reader = Reader::new(&fd, &mut buf);
        let mut seen = Vec::new();
        loop {
            match reader.next() {
                Ok(event) => {
                    let (_, path) = watches.iter().find(|(wd, _)| *wd == event.wd()).expect("unknown watch or lost opens");
                    if !seen.contains(path) {
                        seen.push(*path);
                    }
                }
                Err(rustix::io::Errno::AGAIN) => return seen,
                Err(e) => panic!("{e}"),
            }
        }
    }
}
