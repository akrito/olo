use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

#[path = "../../../crates/armada-proto/tests/scratch/mod.rs"]
mod scratch;
pub(crate) use scratch::TestDir;

impl TestDir {
    pub(crate) fn new(kind: &str) -> Self {
        Self::make("olo-armada-t.", &format!("{kind}."), 107 - "/mock-rpc.sock".len(), None)
    }
}

/// A test can finish with its window still open on another thread.
/// Drop its folder on close, or when the test program exits.
pub(crate) struct WindowDir(pub(crate) PathBuf);

static WINDOWS: LazyLock<Mutex<Vec<TestDir>>> = LazyLock::new(|| {
    extern "C" fn close_remaining() {
        WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    // SAFETY: the callback has the C ABI, takes no arguments and uses only static data.
    assert_eq!(unsafe { libc::atexit(close_remaining) }, 0);
    Mutex::new(Vec::new())
});

impl WindowDir {
    pub(crate) fn new() -> Self {
        let dir = TestDir::new("window-files");
        let path = dir.clone();
        WINDOWS.lock().unwrap().push(dir);
        Self(path)
    }
}

impl Drop for WindowDir {
    fn drop(&mut self) {
        let mut open = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = open.iter().position(|dir| **dir == self.0) {
            open.swap_remove(index);
        }
    }
}

/// A connection to a daemon that has gone away. Drop the folder before returning.
pub(crate) fn nowhere() -> PathBuf {
    TestDir::new("nowhere").join("d.sock")
}

/// The app and its child processes may use a test home or a socket inside
/// one of our private directories. Other Armada runs share the parent.
pub(crate) fn is_a_tests(path: &Path) -> bool {
    use std::path::Component;
    let a_test_dirs = |name: &str| {
        name.strip_prefix("olo-armada-")
            .and_then(|rest| rest.rsplit_once('.'))
            .is_some_and(|(kind, id)| !kind.is_empty() && id.len() == scratch::RANDOM_BYTES && id.bytes().all(|b| b.is_ascii_alphanumeric()))
    };
    [scratch::root(), PathBuf::from("/var/tmp")].iter().any(|parent| {
        path.strip_prefix(parent).ok().is_some_and(|rest| {
            rest.components().all(|part| matches!(part, Component::Normal(_))) && rest.components().next().is_some_and(|folder| folder.as_os_str().to_str().is_some_and(a_test_dirs))
        })
    })
}

#[test]
fn a_tests_own_folder_is_a_testdirs_and_nothing_wider() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = TestDir::new("guard-test");
    let other = TestDir::new("guard-test");
    assert_ne!(*dir, *other);
    assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    let path = other.clone();
    drop(other);
    assert!(!path.exists());
    assert!(dir.is_dir());
    let inside = |rest: &str| format!("{}/{rest}", dir.display());
    for own in [dir.display().to_string(), inside("hosts.json"), inside("config/olo-agent-armada/hosts.json")] {
        assert!(is_a_tests(Path::new(&own)), "{own}: a test's own");
    }
    for outside in [
        inside("../olo-armada-lead/hosts.json"),
        "/var/tmp/olo-armada-.0123456789ab/hosts.json".into(),
        "/var/tmp/olo-armada-guard.0123456789a!/hosts.json".into(),
        "/tmp/olo-armada-guard.0123456789ab/hosts.json".into(),
        "/var/tmp/olo-armada-x/../y".into(),
        "/var/tmp/olo-armada-lead/hosts.json".into(),
        "/var/tmp/olo-armada-live/state".into(),
        "/var/tmp/olo-armada-vm-lab/disk".into(),
        "/var/tmp/olo-armada--0123456789ab/hosts.json".into(),
        "/var/tmp/olo-armada-guard-0123456789AB/hosts.json".into(),
        "/var/tmp/other/x".into(),
        "/var/tmp".into(),
        "/var/tmp/".into(),
        "/home/sam/.config/olo-agent-armada/hosts.json".into(),
        "/tmp/olo-armada-guard-0123456789ab/hosts.json".into(),
        "olo-armada-guard-0123456789ab/hosts.json".into(),
        "var/tmp/olo-armada-guard-0123456789ab/hosts.json".into(),
        String::new(),
    ] {
        assert!(!is_a_tests(Path::new(&outside)), "{outside:?}: not a test's own");
    }
}
