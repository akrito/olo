//! Camera's window in a headless program of the test's own, with stand-in
//! cameras from a folder: each streams while its file is locked
//! (`olo_camera::Source::Folder`), so a test sees a camera's light.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use olo_camera::Source;
use olo_kit::{WindowHandle, WindowOptions};

use crate::view::Camera;

/// The longest any wait here takes before the test is called broken.
const HANG: Duration = Duration::from_secs(75);

/// Whether the stand-in at `path` is streaming: its file is locked.
fn on(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else { return false };
    use std::os::fd::AsRawFd as _;
    // SAFETY: flock on a file this test opened; the lock, if taken, goes
    // with the file.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) != 0 }
}

/// Waits for `ready`, looking again each 20 ms, at most [`HANG`].
fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < HANG, "waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn open(cams: &Path, store: Option<PathBuf>) -> WindowHandle<Camera> {
    let source = Source::Folder(cams.to_owned());
    olo_kit::open_window(WindowOptions::new("Camera", 640.0, 480.0), move |cx| Camera::new(source, store, None, cx))
}

fn folder(cameras: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::Builder::new().prefix("olo-camera-test.").tempdir().unwrap();
    std::fs::create_dir(dir.path().join("cams")).unwrap();
    for (key, name) in cameras {
        std::fs::write(dir.path().join("cams").join(key), format!("{name}\n")).unwrap();
    }
    dir
}

/// The preview shows what the camera sees, mirrored, and says so to
/// agents. The camera is on only while its window is shown: out of
/// sight (minimized, on a workspace not shown) its light goes off, back
/// in sight it comes on again, and closing the window turns it off.
#[test]
fn the_camera_shows_and_is_off_while_its_window_is_out_of_sight_and_once_it_closes() {
    let _lint = olo_kit::lint::Lint::new();
    let dir = folder(&[("a", "Test A")]);
    let a = dir.path().join("cams/a");
    let window = open(&dir.path().join("cams"), None);
    wait_for("the camera on", || on(&a));
    let preview = "Camera: Test A, 1920 × 1080, mirrored";
    wait_for("the camera's picture in the preview", || olo_kit::lint::nodes(&window).iter().any(|n| n.role == "Image" && n.name.as_deref() == Some(preview)));
    window.update(|_, cx| cx.headless_suspended(true));
    wait_for("the camera off out of sight", || !on(&a));
    window.update(|_, cx| cx.headless_suspended(false));
    wait_for("the camera on again in sight", || on(&a));
    window.update(|_, cx| cx.close_window());
    wait_for("the camera off once the window closed", || !on(&a));
}

/// The camera chosen is remembered by its key: Camera opens it again,
/// moves to another while it's unplugged, and back to it when it's
/// plugged in again, wherever its node then is.
#[test]
fn the_chosen_camera_is_remembered_and_comes_back() {
    let _lint = olo_kit::lint::Lint::new();
    let dir = folder(&[("a", "Test A"), ("b", "Test B")]);
    let cams = dir.path().join("cams");
    let (a, b) = (cams.join("a"), cams.join("b"));
    let store = dir.path().join("camera.json");
    let window = open(&cams, Some(store.clone()));
    wait_for("the first camera on", || on(&a));
    window.update(|v, cx| {
        olo_kit::View::command(v, "camera:b", cx);
    });
    wait_for("the second camera on, the first off", || on(&b) && !on(&a));
    window.update(|_, cx| cx.close_window());
    wait_for("both off", || !on(&a) && !on(&b));

    let window = open(&cams, Some(store));
    wait_for("the second camera on again, as it was chosen", || on(&b) && !on(&a));
    std::fs::remove_file(&b).unwrap();
    wait_for("the first camera on once the second is unplugged", || on(&a));
    std::fs::write(&b, "Test B\n").unwrap();
    wait_for("the second camera back once it's plugged in", || on(&b) && !on(&a));
    window.update(|_, cx| cx.close_window());
}
