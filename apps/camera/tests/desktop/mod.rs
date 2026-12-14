//! A headless app_server of the test's own, drawing in software, for
//! Camera's window: app_server says whether a person would see it
//! (olo-surface-sight-v1), as on the person's desktop. The tests that use
//! it are live: they need `olo-app-server` (and, for sound,
//! `olo-fakesound`) built beside `olo-camera`.

#![allow(dead_code)]

use std::{
    io::{BufRead as _, BufReader, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

use olo_protocol::{Client, Event, EventKind, Reply, Request, SyntheticEvent, WindowInfo};

/// A program built beside `olo-camera`, in the same profile.
pub fn built(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_BIN_EXE_olo-camera")).with_file_name(name);
    assert!(path.is_file(), "build {name} beside olo-camera before running the live tests");
    path
}

/// Software drawing, for app_server and the kit's Vulkan: nothing a test
/// draws touches the person's GPU.
fn software(command: &mut Command) {
    command.env("OLO_HEADLESS_RENDERER", "software").env("LIBGL_ALWAYS_SOFTWARE", "1").env("GALLIUM_DRIVER", "llvmpipe").env("VK_LOADER_DRIVERS_SELECT", "lvp*").env("LP_NUM_THREADS", "2");
    if let Some(mesa) = ["/usr/share/glvnd/egl_vendor.d/50_mesa.json", "/etc/glvnd/egl_vendor.d/50_mesa.json"].into_iter().find(|p| Path::new(p).is_file()) {
        command.env("__EGL_VENDOR_LIBRARY_FILENAMES", mesa);
    }
}

pub struct Desktop {
    child: Child,
    reader: Option<std::thread::JoinHandle<()>>,
    runtime: PathBuf,
    deadline: Instant,
}

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.child.kill();
        super::test_child::wait(&mut self.child, self.deadline);
        let _ = self.reader.take().unwrap().join();
    }
}

impl Desktop {
    /// app_server on one 1280 × 800 display at 1×, its runtime folder
    /// `runtime` (Camera's too), its home `home`; `settings`' top-level
    /// keys go over its app_server.json's, which, as a test session's,
    /// never locks, blanks or sleeps.
    pub fn start(runtime: &Path, home: &Path, settings: Option<serde_json::Value>, deadline: Instant) -> Desktop {
        let program = built("olo-app-server");
        std::fs::DirBuilder::new().recursive(true).create(runtime).unwrap();
        std::fs::set_permissions(runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = home.join("desktop-config");
        std::fs::create_dir_all(config.join("olo")).unwrap();
        let mut all = serde_json::json!({
            "power": { "display_off_minutes": 0, "sleep_minutes": 0, "lock_on_display_off": false },
            "screen_saver": { "enabled": false, "lock": false },
            "display": { "scale": 1.0 },
        });
        if let (Some(all), Some(serde_json::Value::Object(settings))) = (all.as_object_mut(), settings) {
            all.extend(settings);
        }
        std::fs::write(config.join("olo/app_server.json"), all.to_string()).unwrap();
        let log = std::fs::File::create(runtime.with_file_name("app_server.log")).unwrap();
        let mut command = Command::new(program);
        command
            .args(["--headless", "1280x800"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home)
            .env("TMPDIR", runtime)
            .env("PULSE_SERVER", format!("unix:{}", runtime.join("no-sound").display()))
            .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nonexistent")
            .env("MESA_SHADER_CACHE_DISABLE", "true")
            .env("OLO_POOL_PORT", "0")
            .env("XDG_RUNTIME_DIR", runtime)
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_STATE_HOME", home.join("desktop-state"))
            .env("XDG_DATA_HOME", home.join("desktop-data"))
            .env("OLO_REALTIME", "0")
            .env("RUST_LOG", "info")
            .stdout(Stdio::piped())
            .stderr(log);
        software(&mut command);
        let mut child = command.spawn().expect("app_server starts");
        let out = child.stdout.take().unwrap();
        let (ready, listening) = mpsc::sync_channel(1);
        let reader = std::thread::spawn(move || {
            let mut ready = Some(ready);
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if line.contains("IPC listening")
                    && let Some(ready) = ready.take()
                {
                    let _ = ready.send(());
                }
            }
        });
        let desktop = Desktop { child, reader: Some(reader), runtime: runtime.to_owned(), deadline };
        listening.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("the hang guard ended the wait for app_server's socket");
        desktop
    }

    /// Runs `command` as a program on this desktop.
    pub fn client(&self, command: &mut Command) {
        command.env("WAYLAND_DISPLAY", "wayland-1").env("XDG_RUNTIME_DIR", &self.runtime).env("OLO_SOCKET", self.socket());
        software(command);
    }

    fn socket(&self) -> PathBuf {
        self.runtime.join("olo-wayland-1.sock")
    }

    fn ipc(&self) -> Client {
        Client::connect_to(&self.socket()).unwrap().answers_within(self.deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)))
    }

    pub fn request(&self, request: &Request) -> Reply {
        self.ipc().request(request).unwrap()
    }

    /// The window of app `app_id`, once there is one (app_server says
    /// when the windows change).
    pub fn window(&self, app_id: &str) -> WindowInfo {
        let events = self.ipc().into_events_of(&[EventKind::Windows]).unwrap();
        if let Reply::Windows { windows } = self.request(&Request::ListWindows)
            && let Some(w) = windows.into_iter().find(|w| w.app_id == app_id)
        {
            return w;
        }
        for event in events {
            if let Event::WindowsChanged { windows } = event.expect("the hang guard ended the wait for a window")
                && let Some(w) = windows.into_iter().find(|w| w.app_id == app_id)
            {
                return w;
            }
        }
        panic!("app_server stopped telling of windows before {app_id}'s came")
    }

    /// Return pressed and let go, into whatever has the keyboard.
    pub fn press_return(&self) {
        let key = |pressed| SyntheticEvent::Key { key: 28, pressed };
        let reply = self.request(&Request::Synthetic { events: vec![key(true), key(false)] });
        assert!(matches!(reply, Reply::Ok), "{reply:?}");
    }

    /// The overview opened (`true`) or left: it covers the windows.
    pub fn overview(&self, show: bool) {
        let reply = self.request(&Request::Overview { show: Some(show), app: None });
        assert!(matches!(reply, Reply::Overview { .. }), "{reply:?}");
    }
}

