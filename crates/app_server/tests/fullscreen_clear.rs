//! Regression tests for fullscreen clearing on `olo-app-server`:
//!
//! 1. A client that never binds `wl_output` requests `set_fullscreen(None)`
//!    and then `unset_fullscreen()`. `FullscreenSurface` must be cleared and
//!    the rendered background must return to the non-black desktop colour.
//! 2. A mapped fullscreen client that unmaps via a null buffer and remaps at
//!    ordinary size must not trap the display in black fullscreen rendering.
//! 3. With a bound `wl_output`, when window B takes fullscreen from window A:
//!    A leaves fullscreen cleanly, a late `unset_fullscreen()` from A neither
//!    clobbers B's fullscreen nor raises A above B, and when B exits or is
//!    destroyed first, A remains visible/normal and the display returns to
//!    ordinary non-black rendering.
//! 4. Unplugging and replugging the only display (`PlugDisplay`) while a
//!    window is fullscreen cleanly transitions it out of fullscreen instead of
//!    stranding it invisible, and `unset_fullscreen()` against a dead
//!    `wl_output` does not panic `app_server`.

use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{fs::DirBuilderExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

use olo_protocol::{ImageFormat, Reply, Request, WindowInfo};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::ObjectId,
    delegate_noop,
    protocol::{wl_buffer, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::{
    activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1},
    decoration::zv1::client::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1},
    shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

const HANG_GUARD: Duration = Duration::from_secs(75);

struct ServerGuard {
    child: Child,
    dir: PathBuf,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct TestServer {
    guard: ServerGuard,
    wayland_socket: PathBuf,
    ipc_socket: PathBuf,
}

fn mesa_egl_vendor_manifest() -> Option<PathBuf> {
    for p in ["/usr/share/glvnd/egl_vendor.d/50_mesa.json", "/etc/glvnd/egl_vendor.d/50_mesa.json"] {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    None
}

impl TestServer {
    fn start(size: &str) -> Self {
        Self::start_in(size, false)
    }

    fn launch(size: &str, agent_screen: bool, prepare: impl FnOnce(&mut Command, &Path)) -> ServerGuard {
        static NEXT_DIR: AtomicU32 = AtomicU32::new(0);
        let scratch = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/var/tmp"));
        let mut dir = None;
        for _ in 0..32 {
            let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            // Leave room for the Wayland and IPC socket names.
            let candidate = scratch.join(format!("fc-{}-{n}", std::process::id()));
            if std::fs::DirBuilder::new().mode(0o700).create(&candidate).is_ok() {
                dir = Some(candidate);
                break;
            }
        }
        let dir = dir.expect("create private compositor scratch directory");
        let runtime = dir.join("r");
        let home = dir.join("home");
        std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        std::fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        let stderr_path = dir.join("stderr.log");
        let stderr_file = OpenOptions::new().create_new(true).write(true).open(&stderr_path).unwrap();

        let mut cmd = Command::new(env!("CARGO_BIN_EXE_olo-app-server"));
        cmd.args(["--headless", size])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("OLO_REALTIME", "0")
            // Test compositors always draw in software, never on the person's GPU.
            .env("OLO_HEADLESS_RENDERER", "software")
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("GALLIUM_DRIVER", "llvmpipe")
            .env("LP_NUM_THREADS", "2")
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_file));
        if let Some(mesa) = mesa_egl_vendor_manifest() {
            cmd.env("__EGL_VENDOR_LIBRARY_FILENAMES", mesa);
        }
        if agent_screen {
            cmd.env("OLO_SCREEN", "samples");
        }
        prepare(&mut cmd, &runtime);
        let child = cmd.spawn().expect("spawn headless olo-app-server");
        ServerGuard { child, dir }
    }

    fn start_in(size: &str, agent_screen: bool) -> Self {
        let mut guard = Self::launch(size, agent_screen, |_, _| {});
        let runtime = guard.dir.join("r");
        let stderr_path = guard.dir.join("stderr.log");
        let deadline = Instant::now() + HANG_GUARD;
        let (wayland_socket, ipc_socket) = loop {
            if let Ok(Some(status)) = guard.child.try_wait() {
                let log = std::fs::read_to_string(&stderr_path).unwrap_or_default();
                panic!("headless olo-app-server exited early ({status}):\n{log}");
            }
            if let Ok(entries) = std::fs::read_dir(&runtime) {
                let mut wl = None;
                let mut ipc = None;
                for e in entries.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with("wayland-") && !name.ends_with(".lock") {
                        wl = Some(e.path());
                    } else if name.starts_with("olo-wayland-") && name.ends_with(".sock") {
                        ipc = Some(e.path());
                    }
                }
                if let (Some(w), Some(i)) = (wl, ipc)
                    && matches!(Self::ipc_request(&i, &Request::Ping), Ok(Reply::Pong { .. }))
                {
                    break (w, i);
                }
            }
            if Instant::now() >= deadline {
                let log = std::fs::read_to_string(&stderr_path).unwrap_or_default();
                panic!("timed out waiting for headless olo-app-server sockets:\n{log}");
            }
            std::thread::sleep(Duration::from_millis(20));
        };

        Self { guard, wayland_socket, ipc_socket }
    }

    fn ipc_request(path: &Path, req: &Request) -> std::io::Result<Reply> {
        let mut stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(HANG_GUARD))?;
        stream.set_write_timeout(Some(HANG_GUARD))?;
        let line = serde_json::to_string(req).unwrap();
        writeln!(stream, "{line}")?;
        let mut reader = BufReader::new(stream);
        let mut out = String::new();
        reader.read_line(&mut out)?;
        serde_json::from_str::<Reply>(out.trim()).map_err(|e| std::io::Error::other(format!("bad reply {out:?}: {e}")))
    }

    fn request(&self, req: &Request) -> Reply {
        Self::ipc_request(&self.ipc_socket, req).expect("ipc request")
    }

    fn ping(&self) {
        match self.request(&Request::Ping) {
            Reply::Pong { .. } => {}
            other => panic!("unexpected ping reply: {other:?}"),
        }
    }

    fn output_logical_size(&self) -> (String, (i32, i32)) {
        match self.request(&Request::Outputs) {
            Reply::Outputs { outputs } => {
                let o = outputs.first().expect("at least one headless output");
                let mode = o.current_mode.as_ref().expect("current mode");
                let w = ((mode.width as f64) / o.scale).round() as i32;
                let h = ((mode.height as f64) / o.scale).round() as i32;
                (o.name.clone(), (w, h))
            }
            other => panic!("unexpected outputs reply: {other:?}"),
        }
    }

    fn list_windows(&self) -> Vec<WindowInfo> {
        match self.request(&Request::ListWindows) {
            Reply::Windows { windows } => windows,
            other => panic!("unexpected list_windows reply: {other:?}"),
        }
    }

    fn plug_display(&self, name: &str, plugged: bool) {
        match self.request(&Request::PlugDisplay { name: name.to_string(), plugged }) {
            Reply::Ok => {}
            other => panic!("plug_display({name}, {plugged}) failed: {other:?}"),
        }
    }

    fn screenshot_pixel(&self, tag: &str, x: u32, y: u32, as_shown: bool) -> [u8; 3] {
        let path = self.guard.dir.join(format!("shot-{tag}.png"));
        match self.request(&Request::Screenshot { path: path.to_string_lossy().into_owned(), output: None, window: None, border: true, pointer: false, format: ImageFormat::Png, as_shown }) {
            Reply::Ok => {}
            other => panic!("screenshot({tag}) failed: {other:?}"),
        }
        let img = image::open(&path).expect("open screenshot png").to_rgb8();
        let px = img.get_pixel(x.min(img.width() - 1), y.min(img.height() - 1));
        px.0
    }
}

