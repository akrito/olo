//! End-to-end tests for moving open windows clear of Deskbar when Deskbar
//! moves to a new spot or when a row first takes its edge.
//!
//! 1. Moving Deskbar to Top Left over a floating window shifts it beside the
//!    column while leaving untouched windows where they are; a window placed
//!    under Deskbar afterwards stays put on subsequent redraws at that spot.
//! 2. Moving Deskbar to Along the Bottom over a floating window whose foot sits
//!    at the screen's bottom lifts it above the row (preserving size when it
//!    fits, shrinking to usable height when taller than the usable area),
//!    while an untouched window stays put.
//! 3. Moving Deskbar to Top Right shifts a covered window left beside it and
//!    leaves an untouched window on the left completely unmoved.
//! 4. When a row Deskbar first takes its edge on a display with an already-open
//!    floating window at that edge, the window lifts clear at once.
//! 5. The only display leaving and coming back (a monitor that drops its link
//!    as it sleeps) leaves a layer surface that named no display one
//!    throughout, on the display again once it is back.

use std::{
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

use olo_protocol::{Frame, Reply, Request, WindowInfo};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_compositor, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::{
    decoration::zv1::client::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1},
    shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{self, Layer},
    zwlr_layer_surface_v1::{self, Anchor},
};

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
        static NEXT_DIR: AtomicU32 = AtomicU32::new(0);
        let base = std::env::temp_dir();
        let mut dir = None;
        for _ in 0..32u32 {
            let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("dc-{}-{n}", std::process::id()));
            if std::fs::DirBuilder::new().mode(0o700).create(&candidate).is_ok() {
                dir = Some(candidate);
                break;
            }
        }
        let dir = dir.expect("create private scratch dir");
        let runtime = dir.join("r");
        let home = dir.join("h");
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
            .env("OLO_HEADLESS_RENDERER", "software")
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("GALLIUM_DRIVER", "llvmpipe")
            .env("LP_NUM_THREADS", "2")
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_file));
        if let Some(manifest) = mesa_egl_vendor_manifest() {
            cmd.env("__EGL_VENDOR_LIBRARY_FILENAMES", manifest);
        }
        let child = cmd.spawn().expect("spawn olo-app-server");
        let guard = ServerGuard { child, dir: dir.clone() };
        let deadline = Instant::now() + Duration::from_secs(15);
        let (wayland_socket, ipc_socket) = loop {
            if let Ok(entries) = std::fs::read_dir(&runtime) {
                let mut wl = None;
                let mut ipc = None;
                for e in entries.flatten() {
                    let name = e.file_name();
                    let s = name.to_string_lossy();
                    if s.starts_with("wayland-") && !s.ends_with(".lock") {
                        wl = Some(e.path());
                    } else if s.starts_with("olo-wayland-") && s.ends_with(".sock") {
                        ipc = Some(e.path());
                    }
                }
                if let (Some(wl), Some(ipc)) = (wl, ipc)
                    && UnixStream::connect(&ipc).is_ok()
                {
                    break (wl, ipc);
                }
            }
            assert!(Instant::now() < deadline, "app_server did not start; stderr:\n{}", std::fs::read_to_string(&stderr_path).unwrap_or_default());
            std::thread::sleep(Duration::from_millis(25));
        };
        Self { guard, wayland_socket, ipc_socket }
    }

    fn request(&self, req: &Request) -> Reply {
        let mut stream = UnixStream::connect(&self.ipc_socket).expect("connect ipc");
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let line = serde_json::to_string(req).unwrap();
        writeln!(stream, "{line}").unwrap();
        stream.flush().unwrap();
        let mut buf = String::new();
        BufReader::new(stream).read_line(&mut buf).unwrap();
        serde_json::from_str(&buf).unwrap()
    }

    fn list_windows(&self) -> Vec<WindowInfo> {
        match self.request(&Request::ListWindows) {
            Reply::Windows { windows } => windows,
            other => panic!("unexpected ListWindows reply: {other:?}"),
        }
    }

    fn usable_area(&self) -> Frame {
        match self.request(&Request::UsableAreas) {
            Reply::UsableAreas { areas } => areas[0].area,
            other => panic!("unexpected UsableAreas reply: {other:?}"),
        }
    }

    fn place(&self, id: u64, frame: Frame) {
        let _ = self.request(&Request::Place { id, frame });
    }

    fn only_display(&self) -> String {
        match self.request(&Request::Outputs) {
            Reply::Outputs { outputs } => outputs.first().expect("a display").name.clone(),
            other => panic!("unexpected Outputs reply: {other:?}"),
        }
    }

    fn plug_display(&self, name: &str, plugged: bool) {
        match self.request(&Request::PlugDisplay { name: name.to_owned(), plugged }) {
            Reply::Ok => {}
            other => panic!("unexpected PlugDisplay reply: {other:?}"),
        }
    }

    fn has_layer(&self, namespace: &str) -> bool {
        match self.request(&Request::LayerClients) {
            Reply::LayerClients { clients } => clients.iter().any(|(_, n)| n == namespace),
            other => panic!("unexpected LayerClients reply: {other:?}"),
        }
    }
}

