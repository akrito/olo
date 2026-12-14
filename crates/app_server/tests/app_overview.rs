//! The app Overview (⌃↓, `{"type":"overview","show":true,"app":…}`) on a
//! headless app_server with real Wayland clients:
//!
//! - It shows the app's windows from every workspace, each in its
//!   workspace's pane, and no other app's. Minimized windows stay out,
//!   and an app with nothing to show gets no overview.
//! - ⌃↓ brings out the focused app's windows. ⌃↓, ⌃↑ and Esc put it
//!   away, and ⌃↓ puts the full overview away too.
//! - A window picked on another workspace brings that workspace in.

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

use std::{
    fs::File,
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

use olo_protocol::{Frame, OverviewInfo, Reply, Request, SyntheticEvent, WindowId};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const HANG_GUARD: Duration = Duration::from_secs(75);

/// evdev key codes.
const ESC: u32 = 1;
const LEFTCTRL: u32 = 29;
const UP: u32 = 103;
const DOWN: u32 = 108;

struct Server {
    deadline: Instant,
    child: Child,
    log_writer: Option<JoinHandle<()>>,
    dir: TempDir,
    wayland: PathBuf,
    ipc: PathBuf,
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
    fn start() -> Self {
        let deadline = Instant::now() + HANG_GUARD;
        let dir = test_dir::new("aov.");
        let (runtime, home) = (dir.path().join("r"), dir.path().join("h"));
        std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        std::fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        let log = dir.path().join("app_server.log");
        let mut log_file = File::create(&log).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_olo-app-server"));
        cmd.args(["--headless", "1280x800"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("OLO_REALTIME", "0")
            .env("OLO_POOL_PORT", "0")
            .env("OLO_POOL_PROXY_PORT", "0")
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}/bus", runtime.display()))
            .env("DBUS_SYSTEM_BUS_ADDRESS", format!("unix:path={}/system", runtime.display()))
            .env("RUST_LOG", "info")
            // Test compositors draw in software, never on the person's GPU.
            .env("OLO_HEADLESS_RENDERER", "software")
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("GALLIUM_DRIVER", "llvmpipe")
            .env("LP_NUM_THREADS", "2")
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log_file.try_clone().unwrap()));
        if let Some(mesa) = ["/usr/share/glvnd/egl_vendor.d/50_mesa.json", "/etc/glvnd/egl_vendor.d/50_mesa.json"].into_iter().find(|p| Path::new(p).is_file()) {
            cmd.env("__EGL_VENDOR_LIBRARY_FILENAMES", mesa);
        }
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
        listening.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap_or_else(|error| {
            let reason = match error {
                mpsc::RecvTimeoutError::Timeout => "hit the server hang guard waiting for the app_server IPC listener",
                mpsc::RecvTimeoutError::Disconnected => "app_server closed its log before its IPC listener was ready",
            };
            panic!("{reason}:\n{}", std::fs::read_to_string(&log).unwrap_or_default())
        });
        assert!(matches!(server.request(&Request::Ping), Reply::Pong { .. }));
        server
    }

    fn request(&self, req: &Request) -> Reply {
        olo_protocol::Client::connect_to(&self.ipc).unwrap().answers_within(self.deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))).request(req).unwrap()
    }

    fn ask(&self, req: Request) {
        let reply = self.request(&req);
        assert!(matches!(reply, Reply::Ok), "{req:?} answered {reply:?}");
    }

    /// The window called `title`.
    fn id(&self, title: &str) -> WindowId {
        self.windows().into_iter().find(|w| w.title == title).unwrap_or_else(|| panic!("no window {title}")).id
    }

    fn windows(&self) -> Vec<olo_protocol::WindowInfo> {
        let Reply::Windows { windows } = self.request(&Request::ListWindows) else { panic!("no windows") };
        windows
    }

    fn overview(&self, show: Option<bool>, app: Option<&str>) -> OverviewInfo {
        let Reply::Overview { overview } = self.request(&Request::Overview { show, app: app.map(Into::into) }) else { panic!("no overview") };
        overview
    }

    /// Keys pressed together and let go, as a keyboard sends them.
    fn press(&self, keys: &[u32]) {
        let down = keys.iter().map(|&key| SyntheticEvent::Key { key, pressed: true });
        let up = keys.iter().rev().map(|&key| SyntheticEvent::Key { key, pressed: false });
        self.ask(Request::Synthetic { events: down.chain(up).collect() });
    }

    /// The pointer into the overview's margin, over no window's picture,
    /// so the window chosen is the one the overview starts on.
    fn pointer_aside(&self) {
        self.ask(Request::Synthetic { events: vec![SyntheticEvent::Move { x: 2.0, y: 2.0 }] });
    }

    fn workspace_showing(&self) -> u32 {
        let Reply::Workspaces { current, .. } = self.request(&Request::Workspaces) else { panic!("no workspaces") };
        current
    }

    fn scale(&self) -> i32 {
        let Reply::Outputs { outputs } = self.request(&Request::Outputs) else { panic!("no outputs") };
        let scale = outputs.first().expect("a display").scale;
        assert_eq!(scale.fract(), 0.0, "the test draws at a whole scale");
        scale as i32
    }
}