struct ClientState {
    bind_output: bool,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    decoration: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    token: Option<String>,
    activation: Option<xdg_activation_v1::XdgActivationV1>,
    outputs: Vec<wl_output::WlOutput>,
    configured: HashMap<ObjectId, usize>,
    configured_sizes: HashMap<ObjectId, (i32, i32)>,
    sync_done: usize,
}

impl ClientState {
    fn new(bind_output: bool) -> Self {
        Self {
            bind_output,
            compositor: None,
            shm: None,
            wm: None,
            decoration: None,
            token: None,
            activation: None,
            outputs: Vec::new(),
            configured: HashMap::new(),
            configured_sizes: HashMap::new(),
            sync_done: 0,
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for ClientState {
    fn event(app: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => app.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                "wl_shm" => app.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => app.wm = Some(registry.bind(name, version.min(2), qh, ())),
                "zxdg_decoration_manager_v1" => app.decoration = Some(registry.bind(name, 1, qh, ())),
                "xdg_activation_v1" => app.activation = Some(registry.bind(name, 1, qh, ())),
                "wl_output" if app.bind_output => app.outputs.push(registry.bind(name, version.min(4), qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ClientState {
    fn event(_: &mut Self, wm: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for ClientState {
    fn event(app: &mut Self, s: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            s.ack_configure(serial);
            *app.configured.entry(s.id()).or_default() += 1;
        }
    }
}

impl Dispatch<wayland_client::protocol::wl_callback::WlCallback, ()> for ClientState {
    fn event(app: &mut Self, _: &wayland_client::protocol::wl_callback::WlCallback, event: wayland_client::protocol::wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wayland_client::protocol::wl_callback::Event::Done { .. } = event {
            app.sync_done += 1;
        }
    }
}

delegate_noop!(ClientState: ignore wl_compositor::WlCompositor);
delegate_noop!(ClientState: ignore wl_shm::WlShm);
delegate_noop!(ClientState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(ClientState: ignore wl_buffer::WlBuffer);
delegate_noop!(ClientState: ignore wl_surface::WlSurface);
delegate_noop!(ClientState: ignore wl_output::WlOutput);
delegate_noop!(ClientState: ignore xdg_activation_v1::XdgActivationV1);
delegate_noop!(ClientState: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
delegate_noop!(ClientState: ignore zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1);
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for ClientState {
    fn event(app: &mut Self, toplevel: &xdg_toplevel::XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            app.configured_sizes.insert(toplevel.id(), (width, height));
        }
    }
}

/// A sync callback or configure can arrive long after the compositor starts.
fn pump_until(queue: &mut EventQueue<ClientState>, app: &mut ClientState, desc: &str, done: impl Fn(&ClientState) -> bool) {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        queue.flush().expect("wayland flush");
        queue.dispatch_pending(app).expect("wayland dispatch_pending");
        if done(app) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "hit the Wayland hang guard waiting for {desc}");
        if let Some(guard) = queue.prepare_read() {
            let mut pfd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: the read guard keeps this descriptor open during poll.
            let r = unsafe { libc::poll(&mut pfd, 1, remaining.as_millis().max(1) as i32) };
            if r > 0 {
                guard.read().expect("wayland read");
            } else if r < 0 {
                let err = std::io::Error::last_os_error();
                assert_eq!(err.kind(), std::io::ErrorKind::Interrupted, "poll failed waiting for {desc}: {err}");
            }
        }
    }
}

fn round_trip(conn: &Connection, queue: &mut EventQueue<ClientState>, app: &mut ClientState, desc: &str) {
    let before = app.sync_done;
    let qh = queue.handle();
    let _cb = conn.display().sync(&qh, ());
    pump_until(queue, app, desc, |a| a.sync_done > before);
}

struct TestWindow {
    surface: wl_surface::WlSurface,
    xdg_surface: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    _pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
    _file: File,
}

impl TestWindow {
    fn new(dir: &Path, title: &str, w: i32, h: i32, conn: &Connection, app: &mut ClientState, queue: &mut EventQueue<ClientState>) -> Self {
        Self::open(dir, title, (w, h), None, conn, app, queue)
    }

    fn open(dir: &Path, title: &str, (w, h): (i32, i32), framed: Option<&str>, conn: &Connection, app: &mut ClientState, queue: &mut EventQueue<ClientState>) -> Self {
        let qh = queue.handle();
        let surface = app.compositor.as_ref().unwrap().create_surface(&qh, ());
        let xdg_surface = app.wm.as_ref().unwrap().get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_title(title.to_string());
        toplevel.set_app_id(framed.unwrap_or("olo.test.fullscreen").to_string());
        if framed.is_some() {
            let frame = app.decoration.as_ref().unwrap().get_toplevel_decoration(&toplevel, &qh, ());
            frame.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        }
        surface.commit();

        let sid = xdg_surface.id();
        let before = app.configured.get(&sid).copied().unwrap_or(0);
        pump_until(queue, app, &format!("initial configure for {title}"), |a| a.configured.get(&sid).copied().unwrap_or(0) > before);

        let stride = w * 4;
        let len = (stride * h) as usize;
        let path = dir.join(format!("shm-{title}.bin"));
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        // Solid bright yellow-white pixels so the window is unmistakably distinct from both
        // black fullscreen clear and the blue workspace background.
        file.write_all(&vec![0xf0u8; len]).unwrap();
        let pool = app.shm.as_ref().unwrap().create_pool(file.as_fd(), len as i32, &qh, ());
        let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        round_trip(conn, queue, app, &format!("initial commit for {title}"));

        Self { surface, xdg_surface, toplevel, _pool: pool, buffer, _file: file }
    }

    fn commit(&self, conn: &Connection, app: &mut ClientState, queue: &mut EventQueue<ClientState>) {
        self.surface.attach(Some(&self.buffer), 0, 0);
        self.surface.commit();
        round_trip(conn, queue, app, "window commit");
    }

    fn unmap_and_remap(&self, conn: &Connection, app: &mut ClientState, queue: &mut EventQueue<ClientState>) {
        // Null-buffer commit resets the xdg role in Smithay, which triggers a
        // fresh initial configure on the unmap commit (or on the next empty
        // commit). Wait for that configure, then re-attach our small buffer.
        let sid = self.xdg_surface.id();
        let before = app.configured.get(&sid).copied().unwrap_or(0);
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        pump_until(queue, app, "remap configure after null-buffer unmap", |a| a.configured.get(&sid).copied().unwrap_or(0) > before);
        self.commit(conn, app, queue);
    }

    fn destroy(self, conn: &Connection, app: &mut ClientState, queue: &mut EventQueue<ClientState>) {
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
        round_trip(conn, queue, app, "window destroy");
    }
}

fn connect_client(server: &TestServer, bind_output: bool) -> (Connection, EventQueue<ClientState>, ClientState) {
    let stream = UnixStream::connect(&server.wayland_socket).expect("connect wayland");
    let conn = Connection::from_socket(stream).expect("wayland connection");
    let mut queue = conn.new_event_queue::<ClientState>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut app = ClientState::new(bind_output);
    pump_until(&mut queue, &mut app, "globals", |a| {
        a.compositor.is_some() && a.shm.is_some() && a.wm.is_some() && (!bind_output || !a.outputs.is_empty())
    });
    (conn, queue, app)
}

fn wait_for(server: &TestServer, conn: &Connection, app: &mut ClientState, queue: &mut EventQueue<ClientState>, desc: &str, pred: impl Fn(&[WindowInfo]) -> bool) -> Vec<WindowInfo> {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        round_trip(conn, queue, app, desc);
        let windows = server.list_windows();
        if pred(&windows) {
            return windows;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {desc}; last windows = {windows:#?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Assert the bottom-right presented background pixel (1270, 790) outside our
/// small 160×120 / 150×110 windows is NOT pure black (`CLEAR_COLOR_FULLSCREEN`).
fn assert_background_not_fullscreen_black(server: &TestServer, tag: &str) {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        let px = server.screenshot_pixel(tag, 1270, 790, true);
        if px != [0, 0, 0] {
            return;
        }
        assert!(Instant::now() < deadline, "screen stayed stuck on black CLEAR_COLOR_FULLSCREEN at {tag}: pixel = {px:?}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// Assert the presented frame actually enters fullscreen black (`[0, 0, 0]`)
/// before testing that exiting fullscreen restores the desktop background.
fn assert_background_is_fullscreen_black(server: &TestServer, tag: &str) {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        let px = server.screenshot_pixel(tag, 1270, 790, true);
        if px == [0, 0, 0] {
            return;
        }
        assert!(Instant::now() < deadline, "expected black fullscreen background at {tag}, got pixel = {px:?}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// A split replays xdg geometry before its first empty commit. On a
/// smaller Agent Screen the receiving compositor asks the client to
/// shrink on that first configure, before it replays the old buffer.
#[test]
fn a_windows_replayed_geometry_is_fitted_to_its_agent_screen() {
    let server = TestServer::start_in("960x640", true);
    let (_conn, mut queue, mut app) = connect_client(&server, false);
    let qh = queue.handle();
    let surface = app.compositor.as_ref().unwrap().create_surface(&qh, ());
    let xdg = app.wm.as_ref().unwrap().get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_title("Arriving document".into());
    toplevel.set_app_id("olo.test.arrival".into());
    xdg.set_window_geometry(0, 0, 1400, 880);
    surface.commit();
    pump_until(&mut queue, &mut app, "the first configure for the arriving window", |s| s.configured.contains_key(&xdg.id()));
    let (_, expected) = server.output_logical_size();
    assert_eq!(app.configured_sizes[&toplevel.id()], expected);
}

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, ()> for ClientState {
    fn event(app: &mut Self, _: &xdg_activation_token_v1::XdgActivationTokenV1, event: xdg_activation_token_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            app.token = Some(token);
        }
    }
}

#[test]
fn a_background_window_cannot_take_focus_without_input_or_a_launch() {
    // Maple's second process hands the token to the instance with the
    // window. It opens no Wayland connection of its own.
    if let Some(mailbox) = std::env::var_os("MAPLE_HANDOFF") {
        std::fs::write(mailbox, std::env::var("XDG_ACTIVATION_TOKEN").unwrap()).unwrap();
        return;
    }

    let server = TestServer::start("1280x800");
    let (conn, mut queue, mut app) = connect_client(&server, false);
    let window = TestWindow::open(&server.guard.dir, "Maple", (320, 220), Some("net.example.Maple"), &conn, &mut app, &mut queue);
    let _cover = TestWindow::open(&server.guard.dir, "Cover", (320, 220), Some("net.example.Cover"), &conn, &mut app, &mut queue);
    let named = |title| server.list_windows().into_iter().find(|w| w.title == title).unwrap();
    let maple = named("Maple").id;
    let other = named("Cover").id;
    let action = |req| assert_eq!(server.request(&req), Reply::Ok, "{req:?}");
    let launch = |id: &str, class: Option<&str>| {
        let app = olo_protocol::launch::DesktopApp { id: id.into(), startup_wm_class: class.map(String::from) };
        let Reply::ActivationToken { token } = server.request(&Request::DesktopActivationToken { app }) else { panic!("no launch token") };
        let mailbox = server.guard.dir.join("handoff");
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_background_window_cannot_take_focus_without_input_or_a_launch"])
            .stdout(Stdio::null())
            .env("MAPLE_HANDOFF", &mailbox)
            .env("XDG_ACTIVATION_TOKEN", token)
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::read_to_string(mailbox).unwrap()
    };
    let activate = |forwarded: Option<String>, app: &mut ClientState, queue: &mut EventQueue<ClientState>| {
        let activation = app.activation.clone().unwrap();
        let token = forwarded.unwrap_or_else(|| {
            let request = activation.get_activation_token(&queue.handle(), ());
            request.commit();
            round_trip(&conn, queue, app, "a token without a serial");
            app.token.take().unwrap()
        });
        activation.activate(token, &window.surface);
        round_trip(&conn, queue, app, "Maple requested activation");
        named("Maple")
    };

    assert!(named("Cover").focused);
    assert!(!activate(Some("unknown".into()), &mut app, &mut queue).focused);
    assert!(!activate(None, &mut app, &mut queue).focused);
    let handed = launch("net.example.Maple", None);
    assert!(!activate(None, &mut app, &mut queue).focused, "an unrelated process claimed the same app id");

    action(Request::Minimize { id: maple });
    assert!(named("Maple").minimized);
    let shown = activate(Some(handed.clone()), &mut app, &mut queue);
    assert!(shown.focused && !shown.minimized);
    action(Request::Activate { id: other });
    assert!(!activate(Some(handed), &mut app, &mut queue).focused, "the same token worked twice");
    assert!(!activate(None, &mut app, &mut queue).focused, "a forwarded token left another grant");

    action(Request::GroupWindow { id: other, with: maple, index: None });
    wait_for(&server, &conn, &mut app, &mut queue, "Maple behind Cover", |ws| ws.iter().any(|w| w.id == maple && w.behind));
    action(Request::SwitchWorkspace { index: 1, output: None });
    let token = launch("maple", Some("net.example.Maple"));
    activate(Some(token), &mut app, &mut queue);
    wait_for(&server, &conn, &mut app, &mut queue, "Maple in front on its workspace", |ws| {
        ws.iter().any(|w| w.id == maple && w.focused && !w.behind && w.workspace == 0 && w.group.is_some())
    });
}

#[test]
fn launch_workspace_token_places_only_one_new_window_of_its_program() {
    let server = TestServer::start("1280x800");
    let (conn, mut queue, mut app) = connect_client(&server, false);
    let old = TestWindow::new(&server.guard.dir, "Open document", 160, 120, &conn, &mut app, &mut queue);
    let activation = app.activation.clone().unwrap();
    let switch = |index| assert!(matches!(server.request(&Request::SwitchWorkspace { index, output: None }), Reply::Ok));
    let issue = |pid| match server.request(&Request::LaunchActivationToken { pid }) {
        Reply::LaunchActivationToken { token, display } => {
            assert_eq!(server.wayland_socket.file_name().unwrap(), display.as_str());
            token
        }
        reply => panic!("launch token refused: {reply:?}"),
    };
    switch(1);
    let pid = i32::try_from(std::process::id()).unwrap();
    let token = issue(pid);
    let foreign = issue(pid + 1);
    switch(0);

    activation.activate(token.clone(), &old.surface);
    let qh = queue.handle();
    let compositor = app.compositor.clone().unwrap();
    let wm = app.wm.clone().unwrap();
    let mut windows = Vec::new();
    for (title, token, expected_workspace) in [
        ("Wrong program", &foreign, 0),
        ("Launched document", &token, 1),
        ("Repeat token", &token, 0),
    ] {
        let surface = compositor.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_title(title.into());
        surface.commit();
        pump_until(&mut queue, &mut app, "the launched window's first configure", |s| s.configured.contains_key(&xdg.id()));
        activation.activate(token.clone(), &surface);
        surface.attach(Some(&old.buffer), 0, 0);
        surface.commit();
        round_trip(&conn, &mut queue, &mut app, "the launched window's first picture");
        let opened = server.list_windows().into_iter().find(|w| w.title == title).expect("the launched window mapped");
        assert_eq!(opened.workspace, expected_workspace, "{title}");
        windows.push((surface, xdg, toplevel));
    }
}

#[test]
fn fullscreen_without_bound_wl_output_clears_on_unfullscreen_and_null_unmap() {
    let server = TestServer::start("1280x800");
    let (_output_name, full) = server.output_logical_size();
    let (conn, mut queue, mut app) = connect_client(&server, false);
    assert!(app.outputs.is_empty());

    // 1. Open Window A without ever binding `wl_output`.
    let win_a = TestWindow::new(&server.guard.dir, "win-a", 160, 120, &conn, &mut app, &mut queue);
    let wins = wait_for(&server, &conn, &mut app, &mut queue, "win-a mapped", |ws| ws.iter().any(|w| w.title == "win-a" && w.frame.is_some()));
    let a0 = wins.iter().find(|w| w.title == "win-a").unwrap();
    assert!(!a0.fullscreen);
    assert_ne!((a0.frame.as_ref().unwrap().width, a0.frame.as_ref().unwrap().height), full);

    // 2. Request fullscreen with `output = None` and no bound `wl_output`.
    win_a.toplevel.set_fullscreen(None);
    round_trip(&conn, &mut queue, &mut app, "set_fullscreen");
    win_a.commit(&conn, &mut app, &mut queue);
    wait_for(&server, &conn, &mut app, &mut queue, "win-a fullscreen", |ws| ws.iter().any(|w| w.title == "win-a" && w.fullscreen && w.frame.as_ref().is_some_and(|f| (f.width, f.height) == full)));
    assert_background_is_fullscreen_black(&server, "during-fullscreen");

    // 3. Exit fullscreen. Even though `state.fullscreen_output` was `None`,
    //    `FullscreenSurface` must clear and the rendered background must
    //    return to the non-black desktop colour.
    win_a.toplevel.unset_fullscreen();
    round_trip(&conn, &mut queue, &mut app, "unset_fullscreen");
    win_a.commit(&conn, &mut app, &mut queue);
    wait_for(&server, &conn, &mut app, &mut queue, "win-a unfullscreen", |ws| ws.iter().any(|w| w.title == "win-a" && !w.fullscreen && w.frame.as_ref().is_some_and(|f| (f.width, f.height) != full)));
    assert_background_not_fullscreen_black(&server, "after-unfullscreen");

    // 4. Null-buffer unmap while fullscreen, then remap at ordinary size:
    //    must not resurrect black fullscreen rendering.
    win_a.toplevel.set_fullscreen(None);
    round_trip(&conn, &mut queue, &mut app, "set_fullscreen 2");
    win_a.commit(&conn, &mut app, &mut queue);
    let wins = wait_for(&server, &conn, &mut app, &mut queue, "win-a fullscreen 2", |ws| {
        ws.iter().any(|w| w.title == "win-a" && w.fullscreen && w.frame.as_ref().is_some_and(|f| (f.width, f.height) == full))
    });
    let win_a_id = wins.iter().find(|w| w.title == "win-a").unwrap().id;
    assert_background_is_fullscreen_black(&server, "during-fullscreen-2");

    win_a.unmap_and_remap(&conn, &mut app, &mut queue);
    wait_for(&server, &conn, &mut app, &mut queue, "win-a remapped normal", |ws| ws.iter().any(|w| w.id == win_a_id && !w.fullscreen && w.frame.as_ref().is_some_and(|f| (f.width, f.height) != full)));
    assert_background_not_fullscreen_black(&server, "after-null-unmap");

    win_a.destroy(&conn, &mut app, &mut queue);
}

#[test]
fn bound_output_takeover_destroy_and_single_display_unplug_replug() {
    let server = TestServer::start("1280x800");
    let (output_name, full) = server.output_logical_size();
    let (conn, mut queue, mut app) = connect_client(&server, true);
    let wl_out = app.outputs[0].clone();

    // 1. Create B first, then A above B, both with a bound `wl_output` so
    //    `state.fullscreen_output` is `Some(...)`. Having A above B tests
    //    that B's takeover raises B above A so evicted A cannot render over B.
    let win_b = TestWindow::new(&server.guard.dir, "win-b", 150, 110, &conn, &mut app, &mut queue);
    let win_a = TestWindow::new(&server.guard.dir, "win-a", 160, 120, &conn, &mut app, &mut queue);
    let wins =
        wait_for(&server, &conn, &mut app, &mut queue, "a and b mapped", |ws| ws.iter().any(|w| w.title == "win-a" && w.frame.is_some()) && ws.iter().any(|w| w.title == "win-b" && w.frame.is_some()));
    let a_orig_frame = wins.iter().find(|w| w.title == "win-a").unwrap().frame.clone().unwrap();
    assert!(wins.iter().find(|w| w.title == "win-a").unwrap().stack.unwrap() < wins.iter().find(|w| w.title == "win-b").unwrap().stack.unwrap(), "precondition: A starts above B");

    win_a.toplevel.set_fullscreen(Some(&wl_out));
    round_trip(&conn, &mut queue, &mut app, "a fullscreen");
    win_a.commit(&conn, &mut app, &mut queue);
    wait_for(&server, &conn, &mut app, &mut queue, "a fullscreen", |ws| ws.iter().any(|w| w.title == "win-a" && w.fullscreen && w.frame.as_ref().is_some_and(|f| (f.width, f.height) == full)));

    // 2. B takes fullscreen on the same output while A was above B: A must be
    //    cleanly transitioned out of fullscreen and B must sit above A so A
    //    does not render in front of fullscreen B.
    win_b.toplevel.set_fullscreen(Some(&wl_out));
    round_trip(&conn, &mut queue, &mut app, "b fullscreen");
    win_b.commit(&conn, &mut app, &mut queue);
    let wins = wait_for(&server, &conn, &mut app, &mut queue, "b takes fullscreen over a", |ws| {
        ws.iter().any(|w| w.title == "win-a" && !w.fullscreen) && ws.iter().any(|w| w.title == "win-b" && w.fullscreen && w.frame.as_ref().is_some_and(|f| (f.width, f.height) == full))
    });
    let stack_a_before = wins.iter().find(|w| w.title == "win-a").unwrap().stack.unwrap();
    let stack_b_before = wins.iter().find(|w| w.title == "win-b").unwrap().stack.unwrap();
    assert!(stack_b_before < stack_a_before, "takeover must raise B above displaced A");

    // 3. A late unset_fullscreen from A must NOT clear B's fullscreen and must
    //    NOT raise A in front of B (verified after a real Wayland sync barrier).
    win_a.toplevel.unset_fullscreen();
    round_trip(&conn, &mut queue, &mut app, "a late unset");
    win_a.commit(&conn, &mut app, &mut queue);
    round_trip(&conn, &mut queue, &mut app, "a late unset commit");
    let wins = server.list_windows();
    assert!(wins.iter().any(|w| w.title == "win-b" && w.fullscreen && w.frame.as_ref().is_some_and(|f| (f.width, f.height) == full)));
    let stack_a = wins.iter().find(|w| w.title == "win-a").unwrap().stack.unwrap();
    let stack_b = wins.iter().find(|w| w.title == "win-b").unwrap().stack.unwrap();
    assert!(stack_b < stack_a, "late unset on A must not raise A above fullscreen B");

    // 4. Destroy fullscreen B without unset_fullscreen(): display must return
    //    to normal non-black rendering and A must remain ordinary & visible.
    win_b.destroy(&conn, &mut app, &mut queue);
    let wins = wait_for(&server, &conn, &mut app, &mut queue, "b destroyed", |ws| !ws.iter().any(|w| w.title == "win-b"));
    let a = wins.iter().find(|w| w.title == "win-a").unwrap();
    assert!(!a.fullscreen);
    assert_ne!((a.frame.as_ref().unwrap().width, a.frame.as_ref().unwrap().height), full);
    assert_background_not_fullscreen_black(&server, "after-b-destroy");

    // 5. Single-display unplug + replug while A is fullscreen: compositor-side
    //    unplug cleanup must transition A out of fullscreen WITHOUT any client
    //    unset_fullscreen, preserving A's normal coordinates across unplug/replug.
    win_a.toplevel.set_fullscreen(Some(&wl_out));
    round_trip(&conn, &mut queue, &mut app, "a fullscreen before unplug");
    win_a.commit(&conn, &mut app, &mut queue);
    wait_for(&server, &conn, &mut app, &mut queue, "a fullscreen before unplug", |ws| {
        ws.iter().any(|w| w.title == "win-a" && w.fullscreen && w.frame.as_ref().is_some_and(|f| (f.width, f.height) == full))
    });

    server.plug_display(&output_name, false);
    // Compositor's unplug leave_fullscreen must clear A's fullscreen flag on
    // its own (no client unset_fullscreen sent).
    round_trip(&conn, &mut queue, &mut app, "after unplug configure");
    wait_for(&server, &conn, &mut app, &mut queue, "a left fullscreen on unplug", |ws| ws.iter().any(|w| w.title == "win-a" && !w.fullscreen));

    server.plug_display(&output_name, true);
    let wins = wait_for(&server, &conn, &mut app, &mut queue, "a restored after replug", |ws| {
        ws.iter().any(|w| w.title == "win-a" && !w.fullscreen && w.frame.as_ref().is_some_and(|f| (f.width, f.height) != full))
    });
    let a_after = wins.iter().find(|w| w.title == "win-a").unwrap().frame.as_ref().unwrap();
    assert_eq!((a_after.x, a_after.y), (a_orig_frame.x, a_orig_frame.y), "unplug/replug must preserve A's ordinary position");
    assert_background_not_fullscreen_black(&server, "after-replug");

    // A redundant late unset_fullscreen after replug must also succeed cleanly.
    win_a.toplevel.unset_fullscreen();
    round_trip(&conn, &mut queue, &mut app, "late unset after replug");
    server.ping();

    win_a.destroy(&conn, &mut app, &mut queue);
}

// On a second reload the session can ask app_server to stop while it is
// still reading the previous layout. Keep that read open until the signal
// has been sent. No client has had a chance to reclaim its window yet.
#[test]
fn a_stop_during_startup_saves_the_returning_windows() {
    use rustix::fs::{CWD, Mode, mkfifoat};
    use std::os::unix::fs::OpenOptionsExt;

    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        let file = "olo-layout-reload.json";
        let mut guard = TestServer::launch("1280x800", false, |cmd, runtime| {
            cmd.env("WAYLAND_DISPLAY", "reload");
            mkfifoat(CWD, runtime.join(file), Mode::RUSR | Mode::WUSR).unwrap();
        });
        let layout = guard.dir.join("r").join(file);
        let deadline = Instant::now() + HANG_GUARD;
        let mut writer = loop {
            match OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&layout) {
                Ok(writer) => break writer,
                Err(e) if e.raw_os_error() == Some(libc::ENXIO) => (),
                Err(e) => panic!("opening the layout pipe: {e}"),
            }
            assert_eq!(guard.child.try_wait().unwrap(), None, "app_server quit before reading the layout");
            assert!(Instant::now() < deadline, "app_server never opened its layout");
            std::thread::sleep(Duration::from_millis(10));
        };
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let places = serde_json::json!([{"app_id":"olo.tracker","title":"Home","x":200,"y":100,"workspace":2,"minimized":false,"focused":true,"at":at}]);
        writer.write_all(places.to_string().as_bytes()).unwrap();
        // SAFETY: our child cannot have its PID reused until we reap it.
        assert_eq!(unsafe { libc::kill(guard.child.id() as i32, signal) }, 0);
        drop(writer);
        loop {
            if let Some(status) = guard.child.try_wait().unwrap() {
                assert!(status.success(), "signal {signal} during reload: {status}");
                break;
            }
            assert!(Instant::now() < deadline, "app_server ignored signal {signal}");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(layout.is_file(), "app_server did not replace the layout pipe");
        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(layout).unwrap()).unwrap();
        assert_eq!(saved[0]["title"], "Home");
        assert_eq!(saved[0]["workspace"], 2);
    }
}

/// The worker finishes the first display's picture while it is away.
/// Once the second display shows its own copy, both loads have finished.
#[test]
fn wallpaper_finishes_while_its_display_is_unplugged() {
    use rustix::fs::{CWD, FileType, Mode, OFlags, mknodat, open};

    // One strip per display, so the first frame can show the whole picture.
    let server = TestServer::start("1280x800,1280x800");
    server.plug_display("HEADLESS-2", false);
    let picture = server.guard.dir.join("picture.png");
    let ready = server.guard.dir.join("ready.png");
    let color = [213, 33, 97];
    image::RgbImage::from_pixel(8, 8, image::Rgb(color)).save(&ready).unwrap();
    // Hold the first read at the file boundary until the display leaves.
    mknodat(CWD, &picture, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
    let Reply::Settings { mut settings } = server.request(&Request::GetSettings) else { panic!("no settings") };
    settings.wallpaper = Some(picture.to_string_lossy().into_owned());
    assert!(matches!(server.request(&Request::SetSettings { settings }), Reply::Ok));
    let deadline = Instant::now() + HANG_GUARD;
    let mut writer = loop {
        match open(&picture, OFlags::WRONLY | OFlags::NONBLOCK, Mode::empty()) {
            Ok(fd) => break File::from(fd),
            Err(rustix::io::Errno::NXIO) => {
                assert!(Instant::now() < deadline, "hang waiting for the wallpaper reader");
                std::thread::yield_now();
            }
            Err(e) => panic!("open wallpaper pipe: {e}"),
        }
    };
    server.plug_display("HEADLESS-1", false);
    std::fs::rename(&ready, &picture).unwrap();
    writer.write_all(&std::fs::read(&picture).unwrap()).unwrap();
    drop(writer);

    server.plug_display("HEADLESS-2", true);
    while server.screenshot_pixel("second", 640, 400, false) != color {
        assert!(Instant::now() < deadline, "hang waiting for the second display's wallpaper");
    }
    server.plug_display("HEADLESS-2", false);
    server.plug_display("HEADLESS-1", true);
    // Render on request. The last scanout buffer may predate the unplug.
    assert_eq!(server.screenshot_pixel("returned", 640, 400, false), color);
}
