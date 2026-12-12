//! A zoomed window whose app is slow to answer a configure still ends at
//! the room's size when Deskbar folds away and back before it answers.
//!
//! Deskbar folded away and back within a second left Spotify (behind
//! other windows, a frame callback a second) at the folded room's width,
//! under Deskbar: refit compared the room with the size the window had
//! last *drawn*, which was still the unfolded one, so it asked nothing,
//! and the window went on to draw the folded size it had been asked
//! last. Here a layer surface named `deskbar` at the top right, as
//! Deskbar is, folds and unfolds by its width.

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

use olo_protocol::{Frame, Reply, Request, WindowInfo};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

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
        let dir = tempfile::Builder::new().prefix("zr.").tempdir().expect("a private zoom refit directory");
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
        self.requests(&[req]).pop().expect("ipc reply")
    }

    fn requests(&self, requests: &[&Request]) -> Vec<Reply> {
        let mut stream = UnixStream::connect(&self.ipc).expect("connect to IPC");
        stream.set_read_timeout(Some(CONFIGURE_HANG_GUARD)).unwrap();
        stream.set_write_timeout(Some(CONFIGURE_HANG_GUARD)).unwrap();
        let mut batch = Vec::new();
        for req in requests {
            writeln!(batch, "{}", serde_json::to_string(req).unwrap()).unwrap();
        }
        // One write queues all requests for the same IPC dispatch.
        let sent = stream.write(&batch).map_err(|error| ipc_error("sending the IPC request batch", error)).unwrap();
        assert_eq!(sent, batch.len(), "send the IPC batch");
        let mut reader = BufReader::new(stream);
        requests
            .iter()
            .map(|_| {
                let mut line = String::new();
                reader.read_line(&mut line).map_err(|error| ipc_error("waiting for an IPC reply", error)).unwrap();
                serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad reply {line:?}: {e}"))
            })
            .collect()
    }

    fn margin(&self) -> i32 {
        let Reply::Settings { settings, .. } = self.request(&Request::GetSettings) else { panic!("no settings") };
        settings.tiling.margin as i32
    }

    fn window(&self) -> WindowInfo {
        let Reply::Windows { windows } = self.request(&Request::ListWindows) else { panic!("no windows") };
        windows.into_iter().find(|w| w.app_id == "olo.test.zoom-refit").expect("the test window")
    }

    /// The display's room for windows inside the margins: where a window
    /// zooms to.
    fn zoom_area(&self) -> (i32, i32) {
        let Reply::UsableAreas { areas } = self.request(&Request::UsableAreas) else { panic!("no usable areas") };
        let (a, margin) = (&areas.first().expect("a display").area, self.margin());
        (a.width - 2 * margin, a.height - 2 * margin)
    }

    fn scale(&self) -> i32 {
        let Reply::Outputs { outputs } = self.request(&Request::Outputs) else { panic!("no outputs") };
        let scale = outputs.first().expect("a display").scale;
        assert_eq!(scale.fract(), 0.0, "the test draws at a whole scale");
        scale as i32
    }
}

/// A client that answers configures only when told to (`answer`): an
/// app slow to draw a new size.
#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    layers: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    /// The Deskbar stand-in's configures, not yet answered.
    bar: Vec<(u32, (i32, i32))>,
    /// The size of the configure coming with the next `xdg_surface`
    /// configure, and the configures received and not answered.
    size: (i32, i32),
    unanswered: Vec<(u32, (i32, i32))>,
    synced: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(c: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => c.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                "wl_shm" => c.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => c.wm = Some(registry.bind(name, version.min(2), qh, ())),
                "zwlr_layer_shell_v1" => c.layers = Some(registry.bind(name, version.min(4), qh, ())),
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
            c.unanswered.push((serial, c.size));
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

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for Client {
    fn event(c: &mut Self, _: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, event: zwlr_layer_surface_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, width, height } = event {
            c.bar.push((serial, (width as i32, height as i32)));
        }
    }
}

delegate_noop!(Client: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_surface::WlSurface);

struct Window {
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    pool: wl_shm_pool::WlShmPool,
    _file: File,
    scale: i32,
    /// The size it last drew, kept when a configure leaves the size to it.
    drawn: (i32, i32),
}

