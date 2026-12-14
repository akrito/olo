//! A real Wayland client can pause work while its window is out of sight.
//! The server keeps it drawing for the overview and for live shares.

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

use std::{
    fs::File,
    io::{BufRead, BufReader, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            fs::{DirBuilderExt, FileExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use olo_protocol::{Event, EventKind, Frame, ImageFormat, Reply, Request, SyntheticEvent, WindowId};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols::xdg::toplevel_icon::v1::client::{xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1, xdg_toplevel_icon_v1::XdgToplevelIconV1};

use wayland_protocols::ext::{
    foreign_toplevel_list::v1::client::{ext_foreign_toplevel_handle_v1 as handle, ext_foreign_toplevel_list_v1 as list},
    image_capture_source::v1::client::{
        ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1 as WindowSources, ext_image_capture_source_v1::ExtImageCaptureSourceV1 as Source,
    },
    image_copy_capture::v1::client::{ext_image_copy_capture_frame_v1 as frame, ext_image_copy_capture_manager_v1 as copy, ext_image_copy_capture_session_v1 as session},
};

#[allow(non_upper_case_globals, non_camel_case_types, unused_imports, dead_code, missing_docs, clippy::all)]
mod protocol {
    use wayland_client::{self, protocol::*};
    use wayland_protocols::ext::image_capture_source::v1::client::*;
    pub mod __interfaces {
        use wayland_client::{backend as wayland_backend, protocol::__interfaces::*};
        use wayland_protocols::ext::image_capture_source::v1::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("../capture/protocols/olo-image-capture-source-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("../capture/protocols/olo-image-capture-source-v1.xml");
}

use protocol::olo_image_capture_source_manager_v1::OloImageCaptureSourceManagerV1 as WorkspaceSources;

const HANG_GUARD: Duration = Duration::from_secs(75);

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
        let dir = test_dir::new("oos.");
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
        // The runtime directory starts empty, so the server takes its
        // first display name. Wait for its listener before connecting.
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

    fn ipc(&self) -> olo_protocol::Client {
        olo_protocol::Client::connect_to(&self.ipc).unwrap().answers_within(self.deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)))
    }

    fn request(&self, req: &Request) -> Reply {
        self.ipc().request(req).unwrap()
    }

    // The tick that publishes the move has already sent any sight
    // changes. A Wayland round trip can now check even a missing event.
    fn move_to(&self, id: WindowId, index: u32) {
        let mut events = self.ipc().into_events_of(&[EventKind::Windows]).unwrap();
        self.ask(Request::MoveToWorkspace { id, index, output: None });
        assert!(events.any(|event| matches!(event.unwrap(), Event::WindowsChanged { windows } if windows.iter().any(|w| w.id == id && w.workspace == index))));
    }

    fn ask(&self, req: Request) {
        let reply = self.request(&req);
        assert!(matches!(reply, Reply::Ok), "{req:?} answered {reply:?}");
    }

    fn id(&self, app_id: &str) -> WindowId {
        let Reply::Windows { windows } = self.request(&Request::ListWindows) else { panic!("no windows") };
        windows.into_iter().find(|w| w.app_id == app_id).unwrap_or_else(|| panic!("no window {app_id}")).id
    }

    fn scale(&self) -> i32 {
        let Reply::Outputs { outputs } = self.request(&Request::Outputs) else { panic!("no outputs") };
        let scale = outputs.first().expect("a display").scale;
        assert_eq!(scale.fract(), 0.0, "the test draws at a whole scale");
        scale as i32
    }
}

/// A Wayland connection with one or more toplevels.
#[derive(Default)]
struct Client {
    version: u32,
    output: Option<wl_output::WlOutput>,
    workspaces: Option<WorkspaceSources>,
    windows: Option<WindowSources>,
    handles: std::collections::HashMap<String, handle::ExtForeignToplevelHandleV1>,
    copier: Option<copy::ExtImageCopyCaptureManagerV1>,
    size: Option<(i32, i32)>,
    ready: bool,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    icons: Option<XdgToplevelIconManagerV1>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    /// Each window's states as its last configure said them: whether it
    /// is out of sight.
    suspended: Vec<bool>,
    /// The windows that have had a configure.
    configured: Vec<usize>,
    synced: usize,
    drew: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(c: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => c.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                "wl_output" => c.output = Some(registry.bind(name, 1, qh, ())),
                "olo_image_capture_source_manager_v1" => c.workspaces = Some(registry.bind(name, 1, qh, ())),
                "ext_foreign_toplevel_image_capture_source_manager_v1" => c.windows = Some(registry.bind(name, 1, qh, ())),
                "ext_foreign_toplevel_list_v1" => {
                    let _: list::ExtForeignToplevelListV1 = registry.bind(name, 1, qh, ());
                }
                "ext_image_copy_capture_manager_v1" => c.copier = Some(registry.bind(name, 1, qh, ())),
                "xdg_toplevel_icon_manager_v1" => c.icons = Some(registry.bind(name, 1, qh, ())),
                "wl_shm" => c.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => {
                    assert!(version >= 6, "app_server offers xdg_wm_base version {version}, without `suspended`");
                    c.wm = Some(registry.bind(name, c.version, qh, ()));
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(Client: ignore wl_output::WlOutput);
delegate_noop!(Client: ignore WorkspaceSources);
delegate_noop!(Client: ignore WindowSources);
delegate_noop!(Client: ignore Source);
delegate_noop!(Client: ignore copy::ExtImageCopyCaptureManagerV1);

impl Dispatch<list::ExtForeignToplevelListV1, ()> for Client {
    fn event(_: &mut Self, _: &list::ExtForeignToplevelListV1, _: list::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}

    wayland_client::event_created_child!(Client, list::ExtForeignToplevelListV1, [
        list::EVT_TOPLEVEL_OPCODE => (handle::ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<handle::ExtForeignToplevelHandleV1, ()> for Client {
    fn event(c: &mut Self, h: &handle::ExtForeignToplevelHandleV1, event: handle::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let handle::Event::Identifier { identifier } = event {
            c.handles.insert(identifier, h.clone());
        }
    }
}

impl Dispatch<session::ExtImageCopyCaptureSessionV1, ()> for Client {
    fn event(c: &mut Self, _: &session::ExtImageCopyCaptureSessionV1, event: session::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            session::Event::BufferSize { width, height } => c.size = Some((width as i32, height as i32)),
            session::Event::Stopped => panic!("the share stopped"),
            _ => {}
        }
    }
}

impl Dispatch<frame::ExtImageCopyCaptureFrameV1, ()> for Client {
    fn event(c: &mut Self, _: &frame::ExtImageCopyCaptureFrameV1, event: frame::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            frame::Event::Ready => c.ready = true,
            frame::Event::Failed { reason } => panic!("capture failed with {reason:?}"),
            _ => {}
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

impl Dispatch<xdg_toplevel::XdgToplevel, usize> for Client {
    fn event(c: &mut Self, _: &xdg_toplevel::XdgToplevel, event: xdg_toplevel::Event, n: &usize, _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Configure { states, .. } = event {
            let suspended = states.as_chunks::<4>().0.iter().map(|b| u32::from_ne_bytes(*b)).any(|s| s == xdg_toplevel::State::Suspended as u32);
            assert!(c.version >= 6 || !suspended, "a version 5 window received suspended");
            if c.suspended.len() <= *n {
                c.suspended.resize(*n + 1, false);
            }
            c.suspended[*n] = suspended;
        }
    }
}

// (Each configure answered as it comes: the windows keep the size they
// drew.)
impl Dispatch<xdg_surface::XdgSurface, usize> for Client {
    fn event(c: &mut Self, xdg: &xdg_surface::XdgSurface, event: xdg_surface::Event, n: &usize, _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            c.configured.push(*n);
        }
    }
}

struct NextFrame;
impl Dispatch<wl_callback::WlCallback, NextFrame> for Client {
    fn event(c: &mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event, _: &NextFrame, _: &Connection, _: &QueueHandle<Self>) {
        c.drew = true;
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
delegate_noop!(Client: ignore XdgToplevelIconManagerV1);
delegate_noop!(Client: ignore XdgToplevelIconV1);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_surface::WlSurface);

struct Window {
    surface: wl_surface::WlSurface,
    _xdg: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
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
const POOL: usize = (SIZE.0 * SIZE.1 * 4 * 4) as usize;

impl App {
    fn connect(server: &Server, version: u32) -> Self {
        let conn = Connection::from_socket(UnixStream::connect(&server.wayland).expect("connect")).expect("wayland connection");
        let mut queue = conn.new_event_queue::<Client>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Client { version, ..Client::default() };
        let _registered = conn.display().sync(&qh, ());
        pump_until(server.deadline, &mut queue, &mut client, "the Wayland registry round trip", |c| c.synced == 1);
        assert!(client.compositor.is_some() && client.shm.is_some() && client.wm.is_some(), "the server's required Wayland globals");
        let file = tempfile::tempfile_in(server.dir.path()).expect("a file for the windows' buffers");
        file.write_all_at(&vec![255; POOL], POOL as u64).unwrap();
        let pool = client.shm.as_ref().unwrap().create_pool(file.as_fd(), (POOL * 2) as i32, &qh, ());
        App { deadline: server.deadline, conn, queue, client, pool, _file: file, scale: server.scale(), windows: Vec::new() }
    }

    fn toplevel(&mut self, app_id: &str) -> Window {
        let qh = self.queue.handle();
        let n = self.windows.len();
        let surface = self.client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let xdg = self.client.wm.as_ref().unwrap().get_xdg_surface(&surface, &qh, n);
        let toplevel = xdg.get_toplevel(&qh, n);
        toplevel.set_app_id(app_id.into());
        surface.set_buffer_scale(self.scale);
        Window { surface, _xdg: xdg, toplevel }
    }

    fn open(&mut self, app_id: &str) -> usize {
        let n = self.windows.len();
        let window = self.toplevel(app_id);
        let qh = self.queue.handle();
        let surface = &window.surface;
        surface.commit();
        self.pump_until("the first configure", |c| c.configured.contains(&n));
        let (w, h) = (SIZE.0 * self.scale, SIZE.1 * self.scale);
        let buffer = self.pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        buffer.destroy();
        self.windows.push(window);
        self.sync();
        n
    }

    fn share(&mut self, source: Source) -> session::ExtImageCopyCaptureSessionV1 {
        let session = self.client.copier.as_ref().unwrap().create_session(&source, copy::Options::empty(), &self.queue.handle(), ());
        source.destroy();
        self.pump_until("the share's buffer size", |c| c.size.is_some());
        session
    }

    fn centre_pixel(&mut self, server: &Server, share: &session::ExtImageCopyCaptureSessionV1) -> [u8; 3] {
        let (w, h) = self.client.size.unwrap();
        let qh = self.queue.handle();
        let file = tempfile::tempfile_in(server.dir.path()).unwrap();
        file.set_len((w * h * 4) as u64).unwrap();
        let pool = self.client.shm.as_ref().unwrap().create_pool(file.as_fd(), w * h * 4, &qh, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &qh, ());
        let frame = share.create_frame(&qh, ());
        frame.attach_buffer(&buffer);
        frame.damage_buffer(0, 0, w, h);
        self.client.ready = false;
        frame.capture();
        self.pump_until("the shared frame", |c| c.ready);
        frame.destroy();
        buffer.destroy();
        pool.destroy();
        let mut pixel = [0; 3];
        file.read_exact_at(&mut pixel, ((h / 2 * w + w / 2) * 4) as u64).unwrap();
        pixel
    }

    fn pump_until(&mut self, what: &str, done: impl Fn(&Client) -> bool) {
        pump_until(self.deadline, &mut self.queue, &mut self.client, what, done);
    }

    /// A round trip: every event app_server has sent is in.
    fn sync(&mut self) {
        let before = self.client.synced;
        let _cb = self.conn.display().sync(&self.queue.handle(), ());
        self.pump_until("a round trip", |c| c.synced > before);
    }

    /// Whether window `n` was last told it is out of sight.
    fn away(&self, n: usize) -> bool {
        self.client.suspended.get(n).copied().unwrap_or(false)
    }

    /// Waits for window `n` to be told it is out of sight (`away`) or
    /// back.
    fn told(&mut self, n: usize, away: bool, what: &str) {
        self.pump_until(what, |c| c.suspended.get(n).copied().unwrap_or(false) == away);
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

#[test]
fn a_window_out_of_sight_is_told_so_and_told_again_when_it_is_back() {
    let server = Server::start();
    let mut app = App::connect(&server, 6);
    let a = app.open("olo.test.out-of-sight.a");
    let b = app.open("olo.test.out-of-sight.b");
    let id_a = server.id("olo.test.out-of-sight.a");
    assert!(!app.away(a) && !app.away(b), "both are in sight as they open");

    // Minimized, and brought back.
    server.ask(Request::Minimize { id: id_a });
    app.told(a, true, "A to be told it is out of sight once minimized");
    app.sync();
    assert!(!app.away(b), "B, still in sight, was told it is away");
    server.ask(Request::Activate { id: id_a });
    app.told(a, false, "A to be told it is back once brought back");

    // Moved to a workspace the display doesn't show, and shown there.
    server.ask(Request::MoveToWorkspace { id: id_a, index: 1, output: None });
    app.told(a, true, "A to be told it is out of sight on workspace 2");
    server.ask(Request::SwitchWorkspace { index: 1, output: None });
    app.told(a, false, "A to be told it is back once workspace 2 shows");
    app.told(b, true, "B to be told it is out of sight once workspace 1 no longer shows");

    // The display back on the first workspace.
    server.ask(Request::SwitchWorkspace { index: 0, output: None });
    app.told(b, false, "B to be told it is back once workspace 1 shows again");
    app.told(a, true, "A to be told it is out of sight again");

    // The overview shows every workspace's windows, drawing: A is in
    // sight while it is open, and out of it once it has gone.
    let Reply::Overview { overview } = server.request(&Request::Overview { show: Some(true) }) else { panic!("no overview") };
    assert!(overview.shown, "the overview opened");
    app.told(a, false, "A to be told it is in sight in the overview");
    let Reply::Overview { .. } = server.request(&Request::Overview { show: Some(false) }) else { panic!("no overview") };
    app.told(a, true, "A to be told it is out of sight once the overview has gone");
    app.sync();
    assert!(!app.away(b), "B, in sight throughout, was told it is away");
}

#[test]
fn a_running_share_follows_moves_between_hidden_workspaces() {
    let server = Server::start();
    let mut app = App::connect(&server, 6);
    let mut old = App::connect(&server, 5);
    let a = app.open("olo.test.amber");
    let id = server.id("olo.test.amber");
    let b = app.open("olo.test.blue");
    let other = server.id("olo.test.blue");
    old.open("olo.test.old");
    server.move_to(server.id("olo.test.old"), 1);
    server.move_to(other, 1);
    server.move_to(id, 2);
    app.sync();
    old.sync();
    assert!(app.away(a) && app.away(b));
    let before = old.client.configured.len();

    // Neither move parks or brings back a window. Keep workspace 1 on
    // screen and workspace 2 in the same share throughout.
    let source = app.client.workspaces.as_ref().unwrap().create_workspace_source(app.client.output.as_ref().unwrap(), 1, &app.queue.handle(), ());
    let share = app.share(source);
    app.told(b, false, "the workspace share to start");
    assert!(app.away(a));
    server.move_to(id, 1);
    app.sync();
    let entered = !app.away(a);
    server.move_to(other, 2);
    app.sync();
    assert_eq!((entered, app.away(b)), (true, true), "Amber should start drawing and Blue should stop");
    share.destroy();
    app.told(a, true, "the share to end");
    old.sync();
    assert_eq!(old.client.configured.len(), before, "a share sent a version 5 window an extra configure");
}

/// A share of the workspace showing keeps to that workspace while the
/// display slides under a swipe's fingers to the next one: the next
/// workspace's (black) window, held all the way in, is on the screen but
/// never in the share. A share drawn from the screen's picture as it
/// slid would fail here.
#[test]
fn a_workspace_share_keeps_to_its_workspace_while_the_display_slides() {
    let server = Server::start();
    let mut app = App::connect(&server, 6);
    app.open("olo.test.next");
    let id = server.id("olo.test.next");
    let Reply::Windows { windows } = server.request(&Request::ListWindows) else { panic!("no windows") };
    let frame = windows.into_iter().find(|w| w.id == id).and_then(|w| w.frame).expect("the window's frame");
    server.ask(Request::Place { id, frame: Frame { x: (1280 / server.scale() - frame.width) / 2, y: (800 / server.scale() - frame.height) / 2, ..frame } });
    server.move_to(id, 1);
    app.sync();

    let source = app.client.workspaces.as_ref().unwrap().create_workspace_source(app.client.output.as_ref().unwrap(), 0, &app.queue.handle(), ());
    let share = app.share(source);
    assert_ne!(app.centre_pixel(&server, &share), [0; 3], "the next workspace's window shows in the share at rest");
    // Four fingers a whole workspace across, held: the next one fills the screen.
    server.ask(Request::Synthetic { events: vec![SyntheticEvent::SwipeBegin { fingers: 4 }, SyntheticEvent::SwipeMove { dx: -400.0, dy: 0.0, ms: None }] });
    let path = server.dir.path().join("shot.rgba");
    server.ask(Request::Screenshot { path: path.to_string_lossy().into_owned(), output: None, window: None, border: true, pointer: false, format: ImageFormat::Rgba, as_shown: false });
    let shot = std::fs::read(&path).unwrap();
    let (w, h) = (u32::from_le_bytes(shot[0..4].try_into().unwrap()), u32::from_le_bytes(shot[4..8].try_into().unwrap()));
    let at = 8 + ((h / 2 * w + w / 2) * 4) as usize;
    assert_eq!(shot[at..at + 3], [0; 3], "the screen doesn't show the next workspace's window slid in");
    assert_ne!(app.centre_pixel(&server, &share), [0; 3], "the share showed the next workspace sliding in");
}

#[test]
fn sharing_a_minimized_window_keeps_its_picture_live() {
    let server = Server::start();
    let mut app = App::connect(&server, 6);
    let a = app.open("olo.test.amber");
    let id = server.id("olo.test.amber");
    server.ask(Request::Minimize { id });
    app.told(a, true, "the window to minimize");
    let name = format!("olo-{id}");
    app.pump_until("the window's share handle", |c| c.handles.contains_key(&name));
    let qh = app.queue.handle();
    let source = app.client.windows.as_ref().unwrap().create_source(&app.client.handles[&name], &qh, ());
    let share = app.share(source);
    app.told(a, false, "the window share to start");
    assert_eq!(app.centre_pixel(&server, &share), [0; 3]);

    // The second half of the pool holds a white frame.
    let (w, h) = (SIZE.0 * app.scale, SIZE.1 * app.scale);
    let buffer = app.pool.create_buffer(POOL as i32, w, h, w * 4, wl_shm::Format::Xrgb8888, &qh, ());
    let surface = &app.windows[a].surface;
    let _frame = surface.frame(&qh, NextFrame);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, w, h);
    surface.commit();
    buffer.destroy();
    app.sync();
    assert_eq!(app.centre_pixel(&server, &share), [255; 3]);
    app.pump_until("a frame callback for the shared window", |c| c.drew);
    share.destroy();
    app.told(a, true, "the direct share to end");
}

#[test]
fn parked_before_its_first_commit_gets_suspended_in_its_first_configure() {
    let server = Server::start();
    let mut app = App::connect(&server, 6);
    let window = app.toplevel("olo.test.amber");
    app.sync();
    server.move_to(server.id("olo.test.amber"), 1);
    app.sync();
    assert!(app.client.configured.is_empty());
    window.surface.commit();
    app.pump_until("the first configure", |c| !c.configured.is_empty());
    assert!(app.away(0));
}

/// A window icon may lose its buffer before the client destroys the icon.
/// The same connection must still be able to change the window title.
#[test]
fn losing_an_icon_buffer_keeps_the_window_connected() {
    let server = Server::start();
    let mut app = App::connect(&server, 6);
    let n = app.open("olo.test.amber");
    let qh = app.queue.handle();
    let icon = app.client.icons.as_ref().unwrap().create_icon(&qh, ());
    let file = tempfile::tempfile_in(server.dir.path()).unwrap();
    file.set_len(32 * 32 * 4).unwrap();
    let pool = app.client.shm.as_ref().unwrap().create_pool(file.as_fd(), 32 * 32 * 4, &qh, ());
    let buffer = pool.create_buffer(0, 32, 32, 32 * 4, wl_shm::Format::Argb8888, &qh, ());
    icon.add_buffer(&buffer, 1);
    app.client.icons.as_ref().unwrap().set_icon(&app.windows[n].toplevel, Some(&icon));
    app.windows[n].surface.commit();
    app.sync();

    pool.destroy();
    buffer.destroy();
    app.sync();
    app.windows[n].toplevel.set_title("Amber".into());
    app.windows[n].surface.commit();
    icon.destroy();
    app.sync();
    let Reply::Windows { windows } = server.request(&Request::ListWindows) else { panic!("no windows") };
    assert!(windows.iter().any(|w| w.app_id == "olo.test.amber" && w.title == "Amber"));
}
