//! End-to-end tests for the drag-time placement guide on `olo-app-server`:
//!
//! 1. Pointer drags never snap anywhere (corners, sides, top edge, bottom edge,
//!    another window's middle, or over the guide panel itself); the window keeps
//!    its size throughout the move and stays where it is let go.
//! 2. In Standard (floating) mode, each of the nine screen letters (`Q W E A S D
//!    Z X C`), a swap letter (`J`), and `Escape` work during a drag; switching
//!    Preferences ▸ Windows ▸ Dragging a Window off disables both the guide and
//!    its keys.
//! 3. In Auto-Tiling mode, each of the eight slot letters locks the window into
//!    that slot, `S` zooms, `U` unlocks a locked window, `J` swaps tiles
//!    (transferring any lock), `Escape` cancels cleanly, and letting go with no
//!    key pressed matches `tiling.snap = false` (`auto_dropped`).
//! 4. Nothing runs unless a window is being moved, verified strictly by counts
//!    (`pictures_made`, `elements_placed`) with zero clock assertions.

#[path = "drag_guide/own_drop.rs"]
mod own_drop;

#[path = "drag_guide/layout.rs"]
mod layout;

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

use olo_protocol::{DragKey, Frame, ImageFormat, Reply, Request, SnapInfo, SyntheticEvent, Tile, WindowInfo};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_compositor, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::{
    decoration::zv1::client::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1},
    shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    toplevel_tag::v1::client::xdg_toplevel_tag_manager_v1::XdgToplevelTagManagerV1,
};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const KEY_LEFT_ALT: u32 = 56;
const KEY_RIGHT_ALT: u32 = 100;
const KEY_LEFT_SHIFT: u32 = 42;
const KEY_ESC: u32 = 1;
const KEY_Q: u32 = 16;
const KEY_W: u32 = 17;
const KEY_E: u32 = 18;
const KEY_U: u32 = 22;
const KEY_A: u32 = 30;
const KEY_S: u32 = 31;
const KEY_D: u32 = 32;
const KEY_J: u32 = 36;
const KEY_Z: u32 = 44;
const KEY_X: u32 = 45;
const KEY_C: u32 = 46;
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
        Self::start_with_settings(size, None)
    }

    fn start_with_settings(size: &str, settings: Option<&str>) -> Self {
        Self::launch(size, settings, None, None)
    }

    fn launch(size: &str, settings: Option<&str>, layout: Option<&[u8]>, tiles: Option<&[u8]>) -> Self {
        static NEXT_DIR: AtomicU32 = AtomicU32::new(0);
        let base = std::env::temp_dir();
        let mut dir = None;
        for _ in 0..32u32 {
            // Keep socket paths comfortably under Linux SUN_LEN (108 bytes)
            // even when $TMPDIR lives under a long home directory path.
            let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("dg-{}-{n}", std::process::id()));
            if std::fs::DirBuilder::new().mode(0o700).create(&candidate).is_ok() {
                dir = Some(candidate);
                break;
            }
        }
        let dir = dir.expect("create private scratch dir under temp_dir");
        let runtime = dir.join("r");
        let home = dir.join("h");
        std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        std::fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        if let Some(settings) = settings {
            let config = home.join(".config/olo");
            std::fs::create_dir_all(&config).unwrap();
            std::fs::write(config.join("app_server.json"), settings).unwrap();
        }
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
        if let Some(saved) = layout {
            std::fs::write(runtime.join(layout::FILE), saved).unwrap();
            cmd.env("WAYLAND_DISPLAY", "wayland-1").env("RUST_LOG", "app_server=debug").stdout(File::create(dir.join("layout.log")).unwrap());
        }
        if let Some(saved) = tiles {
            std::fs::write(runtime.join(layout::FILE).with_extension("tiles.json"), saved).unwrap();
        }
        if let Some(mesa) = mesa_egl_vendor_manifest() {
            cmd.env("__EGL_VENDOR_LIBRARY_FILENAMES", mesa);
        }
        let child = cmd.spawn().expect("spawn headless olo-app-server");
        let mut guard = ServerGuard { child, dir };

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
                    let name = e.file_name();
                    let s = name.to_string_lossy();
                    if s.starts_with("wayland-") && !s.ends_with(".lock") {
                        wl = Some(e.path());
                    } else if s.starts_with("olo-wayland-") && s.ends_with(".sock") {
                        ipc = Some(e.path());
                    }
                }
                if let (Some(wl), Some(ipc)) = (wl, ipc)
                    && matches!(Self::ipc_request(&ipc, &Request::Ping), Ok(Reply::Pong { .. }))
                {
                    break (wl, ipc);
                }
            }
            if Instant::now() >= deadline {
                let log = std::fs::read_to_string(&stderr_path).unwrap_or_default();
                panic!("timed out waiting for headless olo-app-server sockets:\n{log}");
            }
            std::thread::sleep(Duration::from_millis(25));
        };

        let server = Self { guard, wayland_socket, ipc_socket };
        server.ping();
        server
    }

    fn ipc_request(path: &Path, req: &impl serde::Serialize) -> std::io::Result<Reply> {
        let mut stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(HANG_GUARD))?;
        stream.set_write_timeout(Some(HANG_GUARD))?;
        let mut line = serde_json::to_string(req).unwrap();
        line.push('\n');
        stream.write_all(line.as_bytes())?;
        stream.flush()?;
        let mut resp = String::new();
        BufReader::new(stream).read_line(&mut resp)?;
        serde_json::from_str(&resp).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("bad reply {resp:?}: {e}")))
    }

    fn request(&self, req: &Request) -> Reply {
        Self::ipc_request(&self.ipc_socket, req).expect("IPC request")
    }

    fn ping(&self) {
        match self.request(&Request::Ping) {
            Reply::Pong { .. } => {}
            other => panic!("expected Pong, got {other:?}"),
        }
    }

    fn list_windows(&self) -> Vec<WindowInfo> {
        match self.request(&Request::ListWindows) {
            Reply::Windows { windows } => windows,
            other => panic!("expected Windows, got {other:?}"),
        }
    }

    fn arrangement(&self) -> (Frame, Vec<WindowInfo>) {
        match self.request(&Request::Arrangement) {
            Reply::Arrangement { area, windows, .. } => (area, windows),
            other => panic!("expected Arrangement, got {other:?}"),
        }
    }

    fn snap(&self) -> SnapInfo {
        match self.request(&Request::Snap) {
            Reply::Snap { snap } => snap,
            other => panic!("expected Snap, got {other:?}"),
        }
    }

    fn synth(&self, events: Vec<SyntheticEvent>) {
        match self.request(&Request::Synthetic { events }) {
            Reply::Ok => {}
            other => panic!("expected Ok from Synthetic, got {other:?}"),
        }
    }

    fn screenshot(&self, tag: &str) {
        let path = self.guard.dir.join(format!("shot-{tag}.png"));
        match self.request(&Request::Screenshot { path: path.to_string_lossy().into_owned(), format: ImageFormat::Png, output: None, window: None, border: true, pointer: false, as_shown: false }) {
            Reply::Ok => {}
            other => panic!("screenshot {tag} failed: {other:?}"),
        }
    }
}

