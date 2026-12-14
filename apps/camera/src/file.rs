//! A capture's file before the capture is whole: made in its folder
//! without a name (`O_TMPFILE`), and named only once the photo or video
//! is complete, from its open descriptor. A capture given up (an error,
//! a cancel, a video with no frame, the program ending) leaves nothing,
//! and nothing is removed by a name that another file may have taken
//! since. Where the folder's file system can't make a file without a
//! name, the file is made in a private folder of Camera's beside it
//! (mode 0700, `.olo-camera-…`) and named from its descriptor the same
//! way, so a file put at its name there is never named in its place; the
//! private folder goes once it is done. Where neither can be done (a
//! file system without hard links, FAT), the capture fails rather than
//! be named some other way.

use std::{
    ffi::CString,
    fs::{DirBuilder, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd as _,
        unix::{
            ffi::OsStrExt as _,
            fs::{DirBuilderExt as _, OpenOptionsExt as _},
        },
    },
    path::{Path, PathBuf},
};

/// A capture's file, without a name until [`Provisional::name`].
pub struct Provisional {
    file: File,
    place: Place,
    /// The private folder the file was made in, where the file system
    /// can't make one without a name: the file is [`STAGED`] there. Held
    /// for its removal, after the file's, as this goes.
    _private: Option<Private>,
}

/// The file's name in its private folder.
const STAGED: &str = "capture";

/// A private folder of Camera's (mode 0700), opened.
struct Private {
    path: PathBuf,
    dir: File,
}

impl Private {
    /// A new one in `dir`.
    fn new(dir: &Path) -> io::Result<Private> {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        for n in 0..100u32 {
            let path = dir.join(format!(".olo-camera-{}-{unique:x}-{n}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    let dir = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(&path)?;
                    return Ok(Private { path, dir });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::from_raw_os_error(libc::EEXIST))
    }
}

impl Drop for Private {
    /// Its file's name, if still there, and the folder removed.
    fn drop(&mut self) {
        let staged = CString::new(STAGED).unwrap_or_default();
        // SAFETY: the folder's descriptor is ours; the name is
        // NUL-terminated and lives through the call.
        unsafe { libc::unlinkat(self.dir.as_raw_fd(), staged.as_ptr(), 0) };
        let _ = std::fs::remove_dir(&self.path);
    }
}

#[cfg(test)]
thread_local! {
    /// A test's: the folder's file system taken as one without unnamed
    /// files.
    static NO_TMPFILE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
        Provisional::make(&dir, Place::Asked(to.clone())).map_err(|e| format!("{}: {e}", to.display()))
    }

    /// A file for folder `dir`, to be named `stem.extension`, or the first
    /// free name after it.
    pub fn in_folder(dir: PathBuf, stem: String, extension: &str) -> Result<Provisional, String> {
        let at = dir.clone();
        Provisional::make(&at, Place::Folder { dir, stem, extension: extension.to_owned() }).map_err(|e| format!("{}: {e}", at.display()))
    }

    fn make(dir: &Path, place: Place) -> io::Result<Provisional> {
        let unnamed = OpenOptions::new().read(true).write(true).custom_flags(libc::O_TMPFILE).mode(0o666).open(dir);
        #[cfg(test)]
        let unnamed = if NO_TMPFILE.get() { Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP)) } else { unnamed };
        match unnamed {
            Ok(file) => Ok(Provisional { file, place, _private: None }),
            // (A file system without unnamed files, or a kernel that
            // takes the flag for a folder.)
            Err(e) if matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP | libc::EISDIR | libc::EINVAL)) => {
                let private = Private::new(dir)?;
                let file = OpenOptions::new().read(true).write(true).create_new(true).custom_flags(libc::O_NOFOLLOW).mode(0o666).open(private.path.join(STAGED))?;
                Ok(Provisional { file, place, _private: Some(private) })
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
    pub fn name(self) -> Result<PathBuf, String> {
        for n in 1.. {
            let (path, more) = match &self.place {
                Place::Asked(to) => (to.clone(), false),
                Place::Folder { dir, stem, extension } => (dir.join(if n == 1 { format!("{stem}.{extension}") } else { format!("{stem} ({n}).{extension}") }), n < 999),
            };
            match self.link(&path) {
                // (The private folder, if any, goes as `self` does.)
                Ok(()) => return Ok(path),
                Err(e) if more && e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        unreachable!("the names run out at 999")
    }

    /// A name for the file at `to`, made only where `to` is free, from
    /// its descriptor: never another file's that took the name it was
    /// made with.
    fn link(&self, to: &Path) -> io::Result<()> {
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
}

#[cfg(test)]
mod tests {
    use super::{NO_TMPFILE, Provisional};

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

    /// The same where the file system can't make a file without a name:
    /// the file is made in a private folder of Camera's, and only that
    /// file is ever named. One put at its name there meanwhile is never
    /// named in its place: naming fails. Either way the private folder
    /// goes.
    #[test]
    fn without_unnamed_files_only_the_file_made_is_named() {
        use std::{io::Write as _, os::unix::fs::PermissionsExt as _};
        NO_TMPFILE.set(true);
        let dir = tempfile::Builder::new().prefix("olo-camera-test.").tempdir().unwrap();
        let folder = || Provisional::in_folder(dir.path().to_owned(), "Video".into(), "mp4").unwrap();

        let given_up = folder();
        given_up.file().write_all(b"half a video").unwrap();
        drop(given_up);
        assert!(names(dir.path()).is_empty(), "nothing left of a capture given up: {:?}", names(dir.path()));

        let swapped = folder();
        swapped.file().write_all(b"ours").unwrap();
        let private = std::fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::metadata(&private).unwrap().permissions().mode() & 0o777, 0o700, "Camera's alone");
        let staged = private.join(super::STAGED);
        std::fs::remove_file(&staged).unwrap();
        std::fs::write(&staged, "theirs").unwrap();
        assert!(swapped.name().is_err(), "the file put at its name was named in its place");
        assert!(names(dir.path()).is_empty(), "nothing named, and the private folder gone: {:?}", names(dir.path()));

        let whole = folder();
        whole.file().write_all(b"ours").unwrap();
        let named = whole.name().unwrap();
        assert_eq!(std::fs::read(&named).unwrap(), b"ours");
        assert_eq!(names(dir.path()), ["Video.mp4"], "the private folder gone");
    }
}
