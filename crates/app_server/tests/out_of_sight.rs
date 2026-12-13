//! A window out of sight is told so with xdg_toplevel's `suspended`
//! state (xdg_wm_base version 6), and told again when it is back, on a
//! headless app_server with real Wayland clients:
//!
//! - minimized, then brought back as Deskbar brings it back;
//! - moved to a workspace its display doesn't show, then shown when the
//!   display switches to that workspace;
//! - a window left on a workspace the display stops showing, then back
//!   when the display shows it again;
//! - a window on a workspace not shown, while the overview (⌃Space) shows
//!   it, drawing.
//!
//! A program uses it to stop what only shows while nobody can see it: a
//! camera's preview (its light on), an animation.

use std::{
    fs::File,
    io::{BufRead, BufReader, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::DirBuilderExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use olo_protocol::{Reply, Request, WindowId};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const SERVER_HANG_GUARD: Duration = Duration::from_secs(75);
const CONFIGURE_HANG_GUARD: Duration = Duration::from_secs(75);

struct Server {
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
        let dir = tempfile::Builder::new().prefix("oos.").tempdir().expect("a private directory for the server");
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
        let server = Server { child, log_writer: Some(log_writer), dir, wayland: runtime.join("wayland-1"), ipc: runtime.join("olo-wayland-1.sock") };
        listening.recv_timeout(SERVER_HANG_GUARD).unwrap_or_else(|error| {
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
        let mut stream = UnixStream::connect(&self.ipc).expect("connect to IPC");
        stream.set_read_timeout(Some(CONFIGURE_HANG_GUARD)).unwrap();
        stream.set_write_timeout(Some(CONFIGURE_HANG_GUARD)).unwrap();
        writeln!(stream, "{}", serde_json::to_string(req).unwrap()).map_err(|error| ipc_error("sending an IPC request", error)).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).map_err(|error| ipc_error("waiting for an IPC reply", error)).unwrap();
        serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad reply {line:?}: {e}"))
    }

    /// Asks for `req`, which is to be done.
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

fn ipc_error(what: &str, error: std::io::Error) -> String {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    if matches!(error.kind(), TimedOut | WouldBlock) { format!("hit the IPC hang guard while {what}: {error}") } else { format!("failed while {what}: {error}") }
}

/// One Wayland connection of xdg_wm_base version 6: an app with windows,
/// each numbered by when it opened.
#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    /// Each window's states as its last configure said them: whether it
    /// is out of sight.
    suspended: Vec<bool>,
    /// The windows that have had a configure.
    configured: Vec<usize>,
    synced: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(c: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => c.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                "wl_shm" => c.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => {
                    assert!(version >= 6, "app_server offers xdg_wm_base version {version}, without `suspended`");
                    c.wm = Some(registry.bind(name, 6, qh, ()));
                }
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

impl Dispatch<xdg_toplevel::XdgToplevel, usize> for Client {
    fn event(c: &mut Self, _: &xdg_toplevel::XdgToplevel, event: xdg_toplevel::Event, n: &usize, _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Configure { states, .. } = event {
            let suspended = states.as_chunks::<4>().0.iter().map(|b| u32::from_ne_bytes(*b)).any(|s| s == xdg_toplevel::State::Suspended as u32);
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

struct Window {
    _surface: wl_surface::WlSurface,
    _xdg: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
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

/// Each window's size, in points.
const SIZE: (i32, i32) = (320, 240);
const POOL: usize = (SIZE.0 * SIZE.1 * 4 * 4) as usize;

impl App {
    fn connect(server: &Server) -> Self {
        let conn = Connection::from_socket(UnixStream::connect(&server.wayland).expect("connect")).expect("wayland connection");
        let mut queue = conn.new_event_queue::<Client>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Client::default();
        let _registered = conn.display().sync(&qh, ());
        pump_until(&mut queue, &mut client, "the Wayland registry round trip", |c| c.synced == 1);
        assert!(client.compositor.is_some() && client.shm.is_some() && client.wm.is_some(), "the server's required Wayland globals");
        let file = tempfile::tempfile_in(server.dir.path()).expect("a file for the windows' buffers");
        file.set_len(POOL as u64).unwrap();
        let pool = client.shm.as_ref().unwrap().create_pool(std::os::fd::AsFd::as_fd(&file), POOL as i32, &qh, ());
        App { conn, queue, client, pool, _file: file, scale: server.scale(), windows: Vec::new() }
    }

    /// A window `app_id` opened as apps open them: committed bare, its
    /// first configure answered, then its first content.
    fn open(&mut self, app_id: &str) -> usize {
        let qh = self.queue.handle();
        let n = self.windows.len();
        let surface = self.client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let xdg = self.client.wm.as_ref().unwrap().get_xdg_surface(&surface, &qh, n);
        let toplevel = xdg.get_toplevel(&qh, n);
        toplevel.set_app_id(app_id.into());
        surface.set_buffer_scale(self.scale);
        surface.commit();
        self.pump_until("the first configure", |c| c.configured.contains(&n));
        let (w, h) = (SIZE.0 * self.scale, SIZE.1 * self.scale);
        let buffer = self.pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        buffer.destroy();
        self.windows.push(Window { _surface: surface, _xdg: xdg, _toplevel: toplevel });
        self.sync();
        n
    }

    fn pump_until(&mut self, what: &str, done: impl Fn(&Client) -> bool) {
        pump_until(&mut self.queue, &mut self.client, what, done);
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

#[test]
fn a_window_out_of_sight_is_told_so_and_told_again_when_it_is_back() {
    let server = Server::start();
    let mut app = App::connect(&server);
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