/// The key that types `letter` (the overview's letters are on the
/// keyboard's letter rows, app_server's `hints::letter`).
fn letter_key(letter: &str) -> u32 {
    let c = letter.to_ascii_lowercase().chars().next().expect("a letter");
    [(16, "qwertyuiop"), (30, "asdfghjkl"), (44, "zxcvbnm")].into_iter().find_map(|(first, row)| row.find(c).map(|i| first + i as u32)).unwrap_or_else(|| panic!("no key types {letter}"))
}

/// Whether `a` lies within `b`.
fn inside(a: Frame, b: Frame) -> bool {
    a.x >= b.x && a.y >= b.y && a.x + a.width <= b.x + b.width && a.y + a.height <= b.y + b.height
}

/// The windows an overview shows, by title, sorted.
fn titles(o: &OverviewInfo) -> Vec<&str> {
    let mut t: Vec<&str> = o.windows.iter().map(|w| w.title.as_str()).collect();
    t.sort();
    t
}

/// One Wayland connection: an app with one window or more.
#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    /// Configures received, by the window's number, not yet answered.
    configures: Vec<(usize, u32)>,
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

impl Dispatch<xdg_surface::XdgSurface, usize> for Client {
    fn event(c: &mut Self, _: &xdg_surface::XdgSurface, event: xdg_surface::Event, n: &usize, _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            c.configures.push((*n, serial));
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

delegate_noop!(Client: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_surface::WlSurface);

struct Window {
    _surface: wl_surface::WlSurface,
    _xdg: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
}

struct App {
    deadline: Instant,
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    pool: wl_shm_pool::WlShmPool,
    _file: File,
    scale: i32,
    windows: Vec<Window>,
}

/// Each window's size, in points.
const SIZE: (i32, i32) = (320, 240);

impl App {
    fn connect(server: &Server) -> Self {
        let conn = Connection::from_socket(UnixStream::connect(&server.wayland).expect("connect")).expect("wayland connection");
        let mut queue = conn.new_event_queue::<Client>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Client::default();
        let _registered = conn.display().sync(&qh, ());
        pump_until(server.deadline, &mut queue, &mut client, "the Wayland registry round trip", |c| c.synced == 1);
        assert!(client.compositor.is_some() && client.shm.is_some() && client.wm.is_some(), "the server's required Wayland globals");
        let scale = server.scale();
        let pool_size = (SIZE.0 * SIZE.1 * 4 * scale * scale) as usize;
        let file = tempfile::tempfile_in(server.dir.path()).expect("a file for the windows' buffers");
        file.set_len(pool_size as u64).unwrap();
        let pool = client.shm.as_ref().unwrap().create_pool(file.as_fd(), pool_size as i32, &qh, ());
        App { deadline: server.deadline, conn, queue, client, pool, _file: file, scale, windows: Vec::new() }
    }

    /// A window of app `app_id` called `title`, opened as apps open
    /// them: committed bare, its first configure answered with its
    /// first content.
    fn open(&mut self, app_id: &str, title: &str) {
        let qh = self.queue.handle();
        let n = self.windows.len();
        let surface = self.client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let xdg = self.client.wm.as_ref().unwrap().get_xdg_surface(&surface, &qh, n);
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.into());
        toplevel.set_title(title.into());
        surface.set_buffer_scale(self.scale);
        surface.commit();
        pump_until(self.deadline, &mut self.queue, &mut self.client, "the first configure", |c| c.configures.iter().any(|(w, _)| *w == n));
        let serial = self.client.configures.iter().rev().find(|(w, _)| *w == n).unwrap().1;
        self.client.configures.retain(|(w, _)| *w != n);
        xdg.ack_configure(serial);
        let (w, h) = (SIZE.0 * self.scale, SIZE.1 * self.scale);
        let buffer = self.pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        buffer.destroy();
        self.windows.push(Window { _surface: surface, _xdg: xdg, _toplevel: toplevel });
        let before = self.client.synced;
        let _cb = self.conn.display().sync(&qh, ());
        pump_until(self.deadline, &mut self.queue, &mut self.client, "a round trip", |c| c.synced > before);
    }
}

/// Wait for a protocol event with a hang guard.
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

const INK: &str = "olo.test.ink";
const MOSS: &str = "olo.test.moss";

#[test]
#[ignore = "live: headless app_server with Wayland clients"]
fn the_app_overview_shows_one_apps_windows_from_every_workspace() {
    let server = Server::start();
    let mut app = App::connect(&server);
    for title in ["Ink 1", "Ink 2", "Ink 3"] {
        app.open(INK, title);
    }
    app.open(MOSS, "Moss");
    server.ask(Request::MoveToWorkspace { id: server.id("Ink 2"), index: 1, output: None });
    server.ask(Request::Minimize { id: server.id("Ink 3") });
    server.pointer_aside();
    server.ask(Request::Activate { id: server.id("Ink 1") });

    let o = server.overview(Some(true), Some(INK));
    assert!(o.shown, "Ink's overview opened");
    assert_eq!(o.app.as_deref(), Some(INK));
    assert_eq!(titles(&o), ["Ink 1", "Ink 2"], "Ink's windows but the minimized one, and no other app's");
    let ink2 = o.windows.iter().find(|w| w.title == "Ink 2").unwrap();
    assert_eq!(ink2.workspace, 1, "Ink 2 is in workspace 2's pane");
    assert!(o.panes.iter().any(|p| !p.new && p.workspace == 1 && inside(ink2.frame, p.frame)), "workspace 2 has a pane, Ink 2 in it");
    assert!(o.windows.iter().find(|w| w.title == "Ink 1").unwrap().chosen, "the focused window is chosen");
    let mut letters: Vec<_> = o.windows.iter().map(|w| w.letter.clone()).collect();
    letters.dedup();
    assert!(letters.iter().all(Option::is_some) && letters.len() == 2, "each window is lettered, each its own letter");
    assert!(!server.overview(Some(false), None).shown);

    // Another app than the focused one: its window used last is chosen.
    let o = server.overview(Some(true), Some(MOSS));
    assert_eq!(titles(&o), ["Moss"]);
    assert!(o.windows[0].chosen);
    server.overview(Some(false), None);

    // The full overview has every window still, Moss's too.
    let o = server.overview(Some(true), None);
    assert_eq!((o.app.as_deref(), titles(&o)), (None, vec!["Ink 1", "Ink 2", "Moss"]));
    server.overview(Some(false), None);

    // Nothing to show: no overview. (Ink 2 back on the workspace
    // showing first: a window on one that isn't can't be minimized.)
    server.ask(Request::MoveToWorkspace { id: server.id("Ink 2"), index: 0, output: None });
    for id in ["Ink 1", "Ink 2"].map(|t| server.id(t)) {
        server.ask(Request::Minimize { id });
    }
    assert!(server.windows().iter().filter(|w| w.app_id == INK).all(|w| w.minimized), "every Ink window minimized");
    assert!(!server.overview(Some(true), Some(INK)).shown, "an app whose windows are all minimized has no overview");
    assert!(!server.overview(Some(true), Some("olo.test.none")).shown, "an app with no windows has no overview");
}

#[test]
#[ignore = "live: headless app_server with Wayland clients"]
fn keys_bring_the_app_overview_out_and_away_and_a_pick_goes_to_its_workspace() {
    let server = Server::start();
    let mut app = App::connect(&server);
    app.open(INK, "Ink 1");
    app.open(INK, "Ink 2");
    app.open(MOSS, "Moss");
    server.ask(Request::MoveToWorkspace { id: server.id("Ink 2"), index: 1, output: None });
    server.ask(Request::Activate { id: server.id("Ink 1") });
    let shown = || server.overview(None, None);

    // ⌃↓ out and away again.
    server.press(&[LEFTCTRL, DOWN]);
    let o = shown();
    assert!(o.shown && o.app.as_deref() == Some(INK), "⌃↓ brought out the focused app's windows: {o:?}");
    server.press(&[LEFTCTRL, DOWN]);
    assert!(!shown().shown, "⌃↓ put the app Overview away");

    // Esc, and ⌃↑, put it away; ⌃↑ doesn't bring the full one out instead.
    server.press(&[LEFTCTRL, DOWN]);
    assert!(shown().shown);
    server.press(&[ESC]);
    assert!(!shown().shown, "Esc put the app Overview away");
    server.press(&[LEFTCTRL, DOWN]);
    assert!(shown().shown);
    server.press(&[LEFTCTRL, UP]);
    assert!(!shown().shown, "⌃↑ put the app Overview away");

    // ⌃↓ puts the full overview away too.
    server.press(&[LEFTCTRL, UP]);
    let o = shown();
    assert!(o.shown && o.app.is_none(), "⌃↑ brought out the full overview");
    server.press(&[LEFTCTRL, DOWN]);
    assert!(!shown().shown, "⌃↓ put the full overview away");

    // Ink 2, picked by its letter, comes forward on workspace 2.
    server.press(&[LEFTCTRL, DOWN]);
    let o = shown();
    let letter = o.windows.iter().find(|w| w.title == "Ink 2").and_then(|w| w.letter.clone()).expect("Ink 2 lettered");
    assert_eq!(server.workspace_showing(), 0);
    server.press(&[letter_key(&letter)]);
    assert!(!shown().shown, "picking a window put the overview away");
    assert_eq!(server.workspace_showing(), 1, "Ink 2's workspace shows");
    assert!(server.windows().iter().any(|w| w.title == "Ink 2" && w.focused), "Ink 2 is the active window");
}
