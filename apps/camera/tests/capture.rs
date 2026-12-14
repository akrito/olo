//! Captures other programs ask for, as an agent asks for them: on the
//! command line, or by a menu command over the window's socket.
//! `olo-camera` runs with stand-in cameras from a folder, its answer is
//! read as JSON, and the file it names is read back. A capture runs on a
//! headless app_server of the test's own (live tests: app_server built),
//! which says whether a person would see Camera's window; what is refused
//! before that runs headless, with a stand-in for app_server's socket.

mod desk;
mod desktop;
#[path = "../../../tools/dev/test_child.rs"]
mod test_child;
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

use desk::Desk;
use desktop::{Desktop, Sound, voice_listening};
use olo_protocol::{Frame, Reply, Request};
use watch::{Watch, on};

struct Rig {
    /// app_server, as the test has it answer.
    desk: Desk,
    dir: tempfile::TempDir,
    /// The test's hang guard: every wait of its ends here.
    deadline: Instant,
}

impl Rig {
    /// A home with its Pictures and Videos, a runtime folder, a folder of
    /// stand-ins (one called "Test Camera") and a stand-in app_server.
    fn new(deadline: Instant) -> Rig {
        let dir = tempfile::Builder::new().prefix("cm").tempdir().unwrap();
        for d in ["cams", "home/Pictures", "home/Videos", "home/state/olo", "run"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        std::fs::write(dir.path().join("cams/a"), "Test Camera\n").unwrap();
        let desk = Desk::new(dir.path().join("desk.sock"), deadline);
        Rig { dir, desk, deadline }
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
            .env("TMPDIR", self.path("run"))
            .env("OLO_CAMERA_FAKE", self.path("cams"))
            .env("OLO_DATA", Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"))
            .env("OLO_POOL_PORT", "0")
            .env("PULSE_SERVER", format!("unix:{}", self.path("no-sound").display()))
            .env("PULSE_RUNTIME_PATH", self.path("run"))
            .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nonexistent")
            .env("HOME", self.path("home"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("XDG_STATE_HOME", self.path("home/state"))
            .env("OLO_SOCKET", self.desk.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    /// Camera with the stand-ins, headless, with the stand-in socket.
    fn camera(&self, args: &[&str]) -> Run {
        self.start(&mut self.command(args))
    }

    /// A private desktop with the settings for this test.
    fn desktop(&self, settings: Option<serde_json::Value>) -> Desktop {
        Desktop::start(&self.path("run"), &self.path("home"), settings, self.deadline)
    }

    /// Camera with the stand-ins, on `desktop`.
    fn on(&self, desktop: &Desktop, args: &[&str]) -> Command {
        let mut command = self.command(args);
        command.env_remove("OLO_HEADLESS");
        desktop.client(&mut command);
        command
    }

    fn camera_on(&self, desktop: &Desktop, args: &[&str]) -> Run {
        self.start(&mut self.on(desktop, args))
    }

    fn start(&self, command: &mut Command) -> Run {
        Run::start(command, self.deadline)
    }

    /// Asks Camera's window, as an agent does, over the socket of the
    /// program `pid`: `{"invoke": command}` runs a menu command,
    /// `{"menus": true}` reads the menus, `{"tree": true}` what each
    /// window shows.
    fn ask(&self, pid: u32, what: serde_json::Value) -> serde_json::Value {
        // (The program makes its socket as it starts: waited for.)
        let path = self.path("run").join(format!("olo-menus-{pid}.sock"));
        self.watch(&[&self.path("run")]).until("Camera's socket", || path.exists());
        let mut socket = UnixStream::connect(&path).unwrap();
        socket.set_read_timeout(Some(self.deadline.saturating_duration_since(Instant::now()).max(std::time::Duration::from_millis(1)))).unwrap();
        socket.set_write_timeout(socket.read_timeout().unwrap()).unwrap();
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

/// Whether the window shows a node of `role` named `name`.
fn has(now: &[(String, String, bool)], role: &str, name: &str) -> bool {
    now.iter().any(|(r, n, _)| r == role && n == name)
}

/// A second or more of the video recorded, as its clock says: at the
/// stand-in's 30 frames a second, frames in it. (Its file has its name
/// only once it is finished.)
fn recorded_a_second(rig: &Rig, pid: u32) -> bool {
    rig.shown(pid).iter().any(|(r, n, _)| r == "Status" && n.starts_with("Recording ") && n != "Recording 0:00")
}

/// The window's place on `desktop`, most of it past the display's right
/// edge: app_server keeps a window reachable, so its tab stays on the
/// display.
fn off_the_display(desktop: &Desktop) {
    let id = desktop.window("olo.camera").id;
    let reply = desktop.request(&Request::Place { id, frame: Frame { x: 1100, y: 120, width: 800, height: 600 } });
    assert!(matches!(reply, Reply::Ok), "{reply:?}");
}

/// A run of `olo-camera`: its lines, read as they come. Dropped, as a
/// test that failed drops it, the program is ended and waited for.
struct Run {
    child: Child,
    reader: Option<std::thread::JoinHandle<()>>,
    lines: Receiver<String>,
    deadline: Instant,
}

impl Run {
    fn start(command: &mut Command, deadline: Instant) -> Run {
        let mut child = command.spawn().unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        Run { child, reader: Some(reader), lines, deadline }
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
                    assert!(first.replace(line).is_none(), "Camera answered twice");
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!("the hang guard ended olo-camera"),
            }
        }
        (first, test_child::wait(&mut self.child, self.deadline))
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // (Nothing left running by a test that failed: an orphan kept its
        // camera's mark and its home in the temporary folder.)
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        test_child::wait(&mut self.child, self.deadline);
        let _ = self.reader.take().unwrap().join();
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
#[ignore = "live: Camera on a headless app_server, with app_server built"]
fn a_capture_reads_the_right_way_round() {
    let deadline = watch::guard();
    // (A rig and a desktop for each, so they run at once.)
    let (photo, video) = (Rig::new(deadline), Rig::new(deadline));
    let (photo_desktop, video_desktop) = (photo.desktop(None), video.desktop(None));
    let photo_to = photo.path("photo.jpg");
    let video_to = video.path("video.mp4");
    let taking = photo.camera_on(&photo_desktop, &["--photo", "--to", photo_to.to_str().unwrap()]);
    let recording = video.camera_on(&video_desktop, &["--video", "--seconds", "1", "--to", video_to.to_str().unwrap()]);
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
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let to = rig.path("photo.jpg");
    let (said, status) = rig.start(rig.command(&["--photo", "--to", to.to_str().unwrap()]).env_remove("OLO_HEADLESS")).ended();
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
#[ignore = "live: Camera on a headless app_server, with app_server built"]
fn an_agents_photo_counts_down_where_the_person_sees_it() {
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let desktop = rig.desktop(None);
    let (cams, pictures) = (rig.path("cams"), rig.path("home/Pictures"));
    let watch = rig.watch(&[&cams, &pictures]);
    let camera = rig.camera_on(&desktop, &[]);
    let pid = camera.pid();
    // (The socket comes before the window, and a command that comes
    // before the window is declined: the camera comes on once the window
    // has listed the cameras.)
    watch.until("the camera on", || on(&cams, "a"));
    let photos = || std::fs::read_dir(&pictures).map_or(0, |d| d.filter_map(Result::ok).filter(|e| image::open(e.path()).is_ok()).count());

    assert_eq!(rig.ask(pid, serde_json::json!({ "invoke": "take-photo" }))["ok"], true);
    let now = rig.shown(pid);
    assert!(has(&now, "Status", "Another program asked for a photo. Press Escape to cancel."), "{now:?}");
    assert!(has(&now, "Button", "Cancel"), "the shutter cancels: {now:?}");
    assert!(!rig.enabled(pid, "take-photo"), "no second request while one waits");
    assert_eq!(photos(), 0, "no photo before the countdown ends");
    watch.until("the first photo saved", || photos() == 1);

    // (Asked again once Camera has saved the first, as an agent would see
    // from Take Photo, it counts down from 3 once more: the 3 shows at
    // once, and holds until app_server says the person sees it.)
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
#[ignore = "live: Camera on a headless app_server, with app_server built"]
fn a_recording_keeps_its_camera_and_its_end() {
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let desktop = rig.desktop(None);
    std::fs::write(rig.path("cams/b"), "Other Camera\n").unwrap();
    let (cams, videos) = (rig.path("cams"), rig.path("home/Videos"));
    let watch = rig.watch(&[&cams, &videos]);
    let camera = rig.camera_on(&desktop, &[]);
    let pid = camera.pid();
    watch.until("the first camera on", || on(&cams, "a"));
    // (It counts down, then records.)
    assert_eq!(rig.ask(pid, serde_json::json!({ "invoke": "record" }))["ok"], true);
    rig.until_asked("a second recorded", |rig| recorded_a_second(rig, pid));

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

/// A photo is under way from its shutter until it is saved. Meanwhile
/// another camera isn't opened (the photo would be lost with the first),
/// and closing the window waits for it. A camera that stops before it
/// gives the picture ends the wait: the window closes, with no photo.
#[test]
#[ignore = "live: Camera on a headless app_server, with app_server built"]
fn a_photo_holds_its_camera_until_it_is_saved_or_the_camera_stops() {
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let desktop = rig.desktop(None);
    // (A camera that opens but sends no picture: the photo waits.)
    std::fs::write(rig.path("cams/a"), "Test Camera\nrefuse: frames\n").unwrap();
    std::fs::write(rig.path("cams/b"), "Other Camera\n").unwrap();
    let (cams, pictures) = (rig.path("cams"), rig.path("home/Pictures"));
    let watch = rig.watch(&[&cams]);
    let camera = rig.camera_on(&desktop, &[]);
    let pid = camera.pid();
    watch.until("the camera on", || on(&cams, "a"));
    assert_eq!(rig.ask(pid, serde_json::json!({ "invoke": "take-photo" }))["ok"], true);
    // (The count, then the shutter: Take Photo is back, and off while
    // the photo is under way.)
    rig.until_asked("the shutter", |rig| rig.shown(pid).iter().any(|(r, n, enabled)| r == "Button" && n == "Take Photo" && !enabled));

    rig.ask(pid, serde_json::json!({ "invoke": "camera:b" }));
    rig.ask(pid, serde_json::json!({ "invoke": "close" }));
    let now = rig.shown(pid);
    assert!(has(&now, "Button", "Take Photo"), "the window waits for the photo: {now:?}");
    std::fs::remove_file(cams.join("a")).unwrap();
    assert!(camera.ended().1.success());
    assert!(!watch.was_created(".b.streaming"), "the other camera never came on");
    assert!(std::fs::read_dir(&pictures).unwrap().next().is_none(), "no photo, and nothing of one");
}

/// A camera that stops right after it gave the photo's picture doesn't
/// cut the photo short: the command line's answer waits for the photo,
/// and is the file saved.
#[test]
#[ignore = "live: Camera on a headless app_server, with app_server built"]
fn a_photo_is_answered_as_saved_though_its_camera_stops_after_the_shutter() {
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let desktop = rig.desktop(None);
    // (No picture until the shutter has gone; then one, and the camera
    // is gone.)
    std::fs::write(rig.path("cams/a"), "Test Camera\nrefuse: frames\n").unwrap();
    let to = rig.path("out/photo.jpg");
    std::fs::create_dir(rig.path("out")).unwrap();
    let taking = rig.camera_on(&desktop, &["--photo", "--to", to.to_str().unwrap()]);
    let pid = taking.pid();
    rig.until_asked("the shutter", |rig| rig.shown(pid).iter().any(|(r, n, enabled)| r == "Button" && n == "Take Photo" && !enabled));
    std::fs::File::create_new(rig.path("cams/.a.one")).unwrap();
    let said = taking.answer();
    assert!(rig.path("cams/.a.one").is_file());
    assert_eq!(said["camera"]["key"], "a", "{said}");
    assert_eq!(said["path"].as_str(), to.to_str(), "{said}");
    assert!(std::fs::read(&to).is_ok_and(|b| b.starts_with(&[0xFF, 0xD8])), "the photo saved where its answer says");
}

/// A video the camera gave no picture for is no video: the command line
/// says so, and nothing is left where it was asked for.
#[test]
#[ignore = "live: Camera on a headless app_server, with app_server built"]
fn a_video_without_a_picture_leaves_no_file() {
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let desktop = rig.desktop(None);
    std::fs::write(rig.path("cams/a"), "Test Camera\nrefuse: frames\n").unwrap();
    let to = rig.path("out/video.mp4");
    std::fs::create_dir(rig.path("out")).unwrap();
    let said = rig.camera_on(&desktop, &["--video", "--seconds", "1", "--to", to.to_str().unwrap()]).answer();
    assert!(said["error"].as_str().is_some_and(|e| e.contains("no picture")), "{said}");
    assert!(std::fs::read_dir(rig.path("out")).unwrap().next().is_none(), "nothing left of the video");
}

/// The reason a capture failed is said in the person's language, as the
/// rest of its note is: here a video the camera gave no picture for, in
/// German.
#[test]
#[ignore = "live: Camera on a headless app_server, with app_server built"]
fn a_notes_reason_is_in_the_persons_language() {
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let desktop = rig.desktop(None);
    std::fs::write(rig.path("cams/a"), "Test Camera\nrefuse: frames\n").unwrap();
    let cams = rig.path("cams");
    let watch = rig.watch(&[&cams]);
    let camera = rig.start(rig.on(&desktop, &[]).env("OLO_LANGUAGE", "de"));
    let pid = camera.pid();
    watch.until("the camera on", || on(&cams, "a"));
    // (It counts down, then records: its status says so.)
    assert_eq!(rig.ask(pid, serde_json::json!({ "invoke": "record" }))["ok"], true);
    rig.until_asked("the recording", |rig| rig.shown(pid).iter().any(|(r, n, _)| r == "Status" && n.starts_with("Aufnahme ")));
    rig.ask(pid, serde_json::json!({ "invoke": "record" }));
    let said = "Das Video konnte nicht gesichert werden: die Kamera hat kein Bild geliefert, bevor das Video endete";
    rig.until_asked("the note", |rig| rig.shown(pid).iter().any(|(_, n, _)| n == said));
    rig.ask(pid, serde_json::json!({ "invoke": "close" }));
    assert!(camera.ended().1.success());
}

/// The command line uses the camera chosen in Camera unless `--camera`
/// names one (by its key, node or name), and never takes a photo with
/// another: a camera that isn't connected is refused, and says which.
#[test]
#[ignore = "live: Camera on a headless app_server, with app_server built"]
fn a_capture_is_of_the_camera_asked_for_or_none() {
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let desktop = rig.desktop(None);
    std::fs::write(rig.path("cams/b"), "Other Camera\n").unwrap();
    let to = rig.path("photo.jpg");
    let photo = |args: &[&str]| {
        let _ = std::fs::remove_file(&to);
        rig.camera_on(&desktop, &[&["--photo", "--to", to.to_str().unwrap()], args].concat()).answer()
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
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let to = rig.path("photo.jpg");
    let again = |state: Option<&str>| {
        let mut command = rig.command(&["--photo", "--to", to.to_str().unwrap()]);
        command.env("OLO_RESTARTED", "1");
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

/// Another program's capture counts down only while app_server says the
/// person sees Camera's countdown and Cancel. With the window mostly off
/// its display from before the request, the first number holds, and the
/// request is refused after the time it may wait. Moved off once the
/// count is under way, it stops at once and says why. Nothing is taken
/// either way.
#[test]
#[ignore = "live: Camera on a headless app_server, with app_server built"]
fn a_capture_counts_down_only_in_sight() {
    let deadline = watch::guard();
    let (held, stopped) = (Rig::new(deadline), Rig::new(deadline));
    let (held_desktop, stopped_desktop) = (held.desktop(None), stopped.desktop(None));

    // (A count of 30, so the window is moved well before the shutter: 29
    // shows once app_server has said the person sees the 30.)
    let to = stopped.path("photo.jpg");
    let stopping = stopped.camera_on(&stopped_desktop, &["--photo", "--timer", "30", "--to", to.to_str().unwrap()]);
    let pid = stopping.pid();
    stopped.until_asked("the count under way", |rig| has(&rig.shown(pid), "Status", "29"));
    off_the_display(&stopped_desktop);

    let (cams, pictures) = (held.path("cams"), held.path("home/Pictures"));
    let watch = held.watch(&[&cams]);
    let camera = held.camera_on(&held_desktop, &[]);
    let held_pid = camera.pid();
    watch.until("the camera on", || on(&cams, "a"));
    off_the_display(&held_desktop);
    assert_eq!(held.ask(held_pid, serde_json::json!({ "invoke": "take-photo" }))["ok"], true);

    let said = stopping.answer();
    assert!(said["error"].as_str().is_some_and(|e| e.contains("Part of Camera's window is off the screen")), "{said}");
    assert!(!to.exists());
    held.until_asked("the request refused", |rig| {
        let now = rig.shown(held_pid);
        assert!(!has(&now, "Status", "2"), "no count while the window is off its display: {now:?}");
        now.iter().any(|(_, n, _)| n.contains("cancelled because Camera’s window was out of sight"))
    });
    assert!(std::fs::read_dir(&pictures).unwrap().next().is_none(), "no photo");
    assert_eq!(held.ask(held_pid, serde_json::json!({ "invoke": "quit" }))["ok"], true);
    assert!(camera.ended().1.success());
}

/// A video another program asks for, once the person has confirmed it,
/// records the microphone the confirmation names, directly and for the
/// whole video. With voice processing on, the confirmation says so, and
/// the video records that microphone rather than the voice service's
/// source, and keeps it when the default microphone changes as it
/// records. Asked to move it, the sound server leaves it where it is;
/// unplugged, the window says the sound stopped, and no other
/// microphone takes its place.
#[test]
#[ignore = "live: Camera on a headless app_server, with app_server and olo-fakesound built"]
fn a_video_records_the_microphone_the_person_confirmed() {
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let desktop = rig.desktop(Some(serde_json::json!({ "camera": { "confirm_on_screen": true } })));
    let mut sound = Sound::start(&rig.path("sound.sock"), &[("FAKESOUND_MICS", "2"), ("FAKESOUND_VOICE", "1")], rig.deadline);
    let server = format!("unix:{}", sound.socket.display());
    voice_listening(&rig.path("run"), "fake-mic");
    let to = rig.path("video.mp4");
    // (Long enough to outlast the test, which stops it.)
    let recording = rig.start(rig.on(&desktop, &["--video", "--seconds", "60", "--to", to.to_str().unwrap()]).env("PULSE_SERVER", &server));
    let pid = recording.pid();

    let without = "The microphone is recorded without voice processing.";
    rig.until_asked("the confirmation", |rig| rig.shown(pid).iter().any(|(_, n, _)| n.contains(without)));
    let asked = rig.shown(pid).into_iter().find(|(_, n, _)| n.contains(without)).unwrap().1;
    assert!(asked.contains("Fake Microphone"), "the microphone the voice service listens to: {asked}");
    // (OK, the alert's default button.)
    desktop.press_return();
    let mut said = sound.until("record stream", |l| l.contains(": record ") && !l.contains("record stream"));
    sound.tell("default fake-mic-2");
    said.extend(sound.until("the default moved", |l| l.contains("default microphone set to fake-mic-2")));
    rig.until_asked("a second recorded", |rig| recorded_a_second(rig, pid));
    sound.tell("move fake-mic-2");
    let stays = sound.until("the move refused", |l| l.contains("record stream") && l.contains("fake-mic"));
    assert!(stays.last().is_some_and(|l| l.contains("stays on fake-mic:")), "the recording asked not to be moved: {stays:?}");
    said.extend(stays);
    sound.tell("unplug fake-mic");
    said.extend(sound.until("the recording ended", |l| l.contains("ended: fake-mic was unplugged")));
    rig.until_asked("the window to say the sound stopped", |rig| rig.shown(pid).iter().any(|(_, n, _)| n.contains("The sound stopped reaching the video")));
    assert_eq!(rig.ask(pid, serde_json::json!({ "invoke": "record" }))["ok"], true);

    let answer = recording.answer();
    assert_eq!(answer["path"], to.to_str().unwrap(), "{answer}");
    said.extend(sound.said());
    // (A stream's first line; its later ones say "record stream".)
    let records: Vec<&String> = said.iter().filter(|l| l.contains(": record ") && !l.contains("record stream")).collect();
    assert_eq!(records.len(), 1, "one recording of the microphone: {records:?}");
    assert!(records[0].contains(" from fake-mic:"), "the confirmed microphone, directly: {records:?}");
}

/// A capture another program asks for is refused, and says why, when
/// Camera can't read whether the person wants to confirm it or whether
/// the screen is on, or when the screen is locked; and when nothing says
/// its window is seen (here, with no Wayland display).
#[test]
fn a_capture_is_refused_when_the_desktop_cant_say_the_person_would_see_it() {
    let deadline = watch::guard();
    type Case = (fn(&Desk), &'static str);
    let cases: [Case; 4] = [
        (Desk::refuse_settings, "couldn't read Olo's settings"),
        (Desk::refuse_power, "couldn't read whether the screen is on"),
        (|_| {}, "The desktop didn't say that Camera's window is in view"),
        (Desk::lock, "locked"),
    ];
    let runs: Vec<_> = cases
        .iter()
        .map(|(set, said)| {
            let rig = Rig::new(deadline);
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

fn close_during_start(action: &str) {
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let desktop = rig.desktop(Some(serde_json::json!({ "camera": { "confirm_on_screen": true } })));
    let sound = Sound::start(&rig.path("sound.sock"), &[("FAKESOUND_HOLD_LATENCY", "1")], deadline);
    let to = rig.path("video.mp4");
    let run = rig.start(rig.on(&desktop, &["--video", "--seconds", "60", "--to", to.to_str().unwrap()]).env("PULSE_SERVER", format!("unix:{}", sound.socket.display())));
    let pid = run.pid();
    rig.until_asked("the microphone confirmation", |rig| rig.shown(pid).iter().any(|(_, n, _)| n.contains("Fake Microphone")));
    desktop.press_return();
    let held = sound.until("latency request", |l| l.contains("holding latency for client"));
    let client = held.last().unwrap().split_whitespace().last().unwrap();
    assert_eq!(rig.ask(pid, serde_json::json!({"invoke":action}))["ok"], true);
    sound.until("disconnect", |l| l == format!("fakesound: client {client} gone"));
    let answer = run.answer();
    assert_eq!(answer["error"], "The video was cancelled before it started.", "{answer}");
    assert!(!to.exists());
}

#[test]
#[ignore = "live: requires app_server and olo-fakesound"]
fn close_cancels_a_microphone_waiting_for_its_first_reply() {
    close_during_start("close");
}

#[test]
#[ignore = "live: requires app_server and olo-fakesound"]
fn quit_cancels_a_microphone_waiting_for_its_first_reply() {
    close_during_start("quit");
}

/// The microphone's server never acknowledges delete. Disconnect the
/// camera during that wait and keep the original camera in the answer.
#[test]
#[ignore = "live: requires app_server and olo-fakesound"]
fn stop_keeps_the_video_when_sound_never_acknowledges_delete() {
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let desktop = rig.desktop(None);
    let sound = Sound::start(&rig.path("sound.sock"), &[("FAKESOUND_HOLD_DELETE", "1")], deadline);
    let to = rig.path("video.mp4");
    let run = rig.start(rig.on(&desktop, &["--video", "--seconds", "60", "--to", to.to_str().unwrap()]).env("PULSE_SERVER", format!("unix:{}", sound.socket.display())));
    let pid = run.pid();
    rig.until_asked("a second of video", |r| recorded_a_second(r, pid));
    assert_eq!(rig.ask(pid, serde_json::json!({"invoke":"record"}))["ok"], true);
    let held = sound.until("delete request", |l| l.contains("holding delete for client"));
    let client = held.last().unwrap().split_whitespace().last().unwrap();
    std::fs::remove_file(rig.path("cams/a")).unwrap();
    sound.until("disconnect", |l| l == format!("fakesound: client {client} gone"));
    let answer = run.answer();
    assert_eq!(answer["camera"]["key"], "a", "{answer}");
    assert_eq!(answer["path"], to.to_str().unwrap());
    olo_video::read::Video::open(&to).expect("a finished video");
}

/// A recording without a confirmation follows the default input. Losing
/// its last microphone must still tell the person that the video is silent.
#[test]
#[ignore = "live: requires app_server and olo-fakesound"]
fn losing_the_default_microphone_warns_while_video_continues() {
    let deadline = watch::guard();
    let rig = Rig::new(deadline);
    let desktop = rig.desktop(None);
    let mut sound = Sound::start(&rig.path("sound.sock"), &[], deadline);
    let to = rig.path("video.mp4");
    let run = rig.start(rig.on(&desktop, &["--video", "--seconds", "120", "--to", to.to_str().unwrap()]).env("PULSE_SERVER", format!("unix:{}", sound.socket.display())));
    let pid = run.pid();
    rig.until_asked("the recording", |r| recorded_a_second(r, pid));
    sound.tell("unplug fake-mic");
    sound.until("the microphone unplugged", |line| line.contains("ended: fake-mic was unplugged"));
    rig.until_asked("the sound loss shown", |r| r.shown(pid).iter().any(|(_, n, _)| n.contains("The sound stopped reaching the video")));
    assert_eq!(rig.ask(pid, serde_json::json!({"invoke":"record"}))["ok"], true);
    assert_eq!(run.answer()["path"], to.to_str().unwrap());
    olo_video::read::Video::open(&to).expect("a finished video");
}