/// Room for a buffer of the whole display at scale 2.
const POOL: usize = 2560 * 1600 * 4;

fn ipc_error(what: &str, error: std::io::Error) -> String {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    if matches!(error.kind(), TimedOut | WouldBlock) { format!("hit the IPC hang guard while {what}: {error}") } else { format!("failed while {what}: {error}") }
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

impl Window {
    fn open(server: &Server) -> Self {
        let conn = Connection::from_socket(UnixStream::connect(&server.wayland).expect("connect")).expect("wayland connection");
        let mut queue = conn.new_event_queue::<Client>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Client::default();
        let _registered = conn.display().sync(&qh, ());
        pump_until(&mut queue, &mut client, "the Wayland registry round trip", |c| c.synced == 1);
        assert!(client.compositor.is_some() && client.shm.is_some() && client.wm.is_some() && client.layers.is_some(), "the server's required Wayland globals");
        let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let xdg = client.wm.as_ref().unwrap().get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_app_id("olo.test.zoom-refit".into());
        let path = server.dir.path().join("shm.bin");
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        file.set_len(POOL as u64).unwrap();
        let pool = client.shm.as_ref().unwrap().create_pool(file.as_fd(), POOL as i32, &qh, ());
        let scale = server.scale();
        surface.set_buffer_scale(scale);
        surface.commit();
        let mut w = Window { conn, queue, client, surface, xdg, toplevel, pool, _file: file, scale, drawn: (320, 240) };
        w.pump_until("the first configure", |c| !c.unanswered.is_empty());
        w.answer();
        w
    }

    fn pump_until(&mut self, what: &str, done: impl Fn(&Client) -> bool) {
        pump_until(&mut self.queue, &mut self.client, what, done);
    }

    /// A round trip: every event the compositor has sent is in.
    fn sync(&mut self) {
        let before = self.client.synced;
        let _cb = self.conn.display().sync(&self.queue.handle(), ());
        self.pump_until("a round trip", |c| c.synced > before);
    }

    /// Answer the last configure received, drawing its size (as a slow
    /// app finally does: only the latest counts).
    fn answer(&mut self) {
        let (serial, size) = *self.client.unanswered.last().expect("a configure to answer");
        let (w, h) = if size.0 > 0 && size.1 > 0 { size } else { self.drawn };
        self.drawn = (w, h);
        self.client.unanswered.clear();
        self.xdg.ack_configure(serial);
        let surface = self.surface.clone();
        self.draw(&surface, (w, h));
    }

    /// Answer every configure until ListWindows says the compositor has
    /// finished moving and the client has drawn what it asked for.
    fn settle(&mut self, server: &Server) -> Frame {
        let deadline = Instant::now() + CONFIGURE_HANG_GUARD;
        loop {
            self.sync();
            if !self.client.unanswered.is_empty() {
                self.answer();
            } else {
                let w = server.window();
                if !w.settling {
                    return w.frame.expect("the settled window is on screen");
                }
            }
            assert!(Instant::now() < deadline, "hit the hang guard waiting for the zoomed window to settle");
        }
    }

    /// `surface` drawn at `size` (logical), committed.
    fn draw(&mut self, surface: &wl_surface::WlSurface, (w, h): (i32, i32)) {
        let (bw, bh) = (w * self.scale, h * self.scale);
        assert!((bw * bh * 4) as usize <= POOL, "a buffer bigger than the pool");
        let buffer = self.pool.create_buffer(0, bw, bh, bw * 4, wl_shm::Format::Argb8888, &self.queue.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        buffer.destroy();
        self.sync();
    }

    /// A stand-in for Deskbar: a layer surface named `deskbar` at the
    /// display's top right, `width` wide.
    fn deskbar(&mut self, width: i32) -> (wl_surface::WlSurface, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1) {
        let qh = self.queue.handle();
        let surface = self.client.compositor.as_ref().unwrap().create_surface(&qh, ());
        surface.set_buffer_scale(self.scale);
        let layer = self.client.layers.as_ref().unwrap().get_layer_surface(&surface, None, zwlr_layer_shell_v1::Layer::Top, "deskbar".into(), &qh, ());
        layer.set_anchor(zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Right);
        let bar = (surface, layer);
        self.fold(&bar, width);
        bar
    }

    /// Deskbar folded to, or unfolded at, `width`: as it does, it asks
    /// that size, and draws it once told to.
    fn fold(&mut self, (surface, layer): &(wl_surface::WlSurface, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1), width: i32) {
        layer.set_size(width as u32, 120);
        surface.commit();
        self.pump_until("Deskbar's configure", |c| !c.bar.is_empty());
        let (serial, size) = *self.client.bar.last().unwrap();
        self.client.bar.clear();
        layer.ack_configure(serial);
        self.draw(surface, size);
    }
}

/// Deskbar returns before the client answers the width it was asked
/// for when Deskbar folded. The latest configure must put it back.
fn deskbar_returns_before_the_client_draws(horizontal_only: bool) {
    let server = Server::start();
    let mut window = Window::open(&server);
    let bar = window.deskbar(200);

    if horizontal_only {
        let reply = server.request(&Request::RunShortcut { id: "zoom-horizontal".into(), window: Some(server.window().id), output: None });
        assert!(matches!(reply, Reply::Ok), "{reply:?}");
    } else {
        window.toplevel.set_maximized();
    }
    let before = window.settle(&server);
    let room = server.zoom_area();
    assert_eq!(before.width, room.0, "the zoom first fits beside the expanded Deskbar");
    if !horizontal_only {
        assert_eq!(before.height, room.1);
    }
    let drawn = window.drawn;

    window.fold(&bar, 30);
    assert!(server.zoom_area().0 > room.0, "Deskbar gives the room back");
    let wider = window.client.unanswered.last().expect("the folded Deskbar prompts a wider configure");
    assert!(wider.1.0 > drawn.0, "the configure asks for the wider room");
    assert_eq!(window.drawn, drawn, "the client still has its old buffer attached");

    window.fold(&bar, 200);
    assert_eq!(server.zoom_area(), room);
    // `fold` committed the new buffer and completed a Wayland round trip.
    // The returned width must already have reached the client.
    let restored = window.client.unanswered.last().expect("Deskbar's return prompts another configure");
    assert_eq!(restored.1, drawn, "Deskbar's return asks for the restored width");
    assert_eq!(window.settle(&server), before, "the client finishes drawing beside Deskbar");
}

#[test]
fn a_zoomed_window_slow_to_answer_ends_at_the_rooms_size() {
    deskbar_returns_before_the_client_draws(false);
}

#[test]
fn a_window_zoomed_along_one_axis_slow_to_answer_ends_where_it_was() {
    deskbar_returns_before_the_client_draws(true);
}

#[test]
fn a_part_zoom_during_a_margin_change_glides_to_the_new_fit() {
    let server = Server::start();
    let mut window = Window::open(&server);
    let id = server.window().id;
    let Reply::Settings { settings: original, .. } = server.request(&Request::GetSettings) else { panic!("no settings") };
    let mut narrow = original.clone();
    narrow.tiling.margin += 40;
    let narrowed = Request::SetSettings { settings: narrow };
    let zoom = Request::RunShortcut { id: "zoom-75".into(), window: Some(id), output: None };
    assert!(matches!(server.request(&narrowed), Reply::Ok));
    assert!(matches!(server.request(&zoom), Reply::Ok));
    let expected = window.settle(&server);

    // Keep the narrow part's frame as the floating window's own, then
    // restore the bigger room. A new part zoom will glide outward.
    assert!(matches!(server.request(&Request::Place { id, frame: expected }), Reply::Ok));
    assert!(matches!(server.request(&Request::SetSettings { settings: original }), Reply::Ok));
    assert_eq!(window.settle(&server), expected);

    // Both operations reach the compositor in the same dispatch. The
    // part zoom starts a glide. Changing the margin back refits it before
    // it advances, while its current frame already fits the smaller room.
    assert!(matches!(server.requests(&[&zoom, &narrowed]).as_slice(), [Reply::Ok, Reply::Ok]));
    assert_eq!(window.settle(&server), expected, "the glide must finish at the changed room's part");
}