#[test]
fn password_manager_settings_survive_older_clients() {
    use serde_json::json;

    let server = TestServer::start_with_settings("900x650", Some(r#"{"security":{"passwords":{"ssh_agent":false}}}"#));
    let get = || {
        let Reply::Settings { settings } = server.request(&Request::GetSettings) else { panic!("expected settings") };
        serde_json::to_value(settings.security.passwords).unwrap()
    };
    let set = |settings| {
        let request = json!({"type": "set_settings", "settings": settings});
        assert_eq!(TestServer::ipc_request(&server.ipc_socket, &request).unwrap(), Reply::Ok);
    };
    let old = get();
    assert_eq!(old["manager"], "olo");
    assert_eq!(old["unlock_with_screen"], true);
    assert_eq!(old["ssh_agent"], false);

    set(json!({"security":{"passwords":{"manager":"1password", "unlock_with_screen":false}}}));
    for settings in [json!({"security":{"passwords":{"lock_minutes":5}}}), json!({"security":{}}), json!({})] {
        set(settings);
        let saved = get();
        assert_eq!(saved["manager"], "1password");
        assert_eq!(saved["unlock_with_screen"], false);
    }
    let config = server.guard.dir.join("h/.config/olo/app_server.json");
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
    assert_eq!(saved["security"]["passwords"], get());

    set(json!({"security":{"passwords":{"manager":"olo"}}}));
    assert_eq!(get()["manager"], "olo");
    assert_eq!(get()["unlock_with_screen"], false);
    set(json!({"security":{"passwords":{"manager":"1password"}}}));
    set(json!({"security":{"passwords":{"unlock_with_screen":true}}}));
    assert_eq!(get()["manager"], "1password");
    assert_eq!(get()["unlock_with_screen"], true);
}

#[test]
fn the_chrome_choice_survives_older_clients_and_reports_a_failed_save() {
    let server = TestServer::start_with_settings("900x650", Some(r#"{"workspace_count":4}"#));
    let get = || {
        let Reply::Settings { settings } = server.request(&Request::GetSettings) else { panic!("expected settings") };
        settings
    };
    let mut other = get();
    assert!(!other.chrome.use_installed, "settings from before the chooser must start Olo's copy");
    other.workspace_count = 5;
    assert!(matches!(server.request(&Request::SetSettings { settings: other }), Reply::Ok));
    assert!(matches!(server.request(&Request::SetChromeChoice { use_installed: true }), Reply::Ok));
    assert!(get().chrome.use_installed);
    assert_eq!(get().workspace_count, 5, "the chooser must preserve the other client's save");

    let mut old = serde_json::to_value(get()).unwrap();
    old.as_object_mut().unwrap().remove("chrome");
    old["workspace_count"] = 6.into();
    let reply = TestServer::ipc_request(&server.ipc_socket, &serde_json::json!({"type": "set_settings", "settings": old})).unwrap();
    assert!(matches!(reply, Reply::Ok));
    let mut explicit = get();
    assert!(explicit.chrome.use_installed, "an older client must leave the launch choice in place");
    assert_eq!(explicit.workspace_count, 6);

    explicit.chrome = Default::default();
    assert!(matches!(server.request(&Request::SetSettings { settings: explicit }), Reply::Ok));
    assert!(!get().chrome.use_installed, "an explicit reset must still choose Olo's copy");

    let config = server.guard.dir.join("h/.config/olo/app_server.json");
    let saved = std::fs::read(&config).unwrap();
    assert!(!serde_json::from_slice::<olo_protocol::Settings>(&saved).unwrap().chrome.use_installed);
    std::fs::create_dir(config.with_extension("json.tmp")).unwrap();
    assert!(matches!(server.request(&Request::SetChromeChoice { use_installed: true }), Reply::Error { .. }));
    assert!(!get().chrome.use_installed, "an unsuccessful save must leave the current choice in place");
    assert_eq!(std::fs::read(&config).unwrap(), saved);
}

struct ClientState {
    tags: Option<XdgToplevelTagManagerV1>,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    deco: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    pointer: Option<wl_pointer::WlPointer>,
    pressed_buttons: Vec<u32>,
    pending_size: Option<(i32, i32)>,
    commit_size: Option<(i32, i32)>,
    configured: u64,
    defer_ack: bool,
    configure_serial: Option<u32>,
    sync_done: u64,
}

impl ClientState {
    fn new() -> Self {
        Self {
            tags: None,
            compositor: None,
            shm: None,
            wm: None,
            deco: None,
            pointer: None,
            pressed_buttons: Vec::new(),
            pending_size: None,
            commit_size: None,
            configured: 0,
            defer_ack: false,
            configure_serial: None,
            sync_done: 0,
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for ClientState {
    fn event(app: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "xdg_toplevel_tag_manager_v1" => app.tags = Some(registry.bind(name, 1, qh, ())),
                "wl_compositor" => app.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                "wl_shm" => app.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => app.wm = Some(registry.bind(name, version.min(2), qh, ())),
                "zxdg_decoration_manager_v1" => app.deco = Some(registry.bind(name, 1, qh, ())),
                "wl_seat" => {
                    let seat: wl_seat::WlSeat = registry.bind(name, version.min(5), qh, ());
                    app.pointer = Some(seat.get_pointer(qh, ()));
                }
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

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for ClientState {
    fn event(app: &mut Self, _: &xdg_toplevel::XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            app.pending_size = Some((width, height));
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for ClientState {
    fn event(app: &mut Self, s: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            if app.defer_ack {
                app.configure_serial = Some(serial);
            } else {
                s.ack_configure(serial);
            }
            app.configured += 1;
            app.commit_size = Some(app.pending_size.take().unwrap_or((0, 0)));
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
delegate_noop!(ClientState: ignore XdgToplevelTagManagerV1);
delegate_noop!(ClientState: ignore wl_shm::WlShm);
delegate_noop!(ClientState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(ClientState: ignore wl_buffer::WlBuffer);
delegate_noop!(ClientState: ignore wl_surface::WlSurface);
delegate_noop!(ClientState: ignore wl_output::WlOutput);
delegate_noop!(ClientState: ignore wl_seat::WlSeat);
delegate_noop!(ClientState: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
delegate_noop!(ClientState: ignore zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1);

impl Dispatch<wl_pointer::WlPointer, ()> for ClientState {
    fn event(app: &mut Self, _: &wl_pointer::WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_pointer::Event::Button { button, state: wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed), .. } = event {
            app.pressed_buttons.push(button);
        }
    }
}

fn pump_until(conn: &Connection, queue: &mut EventQueue<ClientState>, app: &mut ClientState, deadline: Instant, desc: &str, mut done: impl FnMut(&ClientState) -> bool) {
    loop {
        queue.flush().expect("wayland flush");
        queue.dispatch_pending(app).expect("wayland dispatch_pending");
        if done(app) {
            return;
        }
        let now = Instant::now();
        assert!(now < deadline, "timed out waiting for Wayland state: {desc}");
        let rem_ms = (deadline - now).as_millis().min(20) as i32;
        if let Some(guard) = queue.prepare_read() {
            let mut pfd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let r = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
            if r < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                panic!("poll failed waiting for {desc}: {err}");
            }
            if r > 0 {
                guard.read().expect("wayland read");
            }
        }
        queue.dispatch_pending(app).expect("wayland dispatch_pending");
        let _ = conn;
    }
}

fn sync_client(conn: &Connection, queue: &mut EventQueue<ClientState>, app: &mut ClientState, desc: &str) {
    let before = app.sync_done;
    let qh = queue.handle();
    let _cb = conn.display().sync(&qh, ());
    pump_until(conn, queue, app, Instant::now() + HANG_GUARD, desc, |a| a.sync_done > before);
}

struct DragWindow {
    conn: Connection,
    queue: EventQueue<ClientState>,
    app: ClientState,
    dir: PathBuf,
    title: String,
    default_size: (i32, i32),
    current_size: (i32, i32),
    seq: u32,
    surface: wl_surface::WlSurface,
    xdg_surface: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    _deco: Option<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1>,
    _pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
    _file: File,
}

impl DragWindow {
    fn open(server: &TestServer, title: &str, app_id: &str, w: i32, h: i32) -> Self {
        Self::open_with_key(server, title, app_id, w, h, None)
    }

    fn open_with_key(server: &TestServer, title: &str, app_id: &str, w: i32, h: i32, key: Option<&str>) -> Self {
        let stream = UnixStream::connect(&server.wayland_socket).expect("connect wayland");
        let conn = Connection::from_socket(stream).expect("wayland connection");
        let mut queue = conn.new_event_queue::<ClientState>();
        let qh = queue.handle();
        let mut app = ClientState::new();
        let _reg = conn.display().get_registry(&qh, ());
        sync_client(&conn, &mut queue, &mut app, "bind globals");
        assert!(app.compositor.is_some() && app.shm.is_some() && app.wm.is_some());

        let surface = app.compositor.as_ref().unwrap().create_surface(&qh, ());
        let xdg_surface = app.wm.as_ref().unwrap().get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        let deco = app.deco.as_ref().map(|dm| {
            let d = dm.get_toplevel_decoration(&toplevel, &qh, ());
            d.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
            d
        });
        toplevel.set_title(title.to_string());
        toplevel.set_app_id(app_id.to_string());
        if let Some(key) = key {
            app.tags.as_ref().unwrap().set_toplevel_tag(&toplevel, format!("restore:{key}"));
        }
        toplevel.set_min_size(120, 80);
        surface.commit();

        let before = app.configured;
        pump_until(&conn, &mut queue, &mut app, Instant::now() + HANG_GUARD, &format!("initial configure {title}"), |a| a.configured > before);
        app.commit_size = None;

        let (file, pool, buffer) = Self::make_buffer(&server.guard.dir, title, 0, w, h, app.shm.as_ref().unwrap(), &qh);
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        sync_client(&conn, &mut queue, &mut app, &format!("initial commit {title}"));

        Self {
            conn,
            queue,
            app,
            dir: server.guard.dir.clone(),
            title: title.to_string(),
            default_size: (w, h),
            current_size: (w, h),
            seq: 1,
            surface,
            xdg_surface,
            toplevel,
            _deco: deco,
            _pool: pool,
            buffer,
            _file: file,
        }
    }

    fn make_buffer(dir: &Path, title: &str, seq: u32, w: i32, h: i32, shm: &wl_shm::WlShm, qh: &QueueHandle<ClientState>) -> (File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
        let stride = w * 4;
        let len = (stride * h) as usize;
        let path = dir.join(format!("shm-{title}-{seq}.bin"));
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        file.write_all(&vec![0xd8u8; len]).unwrap();
        let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
        let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, qh, ());
        (file, pool, buffer)
    }

    /// Process any pending Wayland configure events and commit a matching-size buffer.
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
            self.draw(w, h);
        }
    }

    fn draw(&mut self, w: i32, h: i32) {
        if (w, h) != self.current_size {
            let qh = self.queue.handle();
            let (file, pool, buffer) = Self::make_buffer(&self.dir, &self.title, self.seq, w, h, self.app.shm.as_ref().unwrap(), &qh);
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

    fn sync(&mut self, desc: &str) {
        sync_client(&self.conn, &mut self.queue, &mut self.app, desc);
    }

    fn destroy(self) {
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
        let _ = self.conn.flush();
    }
}

fn pump_all(wins: &mut [&mut DragWindow]) {
    for w in wins.iter_mut() {
        w.pump();
    }
}

fn wait_until<T>(server: &TestServer, wins: &mut [&mut DragWindow], desc: &str, mut f: impl FnMut(&TestServer) -> Option<T>) -> T {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        pump_all(wins);
        if let Some(v) = f(server) {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {desc}");
        std::thread::sleep(Duration::from_millis(12));
    }
}

fn find_win(server: &TestServer, id: u64) -> WindowInfo {
    server.list_windows().into_iter().find(|w| w.id == id).expect("window exists")
}

fn find_arranged(server: &TestServer, id: u64) -> WindowInfo {
    server.arrangement().1.into_iter().find(|w| w.id == id).expect("arranged window exists")
}

fn wait_settled(server: &TestServer, wins: &mut [&mut DragWindow], id: u64) -> WindowInfo {
    wait_until(server, wins, &format!("window {id} settled"), |s| {
        s.list_windows().into_iter().find(|w| w.id == id && w.frame.is_some() && !w.settling)
    })
}

fn start_drag(server: &TestServer, wins: &mut [&mut DragWindow], id: u64, expect_guide: bool) -> (f64, f64) {
    let w = find_win(server, id);
    let tf = w.tab_frame.expect("decorated window has tab_frame");
    let px = tf.x as f64 + (tf.width as f64 / 2.0);
    let py = tf.y as f64 + (tf.height as f64 / 2.0);
    // `deco_button` installs `PointerMoveSurfaceGrab` via `insert_idle`, so the
    // button press must be its own IPC round-trip before the drag moves arrive.
    server.synth(vec![
        SyntheticEvent::Move { x: px, y: py },
        SyntheticEvent::Button { button: BTN_LEFT, pressed: true },
    ]);
    server.ping();
    server.synth(vec![SyntheticEvent::Move { x: px + 6.0, y: py + 6.0 }]);
    server.synth(vec![SyntheticEvent::Move { x: px + 12.0, y: py + 12.0 }]);
    if expect_guide {
        wait_until(server, wins, "drag guide visible", |s| {
            let snap = s.snap();
            (snap.window == Some(id)).then_some(())
        });
    } else {
        pump_all(wins);
        server.ping();
    }
    (px + 12.0, py + 12.0)
}

fn tap_key(server: &TestServer, key: u32) {
    server.synth(vec![SyntheticEvent::Key { key, pressed: true }, SyntheticEvent::Key { key, pressed: false }]);
}

fn release_left(server: &TestServer) {
    server.synth(vec![SyntheticEvent::Button { button: BTN_LEFT, pressed: false }]);
}

fn set_drag_key(server: &TestServer, key: DragKey) {
    let Reply::Settings { mut settings } = server.request(&Request::GetSettings) else { panic!("expected settings") };
    settings.keyboard.drag_windows = Some(key);
    assert!(matches!(server.request(&Request::SetSettings { settings }), Reply::Ok));
}

fn modifier_drag(server: &TestServer, key: u32, button: u32, from: (i32, i32), to: (i32, i32)) {
    let mut events = vec![
        SyntheticEvent::Move { x: f64::from(from.0), y: f64::from(from.1) },
        SyntheticEvent::Key { key, pressed: true },
        SyntheticEvent::Button { button, pressed: true },
    ];
    if from != to {
        events.push(SyntheticEvent::Move { x: f64::from(to.0), y: f64::from(to.1) });
    }
    events.extend([SyntheticEvent::Button { button, pressed: false }, SyntheticEvent::Key { key, pressed: false }]);
    server.synth(events);
}

#[test]
fn modifier_drag_uses_the_contents_buttons_and_leaves_altgr_available() {
    let server = TestServer::start("2560x1600");
    let (mut a, mut b, id, _, _) = open_pair(&server);
    let placed = wait_settled(&server, &mut [&mut a, &mut b], id);
    let Frame { x, y, width, height } = placed.content.unwrap();
    let point = (x + width / 2, y + height / 2);
    let to = (point.0 + 45, point.1 + 30);
    let frame = placed.frame.unwrap();
    set_drag_key(&server, DragKey::Off);
    modifier_drag(&server, KEY_LEFT_ALT, BTN_LEFT, point, to);
    set_drag_key(&server, DragKey::Alt);
    modifier_drag(&server, KEY_RIGHT_ALT, BTN_LEFT, point, to);
    modifier_drag(&server, KEY_LEFT_ALT, BTN_MIDDLE, point, to);
    sync_client(&a.conn, &mut a.queue, &mut a.app, "ordinary pointer presses");
    assert_eq!(a.app.pressed_buttons, [BTN_LEFT, BTN_LEFT, BTN_MIDDLE]);
    assert_eq!(find_win(&server, id).frame.unwrap(), frame);

    modifier_drag(&server, KEY_LEFT_ALT, BTN_LEFT, point, to);
    let moved = wait_settled(&server, &mut [&mut a, &mut b], id);
    let moved_frame = moved.frame.unwrap();
    assert_eq!((moved_frame.x - frame.x, moved_frame.y - frame.y), (45, 30));
    let Frame { x, y, width, height } = moved.content.unwrap();
    let edge_x = f64::from(x + width * 3 / 4);
    let edge_y = f64::from(y + height / 2);
    server.synth(vec![
        SyntheticEvent::Move { x: edge_x, y: edge_y },
        SyntheticEvent::Key { key: KEY_LEFT_ALT, pressed: true },
        SyntheticEvent::Button { button: BTN_RIGHT, pressed: true },
        SyntheticEvent::Move { x: edge_x + 55.0, y: edge_y },
    ]);
    sync_client(&a.conn, &mut a.queue, &mut a.app, "resize configure");
    assert_eq!(a.app.pressed_buttons, [BTN_LEFT, BTN_LEFT, BTN_MIDDLE]);
    wait_until(&server, &mut [&mut a, &mut b], "right drag resized the content", |s| (find_win(s, id).content.unwrap().width == width + 55).then_some(()));
    server.synth(vec![
        SyntheticEvent::Button { button: BTN_RIGHT, pressed: false },
        SyntheticEvent::Key { key: KEY_LEFT_ALT, pressed: false },
    ]);
    assert_eq!(wait_settled(&server, &mut [&mut a, &mut b], id).content.unwrap().width, width + 55);
}

#[test]
fn upper_left_resize_anchors_each_commit_without_raising_the_window() {
    let server = TestServer::start("2560x1600");
    let (mut a, mut b, id, other, _) = open_pair(&server);
    let before = wait_settled(&server, &mut [&mut a, &mut b], id);
    let Frame { x, y, width, height } = before.content.unwrap();
    let px = f64::from(x + width / 6);
    let py = f64::from(y + height / 6);
    set_drag_key(&server, DragKey::Alt);
    server.synth(vec![
        SyntheticEvent::Move { x: px, y: py },
        SyntheticEvent::Key { key: KEY_LEFT_ALT, pressed: true },
        SyntheticEvent::Button { button: BTN_RIGHT, pressed: true },
    ]);
    a.sync("initial resizing configure");
    a.app.commit_size = None;
    a.draw(width, height);
    a.sync("initial resizing buffer");
    server.synth(vec![SyntheticEvent::Move { x: px - 40.0, y: py - 30.0 }]);

    let check_edges = |dx, dy| {
        let frame = find_win(&server, id).content.unwrap();
        assert_eq!((frame.width, frame.height), (width + dx, height + dy));
        assert_eq!((frame.x + frame.width, frame.y + frame.height), (x + width, y + height), "opposite edges stay put");
    };
    a.sync("first resize configure");
    assert_eq!(a.app.commit_size.take(), Some((width + 40, height + 30)));
    a.draw(width + 40, height + 30);
    a.sync("first resize buffer");
    check_edges(40, 30);

    server.synth(vec![SyntheticEvent::Move { x: px - 64.0, y: py - 52.0 }, SyntheticEvent::Button { button: BTN_RIGHT, pressed: false }, SyntheticEvent::Key { key: KEY_LEFT_ALT, pressed: false }]);
    assert!(matches!(server.request(&Request::Activate { id: other }), Reply::Ok));
    let front = find_win(&server, other);
    assert!(front.focused && front.stack.unwrap() < find_win(&server, id).stack.unwrap());

    a.sync("final resize configure");
    assert_eq!(a.app.commit_size.take(), Some((width + 64, height + 52)));
    a.draw(width + 64, height + 52);
    a.sync("final resize buffer");
    check_edges(64, 52);
    let front = find_win(&server, other);
    assert!(front.focused && front.stack.unwrap() < find_win(&server, id).stack.unwrap(), "the final buffer raised the resized window");
}

#[test]
fn a_right_click_resize_ends_when_the_client_only_acks_the_release() {
    let server = TestServer::start("2560x1600");
    let (mut a, mut b, id, _, area) = open_pair(&server);
    let initial = wait_settled(&server, &mut [&mut a, &mut b], id).frame.unwrap();
    let at_right = Frame { x: area.x + area.width - initial.width - 60, ..initial };
    assert!(matches!(server.request(&Request::Place { id, frame: at_right }), Reply::Ok));
    let before = wait_settled(&server, &mut [&mut a, &mut b], id);
    let Frame { x, y, width, height } = before.content.unwrap();
    set_drag_key(&server, DragKey::Alt);
    a.app.defer_ack = true;
    let at = (x + width / 6, y + height / 6);
    let configured = a.app.configured;
    modifier_drag(&server, KEY_LEFT_ALT, BTN_RIGHT, at, at);
    a.sync("release configure without acknowledging the press");
    assert!(a.app.configured > configured);
    a.xdg_surface.ack_configure(a.app.configure_serial.take().expect("release configure"));
    a.app.defer_ack = false;
    a.app.commit_size = None;
    a.draw(width, height);
    a.sync("release buffer");
    assert_eq!(find_win(&server, id).frame, before.frame);

    let mid = (x + width / 2, y + height / 2);
    modifier_drag(&server, KEY_LEFT_ALT, BTN_LEFT, mid, (mid.0 + 20, mid.1 + 40));
    let moved = wait_settled(&server, &mut [&mut a, &mut b], id).content.unwrap();
    assert_eq!((moved.x, moved.y), (x + 20, y + 40), "placement after the move");
    a.draw(width, height);
    a.sync("redraw after the move");
    assert_eq!(find_win(&server, id).content, Some(moved), "placement after the move and redraw");

    // A later app-driven size change must fit on the screen as usual.
    a.draw(width + 150, height);
    a.sync("app grows after the click and move");
    let grown = find_win(&server, id).content.unwrap();
    assert_eq!(grown.width, width + 150);
    assert!(grown.x + grown.width <= area.x + area.width, "the resize click still prevents fitting: {grown:?}");
}

#[test]
fn a_late_resize_buffer_keeps_the_move_after_release() {
    let server = TestServer::start("2560x1600");
    let (mut a, mut b, id, _, _) = open_pair(&server);
    let before = wait_settled(&server, &mut [&mut a, &mut b], id).content.unwrap();
    let Frame { x, y, width, height } = before;
    set_drag_key(&server, DragKey::Alt);
    a.app.defer_ack = true;
    let corner = (x + width / 6, y + height / 6);
    modifier_drag(&server, KEY_LEFT_ALT, BTN_RIGHT, corner, (corner.0 - 40, corner.1 - 30));
    a.sync("release configure before the move");
    assert_eq!(a.app.commit_size.take(), Some((width + 40, height + 30)));
    let final_serial = a.app.configure_serial.take().expect("release configure");
    assert_eq!(find_win(&server, id).content, Some(before));

    let mid = (x + width / 2, y + height / 2);
    modifier_drag(&server, KEY_LEFT_ALT, BTN_LEFT, mid, (mid.0 + 80, mid.1 + 55));
    let moved = Frame { x: x + 80, y: y + 55, ..before };
    assert_eq!(find_win(&server, id).content, Some(moved));

    a.xdg_surface.ack_configure(final_serial);
    a.app.defer_ack = false;
    a.draw(width + 40, height + 30);
    a.sync("final resize buffer after the move");
    let expected = Frame { width: width + 40, height: height + 30, ..moved };
    assert_eq!(find_win(&server, id).content, Some(expected), "the late buffer undid the move");
}

#[test]
fn modifier_press_outside_a_dialog_reaches_the_fullscreen_window() {
    let server = TestServer::start("1280x800");
    let mut full = DragWindow::open(&server, "Garden", "example.garden", 420, 300);
    full.toplevel.set_fullscreen(None);
    wait_until(&server, &mut [&mut full], "fullscreen window", |s| s.list_windows().into_iter().find(|w| w.title == "Garden" && w.fullscreen));
    let mut dialog = DragWindow::open(&server, "Notes", "example.notes", 250, 180);
    dialog.toplevel.set_min_size(250, 180);
    dialog.toplevel.set_max_size(250, 180);
    dialog.surface.commit();
    let before = wait_until(&server, &mut [&mut full, &mut dialog], "dialog in front of fullscreen", |s| {
        s.list_windows().into_iter().find(|w| w.title == "Notes" && w.focused && w.tab_frame.is_some()).and_then(|w| w.frame)
    });
    let point = (24, 24);
    assert!(point.0 < before.x || point.0 >= before.x + before.width || point.1 < before.y || point.1 >= before.y + before.height);
    set_drag_key(&server, DragKey::Alt);
    modifier_drag(&server, KEY_LEFT_ALT, BTN_LEFT, point, (point.0 + 60, point.1 + 60));
    sync_client(&full.conn, &mut full.queue, &mut full.app, "fullscreen receives its press");
    assert_eq!(full.app.pressed_buttons, [BTN_LEFT]);
    assert_eq!(server.list_windows().into_iter().find(|w| w.title == "Notes").unwrap().frame, Some(before));
}

#[test]
fn modifier_on_tab_keeps_shift_slide() {
    let server = TestServer::start("2560x1600");
    set_drag_key(&server, DragKey::Alt);
    let (mut a, mut b, id, _, _) = open_pair(&server);
    let before = wait_settled(&server, &mut [&mut a, &mut b], id);
    let tab = before.tab_frame.unwrap();
    let x = f64::from(tab.x) + f64::from(tab.width) / 2.0;
    let y = f64::from(tab.y) + f64::from(tab.height) / 2.0;
    server.synth(vec![
        SyntheticEvent::Move { x, y },
        SyntheticEvent::Key { key: KEY_LEFT_SHIFT, pressed: true },
        SyntheticEvent::Key { key: KEY_LEFT_ALT, pressed: true },
        SyntheticEvent::Button { button: BTN_LEFT, pressed: true },
    ]);
    server.ping();
    server.synth(vec![SyntheticEvent::Move { x: x + 60.0, y }]);
    let after = find_win(&server, id);
    assert_eq!(after.frame, before.frame, "Shift still slides the tab along its frame");
    assert!(after.tab_frame.unwrap().x > tab.x, "the tab moved right");
    server.synth(vec![
        SyntheticEvent::Button { button: BTN_LEFT, pressed: false },
        SyntheticEvent::Key { key: KEY_LEFT_ALT, pressed: false },
        SyntheticEvent::Key { key: KEY_LEFT_SHIFT, pressed: false },
    ]);
}

fn approx_part(got: Option<[f32; 4]>, want: (f32, f32, f32, f32)) -> bool {
    let Some(g) = got else { return false };
    (g[0] - want.0).abs() < 0.02 && (g[1] - want.1).abs() < 0.02 && (g[2] - want.2).abs() < 0.02 && (g[3] - want.3).abs() < 0.02
}

fn open_pair(server: &TestServer) -> (DragWindow, DragWindow, u64, u64, Frame) {
    let mut a = DragWindow::open(server, "Alpha", "olo.test.alpha", 360, 240);
    let mut b = DragWindow::open(server, "Beta", "olo.test.beta", 340, 220);
    let (id_a, id_b) = wait_until(server, &mut [&mut a, &mut b], "both windows mapped", |s| {
        let ws = s.list_windows();
        let a = ws.iter().find(|w| w.title == "Alpha" && w.frame.is_some())?.id;
        let b = ws.iter().find(|w| w.title == "Beta" && w.frame.is_some())?.id;
        Some((a, b))
    });
    let (area, _) = server.arrangement();
    // Place them apart, with Alpha in front.
    let _ = server.request(&Request::Place { id: id_b, frame: Frame { x: area.x + 40, y: area.y + 40, width: 340, height: 220 } });
    let _ = server.request(&Request::Place { id: id_a, frame: Frame { x: area.x + 440, y: area.y + 200, width: 360, height: 240 } });
    let _ = server.request(&Request::Activate { id: id_a });
    wait_settled(server, &mut [&mut a, &mut b], id_a);
    wait_settled(server, &mut [&mut a, &mut b], id_b);
    (a, b, id_a, id_b, area)
}

#[test]
fn tile_requests_see_the_new_arrangement_in_the_same_batch() {
    use olo_protocol::{TilingLayout, WindowingMode};

    let server = TestServer::start("1280x800");
    let (_a, _b, left, right, _) = open_pair(&server);
    let output = Some("HEADLESS-1".to_owned());
    // One write lets the server handle the whole script before its next tick.
    let mut bytes = Vec::new();
    for request in [
        Request::SetWindowingMode { mode: WindowingMode::AutoTiling, workspace: None, output: output.clone() },
        Request::SetTilingLayout { layout: TilingLayout::MainAndStack, workspace: None, output: output.clone() },
        Request::MakeMain { id: right },
        Request::SetWindowingMode { mode: WindowingMode::Standard, workspace: None, output: output.clone() },
        Request::SetAutoTiling { on: Some(true), workspace: None, output },
        Request::PinMain { id: left, on: Some(true) },
        Request::WindowingMode { workspace: None },
    ] {
        serde_json::to_writer(&mut bytes, &request).unwrap();
        bytes.push(b'\n');
    }
    let mut stream = UnixStream::connect(&server.ipc_socket).unwrap();
    stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
    stream.set_write_timeout(Some(HANG_GUARD)).unwrap();
    stream.write_all(&bytes).unwrap();
    let mut lines = BufReader::new(stream).lines();
    let mut reply = || serde_json::from_str::<Reply>(&lines.next().unwrap().unwrap()).unwrap();
    let mode = reply();
    assert_eq!(reply(), Reply::Ok, "SetTilingLayout");
    assert_eq!(reply(), Reply::Ok, "MakeMain");
    assert!(matches!(mode, Reply::WindowingMode { displays, .. } if displays[0].main.is_some()));
    assert!(matches!(reply(), Reply::WindowingMode { displays, .. } if displays[0].main.is_none()));
    assert!(matches!(reply(), Reply::AutoTiling { .. }));
    assert_eq!(reply(), Reply::Ok, "PinMain");
    let Reply::WindowingMode { displays, .. } = reply() else { panic!() };
    assert_eq!(displays[0].main, Some(left));
    assert!(displays[0].main_pinned);
}

#[test]
fn shortcuts_that_leave_a_window_in_place_let_it_return_on_replug() {
    let server = TestServer::start("1280x800,1280x800");
    let mut amber = DragWindow::open(&server, "Amber", "olo.test.amber", 320, 200);
    let id = wait_until(&server, &mut [&mut amber], "Amber mapped", |s| s.list_windows().first().map(|w| w.id));
    let apply = |request| assert_eq!(server.request(&request), Reply::Ok, "{request:?}");
    let plug = |plugged| apply(Request::PlugDisplay { name: "HEADLESS-2".into(), plugged });
    let shortcut = |action: &str| apply(Request::RunShortcut { id: action.into(), window: Some(id), output: None });
    let keys = |down: &[u32]| {
        let press = down.iter().map(|&key| SyntheticEvent::Key { key, pressed: true });
        let release = down.iter().rev().map(|&key| SyntheticEvent::Key { key, pressed: false });
        server.synth(press.chain(release).collect());
    };
    let Reply::UsableAreas { areas } = server.request(&Request::UsableAreas) else { panic!() };
    let area = areas.iter().find(|a| a.output == "HEADLESS-2").unwrap().area;
    let frame = Frame { x: area.x + 40, y: area.y + 40, width: 320, height: 200 };
    let mut failures = Vec::new();
    for action in ["control", "Ctrl+Tab", "Ctrl+Alt+Cmd+L", "next-tab", "focus-right", "next-display", "window-to-previous-workspace", "swap-left", "center"] {
        apply(Request::Place { id, frame });
        apply(Request::Activate { id });
        let home = wait_settled(&server, &mut [&mut amber], id);
        assert_eq!(home.output.as_deref(), Some("HEADLESS-2"));
        plug(false);
        let away = wait_settled(&server, &mut [&mut amber], id);
        assert!(away.focused && away.output.as_deref() == Some("HEADLESS-1"));
        match action {
            "control" => {}
            "Ctrl+Tab" => keys(&[29, 15]),
            "Ctrl+Alt+Cmd+L" => keys(&[29, KEY_LEFT_ALT, 125, 38]),
            _ => shortcut(action),
        }
        let after = wait_settled(&server, &mut [&mut amber], id);
        let expected = if action == "center" {
            assert_ne!(after.frame, away.frame);
            // A later Next Tab must not undo the choice to move it.
            shortcut("next-tab");
            after
        } else {
            assert_eq!(after.frame, away.frame, "{action}");
            home
        };
        plug(true);
        let back = wait_settled(&server, &mut [&mut amber], id);
        if back.output != expected.output || back.frame != expected.frame {
            failures.push((action, back.output, back.frame));
        }
    }
    assert!(failures.is_empty(), "wrong places after replug: {failures:?}");
}

#[test]
fn palette_shortcuts_use_the_display_where_the_palette_opened_without_focus() {
    use olo_protocol::{TilingLayout, WindowingMode};

    let server = TestServer::start("1280x800,1280x800");
    let (mut a, mut b, left, right, _) = open_pair(&server);
    let tiled = Some("HEADLESS-1".to_owned());
    let apply = |request| assert!(matches!(server.request(&request), Reply::Ok), "{request:?}");
    let mode = Request::SetWindowingMode { mode: WindowingMode::AutoTiling, workspace: None, output: tiled.clone() };
    assert!(matches!(server.request(&mode), Reply::WindowingMode { .. }));
    apply(Request::SetTilingLayout { layout: TilingLayout::MainAndStack, workspace: None, output: tiled });
    apply(Request::MakeMain { id: right });
    apply(Request::MakeMain { id: left });
    let main = || {
        let Reply::WindowingMode { displays, .. } = server.request(&Request::WindowingMode { workspace: None }) else { panic!() };
        let display = displays.iter().find(|d| d.output == "HEADLESS-1").unwrap();
        (display.main, display.previous_main)
    };
    assert_eq!(main(), (Some(left), Some(right)));
    wait_settled(&server, &mut [&mut a, &mut b], left);
    wait_settled(&server, &mut [&mut a, &mut b], right);

    // Open on the empty display. Let the layer close and focus return to
    // the leftmost tile before the worker sends the chosen shortcut.
    let Reply::UsableAreas { areas } = server.request(&Request::UsableAreas) else { panic!() };
    let area = areas.iter().find(|a| a.output == "HEADLESS-2").unwrap().area;
    server.synth(vec![SyntheticEvent::Move { x: (area.x + area.width / 2) as f64, y: (area.y + area.height / 2) as f64 }]);
    assert!(matches!(server.request(&Request::PointerDisplay), Reply::Display { name: Some(n) } if n == "HEADLESS-2"), "{areas:?}");
    server.synth(vec![SyntheticEvent::Button { button: BTN_LEFT, pressed: true }]);
    release_left(&server);
    let Reply::PaletteContext { windows, output: Some(output) } = server.request(&Request::PaletteContext) else { panic!() };
    assert!(windows.iter().all(|w| !w.focused));
    assert_eq!(output, "HEADLESS-2");
    let run = |id: &str, name: &str| apply(Request::RunShortcut { id: id.into(), window: None, output: Some(name.into()) });
    apply(Request::Activate { id: left });
    assert!(find_win(&server, left).focused);
    run("focus-left", &output);
    let nearest = find_win(&server, right).focused;
    apply(Request::Activate { id: left });
    run("swap-main", &output);
    assert_eq!((nearest, main()), (true, (Some(left), Some(right))));
    run("focus-next-tile", &output);
    assert!(find_win(&server, left).focused);
    run("swap-main", "gone");
    assert_eq!(main(), (Some(left), Some(right)));
    run("swap-main", "HEADLESS-1");
    assert_eq!(main(), (Some(right), Some(left)));
}

/// Moving the pointer through every place a hotspot pad used to live (all
/// four corners, sides, top edge, top-half middle, bottom middle, another
/// window's middle, and the guide panel itself) must never resize or place
/// the window; letting go in a corner leaves it where it was let go.
/// (Forced red check: on main before drag-guide, moving to the corner snaps
/// the window into a quarter tile and sets `inside == true`.)
#[test]
fn pointer_drag_never_snaps_anywhere_and_stays_where_dropped() {
    let server = TestServer::start("1280x800");
    let (mut a, mut b, id_a, id_b, area) = open_pair(&server);
    let start_a = find_win(&server, id_a).frame.unwrap();
    let start_b = find_win(&server, id_b).frame.unwrap();
    let b_mid = (start_b.x as f64 + start_b.width as f64 / 2.0, start_b.y as f64 + start_b.height as f64 / 2.0);

    start_drag(&server, &mut [&mut a, &mut b], id_a, true);

    // Move through every place a hotspot pad used to live FIRST so a forced
    // red run against main fails directly on pointer snapping in a corner.
    let mut hot_points: Vec<(&str, f64, f64)> = vec![
        ("top-left corner", 0.0, 0.0),
        ("top-right corner", (area.x + area.width + 6) as f64, 0.0),
        ("bottom-left corner", 0.0, (area.y + area.height + 6) as f64),
        ("bottom-right corner", (area.x + area.width + 6) as f64, (area.y + area.height + 6) as f64),
        ("left middle", 0.0, (area.y + area.height / 2) as f64),
        ("right middle", (area.x + area.width + 6) as f64, (area.y + area.height / 2) as f64),
        ("very top edge", (area.x + area.width / 2) as f64, 1.0),
        ("top-half center", (area.x + area.width / 2) as f64, (area.y + 52) as f64),
        ("bottom middle", (area.x + area.width / 2) as f64, (area.y + area.height + 6) as f64),
        ("other window middle", b_mid.0, b_mid.1),
    ];
    let snap = server.snap();
    if let Some(guide) = snap.guide.as_ref() {
        hot_points.push(("over the guide itself", guide.x as f64 + guide.width as f64 / 2.0, guide.y as f64 + guide.height as f64 / 2.0));
    }

    for (label, x, y) in hot_points {
        server.synth(vec![SyntheticEvent::Move { x, y }]);
        pump_all(&mut [&mut a, &mut b]);
        server.screenshot("hot-check");
        pump_all(&mut [&mut a, &mut b]);
        let cur_snap = server.snap();
        assert!(cur_snap.pads.iter().all(|p| !p.inside), "at {label} ({x},{y}), no pad may be inside: {:?}", cur_snap.pads);
        let fa = find_win(&server, id_a).frame.unwrap();
        let fb = find_win(&server, id_b).frame.unwrap();
        assert_eq!((fa.width, fa.height), (start_a.width, start_a.height), "at {label} ({x},{y}), Alpha resized from {start_a:?} to {fa:?}");
        assert_eq!(fb, start_b, "at {label} ({x},{y}), Beta moved unexpectedly");
    }

    // Verify the guide panel rect and entry letters while still dragging.
    assert_eq!(snap.window, Some(id_a));
    let guide = snap.guide.expect("guide panel rect reported over IPC");
    assert!(
        guide.x >= area.x && guide.y >= area.y && guide.x + guide.width <= area.x + area.width && guide.y + guide.height <= area.y + area.height,
        "guide {guide:?} inside tiling area {area:?}"
    );
    let letters: String = snap.pads.iter().map(|p| p.letter.as_str()).collect();
    assert_eq!(letters, "QWEASDZXCJ", "nine screen places + Beta swap");
    assert!(snap.pads.iter().all(|p| !p.inside), "no pad ever reports inside=true");

    // Drop right inside the top-right corner where E used to snap.
    let drop_x = (area.x + area.width - 10) as f64;
    let drop_y = (area.y + 4) as f64;
    server.synth(vec![SyntheticEvent::Move { x: drop_x, y: drop_y }]);
    pump_all(&mut [&mut a, &mut b]);
    let before_drop = find_win(&server, id_a).frame.unwrap();
    release_left(&server);
    let after_drop = wait_settled(&server, &mut [&mut a, &mut b], id_a);
    let arr = find_arranged(&server, id_a);
    assert_eq!(after_drop.frame.unwrap(), before_drop, "dropped window stays right where it was let go");
    assert_eq!((after_drop.frame.unwrap().width, after_drop.frame.unwrap().height), (start_a.width, start_a.height));
    assert!(!arr.tiled && !arr.zoomed, "dropped in corner must not tile or zoom: tiled={} zoomed={}", arr.tiled, arr.zoomed);
    assert_eq!(server.snap().window, None, "guide cleared after drop");
    assert!(server.snap().pads.is_empty());

    a.destroy();
    b.destroy();
}

/// In Standard (floating) mode, every one of the nine letters (`Q W E A S D
/// Z X C`), a swap letter (`J`), and `Escape` work during a drag; disabling
/// `tiling.snap` turns off both the guide and its keys.
#[test]
fn drag_guide_keys_in_floating_mode() {
    let server = TestServer::start("1280x800");
    let (mut a, mut b, id_a, id_b, area) = open_pair(&server);

    let tile_keys = [
        ("Q", KEY_Q, Tile::TopLeft),
        ("W", KEY_W, Tile::Top),
        ("E", KEY_E, Tile::TopRight),
        ("A", KEY_A, Tile::Left),
        ("D", KEY_D, Tile::Right),
        ("Z", KEY_Z, Tile::BottomLeft),
        ("X", KEY_X, Tile::Bottom),
        ("C", KEY_C, Tile::BottomRight),
    ];
    for (name, key, tile) in tile_keys {
        start_drag(&server, &mut [&mut a, &mut b], id_a, true);
        tap_key(&server, key);
        wait_until(&server, &mut [&mut a, &mut b], &format!("tile {name}"), |s| {
            let arr = find_arranged(s, id_a);
            (s.snap().window.is_none() && arr.tiled && !arr.zoomed && approx_part(arr.part, tile.fraction())).then_some(())
        });
        release_left(&server);
        wait_settled(&server, &mut [&mut a, &mut b], id_a);
    }

    // S zooms to the whole tiling area.
    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    tap_key(&server, KEY_S);
    wait_until(&server, &mut [&mut a, &mut b], "zoom via S", |s| {
        let arr = find_arranged(s, id_a);
        (s.snap().window.is_none() && arr.zoomed && !arr.tiled).then_some(())
    });
    release_left(&server);
    let zoomed = wait_settled(&server, &mut [&mut a, &mut b], id_a);
    assert_eq!(zoomed.frame.unwrap(), area);

    // Escape while dragging a zoomed window restores zoom.
    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    server.synth(vec![SyntheticEvent::Move { x: (area.x + 500) as f64, y: (area.y + 300) as f64 }]);
    pump_all(&mut [&mut a, &mut b]);
    tap_key(&server, KEY_ESC);
    wait_until(&server, &mut [&mut a, &mut b], "escape restores zoom", |s| {
        let arr = find_arranged(s, id_a);
        (s.snap().window.is_none() && arr.zoomed).then_some(())
    });
    release_left(&server);
    wait_settled(&server, &mut [&mut a, &mut b], id_a);

    // Put Alpha in Left half, then swap with Beta via J: Beta takes Left half
    // and Alpha takes Beta's frame.
    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    tap_key(&server, KEY_A);
    wait_until(&server, &mut [&mut a, &mut b], "left half before swap", |s| {
        let arr = find_arranged(s, id_a);
        (arr.tiled && approx_part(arr.part, Tile::Left.fraction())).then_some(())
    });
    release_left(&server);
    let left_frame = wait_settled(&server, &mut [&mut a, &mut b], id_a).frame.unwrap();
    let beta_before = wait_settled(&server, &mut [&mut a, &mut b], id_b).frame.unwrap();

    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    let swap_pad = server.snap().pads.into_iter().find(|p| p.place == format!("Window {id_b}")).expect("Beta swap key");
    assert_eq!(swap_pad.letter, "J");
    tap_key(&server, KEY_J);
    wait_until(&server, &mut [&mut a, &mut b], "swap via J", |s| {
        let wa = find_win(s, id_a).frame?;
        let wb = find_win(s, id_b).frame?;
        let ab = find_arranged(s, id_b);
        (s.snap().window.is_none() && wa == beta_before && wb == left_frame && ab.tiled && approx_part(ab.part, Tile::Left.fraction())).then_some(())
    });
    release_left(&server);

    // Escape from a floating drag restores Alpha's exact frame.
    let free_before = wait_settled(&server, &mut [&mut a, &mut b], id_a).frame.unwrap();
    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    server.synth(vec![SyntheticEvent::Move { x: (area.x + 700) as f64, y: (area.y + 420) as f64 }]);
    pump_all(&mut [&mut a, &mut b]);
    tap_key(&server, KEY_ESC);
    wait_until(&server, &mut [&mut a, &mut b], "escape restores floating frame", |s| {
        let wa = find_win(s, id_a).frame?;
        (s.snap().window.is_none() && wa == free_before).then_some(())
    });
    release_left(&server);

    // Preferences ▸ Windows ▸ Dragging a Window off disables guide and keys.
    let mut settings = match server.request(&Request::GetSettings) {
        Reply::Settings { settings } => settings,
        other => panic!("GetSettings failed: {other:?}"),
    };
    settings.tiling.snap = false;
    assert!(matches!(server.request(&Request::SetSettings { settings }), Reply::Ok));

    start_drag(&server, &mut [&mut a, &mut b], id_a, false);
    assert_eq!(server.snap().window, None, "no guide when snap setting is off");
    assert_eq!(server.snap().guide, None);
    tap_key(&server, KEY_Q);
    pump_all(&mut [&mut a, &mut b]);
    release_left(&server);
    let after_off = wait_settled(&server, &mut [&mut a, &mut b], id_a);
    let arr_off = find_arranged(&server, id_a);
    assert!(!arr_off.tiled && !arr_off.zoomed, "Q must not tile when guide is disabled");
    assert_eq!((after_off.frame.unwrap().width, after_off.frame.unwrap().height), (free_before.width, free_before.height));

    a.destroy();
    b.destroy();
}

/// In Auto-Tiling mode, each of the eight slot letters locks the window into
/// that slot, `S` zooms, `U` unlocks a locked window, `J` swaps tiles and
/// transfers any lock, `Escape` cancels, and letting go with no key pressed
/// follows `auto_dropped` (matching `tiling.snap = false`).
#[test]
fn drag_guide_keys_and_drop_in_auto_tiling() {
    let server = TestServer::start("1280x800");
    let (mut a, mut b, id_a, id_b, area) = open_pair(&server);

    let _ = server.request(&Request::SetAutoTiling { on: Some(true), workspace: None, output: None });
    wait_until(&server, &mut [&mut a, &mut b], "auto-tiling active", |s| {
        let aa = find_arranged(s, id_a);
        let ab = find_arranged(s, id_b);
        (aa.tiled && ab.tiled).then_some(())
    });
    wait_settled(&server, &mut [&mut a, &mut b], id_a);
    wait_settled(&server, &mut [&mut a, &mut b], id_b);

    let slot_keys = [
        ("Q", KEY_Q, Tile::TopLeft),
        ("W", KEY_W, Tile::Top),
        ("E", KEY_E, Tile::TopRight),
        ("A", KEY_A, Tile::Left),
        ("D", KEY_D, Tile::Right),
        ("Z", KEY_Z, Tile::BottomLeft),
        ("X", KEY_X, Tile::Bottom),
        ("C", KEY_C, Tile::BottomRight),
    ];
    for (name, key, tile) in slot_keys {
        start_drag(&server, &mut [&mut a, &mut b], id_a, true);
        let snap = server.snap();
        let entry = snap.pads.iter().find(|p| p.letter == name).expect("slot entry");
        assert!(entry.lock, "Auto-Tiling slot {name} must advertise lock=true");
        let whole = snap.pads.iter().find(|p| p.letter == "S").expect("S entry");
        assert!(!whole.lock, "S zooms rather than locking");
        tap_key(&server, key);
        wait_until(&server, &mut [&mut a, &mut b], &format!("auto-tiling lock {name}"), |s| {
            (s.snap().window.is_none() && find_win(s, id_a).locked_slot == Some(tile)).then_some(())
        });
        release_left(&server);
        wait_settled(&server, &mut [&mut a, &mut b], id_a);
        wait_settled(&server, &mut [&mut a, &mut b], id_b);
    }

    // While locked (BottomRight from loop), dragging lists U (Unlock) and
    // pressing U unlocks Alpha.
    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    let snap = server.snap();
    assert!(snap.pads.iter().any(|p| p.letter == "U" && p.place == "Unlock"), "locked drag lists U Unlock: {:?}", snap.pads);
    assert_eq!(snap.pads.iter().filter(|p| p.letter == "U").count(), 1);
    tap_key(&server, KEY_U);
    wait_until(&server, &mut [&mut a, &mut b], "unlock via U", |s| (s.snap().window.is_none() && find_win(s, id_a).locked_slot.is_none()).then_some(()));
    release_left(&server);
    wait_settled(&server, &mut [&mut a, &mut b], id_a);

    // S zooms in Auto-Tiling mode; Escape during drag restores without changing lock.
    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    tap_key(&server, KEY_S);
    wait_until(&server, &mut [&mut a, &mut b], "auto-tiling zoom S", |s| (s.snap().window.is_none() && find_arranged(s, id_a).zoomed).then_some(()));
    release_left(&server);
    // Unzoom via shortcut so both are tiles again.
    let _ = server.request(&Request::RunShortcut { id: "zoom".into(), window: Some(id_a), output: None });
    wait_until(&server, &mut [&mut a, &mut b], "unzoomed", |s| (!find_arranged(s, id_a).zoomed).then_some(()));
    wait_settled(&server, &mut [&mut a, &mut b], id_a);

    // Lock Alpha to Left, then swap with Beta via J: lock transfers to Beta.
    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    tap_key(&server, KEY_A);
    wait_until(&server, &mut [&mut a, &mut b], "locked Left", |s| (find_win(s, id_a).locked_slot == Some(Tile::Left)).then_some(()));
    release_left(&server);
    wait_settled(&server, &mut [&mut a, &mut b], id_a);
    wait_settled(&server, &mut [&mut a, &mut b], id_b);

    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    tap_key(&server, KEY_J);
    wait_until(&server, &mut [&mut a, &mut b], "auto swap via J transfers lock", |s| {
        (s.snap().window.is_none() && find_win(s, id_a).locked_slot.is_none() && find_win(s, id_b).locked_slot == Some(Tile::Left)).then_some(())
    });
    release_left(&server);
    wait_settled(&server, &mut [&mut a, &mut b], id_a);
    wait_settled(&server, &mut [&mut a, &mut b], id_b);

    // Escape in Auto-Tiling restores Alpha's tile and keeps Beta's lock intact.
    let a_before_esc = find_win(&server, id_a).frame.unwrap();
    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    server.synth(vec![SyntheticEvent::Move { x: (area.x + 120) as f64, y: (area.y + 120) as f64 }]);
    pump_all(&mut [&mut a, &mut b]);
    tap_key(&server, KEY_ESC);
    wait_until(&server, &mut [&mut a, &mut b], "auto escape", |s| {
        s.snap().window.is_none().then_some(())
    });
    release_left(&server);
    assert_eq!(wait_settled(&server, &mut [&mut a, &mut b], id_a).frame, Some(a_before_esc));
    assert_eq!(find_win(&server, id_b).locked_slot, Some(Tile::Left));

    // Dragging an unlocked auto-tile to the top-right corner (over its own tile)
    // and letting go with NO key pressed must NOT lock it into TopRight: it
    // follows `auto_dropped` (returns to its tile).
    let a_tile = find_win(&server, id_a).frame.unwrap();
    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    server.synth(vec![SyntheticEvent::Move { x: (a_tile.x + a_tile.width - 8) as f64, y: (a_tile.y + 8) as f64 }]);
    pump_all(&mut [&mut a, &mut b]);
    release_left(&server);
    let a_after = wait_settled(&server, &mut [&mut a, &mut b], id_a);
    assert_eq!(a_after.locked_slot, None, "dropping in corner with no key must not lock slot");
    assert_eq!(a_after.frame.unwrap(), a_tile, "dropping over own tile returns it to its tile");

    // Dragging Alpha onto the middle of Beta and letting go with NO key pressed
    // swaps the two tiles via `auto_dropped` (same as `tiling.snap = false`),
    // transferring Beta's Left lock to Alpha.
    let b_tile = find_win(&server, id_b).frame.unwrap();
    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    server.synth(vec![SyntheticEvent::Move { x: b_tile.x as f64 + b_tile.width as f64 / 2.0, y: b_tile.y as f64 + b_tile.height as f64 / 2.0 }]);
    pump_all(&mut [&mut a, &mut b]);
    release_left(&server);
    wait_until(&server, &mut [&mut a, &mut b], "auto_dropped pointer swap", |s| {
        (s.snap().window.is_none() && find_win(s, id_a).locked_slot == Some(Tile::Left) && find_win(s, id_b).locked_slot.is_none()).then_some(())
    });

    a.destroy();
    b.destroy();
}

/// The next grab starts before a cancelled move finishes returning. Test both
/// an own-tile drop and a drop on another tile while the drawn frame lags the pointer.
#[test]
fn regrabbing_during_escape_glide_uses_the_pointer_drop_and_stays_placed() {
    let server = TestServer::start("1280x800");
    let (mut a, mut b, id_a, id_b, _) = open_pair(&server);
    assert!(matches!(server.request(&Request::SetAutoTiling { on: Some(true), workspace: None, output: None }), Reply::AutoTiling { .. }));
    wait_until(&server, &mut [&mut a, &mut b], "auto-tiling active", |s| (find_arranged(s, id_a).tiled && find_arranged(s, id_b).tiled).then_some(()));
    assert!(matches!(server.request(&Request::LockSlot { id: id_b, tile: Some(Tile::Left) }), Reply::Ok));
    let own = wait_settled(&server, &mut [&mut a, &mut b], id_a).frame.unwrap();
    let other = wait_settled(&server, &mut [&mut a, &mut b], id_b).frame.unwrap();

    for (target_x, target_y, expect_swap) in [
        ((own.x + own.width - 8) as f64, (own.y + 8) as f64, false),
        (other.x as f64 + other.width as f64 / 2.0, other.y as f64 + other.height as f64 / 2.0, true),
    ] {
        let guard = Instant::now() + HANG_GUARD;
        loop {
            let tab = find_win(&server, id_a).tab_frame.unwrap();
            let x = tab.x as f64 + tab.width as f64 / 2.0;
            let y = tab.y as f64 + tab.height as f64 / 2.0;
            let shift = (tab.width as f64 / 3.0).min(40.0);
            start_drag(&server, &mut [&mut a, &mut b], id_a, true);
            server.synth(vec![SyntheticEvent::Move { x: x + shift, y }]);
            // The tab covers this point at either end of the glide. Press within
            // the same input batch as Escape, then let the deferred grab install.
            server.synth(vec![
                SyntheticEvent::Key { key: KEY_ESC, pressed: true },
                SyntheticEvent::Key { key: KEY_ESC, pressed: false },
                SyntheticEvent::Button { button: BTN_LEFT, pressed: false },
                SyntheticEvent::Move { x: x + shift / 2.0, y },
                SyntheticEvent::Button { button: BTN_LEFT, pressed: true },
            ]);
            server.ping();
            if find_win(&server, id_a).settling {
                // Window geometry cannot advance between these two events.
                server.synth(vec![
                    SyntheticEvent::Move { x: target_x, y: target_y },
                    SyntheticEvent::Button { button: BTN_LEFT, pressed: false },
                ]);
                break;
            }
            // The compositor already finished that return. Start from its tile again.
            release_left(&server);
            assert!(Instant::now() < guard, "could not regrab during a return glide");
            wait_settled(&server, &mut [&mut a, &mut b], id_a);
        }
        let a_after = wait_settled(&server, &mut [&mut a, &mut b], id_a);
        let b_after = wait_settled(&server, &mut [&mut a, &mut b], id_b);
        let expected = if expect_swap { (other, own, Some(Tile::Left), None) } else { (own, other, None, Some(Tile::Left)) };
        assert_eq!((a_after.frame.unwrap(), b_after.frame.unwrap(), a_after.locked_slot, b_after.locked_slot), expected);
    }
}

/// Nothing runs unless a window is being moved, measured strictly by counts:
/// 0 pictures made and 0 elements placed before any move; 1 picture made on
/// the first drag and 0 additional pictures during pointer motion on one
/// display; 0 new pictures and 0 new elements placed once the move ends;
/// cache hit (0 new pictures) on a repeat drag with the same guide contents.
#[test]
fn nothing_runs_unless_a_window_is_being_moved_by_counts() {
    let server = TestServer::start("1280x800");
    let (mut a, mut b, id_a, _id_b, area) = open_pair(&server);

    // Move pointer around and render frames while no window is being moved.
    let mid_x = (area.x + area.width / 2) as f64;
    let mid_y = (area.y + area.height / 2) as f64;
    for (i, (x, y)) in [(area.x as f64 + 20.0, area.y as f64 + 20.0), (mid_x, mid_y), ((area.x + area.width - 20) as f64, (area.y + area.height - 20) as f64)].into_iter().enumerate() {
        server.synth(vec![SyntheticEvent::Move { x, y }]);
        pump_all(&mut [&mut a, &mut b]);
        server.screenshot(&format!("idle-before-{i}"));
    }
    let idle = server.snap();
    assert_eq!(idle.window, None);
    assert_eq!(idle.pictures_made, 0, "0 guide pictures made before any drag");
    assert_eq!(idle.elements_placed, 0, "0 guide elements placed before any drag");

    // Begin drag: exactly 1 picture made; rendering places elements.
    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    server.screenshot("drag-1-start");
    let drag1 = server.snap();
    assert_eq!(drag1.pictures_made, 1, "first drag rasterizes 1 guide picture");
    assert!(drag1.elements_placed >= 1, "active drag places guide element into frames");

    // Pointer motion across the display makes 0 additional pictures; end at the
    // center of `area` so the tab stays well inside the screen for drag 2.
    for (i, (x, y)) in [(10.0, 10.0), ((area.x + area.width - 10) as f64, 10.0), (10.0, (area.y + area.height - 10) as f64), (mid_x, mid_y)].into_iter().enumerate() {
        server.synth(vec![SyntheticEvent::Move { x, y }]);
        pump_all(&mut [&mut a, &mut b]);
        server.screenshot(&format!("drag-1-move-{i}"));
    }
    let drag1_after_moves = server.snap();
    assert_eq!(drag1_after_moves.pictures_made, 1, "pointer motion on one display makes 0 new pictures");
    assert!(drag1_after_moves.elements_placed > drag1.elements_placed);

    // End drag: counts freeze across subsequent pointer motion and renders.
    release_left(&server);
    wait_until(&server, &mut [&mut a, &mut b], "drag ended", |s| s.snap().window.is_none().then_some(()));
    server.screenshot("after-drag-settle");
    let after = server.snap();
    for i in 0..3 {
        server.synth(vec![SyntheticEvent::Move { x: area.x as f64 + 40.0 + i as f64 * 80.0, y: area.y as f64 + 60.0 }]);
        pump_all(&mut [&mut a, &mut b]);
        server.screenshot(&format!("idle-after-{i}"));
    }
    let still_idle = server.snap();
    assert_eq!(still_idle.pictures_made, after.pictures_made, "0 pictures made while idle after drag");
    assert_eq!(still_idle.elements_placed, after.elements_placed, "0 elements placed while idle after drag");

    // Second drag with identical guide contents hits the pixmap cache (0 new pictures).
    start_drag(&server, &mut [&mut a, &mut b], id_a, true);
    server.screenshot("drag-2");
    let drag2 = server.snap();
    assert_eq!(drag2.pictures_made, after.pictures_made, "repeat drag with same guide hits cache (0 new pictures)");
    assert!(drag2.elements_placed > still_idle.elements_placed, "second drag places guide element while active");
    release_left(&server);
    wait_until(&server, &mut [&mut a, &mut b], "second drag ended", |s| s.snap().window.is_none().then_some(()));

    a.destroy();
    b.destroy();
}