#[derive(Default)]
struct ClientState {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    deco_mgr: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    output: Option<wl_output::WlOutput>,
    pending_size: Option<(i32, i32)>,
    commit_size: Option<(i32, i32)>,
    configured: bool,
    layer_configured: Option<(u32, u32)>,
    presses: usize,
}

delegate_noop!(ClientState: ignore wl_seat::WlSeat);

impl Dispatch<wl_pointer::WlPointer, ()> for ClientState {
    fn event(state: &mut Self, _: &wl_pointer::WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_pointer::Event::Button { state: wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed), .. } = event {
            state.presses += 1;
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for ClientState {
    fn event(state: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, version.min(5), qh, ())),
                "wl_seat" => {
                    let seat: wl_seat::WlSeat = registry.bind(name, version.min(5), qh, ());
                    seat.get_pointer(qh, ());
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => state.wm_base = Some(registry.bind(name, version.min(2), qh, ())),
                "zxdg_decoration_manager_v1" => state.deco_mgr = Some(registry.bind(name, 1, qh, ())),
                "zwlr_layer_shell_v1" => state.layer_shell = Some(registry.bind(name, version.min(4), qh, ())),
                "wl_output" if state.output.is_none() => state.output = Some(registry.bind(name, version.min(4), qh, ())),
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
    fn event(state: &mut Self, surface: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            state.configured = true;
            state.commit_size = Some(state.pending_size.take().unwrap_or((0, 0)));
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for ClientState {
    fn event(state: &mut Self, _: &xdg_toplevel::XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            state.pending_size = Some((width, height));
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for ClientState {
    fn event(state: &mut Self, ls: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, event: zwlr_layer_surface_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, width, height } = event {
            ls.ack_configure(serial);
            state.layer_configured = Some((width, height));
        }
    }
}

delegate_noop!(ClientState: ignore wl_compositor::WlCompositor);
delegate_noop!(ClientState: ignore wl_surface::WlSurface);
delegate_noop!(ClientState: ignore wl_shm::WlShm);
delegate_noop!(ClientState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(ClientState: ignore wl_buffer::WlBuffer);
delegate_noop!(ClientState: ignore wl_output::WlOutput);
delegate_noop!(ClientState: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
delegate_noop!(ClientState: ignore zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1);
delegate_noop!(ClientState: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);

fn make_buffer(dir: &Path, tag: &str, seq: u32, w: i32, h: i32, shm: &wl_shm::WlShm, qh: &QueueHandle<ClientState>) -> (File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
    let stride = w * 4;
    let len = (stride * h) as usize;
    let path = dir.join(format!("shm-{tag}-{seq}.bin"));
    let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
    file.write_all(&vec![0xff; len]).unwrap();
    let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
    let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, qh, ());
    (file, pool, buffer)
}

struct FloatWindow {
    conn: Connection,
    queue: EventQueue<ClientState>,
    app: ClientState,
    dir: PathBuf,
    title: String,
    default_size: (i32, i32),
    current_size: (i32, i32),
    seq: u32,
    surface: wl_surface::WlSurface,
    _xdg_surface: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
    _deco: Option<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1>,
    _pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
    _file: File,
}

impl FloatWindow {
    fn open(server: &TestServer, title: &str, app_id: &str, w: i32, h: i32) -> Self {
        let stream = UnixStream::connect(&server.wayland_socket).expect("connect wayland");
        let conn = Connection::from_socket(stream).unwrap();
        let mut queue = conn.new_event_queue::<ClientState>();
        let qh = queue.handle();
        let mut app = ClientState::default();
        let _registry = conn.display().get_registry(&qh, ());
        queue.roundtrip(&mut app).unwrap();

        let compositor = app.compositor.as_ref().unwrap().clone();
        let shm = app.shm.as_ref().unwrap().clone();
        let wm_base = app.wm_base.as_ref().unwrap().clone();
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_title(title.into());
        toplevel.set_app_id(app_id.into());
        let deco = app.deco_mgr.as_ref().map(|m| {
            let d = m.get_toplevel_decoration(&toplevel, &qh, ());
            d.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
            d
        });
        surface.commit();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.configured {
            assert!(Instant::now() < deadline, "xdg configure timeout for {title}");
            queue.roundtrip(&mut app).unwrap();
        }
        let dir = server.guard.dir.clone();
        let (file, pool, buffer) = make_buffer(&dir, title, 0, w, h, &shm, &qh);
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        queue.roundtrip(&mut app).unwrap();
        app.commit_size = None;
        Self { conn, queue, app, dir, title: title.into(), default_size: (w, h), current_size: (w, h), seq: 1, surface, _xdg_surface: xdg_surface, _toplevel: toplevel, _deco: deco, _pool: pool, buffer, _file: file }
    }

    fn pump(&mut self) {
        let _ = self.queue.flush();
        let _ = self.queue.dispatch_pending(&mut self.app);
        if let Some(guard) = self.queue.prepare_read() {
            let mut pfd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let r = unsafe { libc::poll(&mut pfd, 1, 5) };
            if r > 0 {
                let _ = guard.read();
            }
        }
        let _ = self.queue.dispatch_pending(&mut self.app);
        if let Some((cw, ch)) = self.app.commit_size.take() {
            let (w, h) = if cw > 0 && ch > 0 { (cw, ch) } else { self.default_size };
            if (w, h) != self.current_size {
                let qh = self.queue.handle();
                let (file, pool, buffer) = make_buffer(&self.dir, &self.title, self.seq, w, h, self.app.shm.as_ref().unwrap(), &qh);
                self.seq += 1;
                self._file = file;
                self._pool = pool;
                self.buffer = buffer;
                self.current_size = (w, h);
            }
            self.surface.attach(Some(&self.buffer), 0, 0);
            self.surface.commit();
            let _ = self.queue.flush();
        }
        let _ = &self.conn;
    }
}

struct FakeDeskbar {
    conn: Connection,
    queue: EventQueue<ClientState>,
    app: ClientState,
    dir: PathBuf,
    seq: u32,
    surface: wl_surface::WlSurface,
    layer: zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    _pool: Option<wl_shm_pool::WlShmPool>,
    _buffer: Option<wl_buffer::WlBuffer>,
    _file: Option<File>,
}

impl FakeDeskbar {
    fn open(server: &TestServer, anchor: Anchor, exclusive_zone: i32, w: u32, h: u32) -> Self {
        Self::open_on(server, true, anchor, exclusive_zone, w, h)
    }

    /// As Deskbar itself asks: for no display by name, so on the main one
    /// and following it.
    fn open_following(server: &TestServer, anchor: Anchor, exclusive_zone: i32, w: u32, h: u32) -> Self {
        Self::open_on(server, false, anchor, exclusive_zone, w, h)
    }

    fn open_on(server: &TestServer, named: bool, anchor: Anchor, exclusive_zone: i32, w: u32, h: u32) -> Self {
        let stream = UnixStream::connect(&server.wayland_socket).expect("connect wayland");
        let conn = Connection::from_socket(stream).unwrap();
        let mut queue = conn.new_event_queue::<ClientState>();
        let qh = queue.handle();
        let mut app = ClientState::default();
        let _registry = conn.display().get_registry(&qh, ());
        queue.roundtrip(&mut app).unwrap();

        let compositor = app.compositor.as_ref().unwrap().clone();
        let layer_shell = app.layer_shell.as_ref().unwrap().clone();
        let output = app.output.clone().filter(|_| named);
        let surface = compositor.create_surface(&qh, ());
        let layer = layer_shell.get_layer_surface(&surface, output.as_ref(), Layer::Top, "deskbar".into(), &qh, ());
        let mut bar = Self { conn, queue, app, dir: server.guard.dir.clone(), seq: 0, surface, layer, _pool: None, _buffer: None, _file: None };
        bar.set_place(anchor, exclusive_zone, w, h);
        bar
    }

    fn set_place(&mut self, anchor: Anchor, exclusive_zone: i32, req_w: u32, req_h: u32) {
        self.app.layer_configured = None;
        self.layer.set_anchor(anchor);
        self.layer.set_exclusive_zone(exclusive_zone);
        // Stretched axes ask for 0 per layer-shell protocol.
        let ask_w = if anchor.contains(Anchor::Left | Anchor::Right) { 0 } else { req_w };
        let ask_h = if anchor.contains(Anchor::Top | Anchor::Bottom) { 0 } else { req_h };
        self.layer.set_size(ask_w, ask_h);
        self.surface.commit();
        self.queue.roundtrip(&mut self.app).unwrap();
        let (cw, ch) = self.app.layer_configured.unwrap_or((req_w, req_h));
        let bw = if cw > 0 { cw as i32 } else { req_w as i32 };
        let bh = if ch > 0 { ch as i32 } else { req_h as i32 };
        let qh = self.queue.handle();
        let shm = self.app.shm.as_ref().unwrap().clone();
        let (file, pool, buffer) = make_buffer(&self.dir, "deskbar", self.seq, bw, bh, &shm, &qh);
        self.seq += 1;
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.commit();
        self.queue.roundtrip(&mut self.app).unwrap();
        self._file = Some(file);
        self._pool = Some(pool);
        self._buffer = Some(buffer);
        let _ = &self.conn;
    }

    fn click(&mut self, server: &TestServer, x: f64, y: f64) {
        use olo_protocol::SyntheticEvent::{Button, Move};

        let events = vec![Move { x, y }, Button { button: 0x110, pressed: true }, Button { button: 0x110, pressed: false }];
        assert!(matches!(server.request(&Request::Synthetic { events }), Reply::Ok));
        self.queue.roundtrip(&mut self.app).unwrap();
        assert_eq!(std::mem::take(&mut self.app.presses), 1, "Deskbar click at ({x}, {y})");
    }

    fn destroy(mut self) {
        self.layer.destroy();
        self.surface.destroy();
        let _ = self.queue.roundtrip(&mut self.app);
    }
}

fn find_win(server: &TestServer, title: &str) -> WindowInfo {
    server.list_windows().into_iter().find(|w| w.title == title).expect("window exists")
}

fn wait_until<T>(server: &TestServer, wins: &mut [&mut FloatWindow], desc: &str, mut f: impl FnMut(&TestServer) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for w in wins.iter_mut() {
            w.pump();
        }
        if let Some(v) = f(server) {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {desc}");
        std::thread::sleep(Duration::from_millis(12));
    }
}

#[test]
#[ignore = "live: app_server routes clicks at the screen edge to Deskbar"]
fn bottom_row_gets_clicks_against_the_screen_edges() {
    let server = TestServer::start("2560x1600");
    let mut bar = FakeDeskbar::open(&server, Anchor::Bottom | Anchor::Left | Anchor::Right, 30, 1280, 30);
    // A mouse pushed past the bottom stops at 799.999. At 2× the last
    // device pixel on the right starts at 1279.5 points.
    for (x, y) in [(640.0, 799.999), (1279.5, 785.0)] {
        bar.click(&server, x, y);
    }
}

/// Measure both edges and click the first and last pixels of the layer.
/// A 1600-pixel display at 1.5× rounds to 1067 points, which put its last row off screen.
#[test]
fn deskbar_reaches_the_last_pixel_without_losing_a_row() {
    for (width, height, scale) in [(2560, 1600, 1.5), (2559, 1599, 1.25), (2561, 1601, 1.75), (2559, 1599, 2.0)] {
        let server = TestServer::start(&format!("{width}x{height}"));
        let Reply::Settings { mut settings } = server.request(&Request::GetSettings) else { panic!("no settings") };
        settings.display.scale = scale;
        assert!(matches!(server.request(&Request::SetSettings { settings }), Reply::Ok));
        let mut bar = FakeDeskbar::open(&server, Anchor::Bottom | Anchor::Right, 0, 172, 110);
        let path = server.guard.dir.join("bar.png");
        let shot = Request::Screenshot { path: path.to_string_lossy().into_owned(), format: olo_protocol::ImageFormat::Png, output: None, window: None, border: true, pointer: false, as_shown: false };
        assert!(matches!(server.request(&shot), Reply::Ok));
        let frame = image::open(path).unwrap().to_rgb8();
        // The test layer is opaque white. Count through the middle of each edge.
        let white = |x, y| frame.get_pixel(x, y).0.iter().all(|&channel| channel >= 250);
        let rows = (0..height).rev().take_while(|&y| white(width - 100, y)).count();
        let cols = (0..width).rev().take_while(|&x| white(x, height - 80)).count();
        assert_eq!((cols, rows), ((172.0 * scale).round() as usize, (110.0 * scale).round() as usize), "{width}×{height} at {scale}×");
        let (w, h) = (width as f64, height as f64);
        bar.click(&server, (w - cols as f64 + 0.1) / scale, (h - rows as f64 + 0.1) / scale);
        bar.click(&server, (w - 0.1) / scale, (h - 0.1) / scale);
        bar.click(&server, (w / scale).ceil() - 0.001, (h / scale).ceil() - 0.001);
    }
}

#[test]
fn moving_deskbar_clears_covered_floating_windows_and_leaves_untouched_alone() {
    let server = TestServer::start("2560x1600");
    let mut deskbar = FakeDeskbar::open(&server, Anchor::Top | Anchor::Right, 0, 172, 200);
    let mut alpha = FloatWindow::open(&server, "Alpha", "olo.test.alpha", 560, 360);
    let mut beta = FloatWindow::open(&server, "Beta", "olo.test.beta", 460, 340);

    let (id_a, id_b) = wait_until(&server, &mut [&mut alpha, &mut beta], "both mapped", |s| {
        let ws = s.list_windows();
        let a = ws.iter().find(|w| w.title == "Alpha" && w.frame.is_some())?.id;
        let b = ws.iter().find(|w| w.title == "Beta" && w.frame.is_some())?.id;
        Some((a, b))
    });

    // 1. Deskbar moves to Top Left over Alpha; Beta sits clear on the right half.
    let alpha_size = find_win(&server, "Alpha").frame.unwrap();
    let beta_size = find_win(&server, "Beta").frame.unwrap();
    server.place(id_a, Frame { x: 24, y: 36, width: alpha_size.width, height: alpha_size.height });
    server.place(id_b, Frame { x: 420, y: 120, width: beta_size.width, height: beta_size.height });
    let beta_before = wait_until(&server, &mut [&mut alpha, &mut beta], "placed before TopLeft", |s| {
        let fa = find_win(s, "Alpha").frame?;
        let fb = find_win(s, "Beta").frame?;
        (fa.x == 24 && fb.x == 420).then_some(fb)
    });

    deskbar.set_place(Anchor::Top | Anchor::Left, 0, 172, 200);
    let fa_tl = wait_until(&server, &mut [&mut alpha, &mut beta], "Alpha moved clear of TopLeft Deskbar", |s| {
        let u = s.usable_area();
        let f = find_win(s, "Alpha").frame?;
        (u.x >= 176 && f.x >= u.x).then_some(f)
    });
    assert_eq!(fa_tl.x, 176, "Alpha shifts beside TopLeft column with DESKBAR_GAP");
    assert_eq!(fa_tl.y, 36);
    assert_eq!((fa_tl.width, fa_tl.height), (alpha_size.width, alpha_size.height), "Alpha keeps its size");
    assert_eq!(find_win(&server, "Beta").frame.unwrap(), beta_before, "untouched Beta must not move");

    // Dragging/placing Alpha back under TopLeft Deskbar afterwards: redrawing
    // Deskbar at the same spot (e.g. growing taller) must NOT push Alpha back.
    server.place(id_a, Frame { x: 24, y: 36, width: alpha_size.width, height: alpha_size.height });
    wait_until(&server, &mut [&mut alpha, &mut beta], "Alpha back under Deskbar", |s| (find_win(s, "Alpha").frame?.x == 24).then_some(()));
    deskbar.set_place(Anchor::Top | Anchor::Left, 0, 172, 260);
    assert_eq!(find_win(&server, "Alpha").frame.unwrap().x, 24, "window placed under Deskbar afterwards stays put");

    // 2. Deskbar moves to Along the Bottom over Alpha whose foot is at screen bottom (800).
    let a_bot_y = 800 - alpha_size.height;
    server.place(id_a, Frame { x: 200, y: a_bot_y, width: alpha_size.width, height: alpha_size.height });
    server.place(id_b, Frame { x: 300, y: 40, width: beta_size.width, height: beta_size.height });
    let beta_before_bot = wait_until(&server, &mut [&mut alpha, &mut beta], "placed before Bottom", |s| {
        let fa = find_win(s, "Alpha").frame?;
        let fb = find_win(s, "Beta").frame?;
        (fa.y == a_bot_y && fb.y == 40).then_some(fb)
    });

    deskbar.set_place(Anchor::Bottom | Anchor::Left | Anchor::Right, 30, 1280, 30);
    let fa_bot = wait_until(&server, &mut [&mut alpha, &mut beta], "Alpha lifted above Bottom row", |s| {
        let u = s.usable_area();
        let f = find_win(s, "Alpha").frame?;
        (u.height == 770 && f.y + f.height <= u.height).then_some(f)
    });
    assert_eq!(fa_bot.x, 200);
    assert_eq!(fa_bot.y + fa_bot.height, 770, "Alpha's foot sits clear above Bottom row");
    assert_eq!((fa_bot.width, fa_bot.height), (alpha_size.width, alpha_size.height), "Alpha keeps its size");
    assert_eq!(find_win(&server, "Beta").frame.unwrap(), beta_before_bot, "untouched Beta stays put on Bottom move");

    // 3. Deskbar moves to Top Right: Alpha on the left stays untouched; Beta under TopRight shifts left.
    server.place(id_a, Frame { x: 40, y: 40, width: alpha_size.width, height: alpha_size.height });
    server.place(id_b, Frame { x: 740, y: 40, width: beta_size.width, height: beta_size.height });
    let alpha_before_tr = wait_until(&server, &mut [&mut alpha, &mut beta], "placed before TopRight", |s| {
        let fa = find_win(s, "Alpha").frame?;
        let fb = find_win(s, "Beta").frame?;
        (fa.x == 40 && fb.x == 740).then_some(fa)
    });

    deskbar.set_place(Anchor::Top | Anchor::Right, 0, 172, 200);
    let fb_tr = wait_until(&server, &mut [&mut alpha, &mut beta], "Beta shifted left of TopRight Deskbar", |s| {
        let u = s.usable_area();
        let f = find_win(s, "Beta").frame?;
        (u.x == 0 && u.width == 1104 && f.x + f.width <= u.width).then_some(f)
    });
    assert_eq!(fb_tr.x + fb_tr.width, 1104, "Beta's right edge stops beside TopRight column");
    assert_eq!((fb_tr.width, fb_tr.height), (beta_size.width, beta_size.height), "Beta keeps its size");
    assert_eq!(find_win(&server, "Alpha").frame.unwrap(), alpha_before_tr, "untouched Alpha must not move on TopRight move");
}

#[test]
fn bottom_row_first_taking_edge_lifts_covered_window_and_shrinks_tall_window() {
    let server = TestServer::start("2560x1600");
    let mut foot = FloatWindow::open(&server, "Foot", "olo.test.foot", 500, 400);
    let mut tall = FloatWindow::open(&server, "Tall", "olo.test.tall", 420, 750);

    let (id_f, id_t) = wait_until(&server, &mut [&mut foot, &mut tall], "both mapped before Deskbar", |s| {
        let ws = s.list_windows();
        let f = ws.iter().find(|w| w.title == "Foot" && w.frame.is_some())?.id;
        let t = ws.iter().find(|w| w.title == "Tall" && w.frame.is_some())?.id;
        Some((f, t))
    });

    let f_sz = find_win(&server, "Foot").frame.unwrap();
    let t_sz = find_win(&server, "Tall").frame.unwrap();
    assert!(t_sz.height > 770, "Tall frame ({} pt) must exceed 770 pt usable height", t_sz.height);
    server.place(id_f, Frame { x: 60, y: 800 - f_sz.height, width: f_sz.width, height: f_sz.height });
    server.place(id_t, Frame { x: 620, y: 0, width: t_sz.width, height: t_sz.height });
    wait_until(&server, &mut [&mut foot, &mut tall], "positioned at screen bottom", |s| {
        let ff = find_win(s, "Foot").frame?;
        let ft = find_win(s, "Tall").frame?;
        (ff.y + ff.height == 800 && ft.y == 0).then_some(())
    });

    // Bottom row Deskbar appears for the first time and takes the bottom 30 pt edge.
    let _deskbar = FakeDeskbar::open(&server, Anchor::Bottom | Anchor::Left | Anchor::Right, 30, 1280, 30);

    let (ff_after, ft_after) = wait_until(&server, &mut [&mut foot, &mut tall], "Foot lifted and Tall shrunk", |s| {
        let ff = find_win(s, "Foot").frame?;
        let ft = find_win(s, "Tall").frame?;
        (ff.y + ff.height == 770 && ft.height == 770 && ft.y == 0).then_some((ff, ft))
    });
    assert_eq!(ff_after.height, f_sz.height, "Foot keeps its size");
    assert_eq!(ft_after.y, 0);
    assert_eq!(ft_after.height, 770, "Tall shrinks to fit the 770 pt usable height");
}

#[test]
fn fold_unfold_leaves_window_alone_and_subsequent_move_still_clears() {
    let server = TestServer::start("2560x1600");
    let mut deskbar = FakeDeskbar::open(&server, Anchor::Top | Anchor::Right, 0, 172, 200);
    let mut right_win = FloatWindow::open(&server, "RightWin", "olo.test.right", 440, 320);
    let mut left_win = FloatWindow::open(&server, "LeftWin", "olo.test.left", 440, 320);

    let (id_r, id_l) = wait_until(&server, &mut [&mut right_win, &mut left_win], "both mapped", |s| {
        let ws = s.list_windows();
        let r = ws.iter().find(|w| w.title == "RightWin" && w.frame.is_some())?.id;
        let l = ws.iter().find(|w| w.title == "LeftWin" && w.frame.is_some())?.id;
        Some((r, l))
    });
    wait_until(&server, &mut [&mut right_win, &mut left_win], "TopRight active", |s| (s.usable_area().width == 1104).then_some(()));

    // Fold Deskbar at Top Right (`28x26` <= DESKBAR_FOLDED): usable width returns to 1280.
    deskbar.set_place(Anchor::Top | Anchor::Right, 0, 28, 26);
    wait_until(&server, &mut [&mut right_win, &mut left_win], "Deskbar folded", |s| (s.usable_area().width == 1280).then_some(()));

    // Place RightWin under Top Right while Deskbar is folded.
    let r_sz = find_win(&server, "RightWin").frame.unwrap();
    let l_sz = find_win(&server, "LeftWin").frame.unwrap();
    server.place(id_r, Frame { x: 760, y: 40, width: r_sz.width, height: r_sz.height });
    server.place(id_l, Frame { x: 24, y: 36, width: l_sz.width, height: l_sz.height });
    let r_before = wait_until(&server, &mut [&mut right_win, &mut left_win], "placed while folded", |s| {
        let fr = find_win(s, "RightWin").frame?;
        let fl = find_win(s, "LeftWin").frame?;
        (fr.x == 760 && fl.x == 24).then_some(fr)
    });
    assert!(r_before.x + r_before.width > 1108, "RightWin must sit under the TopRight column");

    // Unfold Deskbar back at Top Right: RightWin must stay where the person left it.
    deskbar.set_place(Anchor::Top | Anchor::Right, 0, 172, 200);
    wait_until(&server, &mut [&mut right_win, &mut left_win], "Deskbar unfolded", |s| (s.usable_area().width == 1104).then_some(()));
    assert_eq!(find_win(&server, "RightWin").frame.unwrap(), r_before, "unfolding at TopRight must not shove aside a window placed there while folded");

    // Moving Deskbar to Top Left afterwards still clears covered LeftWin.
    deskbar.set_place(Anchor::Top | Anchor::Left, 0, 172, 200);
    let fl_after = wait_until(&server, &mut [&mut right_win, &mut left_win], "LeftWin moved clear after fold+unfold+move", |s| {
        let u = s.usable_area();
        let f = find_win(s, "LeftWin").frame?;
        (u.x >= 176 && f.x >= u.x).then_some(f)
    });
    assert_eq!(fl_after.x, 176);
    assert_eq!((fl_after.width, fl_after.height), (l_sz.width, l_sz.height));
}

#[test]
fn deskbar_restart_at_same_spot_leaves_covered_window_alone() {
    let server = TestServer::start("2560x1600");
    let deskbar = FakeDeskbar::open(&server, Anchor::Top | Anchor::Right, 0, 172, 200);
    let mut win = FloatWindow::open(&server, "UnderBar", "olo.test.under", 440, 320);

    let id = wait_until(&server, &mut [&mut win], "mapped", |s| s.list_windows().into_iter().find(|w| w.title == "UnderBar" && w.frame.is_some()).map(|w| w.id));
    wait_until(&server, &mut [&mut win], "TopRight active", |s| (s.usable_area().width == 1104).then_some(()));

    // Person places UnderBar under Deskbar at Top Right.
    let sz = find_win(&server, "UnderBar").frame.unwrap();
    server.place(id, Frame { x: 760, y: 40, width: sz.width, height: sz.height });
    let before = wait_until(&server, &mut [&mut win], "placed under Deskbar", |s| {
        let f = find_win(s, "UnderBar").frame?;
        (f.x == 760 && f.y == 40).then_some(f)
    });
    assert!(before.x + before.width > 1108, "UnderBar must overlap TopRight Deskbar");

    // Deskbar exits / destroys its layer surface (as on restart or crash), then returns at Top Right.
    deskbar.destroy();
    wait_until(&server, &mut [&mut win], "Deskbar layer gone", |s| (s.usable_area().width == 1280).then_some(()));

    let _deskbar_restarted = FakeDeskbar::open(&server, Anchor::Top | Anchor::Right, 0, 172, 200);
    wait_until(&server, &mut [&mut win], "Deskbar layer back at TopRight", |s| (s.usable_area().width == 1104).then_some(()));

    assert_eq!(find_win(&server, "UnderBar").frame.unwrap(), before, "Deskbar restarting at the same spot must not move a window placed under it");
}

/// Inferno's monitor drops its link two and a half minutes into each sleep
/// and comes back as a new display: the desktop, which names no display,
/// was left on the one that went and on none from then on (the wallpaper
/// and the pointer, nothing to click, at every wake: 2026-12-11). With no
/// display such a layer surface is kept, and is on the next to come.
#[test]
fn deskbar_outlives_the_only_display_leaving() {
    let server = TestServer::start("2560x1600");
    let mut deskbar = FakeDeskbar::open_following(&server, Anchor::Top | Anchor::Right, 0, 172, 200);
    wait_until(&server, &mut [], "Deskbar at Top Right", |s| (s.usable_area().width == 1104).then_some(()));
    let display = server.only_display();

    server.plug_display(&display, false);
    assert!(server.has_layer("deskbar"), "with no display left Deskbar must still be a layer surface, kept for the next");

    server.plug_display(&display, true);
    let deadline = Instant::now() + Duration::from_secs(8);
    while server.usable_area().width != 1104 {
        assert!(Instant::now() < deadline, "Deskbar must be on the display again once it is back");
        deskbar.queue.roundtrip(&mut deskbar.app).unwrap();
        std::thread::sleep(Duration::from_millis(12));
    }
    assert!(server.has_layer("deskbar"));
}
