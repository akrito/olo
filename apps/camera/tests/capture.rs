//! Captures other programs ask for, as an agent asks for them: on the
//! command line, or by a menu command over the window's socket.
//! `olo-camera` runs headless with stand-in cameras from a folder and a
//! stand-in for app_server, its answer is read as JSON, and the file it
//! names is read back.

mod desk;
mod watch;

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::AtomicBool,
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    time::Instant,
};

use desk::{Desk, hidden, seen};
use olo_protocol::Hidden;
use watch::{Watch, on};

struct Rig {
    dir: tempfile::TempDir,
    /// app_server, as the test has it answer.
    desk: Desk,
    /// The test's hang guard: every wait of its ends here.
    deadline: Instant,
}

impl Rig {
    /// A home with its Pictures and Videos, a runtime folder, a folder of
    /// stand-ins (one called "Test Camera") and a stand-in app_server.
    fn new() -> Rig {
        let dir = tempfile::Builder::new().prefix("olo-camera-test.").tempdir().unwrap();
        for d in ["cams", "home/Pictures", "home/Videos", "home/state/olo", "run"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        std::fs::write(dir.path().join("cams/a"), "Test Camera\n").unwrap();
        let desk = Desk::new(dir.path().join("desk.sock"));
        Rig { dir, desk, deadline: watch::guard() }
    }

    fn watch(&self, folders: &[&Path]) -> Watch {
        Watch::new(folders, self.deadline)
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    /// What Camera remembers, as its store keeps it.
    fn remember(&self, camera: &str) {
        std::fs::write(self.path("home/state/olo/camera.json"), format!(r#"{{"camera":"{camera}","mode":"Photo","timer":0,"unmirrored":[]}}"#)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_olo-camera"));
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("OLO_HEADLESS", "1")
            .env("HOME", self.path("home"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("XDG_STATE_HOME", self.path("home/state"))
            .env("OLO_SOCKET", self.desk.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    /// Camera with the stand-ins.
    fn camera(&self, args: &[&str]) -> Run {
        self.start(self.command(args).env("OLO_CAMERA_FAKE", self.path("cams")))
    }

    fn start(&self, command: &mut Command) -> Run {
        Run::start(command, self.deadline)
    }

    /// Asks Camera's window, as an agent does, over the socket of the
    /// program `pid`: `{"invoke": command}` runs a menu command,
    /// `{"menus": true}` reads the menus, `{"tree": true}` what each
    /// window shows.
    fn ask(&self, pid: u32, what: serde_json::Value) -> serde_json::Value {
        let mut socket = UnixStream::connect(self.path("run").join(format!("olo-menus-{pid}.sock"))).unwrap();
        socket.set_read_timeout(Some(self.deadline.saturating_duration_since(Instant::now()).max(std::time::Duration::from_millis(1)))).unwrap();
        socket.write_all(format!("{what}\n").as_bytes()).unwrap();
        socket.shutdown(std::net::Shutdown::Write).unwrap();
        let mut said = String::new();
        socket.read_to_string(&mut said).unwrap();
        serde_json::from_str(said.trim()).unwrap_or_else(|e| panic!("no answer ({e}): {said:?}"))
    }

    /// The nodes of Camera's window that agents read: (role, name, enabled).
    fn shown(&self, pid: u32) -> Vec<(String, String, bool)> {
        let trees = self.ask(pid, serde_json::json!({ "tree": true }));
        let trees = trees.as_array().cloned().or_else(|| trees["trees"].as_array().cloned()).unwrap_or_default();
        trees
            .iter()
            .flat_map(|t| t["nodes"].as_array().cloned().unwrap_or_default())
            .map(|n| (n["role"].as_str().unwrap_or_default().to_owned(), n["name"].as_str().unwrap_or_default().to_owned(), n["enabled"] != false))
            .collect()
    }

    /// Waits for what `ready` asks Camera's window. The window has no event
    /// for what it shows, so it is asked again (each time waiting for its
    /// answer) until it says so, at most until the deadline.
    fn until_asked(&self, what: &str, ready: impl Fn(&Rig) -> bool) {
        while !ready(self) {
            assert!(Instant::now() < self.deadline, "the hang guard ended the wait for {what}");
        }
    }

    /// Whether the menu command `command` is enabled.
    fn enabled(&self, pid: u32, command: &str) -> bool {
        let menus = self.ask(pid, serde_json::json!({ "menus": true }));
        let entries = menus["entries"].as_array().cloned().unwrap_or_default();
        let entry = entries.iter().find(|e| e["command"] == command).unwrap_or_else(|| panic!("no {command} in {menus}"));
        entry["enabled"] != false
    }
}

/// A run of `olo-camera`: its lines, read as they come. Dropped, as a
/// test that failed drops it, the program is ended and waited for.
struct Run {
    child: Child,
    lines: Receiver<String>,
    deadline: Instant,
}

impl Run {
    fn start(command: &mut Command, deadline: Instant) -> Run {
        let mut child = command.spawn().unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        Run { child, lines, deadline }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    /// What it printed, once it has ended.
    fn answer(self) -> serde_json::Value {
        let (said, _) = self.ended();
        let said = said.unwrap_or_else(|| panic!("it ended without an answer"));
        serde_json::from_str(&said).unwrap_or_else(|e| panic!("no answer ({e}): {said:?}"))
    }

    /// Its first line and how it ended, once it has: its output closes as
    /// it ends. A run that hangs is ended at the test's hang guard.
    fn ended(mut self) -> (Option<String>, ExitStatus) {
        let mut first = None;
        loop {
            match self.lines.recv_timeout(self.deadline.saturating_duration_since(Instant::now())) {
                Ok(line) => {
                    first.get_or_insert(line);
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!("the hang guard ended olo-camera"),
            }
        }
        (first, self.child.wait().unwrap())
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // (Nothing left running by a test that failed: an orphan kept its
        // camera's mark and its home in the temporary folder.)
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

/// The one file in `folder`, if there is one.
fn only_file(folder: &Path) -> Option<PathBuf> {
    std::fs::read_dir(folder).ok()?.filter_map(Result::ok).map(|e| e.path()).find(|p| p.is_file())
}

/// A photo or video another program asks for is saved as the camera
/// sees, so text in it reads the right way round, though the preview is
/// mirrored (Preferences ▸ Camera can save it as the preview shows it).
/// The stand-in's red rises from left to right, so a capture the right
/// way round has the brighter red at its right edge.
#[test]
fn a_capture_reads_the_right_way_round() {
    // (A rig for each, so they run at once.)
    let (photo, video) = (Rig::new(), Rig::new());
    let photo_to = photo.path("photo.jpg");
    let video_to = video.path("video.mp4");
    let taking = photo.camera(&["--photo", "--to", photo_to.to_str().unwrap()]);
    let recording = video.camera(&["--video", "--seconds", "1", "--to", video_to.to_str().unwrap()]);
    let (took, recorded) = (taking.answer(), recording.answer());
    // The red at the left and right edges of the middle row.
    let edges = |rgb: &[u8], w: usize, h: usize| {
        let row = &rgb[h / 2 * w * 3..][..w * 3];
        (row[2 * 3], row[(w - 3) * 3])
    };

    assert_eq!(took["mirrored"], false, "{took}");
    let p = image::open(&photo_to).unwrap().to_rgb8();
    assert_eq!(p.dimensions(), (1920, 1080), "the size the stand-in streams");
    let (left, right) = edges(p.as_raw(), 1920, 1080);
    assert!(left + 60 < right, "a photo the right way round: its left edge's red ({left}) is darker than the right's ({right})");

    assert_eq!(recorded["mirrored"], false, "{recorded}");
    let clip = olo_video::read::Video::open(&video_to).unwrap();
    assert_eq!((clip.width, clip.height), (1920, 1080));
    let mut first = None;
    clip.each_picture(&AtomicBool::new(false), &mut |_, _, rgb| {
        first.get_or_insert_with(|| edges(rgb, 1920, 1080));
        Ok(())
    })
    .unwrap();
    let (left, right) = first.expect("a picture in the video");
    assert!(left + 60 < right, "a video the right way round: its left edge's red ({left}) is darker than the right's ({right})");
}

/// Without a display nobody would see the computer's camera come on, so
/// a capture asked for then is refused, and says why.
#[test]
fn a_capture_nobody_could_see_is_refused() {
    let rig = Rig::new();
    let to = rig.path("photo.jpg");
    // (The computer's own cameras: no stand-ins.)
    let (said, status) = rig.start(&mut rig.command(&["--photo", "--to", to.to_str().unwrap()])).ended();
    let said: serde_json::Value = serde_json::from_str(said.as_deref().unwrap_or_default()).unwrap();
    assert!(said["error"].as_str().is_some_and(|e| e.contains("No display")), "{said}");
    assert!(!status.success());
    assert!(!to.exists());
}

/// A photo an agent asks for over the window's socket goes as the
/// command line's does: from the moment it asks, the window says another
/// program asked and how to cancel, and the shutter turns into Cancel;
/// the photo is taken after a countdown from at least 3, though the
/// person's Timer is off.
#[test]
fn an_agents_photo_counts_down_where_the_person_sees_it() {
    let rig = Rig::new();
    let (cams, pictures) = (rig.path("cams"), rig.path("home/Pictures"));
    let watch = rig.watch(&[&cams, &pictures]);
    let camera = rig.camera(&[]);
    let pid = camera.pid();
    // (The socket comes before the window, and a command that comes
    // before the window is declined: the camera comes on once the window
    // has listed the cameras.)
    watch.until("the camera on", || on(&cams, "a"));
    let photos = || std::fs::read_dir(&pictures).map_or(0, |d| d.filter_map(Result::ok).filter(|e| image::open(e.path()).is_ok()).count());

    assert_eq!(rig.ask(pid, serde_json::json!({ "invoke": "take-photo" }))["ok"], true);
    let now = rig.shown(pid);
    let has = |now: &[(String, String, bool)], role: &str, name: &str| now.iter().any(|(r, n, _)| r == role && n == name);
    assert!(has(&now, "Status", "Another program asked for a photo. Press Escape to cancel."), "{now:?}");
    assert!(has(&now, "Button", "Cancel"), "the shutter cancels: {now:?}");
    assert!(!rig.enabled(pid, "take-photo"), "no second request while one waits");
    assert_eq!(photos(), 0, "no photo before the countdown ends");
    watch.until("the first photo saved", || photos() == 1);

    // (Asked again once Camera has saved the first, as an agent would see
    // from Take Photo, it counts down from 3 once more, once app_server
    // says the person sees the window.)
    rig.until_asked("Take Photo again", |rig| rig.enabled(pid, "take-photo"));
    assert_eq!(rig.ask(pid, serde_json::json!({ "invoke": "take-photo" }))["ok"], true);
    rig.until_asked("the countdown from 3", |rig| has(&rig.shown(pid), "Status", "3"));
    assert!(has(&rig.shown(pid), "Button", "Cancel"));
    watch.until("the second photo saved", || photos() == 2);
    assert_eq!(rig.ask(pid, serde_json::json!({ "invoke": "quit" }))["ok"], true);
    assert!(camera.ended().1.success());
}

/// A video is of the camera it started with, mirrored or not from start
/// to end: while it records, an agent's commands to choose another camera
/// and to turn Mirror Preview off (the menu items are disabled, but a
/// command still reaches the window) leave it as it was, and aren't kept
/// to take effect later either. Closing the window right after Stop
/// keeps the video's end: the window closes once the file is finished.
#[test]
fn a_recording_keeps_its_camera_and_its_end() {
    let rig = Rig::new();
    std::fs::write(rig.path("cams/b"), "Other Camera\n").unwrap();
    let (cams, videos) = (rig.path("cams"), rig.path("home/Videos"));
    let watch = rig.watch(&[&cams, &videos]);
    let camera = rig.camera(&[]);
    let pid = camera.pid();
    watch.until("the first camera on", || on(&cams, "a"));
    // (It counts down, then records.)
    assert_eq!(rig.ask(pid, serde_json::json!({ "invoke": "record" }))["ok"], true);
    watch.until("frames in the video", || only_file(&videos).and_then(|v| std::fs::metadata(v).ok()).is_some_and(|m| m.len() > 20_000));

    watch.forget();
    rig.ask(pid, serde_json::json!({ "invoke": "camera:b" }));
    rig.ask(pid, serde_json::json!({ "invoke": "mirror" }));
    let menus = rig.ask(pid, serde_json::json!({ "menus": true }));
    let checked: Vec<&str> =
        menus["entries"].as_array().into_iter().flatten().filter(|e| e["path"] == serde_json::json!(["Camera"]) && e["checked"] == true).filter_map(|e| e["label"].as_str()).collect();
    assert_eq!(checked, ["Test Camera", "Video", "Mirror Preview"], "the camera recording, as it started: {menus}");

    // (Stop, then close at once.)
    rig.ask(pid, serde_json::json!({ "invoke": "record" }));
    rig.ask(pid, serde_json::json!({ "invoke": "close" }));
    assert!(camera.ended().1.success());
    assert!(!watch.was_created(".b.streaming"), "the other camera never came on");
    let video = only_file(&videos).unwrap();
    let clip = olo_video::read::Video::open(&video).unwrap_or_else(|e| panic!("the video is finished: {}: {e}", video.display()));
    let mut pictures = 0;
    clip.each_picture(&AtomicBool::new(false), &mut |_, _, _| {
        pictures += 1;
        Ok(())
    })
    .unwrap();
    assert!(pictures > 0, "its frames decode");
    let kept: serde_json::Value = std::fs::read_to_string(rig.path("home/state/olo/camera.json")).map_or(serde_json::Value::Null, |s| serde_json::from_str(&s).unwrap());
    assert_ne!(kept["camera"], "b", "the camera Camera opens next time: {kept}");
    assert!(kept["unmirrored"].as_array().is_none_or(Vec::is_empty), "Mirror Preview still on: {kept}");
}

/// The command line uses the camera chosen in Camera unless `--camera`
/// names one (by its key, node or name), and never takes a photo with
/// another: a camera that isn't connected is refused, and says which.
#[test]
fn a_capture_is_of_the_camera_asked_for_or_none() {
    let rig = Rig::new();
    std::fs::write(rig.path("cams/b"), "Other Camera\n").unwrap();
    let to = rig.path("photo.jpg");
    let photo = |args: &[&str]| {
        let _ = std::fs::remove_file(&to);
        rig.camera(&[&["--photo", "--to", to.to_str().unwrap()], args].concat()).answer()
    };
    rig.remember("b");
    let said = photo(&[]);
    assert_eq!(said["camera"]["key"], "b", "the camera chosen in Camera: {said}");
    let said = photo(&["--camera", "Test Camera"]);
    assert_eq!(said["camera"]["key"], "a", "the camera named: {said}");

    rig.remember("c");
    let said = photo(&[]);
    assert!(said["error"].as_str().is_some_and(|e| e.contains("The camera chosen in Camera (c)")), "{said}");
    assert!(!to.exists(), "no photo taken with another camera");
    let said = photo(&["--camera", "Third Camera"]);
    assert!(said["error"].as_str().is_some_and(|e| e.contains("Third Camera")), "{said}");
    assert!(!to.exists(), "no photo taken with another camera");
}

/// A command line's capture runs once: when Camera re-executes (an
/// upgrade, app_server restarting), the program that comes back says the
/// answer given before and takes nothing again; one that comes back with
/// nothing saved of the request, or nothing it can read, refuses it
/// rather than start over without the person.
#[test]
fn a_capture_runs_once_across_a_restart() {
    let rig = Rig::new();
    let to = rig.path("photo.jpg");
    let again = |state: Option<&str>| {
        let mut command = rig.command(&["--photo", "--to", to.to_str().unwrap()]);
        command.env("OLO_CAMERA_FAKE", rig.path("cams")).env("OLO_RESTARTED", "1");
        if let Some(state) = state {
            let file = rig.path("run/olo-restore-test.json");
            std::fs::write(&file, state).unwrap();
            command.env("OLO_RESTORE", file);
        }
        rig.start(&mut command).answer()
    };
    let kept = serde_json::json!({ "path": "/kept/Photo.jpg", "bytes": 1000, "mirrored": false, "seconds": null, "camera": { "key": "a", "name": "Test Camera" } });
    let answered = serde_json::json!({ "camera": null, "mode": "Photo", "timer": 0, "unmirrored": [], "request": { "Answered": kept } });
    assert_eq!(again(Some(&answered.to_string())), kept);
    assert!(!to.exists(), "no second photo");

    for state in [None, Some("{ not what Camera saves")] {
        let said = again(state);
        assert!(said["error"].as_str().is_some_and(|e| e.contains("Camera restarted")), "{state:?}: {said}");
        assert!(!to.exists(), "{state:?}: no photo taken without the person");
    }
}

/// Another program's capture counts down only once app_server says the
/// person sees Camera's window, and stops, saying why, when something
/// covers the window before the shutter. Covered all along, it is
/// refused after the time a request may wait, and nothing is taken.
#[test]
fn a_capture_counts_down_only_in_sight() {
    let (stopped, waited) = (Rig::new(), Rig::new());
    let photo = |rig: &Rig| {
        let to = rig.path("photo.jpg");
        (rig.camera(&["--photo", "--to", to.to_str().unwrap()]), to)
    };
    // (Told one after another: covered, seen, so the countdown starts,
    // then covered again before it ends.)
    stopped.desk.first_told(vec![hidden(Hidden::Covered), seen(), hidden(Hidden::Covered)]);
    waited.desk.first_told(vec![hidden(Hidden::Covered)]);
    let ((stopping, stopped_to), (waiting, waited_to)) = (photo(&stopped), photo(&waited));

    let said = stopping.answer();
    assert!(said["error"].as_str().is_some_and(|e| e.contains("covers Camera's window")), "{said}");
    assert!(!stopped_to.exists());
    let said = waiting.answer();
    assert!(said["error"].as_str().is_some_and(|e| e.contains("covers Camera's window")), "{said}");
    assert!(!waited_to.exists(), "no countdown while covered");
}

/// A capture another program asks for is refused, and says why, when
/// Camera can't read whether the person wants to confirm it, whether the
/// screen is on, or whether its window is seen; and when the screen is
/// locked.
#[test]
fn a_capture_is_refused_when_the_desktop_cant_say_the_person_would_see_it() {
    type Case = (fn(&Desk), &'static str);
    let cases: [Case; 4] = [
        (Desk::refuse_settings, "couldn't read Olo's settings"),
        (Desk::refuse_power, "couldn't read whether the screen is on"),
        (Desk::refuse_sight, "couldn't ask the desktop whether its window is in view"),
        (Desk::lock, "locked"),
    ];
    let runs: Vec<_> = cases
        .iter()
        .map(|(set, said)| {
            let rig = Rig::new();
            set(&rig.desk);
            let to = rig.path("photo.jpg");
            let run = rig.camera(&["--photo", "--to", to.to_str().unwrap()]);
            (rig, run, to, *said)
        })
        .collect();
    for (_rig, run, to, expected) in runs {
        let said = run.answer();
        assert!(said["error"].as_str().is_some_and(|e| e.contains(expected)), "{expected}: {said}");
        assert!(!to.exists(), "{expected}: no photo");
    }
}
