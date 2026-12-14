//! A capture's file before the capture is whole: made in its folder
//! without a name (`O_TMPFILE`), and named only once the photo or video
//! is complete. A capture given up (an error, a cancel, a video with no
//! frame, the program ending) leaves nothing, and nothing is removed by
//! a name that another file may have taken since. Where the folder's
//! file system can't make a file without a name, a hidden file stands
//! in, and is removed only while it is still the same file.

use std::{
    ffi::CString,
    fs::{File, OpenOptions},
    io,
    os::{
        fd::AsRawFd as _,
        unix::{
            ffi::OsStrExt as _,
            fs::{MetadataExt as _, OpenOptionsExt as _},
        },
    },
    path::{Path, PathBuf},
};

/// A capture's file, without a name until [`Provisional::name`].
pub struct Provisional {
    file: File,
    place: Place,
    /// The hidden file standing in where the file system can't make one
    /// without a name: its path, and which file it is (device, inode).
    stand_in: Option<(PathBuf, (u64, u64))>,
}

/// Where the file goes once it is whole.
enum Place {
    /// The path a program asked for.
    Asked(PathBuf),
    /// A folder, named `stem`, then `stem (2)` and on where that's taken.
    Folder { dir: PathBuf, stem: String, extension: String },
}

impl Provisional {
    /// A file for `to`, refused now if a file has that name already.
    pub fn at(to: PathBuf) -> Result<Provisional, String> {
        if to.symlink_metadata().is_ok() {
            return Err(format!("{}: {}", to.display(), io::Error::from_raw_os_error(libc::EEXIST)));
        }
        let dir = to.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_owned();
        let stem = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Provisional::make(&dir, &stem, Place::Asked(to.clone())).map_err(|e| format!("{}: {e}", to.display()))
    }

    /// A file for folder `dir`, to be named `stem.extension`, or the first
    /// free name after it.
    pub fn in_folder(dir: PathBuf, stem: String, extension: &str) -> Result<Provisional, String> {
        let at = dir.clone();
        Provisional::make(&at, &stem, Place::Folder { dir, stem: stem.clone(), extension: extension.to_owned() }).map_err(|e| format!("{}: {e}", at.display()))
    }

    fn make(dir: &Path, stem: &str, place: Place) -> io::Result<Provisional> {
        match OpenOptions::new().read(true).write(true).custom_flags(libc::O_TMPFILE).mode(0o666).open(dir) {
            Ok(file) => Ok(Provisional { file, place, stand_in: None }),
            // (A file system without unnamed files, or a kernel that
            // takes the flag for a folder.)
            Err(e) if matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP | libc::EISDIR | libc::EINVAL)) => {
                for n in 1..1000 {
                    let path = dir.join(if n == 1 { format!(".{stem}.part") } else { format!(".{stem} {n}.part") });
                    match OpenOptions::new().read(true).write(true).create_new(true).open(&path) {
                        Ok(file) => {
                            let meta = file.metadata()?;
                            return Ok(Provisional { file, place, stand_in: Some((path, (meta.dev(), meta.ino()))) });
                        }
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                        Err(e) => return Err(e),
                    }
                }
                Err(io::Error::from_raw_os_error(libc::EEXIST))
            }
            Err(e) => Err(e),
        }
    }

    /// The file, to write the capture into.
    pub fn file(&self) -> &File {
        &self.file
    }

    /// The capture is whole: the file takes its name (the first that's
    /// free, in a folder), never in place of a file that has it. Its path.
    pub fn name(mut self) -> Result<PathBuf, String> {
        for n in 1.. {
            let (path, more) = match &self.place {
                Place::Asked(to) => (to.clone(), false),
                Place::Folder { dir, stem, extension } => (dir.join(if n == 1 { format!("{stem}.{extension}") } else { format!("{stem} ({n}).{extension}") }), n < 999),
            };
            match self.link(&path) {
                Ok(()) => {
                    self.let_go_of_stand_in();
                    return Ok(path);
                }
                Err(e) if more && e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        unreachable!("the names run out at 999")
    }

    /// A name for the file at `to`, made only where `to` is free.
    fn link(&self, to: &Path) -> io::Result<()> {
        if let Some((path, _)) = &self.stand_in {
            return std::fs::hard_link(path, to);
        }
        let to = CString::new(to.as_os_str().as_bytes())?;
        let own = CString::new(format!("/proc/self/fd/{}", self.file.as_raw_fd()))?;
        // SAFETY: both paths are NUL-terminated and live through the call.
        if unsafe { libc::linkat(libc::AT_FDCWD, own.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::AT_SYMLINK_FOLLOW) } == 0 {
            return Ok(());
        }
        let through_proc = io::Error::last_os_error();
        if through_proc.raw_os_error() != Some(libc::ENOENT) {
            return Err(through_proc);
        }
        // (No /proc: linked from the descriptor itself.)
        // SAFETY: the descriptor is the file's own; the paths are
        // NUL-terminated and live through the call.
        if unsafe { libc::linkat(self.file.as_raw_fd(), c"".as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::AT_EMPTY_PATH) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    /// The stand-in's hidden name removed, while it is still this file.
    fn let_go_of_stand_in(&mut self) {
        if let Some((path, (dev, ino))) = self.stand_in.take()
            && std::fs::symlink_metadata(&path).is_ok_and(|m| (m.dev(), m.ino()) == (dev, ino))
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

impl Drop for Provisional {
    fn drop(&mut self) {
        self.let_go_of_stand_in();
    }
}

#[cfg(test)]
mod tests {
    use super::Provisional;

    fn names(dir: &std::path::Path) -> Vec<String> {
        let mut all: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        all.sort();
        all
    }

    /// A capture given up leaves nothing in its folder; a whole one takes
    /// the first free name; and one asked for at a path never takes the
    /// place of a file put there meanwhile, nor removes it.
    #[test]
    fn a_capture_file_is_named_only_whole_and_never_over_another() {
        use std::io::Write as _;
        let dir = tempfile::Builder::new().prefix("olo-camera-test.").tempdir().unwrap();
        let folder = || Provisional::in_folder(dir.path().to_owned(), "Photo".into(), "jpg").unwrap();

        let given_up = folder();
        given_up.file().write_all(b"half a photo").unwrap();
        drop(given_up);
        assert!(names(dir.path()).is_empty(), "nothing left of a capture given up: {:?}", names(dir.path()));

        for _ in 0..2 {
            let whole = folder();
            whole.file().write_all(b"a photo").unwrap();
            whole.name().unwrap();
        }
        assert_eq!(names(dir.path()), ["Photo (2).jpg", "Photo.jpg"]);
        assert_eq!(std::fs::read(dir.path().join("Photo.jpg")).unwrap(), b"a photo");

        let to = dir.path().join("asked.jpg");
        let asked = Provisional::at(to.clone()).unwrap();
        asked.file().write_all(b"ours").unwrap();
        std::fs::write(&to, "theirs").unwrap();
        let said = asked.name().unwrap_err();
        assert!(said.contains("exists"), "{said}");
        assert_eq!(std::fs::read(&to).unwrap(), b"theirs", "the other file kept as it was");
        assert!(Provisional::at(to).is_err(), "a path that is taken is refused at once");
        assert_eq!(names(dir.path()), ["Photo (2).jpg", "Photo.jpg", "asked.jpg"], "nothing else left");
    }
}
