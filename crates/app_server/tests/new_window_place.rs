//! Where a new window opens (`TilingSettings::new_window_place`,
//! Preferences ▸ Windows ▸ New Windows in Standard Mode), on a headless app_server
//! with real Wayland clients:
//!
//! - By default, in BeOS's cascade from the display's top left: a second
//!   window a cascade step from the first.
//! - With the middle chosen, a window opens in the middle of the display.
//!   Where a window is already, the next opens a step down and to the
//!   right of it, whether it has the same size (the same top left) or
//!   another (the same middle).
//! - A dialog still opens over its window, a quarter of the way down.
//! - A window that sizes itself after it shows keeps its middle.

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{fs::DirBuilderExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use olo_protocol::{Frame, NewWindowPlace, Reply, Request};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1;
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const SERVER_HANG_GUARD: Duration = Duration::from_secs(75);
const CONFIGURE_HANG_GUARD: Duration = Duration::from_secs(75);
/// The cascade's step (app_server's `tiling::CASCADE`).
const STEP: i32 = 24;

struct Server {
    child: Child,
    dir: TempDir,
    wayland: PathBuf,
    ipc: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(screens: &str) -> Self {
        let dir = test_dir::new("nwp.");
        let (runtime, home) = (dir.path().join("r"), dir.path().join("h"));
        std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        std::fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        let log = dir.path().join("app_server.log");
        let log_file = File::create(&log).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_olo-app-server"));
        cmd.args(["--headless", screens])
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
            .stdout(Stdio::from(log_file.try_clone().unwrap()))
            .stderr(Stdio::from(log_file));
        if let Some(mesa) = ["/usr/share/glvnd/egl_vendor.d/50_mesa.json", "/etc/glvnd/egl_vendor.d/50_mesa.json"].into_iter().find(|p| Path::new(p).is_file()) {
            cmd.env("__EGL_VENDOR_LIBRARY_FILENAMES", mesa);
        }
        let child = cmd.spawn().expect("spawn headless olo-app-server");
        let mut server = Server { child, dir, wayland: runtime.join("wayland-1"), ipc: runtime.join("olo-wayland-1.sock") };
        let deadline = Instant::now() + SERVER_HANG_GUARD;
        while UnixStream::connect(&server.ipc).is_err() {
            if server.child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                panic!("server exited or hit the IPC hang guard: {}", std::fs::read_to_string(&log).unwrap_or_default());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(server.request(&Request::Ping), Reply::Pong { .. }));
        server
    }

    fn request(&self, req: &Request) -> Reply {
        let mut stream = UnixStream::connect(&self.ipc).expect("connect to IPC");
        stream.set_read_timeout(Some(CONFIGURE_HANG_GUARD)).unwrap();
        stream.set_write_timeout(Some(CONFIGURE_HANG_GUARD)).unwrap();
        writeln!(stream, "{}", serde_json::to_string(req).unwrap()).map_err(|error| ipc_error("sending an IPC request", error)).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).map_err(|error| ipc_error("waiting for an IPC reply", error)).unwrap();
        serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad reply {line:?}: {e}"))
    }

    fn choose(&self, place: NewWindowPlace) {
        let Reply::Settings { mut settings, .. } = self.request(&Request::GetSettings) else { panic!("no settings") };
        settings.tiling.new_window_place = Some(place);
        assert!(matches!(self.request(&Request::SetSettings { settings }), Reply::Ok));
    }

    /// The room for windows on the display. With no Deskbar here it is
    /// the whole screen, so its middle is the screen's.
    fn room(&self) -> Frame {
        let Reply::UsableAreas { areas } = self.request(&Request::UsableAreas) else { panic!("no usable areas") };
        areas.into_iter().next().expect("a display").area
    }

    fn scale(&self) -> i32 {
        let Reply::Outputs { outputs } = self.request(&Request::Outputs) else { panic!("no outputs") };
        let scale = outputs.first().expect("a display").scale;
        assert_eq!(scale.fract(), 0.0, "the test draws at a whole scale");
        scale as i32
    }

    /// Window `app_id`'s frame (tab and border included), once it has
    /// stopped settling.
    fn frame(&self, app_id: &str) -> Frame {
        let deadline = Instant::now() + CONFIGURE_HANG_GUARD;
        loop {
            let Reply::Windows { windows } = self.request(&Request::ListWindows) else { panic!("no windows") };
            let w = windows.into_iter().find(|w| w.app_id == app_id).unwrap_or_else(|| panic!("no window {app_id}"));
            if !w.settling
                && let Some(frame) = w.frame
            {
                return frame;
            }
            assert!(Instant::now() < deadline, "hit the hang guard waiting for {app_id} to settle");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn ipc_error(what: &str, error: std::io::Error) -> String {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    if matches!(error.kind(), TimedOut | WouldBlock) { format!("hit the IPC hang guard while {what}: {error}") } else { format!("failed while {what}: {error}") }
}

/// One Wayland connection: an app with one window or more.
#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    activation: Option<xdg_activation_v1::XdgActivationV1>,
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
                "xdg_activation_v1" => c.activation = Some(registry.bind(name, 1, qh, ())),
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

// (The windows draw the size they choose: a floating window's configure
// leaves it to them.)
delegate_noop!(Client: ignore xdg_activation_v1::XdgActivationV1);
delegate_noop!(Client: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_surface::WlSurface);

struct Window {
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
}

struct App {
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    pool: wl_shm_pool::WlShmPool,
    _file: File,
    scale: i32,
    windows: Vec<Window>,
}

/// Room for the largest buffer drawn here.
const POOL: usize = 1280 * 800 * 4;

impl App {
    fn connect(server: &Server, name: &str) -> Self {
        let conn = Connection::from_socket(UnixStream::connect(&server.wayland).expect("connect")).expect("wayland connection");
        let mut queue = conn.new_event_queue::<Client>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Client::default();
        let _registered = conn.display().sync(&qh, ());
        pump_until(&mut queue, &mut client, "the Wayland registry round trip", |c| c.synced == 1);
        assert!(client.compositor.is_some() && client.shm.is_some() && client.wm.is_some(), "the server's required Wayland globals");
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(server.dir.path().join(format!("{name}.shm"))).unwrap();
        file.set_len(POOL as u64).unwrap();
        let pool = client.shm.as_ref().unwrap().create_pool(file.as_fd(), POOL as i32, &qh, ());
        App { conn, queue, client, pool, _file: file, scale: server.scale(), windows: Vec::new() }
    }

    /// A window `app_id` (over window `parent` of this app, if any)
    /// opened as apps open them: committed bare, its first configure
    /// answered with its first content, `size` points.
    fn open(&mut self, app_id: &str, size: (i32, i32), parent: Option<usize>) -> usize {
        self.open_with_token(app_id, size, parent, None)
    }

    fn open_with_token(&mut self, app_id: &str, size: (i32, i32), parent: Option<usize>, token: Option<String>) -> usize {
        let qh = self.queue.handle();
        let n = self.windows.len();
        let surface = self.client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let xdg = self.client.wm.as_ref().unwrap().get_xdg_surface(&surface, &qh, n);
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.into());
        if let Some(p) = parent {
            toplevel.set_parent(Some(&self.windows[p].toplevel));
        }
        surface.set_buffer_scale(self.scale);
        surface.commit();
        pump_until(&mut self.queue, &mut self.client, "the first configure", |c| c.configures.iter().any(|(w, _)| *w == n));
        let serial = self.client.configures.iter().rev().find(|(w, _)| *w == n).unwrap().1;
        self.client.configures.retain(|(w, _)| *w != n);
        xdg.ack_configure(serial);
        if let Some(token) = token {
            self.client.activation.as_ref().unwrap().activate(token, &surface);
        }
        self.windows.push(Window { surface, xdg, toplevel });
        self.draw(n, size);
        n
    }

    /// Window `n` draws itself at `size` points, as an app sizing itself.
    fn draw(&mut self, n: usize, (w, h): (i32, i32)) {
        let (bw, bh) = (w * self.scale, h * self.scale);
        assert!((bw * bh * 4) as usize <= POOL, "a buffer bigger than the pool");
        let buffer = self.pool.create_buffer(0, bw, bh, bw * 4, wl_shm::Format::Argb8888, &self.queue.handle(), ());
        let surface = &self.windows[n].surface;
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        buffer.destroy();
        self.sync();
        // Moving to a different display can send another configure for
        // the size we just drew. Commit its acknowledgement before
        // reading the settled frame.
        if let Some(&(_, serial)) = self.client.configures.iter().rev().find(|(w, _)| *w == n) {
            self.client.configures.retain(|(w, _)| *w != n);
            self.windows[n].xdg.ack_configure(serial);
            self.windows[n].surface.commit();
            self.sync();
        }
    }

    fn sync(&mut self) {
        let before = self.client.synced;
        let _cb = self.conn.display().sync(&self.queue.handle(), ());
        pump_until(&mut self.queue, &mut self.client, "a round trip", |c| c.synced > before);
    }
}

/// Wait for a protocol event with a hang guard.
fn pump_until(queue: &mut EventQueue<Client>, client: &mut Client, what: &str, done: impl Fn(&Client) -> bool) {
    let deadline = Instant::now() + CONFIGURE_HANG_GUARD;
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

fn middle(f: &Frame) -> (i32, i32) {
    (f.x + f.width / 2, f.y + f.height / 2)
}

#[test]
#[ignore = "live: headless app_server with Wayland clients"]
fn new_windows_open_where_the_setting_says() {
    let server = Server::start("2560x1600");
    let room = server.room();
    let (mx, my) = middle(&room);
    let size = (room.width / 4, room.height / 4);

    // The default: the cascade from the top left, the second window a
    // step from the first.
    let mut cascade = App::connect(&server, "cascade");
    cascade.open("olo.test.nwp.cascade-1", size, None);
    cascade.open("olo.test.nwp.cascade-2", size, None);
    let (one, two) = (server.frame("olo.test.nwp.cascade-1"), server.frame("olo.test.nwp.cascade-2"));
    assert!(one.x < mx - one.width / 2 && one.y < my - one.height / 2, "the first window opens up and to the left of the middle: {one:?} in {room:?}");
    assert_eq!((two.x, two.y), (one.x + STEP, one.y + STEP), "the second a cascade step from the first");

    server.choose(NewWindowPlace::Center);
    let mut app = App::connect(&server, "middle");

    // In the middle of the screen.
    let first = app.open("olo.test.nwp.first", size, None);
    let a = server.frame("olo.test.nwp.first");
    assert_eq!(middle(&a), (mx, my), "the first new window opens in the middle: {a:?} in {room:?}");

    // Another of the same size: a step down and to the right of it.
    app.open("olo.test.nwp.same", size, None);
    let b = server.frame("olo.test.nwp.same");
    assert_eq!((b.x, b.y), (a.x + STEP, a.y + STEP), "a window of the same size steps off the first: {b:?}");

    // One of another size whose middle would be the first's, then the
    // second's: a step further.
    app.open("olo.test.nwp.wide", (room.width / 3, room.height / 6), None);
    let c = server.frame("olo.test.nwp.wide");
    // The spare point below the odd-height frame belongs below it
    // after both steps too.
    let at = (room.x + (room.width - c.width) / 2, room.y + (room.height - c.height) / 2);
    assert_eq!((c.x, c.y), (at.0 + 2 * STEP, at.1 + 2 * STEP), "a window of another size steps off both: {c:?}");

    // A dialog opens over its window, a quarter of the way down, not in
    // the screen's middle.
    app.open("olo.test.nwp.dialog", (room.width / 8, room.height / 10), Some(first));
    let d = server.frame("olo.test.nwp.dialog");
    // (Within a point: each half rounded down.)
    assert!((middle(&d).0 - middle(&a).0).abs() <= 1, "a dialog is across its window's middle: {d:?} over {a:?}");
    assert!(middle(&d).1 < middle(&a).1, "a dialog sits in its window's upper half, not in the screen's middle: {d:?} over {a:?}");

    // A window that sizes itself after it shows keeps its middle.
    let grows = app.open("olo.test.nwp.grows", (room.width / 5, room.height / 6), None);
    let before = server.frame("olo.test.nwp.grows");
    app.draw(grows, (room.width / 4, room.height / 5));
    let after = server.frame("olo.test.nwp.grows");
    assert!(after.width > before.width && after.height > before.height, "it drew bigger: {before:?} to {after:?}");
    assert_eq!(middle(&after), middle(&before), "a window sizing itself keeps its middle: {before:?} to {after:?}");

    // Moving the window takes precedence over keeping its middle.
    let Reply::Windows { windows } = server.request(&Request::ListWindows) else { panic!("no windows") };
    let id = windows.iter().find(|w| w.app_id == "olo.test.nwp.grows").unwrap().id;
    let frame = Frame { x: 92, y: 128, ..after };
    assert!(matches!(server.request(&Request::Place { id, frame }), Reply::Ok));
    // Place sends a configure even when only the position changed.
    app.draw(grows, (room.width / 4, room.height / 5));
    let moved = server.frame("olo.test.nwp.grows");
    assert_eq!((moved.x, moved.y), (92, 128));
    app.draw(grows, (room.width / 5, room.height / 6));
    let smaller = server.frame("olo.test.nwp.grows");
    assert!(smaller.width < moved.width && smaller.height < moved.height);
    assert_eq!((smaller.x, smaller.y), (moved.x, moved.y));
}

#[test]
#[ignore = "live: launch tokens across two headless outputs"]
fn a_launch_uses_the_space_on_its_destination_display() {
    let server = Server::start("2560x1600,3200x1920");
    server.choose(NewWindowPlace::Center);
    let Reply::UsableAreas { mut areas } = server.request(&Request::UsableAreas) else { panic!("no screens") };
    areas.sort_by_key(|a| a.area.x);
    let [left, right] = areas.as_slice() else { panic!("expected two screens") };
    let focus = |screen: &olo_protocol::UsableArea| assert!(matches!(server.request(&Request::FocusDisplay { output: screen.output.clone() }), Reply::Ok));

    // The second screen already has a window in the middle. Start a
    // launch there, then go back to the first screen before it opens.
    focus(right);
    let mut app = App::connect(&server, "launch");
    app.open("occupied", (320, 200), None);
    let (x, y) = middle(&right.area);
    assert_eq!(middle(&server.frame("occupied")), (x, y));
    let pid = std::process::id() as i32;
    let Reply::LaunchActivationToken { token, .. } = server.request(&Request::LaunchActivationToken { pid }) else { panic!("no launch token") };
    focus(left);
    app.open("left", (320, 200), None);
    assert_eq!(middle(&server.frame("left")), middle(&left.area));
    let launched = app.open_with_token("launched", (240, 160), None, Some(token));
    assert_eq!(middle(&server.frame("launched")), (x + STEP, y + STEP));
    app.draw(launched, (360, 240));
    assert_eq!(middle(&server.frame("launched")), (x + STEP, y + STEP));

    // While the next launch is pending, switch the destination to
    // another workspace. The window goes to the one we launched from.
    focus(right);
    let Reply::LaunchActivationToken { token, .. } = server.request(&Request::LaunchActivationToken { pid }) else { panic!("no launch token") };
    let switch = |index| assert!(matches!(server.request(&Request::SwitchWorkspace { index, output: Some(right.output.clone()) }), Reply::Ok));
    switch(1);
    focus(left);
    app.open_with_token("waiting", (220, 140), None, Some(token));
    switch(0);
    assert_eq!(middle(&server.frame("waiting")), (x + 2 * STEP, y + 2 * STEP));
}

#[test]
#[ignore = "live: a Wayland dialog loses its parent"]
fn a_dialog_without_its_parent_keeps_its_corner_when_it_grows() {
    let server = Server::start("2560x1600");
    let mut app = App::connect(&server, "dialog");
    let parent = app.open("parent", (480, 320), None);
    let dialog = app.open("child", (160, 100), Some(parent));
    let before = server.frame("child");
    app.windows[dialog].toplevel.set_parent(None);
    app.draw(dialog, (240, 140));
    let after = server.frame("child");
    assert!(after.width > before.width && after.height > before.height);
    assert_eq!((after.x, after.y), (before.x, before.y));
}
