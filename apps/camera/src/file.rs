//! Camera publishes the completed file by descriptor, without replacing
//! an existing destination. It prefers an unnamed file. On filesystems
//! without O_TMPFILE it stages the capture in a private directory and
//! checks the file and directory identities before cleanup. Both paths
//! need hard links.

use std::{
    ffi::{CStr, CString},
    fs::{File, OpenOptions},
    io,
    os::{
        fd::{AsRawFd as _, FromRawFd as _},
        unix::{
            ffi::OsStrExt as _,
            fs::{MetadataExt as _, OpenOptionsExt as _},
        },
    },
    path::{Path, PathBuf},
};

/// A capture's file, without a name until [`Provisional::name`].
pub struct Provisional {
    // Keep both inodes open until cleanup has checked the names.
    _private: Option<Private>,
    file: File,
    place: Place,
}

const STAGED: &CStr = c"capture";

struct Private {
    parent: File,
    name: CString,
    dir: File,
    created: Option<(libc::dev_t, libc::ino_t)>,
}

fn identity(dir: &File, name: &CStr) -> Option<(libc::dev_t, libc::ino_t)> {
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: name and dir live through the call. Only success initializes stat.
    unsafe {
        if libc::fstatat(dir.as_raw_fd(), name.as_ptr(), stat.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) != 0 {
            return None;
        }
        let stat = stat.assume_init();
        Some((stat.st_dev, stat.st_ino))
    }
}

impl Private {
    fn new(dir: &Path) -> io::Result<Private> {
        let parent = OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_DIRECTORY).open(dir)?;
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        for n in 0..100u32 {
            let name = CString::new(format!(".olo-camera-{}-{unique:x}-{n}", std::process::id()))?;
            // SAFETY: parent is open and name is a single NUL-terminated component.
            if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::AlreadyExists {
                    continue;
                }
                return Err(e);
            }
            // SAFETY: same live arguments. A successful open returns a new descriptor.
            let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: we own this descriptor and transfer it once.
            let dir = unsafe { File::from_raw_fd(fd) };
            return Ok(Private { parent, name, dir, created: None });
        }
        Err(io::Error::from_raw_os_error(libc::EEXIST))
    }

    fn create(&mut self) -> io::Result<File> {
        let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: the directory stays open, the name is terminated and O_CREAT has a mode.
        let fd = unsafe { libc::openat(self.dir.as_raw_fd(), STAGED.as_ptr(), flags, 0o666 as libc::mode_t) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a new descriptor owned only by this File.
        let file = unsafe { File::from_raw_fd(fd) };
        let meta = file.metadata()?;
        self.created = Some((meta.dev(), meta.ino()));
        Ok(file)
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        // Linux checks a name and unlinks it in separate calls. Keep both
        // lookups inside the directories we opened, and leave unknown names alone.
        if let Some(ours) = self.created
            && identity(&self.dir, STAGED) == Some(ours)
        {
            // SAFETY: the directory stays open and the name is terminated.
            unsafe { libc::unlinkat(self.dir.as_raw_fd(), STAGED.as_ptr(), 0) };
        }
        if let Ok(meta) = self.dir.metadata()
            && identity(&self.parent, &self.name) == Some((meta.dev(), meta.ino()))
        {
            // SAFETY: both descriptors and the name live through the call.
            unsafe { libc::unlinkat(self.parent.as_raw_fd(), self.name.as_ptr(), libc::AT_REMOVEDIR) };
        }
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
                let mut private = Private::new(dir)?;
                let file = private.create()?;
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

    /// A replacement must survive both publication and cleanup.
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
        let staged = private.join("capture");
        std::fs::remove_file(&staged).unwrap();
        std::fs::write(&staged, "theirs").unwrap();
        assert!(swapped.name().is_err(), "the file put at its name was named in its place");
        assert_eq!(std::fs::read(&staged).unwrap(), b"theirs");
        assert!(!dir.path().join("Video.mp4").exists());
        std::fs::remove_file(staged).unwrap();
        std::fs::remove_dir(private).unwrap();

        let whole = folder();
        whole.file().write_all(b"ours").unwrap();
        let named = whole.name().unwrap();
        assert_eq!(std::fs::read(&named).unwrap(), b"ours");
        assert_eq!(names(dir.path()), ["Video.mp4"], "the private folder gone");
    }

    #[test]
    fn a_failed_open_and_a_directory_swap_leave_other_entries_alone() {
        let root = tempfile::tempdir().unwrap();
        let mut staging = super::Private::new(root.path()).unwrap();
        let path = root.path().join(&names(root.path())[0]);
        let held = root.path().join("moved");
        std::fs::rename(&path, &held).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(held.join("capture"), b"theirs").unwrap();
        assert_eq!(staging.create().unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        drop(staging);
        assert_eq!(std::fs::read(held.join("capture")).unwrap(), b"theirs");
        assert!(path.is_dir(), "a different empty directory now has the old name");
    }
}
