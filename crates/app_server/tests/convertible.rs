//! Test the same output requests that Preferences sends. Turning a
//! display back should restore windows unless someone moved them.
//! Adjusting brightness in HDR should survive the next light sample
//! and a settings save by an older client. The sensor reads a private
//! folder and app_server draws the test windows on headless outputs.

use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{fs::DirBuilderExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use olo_protocol::{Event, EventKind, Frame, OutputConfig, OutputInfo, Reply, Request, WindowInfo};
use tempfile::TempDir;

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const HANG_GUARD: Duration = Duration::from_secs(75);

struct Server {
    child: Child,
    log_writer: Option<JoinHandle<()>>,
    dir: TempDir,
    wayland: PathBuf,
    ipc: PathBuf,
    deadline: Instant,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(writer) = self.log_writer.take() {
            let _ = writer.join();
        }
    }
}

impl Server {
    /// A headless app_server with a screen of each size in `screens`
    /// ("1280x800,1280x800"), and `env` besides; its own home, runtime
    /// folder, Rex server, agents folder and Token Pool port, never the
    /// person's.
    fn start(screens: &str, env: &[(&str, &Path)]) -> Self {
        let dir = test_dir::with_limit("turn.", 78);
        let (runtime, home) = (dir.path().join("r"), dir.path().join("h"));
        std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        std::fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        let log = dir.path().join("app_server.log");
        let mut log_file = File::create(&log).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_olo-app-server"));
        cmd.args(["--headless", screens])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("TMPDIR", dir.path())
            .env("DBUS_SYSTEM_BUS_ADDRESS", format!("unix:path={}/no-system", runtime.display()))
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}/no-session", runtime.display()))
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("OLO_TEST_DESKTOP", "1")
            .env("OLO_REX_AGENTS_DIR", dir.path().join("agents"))
            .env("OLO_REX_MANAGE_SOCK", runtime.join("rex-manage.sock"))
            .env("OLO_POOL_PORT", "0")
            .env("OLO_POOL_PROXY_PORT", "0")
            .env("OLO_REALTIME", "0")
            .env("RUST_LOG", "info")
            // Test compositors draw in software, never on the person's GPU.
            .env("OLO_HEADLESS_RENDERER", "software")
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("GALLIUM_DRIVER", "llvmpipe")
            .env("LP_NUM_THREADS", "2")
            .envs(env.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log_file.try_clone().unwrap()));
        // Leave Mesa selection to app_server's headless startup.
        let deadline = Instant::now() + HANG_GUARD;
        let mut child = cmd.spawn().expect("spawn headless olo-app-server");
        let stdout = child.stdout.take().unwrap();
        let (ready, listening) = mpsc::sync_channel(1);
        let log_writer = thread::spawn(move || {
            let mut ready = Some(ready);
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = writeln!(log_file, "{line}");
                if line.contains("IPC listening")
                    && let Some(ready) = ready.take()
                {
                    let _ = ready.send(());
                }
            }
        });
        let server = Server { deadline, child, log_writer: Some(log_writer), dir, wayland: runtime.join("wayland-1"), ipc: runtime.join("olo-wayland-1.sock") };
        listening.recv_timeout(remaining(deadline)).unwrap_or_else(|_| panic!("hit the server hang guard waiting for the IPC listener:\n{}", std::fs::read_to_string(&log).unwrap_or_default()));
        server
    }

    fn request(&self, req: &Request) -> Reply {
        let mut stream = UnixStream::connect(&self.ipc).expect("connect to IPC");
        stream.set_write_timeout(Some(remaining(self.deadline))).unwrap();
        writeln!(stream, "{}", serde_json::to_string(req).unwrap()).unwrap();
        let mut line = String::new();
        BufReader::new(Guarded(stream, self.deadline)).read_line(&mut line).expect("an IPC reply within the hang guard");
        serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad reply {line:?}: {e}"))
    }

    fn window(&self, app_id: &str) -> WindowInfo {
        let Reply::Windows { windows } = self.request(&Request::ListWindows) else { panic!("no windows") };
        windows.into_iter().find(|w| w.app_id == app_id).expect("the test window")
    }

    fn outputs(&self) -> Vec<OutputInfo> {
        let Reply::Outputs { outputs } = self.request(&Request::Outputs) else { panic!("no outputs") };
        outputs
    }

    fn output(&self, name: &str) -> OutputInfo {
        self.outputs().into_iter().find(|o| o.name == name).expect("the display")
    }

    /// A display configured as Preferences configures one.
    fn configure(&self, name: &str, config: OutputConfig) {
        let reply = self.request(&Request::ConfigureOutput { name: name.into(), config });
        assert!(matches!(reply, Reply::Ok), "{reply:?}");
    }

    /// A display turned to `rotation` degrees.
    fn turn(&self, name: &str, rotation: u16) {
        self.configure(name, OutputConfig { rotation: Some(rotation), ..Default::default() });
    }

    /// A window put at `frame`, as an agent or a person's drag puts one.
    fn place(&self, app_id: &str, frame: Frame) {
        let reply = self.request(&Request::Place { id: self.window(app_id).id, frame });
        assert!(matches!(reply, Reply::Ok), "{reply:?}");
    }

    /// A connection that receives the displays' changes.
    fn outputs_changed(&self) -> Changes {
        let mut stream = UnixStream::connect(&self.ipc).expect("connect to IPC");
        stream.set_write_timeout(Some(remaining(self.deadline))).unwrap();
        writeln!(stream, "{}", serde_json::to_string(&Request::SubscribeTo { events: vec![EventKind::Outputs] }).unwrap()).unwrap();
        let mut reader = BufReader::new(Guarded(stream, self.deadline));
        let mut line = String::new();
        reader.read_line(&mut line).expect("the subscription's reply within the hang guard");
        assert!(matches!(serde_json::from_str(line.trim()), Ok(Reply::Ok)), "{line}");
        Changes(reader)
    }
}

