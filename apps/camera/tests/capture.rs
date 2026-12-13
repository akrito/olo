//! Captures asked for on the command line, as an agent asks for them:
//! `olo-camera` run headless with stand-in cameras from a folder, its
//! answer read as JSON, the file it names read back.

use std::{
    io::{Read as _, Write as _},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// The longest any wait here takes before the test is called broken.
const HANG: Duration = Duration::from_secs(75);

struct Rig {
    dir: tempfile::TempDir,
}

impl Rig {
    /// A home, a runtime folder and a folder of stand-ins, one called
    /// "Test Camera".
    fn new() -> Rig {
        let dir = tempfile::Builder::new().prefix("olo-camera-test.").tempdir().unwrap();
        for d in ["cams", "home", "run"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        std::fs::write(dir.path().join("cams/a"), "Test Camera\n").unwrap();
        Rig { dir }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    fn camera(&self, args: &[&str]) -> Child {
        Command::new(env!("CARGO_BIN_EXE_olo-camera"))
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("OLO_HEADLESS", "1")
            .env("OLO_CAMERA_FAKE", self.path("cams"))
            .env("HOME", self.path("home"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("XDG_STATE_HOME", self.path("home/state"))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }
}

/// What `child` printed, once it has ended (it is killed if it hangs).
fn answer(child: Child) -> serde_json::Value {
    let id = child.id();
    let done = Arc::new(AtomicBool::new(false));
    let ended = done.clone();
    let guard = std::thread::spawn(move || {
        let start = Instant::now();
        while !ended.load(Ordering::SeqCst) {
            if start.elapsed() >= HANG {
                // SAFETY: a signal to the child this test started, which
                // hasn't been waited for (so its id is still its own).
                unsafe { libc::kill(id as i32, libc::SIGKILL) };
                return;
            }
            std::thread::park_timeout(Duration::from_millis(200));
        }
    });
    let out = child.wait_with_output().unwrap();
    done.store(true, Ordering::SeqCst);
    guard.thread().unpark();
    let _ = guard.join();
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("no answer ({e}): {text:?}"))
}

/// Asks Camera's window, as an agent does, over the socket of the
/// program `pid` in `run`: `{"invoke": command}` runs a menu command,
/// `{"menus": true}` reads the menus.
fn ask(run: &Path, pid: u32, what: serde_json::Value) -> serde_json::Value {
    let mut socket = UnixStream::connect(run.join(format!("olo-menus-{pid}.sock"))).unwrap();
    socket.set_read_timeout(Some(HANG)).unwrap();
    socket.write_all(format!("{what}\n").as_bytes()).unwrap();
    socket.shutdown(std::net::Shutdown::Write).unwrap();
    let mut said = String::new();
    socket.read_to_string(&mut said).unwrap();
    serde_json::from_str(said.trim()).unwrap_or_else(|e| panic!("no answer ({e}): {said:?}"))
}

/// Waits for `ready`, looking again each 20 ms, at most [`HANG`].
fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < HANG, "waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Photos and videos are saved as the preview shows them, at the size the
/// camera streams: mirrored, as Photo Booth saves them, unless Camera ▸
/// Mirror Preview is off for that camera. The stand-in's red rises from
/// left to right, so a mirrored capture has the brighter red at its left
/// edge.
#[test]
fn a_capture_is_saved_as_its_preview_shows_it() {
    // (A rig for each, so the three captures run at once.)
    let (photo, video, unmirrored) = (Rig::new(), Rig::new(), Rig::new());
    std::fs::create_dir_all(unmirrored.path("home/state/olo")).unwrap();
    std::fs::write(unmirrored.path("home/state/olo/camera.json"), r#"{"camera":null,"mode":"Photo","timer":0,"unmirrored":["a"]}"#).unwrap();
    let runs: [(&Rig, &str, &[&str]); 3] = [(&photo, "photo.jpg", &["--photo"]), (&video, "video.mp4", &["--video", "--seconds", "1"]), (&unmirrored, "photo.jpg", &["--photo"])];
    let children: Vec<Child> = runs
        .iter()
        .map(|(rig, name, args)| {
            let to = rig.path(name);
            rig.camera(&[args, &["--to", to.to_str().unwrap()][..]].concat())
        })
        .collect();
    let said: Vec<serde_json::Value> = children.into_iter().map(answer).collect();
    // The red at the left and right edges of the middle row.
    let edges = |rgb: &[u8], w: usize, h: usize| {
        let row = &rgb[h / 2 * w * 3..][..w * 3];
        (row[2 * 3], row[(w - 3) * 3])
    };
    let read_photo = |rig: &Rig| {
        let p = image::open(rig.path("photo.jpg")).unwrap().to_rgb8();
        assert_eq!(p.dimensions(), (1920, 1080), "the size the stand-in streams");
        edges(p.as_raw(), 1920, 1080)
    };

    assert_eq!(said[0]["mirrored"], true, "{}", said[0]);
    let (left, right) = read_photo(&photo);
    assert!(left > right + 60, "a photo mirrored: its left edge's red ({left}) is brighter than the right's ({right})");

    assert_eq!(said[1]["mirrored"], true, "{}", said[1]);
    let clip = olo_video::read::Video::open(&video.path("video.mp4")).unwrap();
    assert_eq!((clip.width, clip.height), (1920, 1080));
    let mut first = None;
    clip.each_picture(&AtomicBool::new(false), &mut |_, _, rgb| {
        first.get_or_insert_with(|| edges(rgb, 1920, 1080));
        Ok(())
    })
    .unwrap();
    let (left, right) = first.expect("a picture in the video");
    assert!(left > right + 60, "a video mirrored: its left edge's red ({left}) is brighter than the right's ({right})");

    assert_eq!(said[2]["mirrored"], false, "{}", said[2]);
    let (left, right) = read_photo(&unmirrored);
    assert!(left + 60 < right, "Mirror Preview off: the left edge's red ({left}) is darker than the right's ({right})");
}

/// A camera unplugged while it records ends the recording, and what was
/// recorded until then is a finished MP4 that reads back: the frames,
/// and the index without which no player opens it.
#[test]
fn a_video_cut_short_by_its_camera_is_finished() {
    let rig = Rig::new();
    let to = rig.path("video.mp4");
    let child = rig.camera(&["--video", "--seconds", "60", "--to", to.to_str().unwrap()]);
    // (Some frames written, then the cable comes out.)
    wait_for("frames in the video", || std::fs::metadata(&to).is_ok_and(|m| m.len() > 20_000));
    std::fs::remove_file(rig.path("cams/a")).unwrap();
    let said = answer(child);
    assert_eq!(said["path"].as_str().map(Path::new), Some(to.as_path()), "{said}");
    let video = olo_video::read::Video::open(&to).unwrap();
    let seconds = video.seconds();
    assert!(seconds > 0.0 && seconds < 60.0, "{seconds} s recorded before the camera went");
    let mut pictures = 0;
    video
        .each_picture(&AtomicBool::new(false), &mut |_, _, _| {
            pictures += 1;
            Ok(())
        })
        .unwrap();
    assert!(pictures > 0, "the frames decode");
}

/// A video is of the camera it started with, mirrored or not from start
/// to end: while it records, an agent's commands to choose another camera
/// and to turn Mirror Preview off (the menu items are disabled, but a
/// command still reaches the window) leave it as it was, and aren't kept
/// to take effect later either.
#[test]
fn a_recording_keeps_its_camera() {
    let rig = Rig::new();
    std::fs::write(rig.path("cams/b"), "Other Camera\n").unwrap();
    let child = rig.camera(&[]);
    let (pid, run) = (child.id(), rig.path("run"));
    wait_for("the window's socket", || run.join(format!("olo-menus-{pid}.sock")).exists());
    let checked = || -> Vec<String> {
        let menus = ask(&run, pid, serde_json::json!({ "menus": true }));
        let entries = menus["entries"].as_array().cloned().unwrap_or_default();
        entries
            .iter()
            .filter(|e| e["path"][0] == "Camera" && e["checked"] == true && e["command"].as_str().is_some_and(|c| c.starts_with("camera:")))
            .map(|e| e["label"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    wait_for("the first camera streaming", || checked() == ["Test Camera"]);
    assert_eq!(ask(&run, pid, serde_json::json!({ "invoke": "record" }))["ok"], true);
    let videos = rig.path("home/Videos");
    let video = || std::fs::read_dir(&videos).ok().and_then(|mut d| d.next()).and_then(|e| e.ok()).map(|e| e.path());
    wait_for("frames in the video", || video().and_then(|v| std::fs::metadata(v).ok()).is_some_and(|m| m.len() > 20_000));
    ask(&run, pid, serde_json::json!({ "invoke": "camera:b" }));
    ask(&run, pid, serde_json::json!({ "invoke": "mirror" }));
    assert_eq!(checked(), ["Test Camera"], "the camera recording is still the one shown");
    // (Quit finishes the video first.)
    ask(&run, pid, serde_json::json!({ "invoke": "quit" }));
    let mut child = child;
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < HANG, "waiting for Camera to quit");
        std::thread::sleep(Duration::from_millis(20));
    }
    let video = video().unwrap();
    assert!(olo_video::read::Video::open(&video).is_ok_and(|v| v.seconds() > 0.0), "the video is finished: {}", video.display());
    // (No store at all: nothing chosen to keep.)
    let kept: serde_json::Value = std::fs::read_to_string(rig.path("home/state/olo/camera.json")).map_or(serde_json::Value::Null, |s| serde_json::from_str(&s).unwrap());
    assert_ne!(kept["camera"], "b", "the camera Camera opens next time");
    assert!(kept["unmirrored"].as_array().is_none_or(Vec::is_empty), "Mirror Preview still on: {kept}");
}

/// `--camera` takes a camera's key, node or name, as `olo-camera` does:
/// a photo asked of the second camera by its name is taken with it, and
/// one asked of a camera that isn't connected is refused, not taken
/// with another.
#[test]
fn a_capture_is_of_the_camera_asked_for_or_none() {
    let rig = Rig::new();
    std::fs::write(rig.path("cams/b"), "Other Camera\n").unwrap();
    let to = rig.path("photo.jpg");
    let said = answer(rig.camera(&["--photo", "--camera", "Other Camera", "--to", to.to_str().unwrap()]));
    assert_eq!(said["camera"]["key"], "b", "{said}");
    std::fs::remove_file(&to).unwrap();
    let said = answer(rig.camera(&["--photo", "--camera", "Third Camera", "--to", to.to_str().unwrap()]));
    assert!(said["error"].as_str().is_some_and(|e| e.contains("Third Camera")), "{said}");
    assert!(!to.exists(), "no photo taken with another camera");
}