/// The stand-in sound server, its lines read as they come. Dropped, it
/// is ended.
pub struct Sound {
    child: Child,
    reader: Option<std::thread::JoinHandle<()>>,
    /// Where the test tells it to move or unplug a stream ([`Sound::tell`]).
    commands: std::process::ChildStdin,
    pub socket: PathBuf,
    lines: Receiver<String>,
    deadline: Instant,
}

impl Drop for Sound {
    fn drop(&mut self) {
        let _ = self.child.kill();
        super::test_child::wait(&mut self.child, self.deadline);
        let _ = self.reader.take().unwrap().join();
    }
}

impl Sound {
    /// `olo-fakesound` at `socket`, with what `env` sets.
    pub fn start(socket: &Path, env: &[(&str, &str)], deadline: Instant) -> Sound {
        let program = built("olo-fakesound");
        let mut command = Command::new(program);
        command
            .arg(socket)
            .env_clear()
            .env("HOME", socket.parent().unwrap())
            .env("TMPDIR", socket.parent().unwrap())
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("olo-fakesound starts");
        let commands = child.stdin.take().unwrap();
        let err = child.stderr.take().unwrap();
        let (tx, lines) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let sound = Sound { child, reader: Some(reader), commands, socket: socket.to_owned(), lines, deadline };
        sound.until("listening", |l| l.starts_with("fakesound: listening"));
        sound
    }

    /// Waits for a line `ready` takes, until the hang guard; the lines
    /// before it, with it.
    pub fn until(&self, what: &str, ready: impl Fn(&str) -> bool) -> Vec<String> {
        let mut seen = Vec::new();
        loop {
            match self.lines.recv_timeout(self.deadline.saturating_duration_since(Instant::now())) {
                Ok(line) => {
                    let done = ready(&line);
                    seen.push(line);
                    if done {
                        return seen;
                    }
                }
                Err(RecvTimeoutError::Timeout) => panic!("the hang guard ended the wait for the sound server's {what}"),
                Err(RecvTimeoutError::Disconnected) => panic!("the sound server ended before its {what}"),
            }
        }
    }

    /// The lines it has said since the last look.
    pub fn said(&self) -> Vec<String> {
        self.lines.try_iter().collect()
    }

    /// A command for it, a line: `move SOURCE` moves the record streams
    /// that allow it to that source, `unplug SOURCE` ends the source's.
    pub fn tell(&mut self, command: &str) {
        self.commands.write_all(format!("{command}\n").as_bytes()).unwrap();
        self.commands.flush().unwrap();
    }
}

/// A line of the voice service's state, as `olo-voice --service` keeps it
/// in the runtime folder: listening to `microphone`.
pub fn voice_listening(runtime: &Path, microphone: &str) {
    let state = serde_json::json!({ "pid": 0, "running": true, "microphone": microphone });
    let mut f = std::fs::File::create(runtime.join("olo-voice.json")).unwrap();
    f.write_all(state.to_string().as_bytes()).unwrap();
}