/// The displays' changes as app_server sends them.
struct Changes(BufReader<Guarded>);

// Use the same deadline across partial reads, events and Wayland round trips.
fn remaining(deadline: Instant) -> Duration {
    let left = deadline.saturating_duration_since(Instant::now());
    assert!(!left.is_zero(), "convertible desktop hit the hang guard");
    left
}

struct Guarded(UnixStream, Instant);

impl std::io::Read for Guarded {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        self.0.set_read_timeout(Some(remaining(self.1)))?;
        std::io::Read::read(&mut self.0, bytes)
    }
}

impl Changes {
    /// The displays as the first change that `done` takes says them,
    /// within one hang guard for the whole wait; app_server closing the
    /// connection fails the test.
    fn until(&mut self, what: &str, done: impl Fn(&[OutputInfo]) -> bool) -> Vec<OutputInfo> {
        loop {
            remaining(self.0.get_ref().1);
            let mut line = String::new();
            let read = self.0.read_line(&mut line).unwrap_or_else(|e| panic!("hit the hang guard waiting for {what}: {e}"));
            assert!(read > 0, "app_server closed the connection while waiting for {what}");
            if let Ok(Reply::Event { event: Event::OutputsChanged { outputs } }) = serde_json::from_str(line.trim())
                && done(&outputs)
            {
                return outputs;
            }
        }
    }
}

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    /// The size of the configure coming with the next `xdg_surface`
    /// configure, and the last configure not yet answered.
    size: (i32, i32),
    unanswered: Option<(u32, (i32, i32))>,
    synced: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(c: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => c.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                "wl_shm" => c.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => c.wm = Some(registry.bind(name, version.min(2), qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Client {
    fn event(_: &mut Self, wm: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Client {
    fn event(c: &mut Self, _: &xdg_toplevel::XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            c.size = (width, height);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(c: &mut Self, _: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            c.unanswered = Some((serial, c.size));
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Client {
    fn event(c: &mut Self, _: &wl_callback::WlCallback, event: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_callback::Event::Done { .. } = event {
            c.synced += 1;
        }
    }
}

delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_surface::WlSurface);

/// An app's window that draws each size it's asked for, at scale 1.
struct Window {
    deadline: Instant,
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
    pool: wl_shm_pool::WlShmPool,
    _file: File,
    drawn: (i32, i32),
    app_id: String,
}

/// Room for a buffer of the whole display.
const POOL: usize = 1280 * 1280 * 4;

impl Window {
    fn open(server: &Server, app_id: &str) -> Self {
        let conn = Connection::from_socket(UnixStream::connect(&server.wayland).expect("connect")).expect("wayland connection");
        let queue = conn.new_event_queue::<Client>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let file = OpenOptions::new().read(true).write(true).create_new(true).open(server.dir.path().join(format!("{app_id}.shm"))).unwrap();
        file.set_len(POOL as u64).unwrap();
        let mut client = Client::default();
        let mut queue = queue;
        let _registered = conn.display().sync(&qh, ());
        pump_until(server.deadline, &mut queue, &mut client, "the registry", |c| c.synced == 1);
        let surface = client.compositor.as_ref().expect("wl_compositor").create_surface(&qh, ());
        let xdg = client.wm.as_ref().expect("xdg_wm_base").get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.into());
        let pool = client.shm.as_ref().expect("wl_shm").create_pool(file.as_fd(), POOL as i32, &qh, ());
        surface.commit();
        let mut w = Window { deadline: server.deadline, conn, queue, client, surface, xdg, _toplevel: toplevel, pool, _file: file, drawn: (500, 300), app_id: app_id.into() };
        w.pump_until("the first configure", |c| c.unanswered.is_some());
        w.answer();
        w
    }

    fn pump_until(&mut self, what: &str, done: impl Fn(&Client) -> bool) {
        pump_until(self.deadline, &mut self.queue, &mut self.client, what, done);
    }

    fn sync(&mut self) {
        let before = self.client.synced;
        let _cb = self.conn.display().sync(&self.queue.handle(), ());
        self.pump_until("a round trip", |c| c.synced > before);
    }

    /// The last configure answered with a buffer of its size (the size
    /// drawn before, where it leaves that to the app).
    fn answer(&mut self) {
        let (serial, size) = self.client.unanswered.take().expect("a configure to answer");
        let (w, h) = if size.0 > 0 && size.1 > 0 { size } else { self.drawn };
        self.drawn = (w, h);
        self.xdg.ack_configure(serial);
        let buffer = self.pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &self.queue.handle(), ());
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.commit();
        buffer.destroy();
        self.sync();
    }

    /// Every configure answered until the compositor has finished with
    /// the window: its frame then.
    fn settle(&mut self, server: &Server) -> Frame {
        loop {
            self.sync();
            if self.client.unanswered.is_some() {
                self.answer();
            } else {
                let w = server.window(&self.app_id);
                if !w.settling {
                    return w.frame.expect("the window is on screen");
                }
            }
            assert!(Instant::now() < self.deadline, "hit the hang guard waiting for the window to settle");
        }
    }
}

fn pump_until(deadline: Instant, queue: &mut EventQueue<Client>, client: &mut Client, what: &str, done: impl Fn(&Client) -> bool) {
    loop {
        queue.flush().expect("flush Wayland requests");
        queue.dispatch_pending(client).expect("dispatch Wayland events");
        if done(client) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "hit the Wayland hang guard waiting for {what}");
        if let Some(guard) = queue.prepare_read() {
            let mut fd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: fd describes one descriptor held open by the guard.
            let n = unsafe { libc::poll(&mut fd, 1, remaining.as_millis().max(1) as i32) };
            if n > 0 {
                guard.read().expect("read Wayland events");
            } else if n < 0 {
                let e = std::io::Error::last_os_error();
                assert_eq!(e.kind(), std::io::ErrorKind::Interrupted, "poll Wayland events: {e}");
            }
        }
    }
}

/// A display's size in points, landscape: (wide, high).
fn points(display: &OutputInfo) -> (i32, i32) {
    let mode = display.current_mode.as_ref().expect("a mode");
    let (w, h) = ((mode.width as f64 / display.scale).round() as i32, (mode.height as f64 / display.scale).round() as i32);
    (w.max(h), w.min(h))
}

/// A window at the right of a landscape display, on it: past a portrait
/// one's edge.
fn at_the_right(server: &Server, window: &mut Window, display: &OutputInfo) -> Frame {
    let ((x, y), (wide, high)) = (display.position, points(display));
    server.place(&window.app_id, Frame { x: x + wide - 280, y: y + 40, width: 260, height: 160 });
    let frame = window.settle(server);
    assert!(frame.x >= x && frame.x + frame.width <= x + wide && frame.x + frame.width > x + high, "the window starts on its display where a portrait display can't hold it: {frame:?}");
    frame
}

#[test]
fn each_display_gives_its_windows_their_frames_back_unless_moved_by_hand() {
    let server = Server::start("1280x800,1280x800", &[]);
    let [one, two] = <[OutputInfo; 2]>::try_from(server.outputs()).expect("two displays");
    let mut a = Window::open(&server, "olo.test.turn-back-a");
    let mut b = Window::open(&server, "olo.test.turn-back-b");
    let a_landscape = at_the_right(&server, &mut a, &one);
    at_the_right(&server, &mut b, &two);

    // Both turned to portrait, one after the other: each keeps its own.
    server.turn(&one.name, 90);
    let a_portrait = a.settle(&server);
    assert!(a_portrait.x + a_portrait.width <= one.position.0 + points(&one).1, "the portrait display keeps the window on it: {a_portrait:?}");
    server.turn(&two.name, 90);
    b.settle(&server);
    // The second window moved by hand while its display is turned.
    let (x, y) = server.output(&two.name).position;
    let put = Frame { x: x + 20, y: y + 300, width: 200, height: 140 };
    server.place(&b.app_id, put);
    let b_put = b.settle(&server);
    // A shortcut that doesn't move the window (Caffeinate, as the Palette
    // or a screenshot) isn't a move by hand: the turn back still gives it
    // its frame.
    let reply = server.request(&Request::RunShortcut { id: "caffeinate".into(), window: Some(server.window(&a.app_id).id), output: None });
    assert!(matches!(reply, Reply::Ok), "{reply:?}");

    server.turn(&one.name, 0);
    assert_eq!(a.settle(&server), a_landscape, "the first display's turn back gives its window its landscape frame");
    server.turn(&two.name, 0);
    let b_after = b.settle(&server);
    assert_eq!((b_after.width, b_after.height), (b_put.width, b_put.height), "the window moved by hand keeps the size it was given: {b_after:?}");
    assert!(b_after.x < server.output(&two.name).position.0 + points(&two).1, "the window moved by hand stays where it was put, not at its frame from before: {b_after:?}");
}

/// A dark room's light sensor (raw 0: the light's level is the curve's
/// least, 20%), in a private folder.
fn dark_room() -> TempDir {
    let light = test_dir::new("olo-light.");
    for (file, text) in [("name", "als\n"), ("in_illuminance_raw", "0\n"), ("in_illuminance_scale", "1.0\n")] {
        std::fs::write(light.path().join(file), text).unwrap();
    }
    light
}

#[test]
fn the_light_moves_the_built_in_panel_alone_once_turned_on() {
    let light = dark_room();
    let server = Server::start("1280x800,1280x800", &[("OLO_INTERNAL_OUTPUT", Path::new("HEADLESS-1")), ("OLO_HEADLESS_COLOR", Path::new("p3-hdr")), ("OLO_LIGHT_SENSOR", light.path())]);
    let mut changes = server.outputs_changed();
    for name in ["HEADLESS-1", "HEADLESS-2"] {
        server.configure(name, OutputConfig { hdr: Some(true), ..Default::default() });
    }
    let (panel, other) = (server.output("HEADLESS-1"), server.output("HEADLESS-2"));
    assert_eq!((panel.hdr, other.hdr), (Some(true), Some(true)), "the stand-in displays show HDR");
    assert_eq!((panel.auto_brightness, other.auto_brightness), (Some(false), None), "the built-in panel alone can follow the light, and doesn't until it's turned on");

    // Turned on: the light's fade moves the panel's SDR white to the dark
    // room's level, and leaves the other display's alone.
    server.configure(&panel.name, OutputConfig { auto_brightness: Some(true), ..Default::default() });
    let dark = changes.until("the light's fade to a dark room's level", |outputs| outputs.iter().any(|o| o.name == panel.name && (o.brightness.unwrap_or(1.0) - 0.2).abs() < 0.01));
    let other_now = dark.iter().find(|o| o.name == other.name).expect("the other display");
    assert_eq!(other_now.sdr_nits, other.sdr_nits, "the light leaves the other display's brightness alone");

    let reply = server.request(&Request::SetOutputBrightness { name: panel.name.clone(), level: 0.6 });
    assert!(matches!(reply, Reply::Ok), "{reply:?}");
    let Reply::Settings { settings } = server.request(&Request::GetSettings) else { panic!("no settings") };
    let (follows, bias) = settings.display.auto_brightness_for(&panel.key, &panel.name);
    assert!(follows, "the brightness follows the light once turned on");
    assert!((bias - 0.4).abs() < 0.01, "60% where the light gives 20% is kept as 40% above it, not {bias}");

    // Preferences' "Everything else's brightness" in HDR (SDR's white, by
    // ConfigureOutput) is the person's level too.
    server.configure(&panel.name, OutputConfig { sdr_nits: Some(120.0), ..Default::default() });
    let level = server.output(&panel.name).brightness.expect("the panel's level");
    let Reply::Settings { settings } = server.request(&Request::GetSettings) else { panic!("no settings") };
    let (_, slid) = settings.display.auto_brightness_for(&panel.key, &panel.name);
    assert!((slid - (level - 0.2)).abs() < 0.01 && (slid - bias).abs() > 0.05, "the slider's {level} is kept as its own bias from the light's 20%, not {slid}");

    // A client's bias is kept within the range Olo keeps its own in.
    server.configure(&panel.name, OutputConfig { light_bias: Some(5.0), ..Default::default() });
    let Reply::Settings { settings } = server.request(&Request::GetSettings) else { panic!("no settings") };
    assert_eq!(settings.display.auto_brightness_for(&panel.key, &panel.name).1, 1.0, "a bias past 1 is kept at 1");
    server.configure(&panel.name, OutputConfig { light_bias: Some(bias), ..Default::default() });

    // A client built before these settings sends its copy without them.
    let mut older = serde_json::to_value(&settings).unwrap();
    for config in older["display"]["outputs"].as_object_mut().unwrap().values_mut() {
        for field in ["auto_rotate", "auto_brightness", "light_bias"] {
            config.as_object_mut().unwrap().remove(field);
        }
    }
    let reply = server.request(&Request::SetSettings { settings: serde_json::from_value(older).unwrap() });
    assert!(matches!(reply, Reply::Ok), "{reply:?}");
    let Reply::Settings { settings } = server.request(&Request::GetSettings) else { panic!("no settings") };
    assert_eq!(settings.display.auto_brightness_for(&panel.key, &panel.name), (follows, bias), "an older client's settings keep the person's choice and bias");
}

#[test]
fn two_built_in_panels_follow_no_sensor() {
    let light = dark_room();
    let server = Server::start("1280x800,1280x800", &[("OLO_INTERNAL_OUTPUT", Path::new("HEADLESS-1,HEADLESS-2")), ("OLO_SENSORS", Path::new("1")), ("OLO_LIGHT_SENSOR", light.path())]);
    for mirror in [false, true] {
        if mirror {
            server.configure("HEADLESS-2", OutputConfig { mirror: Some("HEADLESS-1".into()), ..Default::default() });
            assert!(server.output("HEADLESS-2").mirror_of.is_some());
        }
        for o in server.outputs() {
            assert_eq!((o.auto_rotate, o.auto_brightness), (None, None), "ambiguous sensor on {}", o.name);
        }
    }
}

#[test]
fn next_display_only_changes_the_return_frame_if_there_is_a_destination() {
    for screens in ["1280x800", "1280x800,1280x800"] {
        let server = Server::start(screens, &[]);
        let one = server.output("HEADLESS-1");
        let mut window = Window::open(&server, "olo.test.turn-shortcut");
        let landscape = at_the_right(&server, &mut window, &one);
        server.turn(&one.name, 90);
        window.settle(&server);
        let id = server.window(&window.app_id).id;
        let reply = server.request(&Request::RunShortcut { id: "next-display".into(), window: Some(id), output: None });
        assert!(matches!(reply, Reply::Ok), "{reply:?}");
        window.settle(&server);
        server.turn(&one.name, 0);
        let after = window.settle(&server);
        if screens.contains(',') {
            assert!(after.x >= server.output("HEADLESS-2").position.0, "the window should stay on the second screen: {after:?}");
        } else {
            assert_eq!(after, landscape);
        }
    }
}
