//! A window's frame callbacks and preferred scale come from its primary
//! display. A display switched off draws nothing, so a window that moved
//! off it must take the display now drawing it as its primary; kept on
//! the dark one, its callbacks came only from the once-a-second fallback,
//! and every key took up to a second to show (found on a laptop with a
//! monitor switched off in Preferences, 2026-12-14). The preferred scale
//! is the same choice, told as an event, so the test reads that.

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

use olo_protocol::{OutputConfig, Reply, Request};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, wp_fractional_scale_v1};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const HANG_GUARD: Duration = Duration::from_secs(75);

struct Server {
    deadline: Instant,
    child: Child,
    log_writer: Option<JoinHandle<()>>,
    _dir: TempDir,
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
    fn start(screens: &str) -> Self {
        let deadline = Instant::now() + HANG_GUARD;
        let dir = test_dir::new("primary.");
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
        let server = Server { deadline, child, log_writer: Some(log_writer), _dir: dir, wayland: runtime.join("wayland-1"), ipc: runtime.join("olo-wayland-1.sock") };
        listening
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|e| panic!("app_server's IPC listener never came ({e:?}):\n{}", std::fs::read_to_string(&log).unwrap_or_default()));
        server
    }

    fn request(&self, req: &Request) -> Reply {
        olo_protocol::Client::connect_to(&self.ipc)
            .unwrap()
            .answers_within(self.deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)))
            .request(req)
            .unwrap()
    }

    fn ask(&self, req: Request) {
        let reply = self.request(&req);
        assert!(matches!(reply, Reply::Ok), "{req:?} answered {reply:?}");
    }

    fn configure(&self, name: &str, config: OutputConfig) {
        self.ask(Request::ConfigureOutput { name: name.into(), config });
    }
}

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    scales: Option<WpFractionalScaleManagerV1>,
    configured: bool,
    /// The preferred scale last told, in 120ths.
    preferred: Option<u32>,
    synced: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(c: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => c.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                "wl_shm" => c.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => c.wm = Some(registry.bind(name, 1, qh, ())),
                "wp_fractional_scale_manager_v1" => c.scales = Some(registry.bind(name, 1, qh, ())),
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

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(c: &mut Self, xdg: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            c.configured = true;
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for Client {
    fn event(c: &mut Self, _: &wp_fractional_scale_v1::WpFractionalScaleV1, event: wp_fractional_scale_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            c.preferred = Some(scale);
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
delegate_noop!(Client: ignore WpFractionalScaleManagerV1);

/// Wait for what `done` says, with a hang guard.
fn pump_until(deadline: Instant, queue: &mut EventQueue<Client>, client: &mut Client, what: &str, done: impl Fn(&Client) -> bool) {
    loop {
        queue.flush().expect("flush Wayland requests");
        queue.dispatch_pending(client).expect("dispatch Wayland events");
        if done(client) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "hit the Wayland hang guard waiting for {what} (preferred scale told: {:?})", client.preferred);
        if let Some(guard) = queue.prepare_read() {
            let mut fd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: fd describes one descriptor held open by the guard.
            let n = unsafe { libc::poll(&mut fd, 1, remaining.as_millis().max(1) as i32) };
            if n > 0 {
                guard.read().expect("read Wayland events");
            }
        }
    }
}

/// Two screens, the second at 2×: a window moved to the second is told
/// 2×; the second switched off, the window is on the first, which takes
/// over as its primary display and tells it 1×.
#[test]
fn a_window_off_a_display_switched_off_follows_the_one_drawing_it() {
    let server = Server::start("1280x800,1280x800");
    // (Headless screens start at 2×.)
    server.configure("HEADLESS-1", OutputConfig { scale: Some(1.0), ..Default::default() });
    server.configure("HEADLESS-2", OutputConfig { scale: Some(2.0), ..Default::default() });
    let conn = Connection::from_socket(UnixStream::connect(&server.wayland).expect("connect")).expect("wayland connection");
    let mut queue = conn.new_event_queue::<Client>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = Client::default();
    let _sync = conn.display().sync(&qh, ());
    pump_until(server.deadline, &mut queue, &mut client, "the registry", |c| c.synced == 1);
    assert!(client.scales.is_some(), "app_server offers fractional scales");

    let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());
    let _scale = client.scales.as_ref().unwrap().get_fractional_scale(&surface, &qh, ());
    let xdg = client.wm.as_ref().unwrap().get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_app_id("olo.test.primary".into());
    surface.commit();
    pump_until(server.deadline, &mut queue, &mut client, "the first configure", |c| c.configured);
    // A window's picture, drawn again whenever a display has drawn it:
    // what keeps the displays drawing it.
    let (w, h) = (600, 400);
    let file = tempfile::tempfile().unwrap();
    file.set_len((w * h * 4) as u64).unwrap();
    let pool = client.shm.as_ref().unwrap().create_pool(file.as_fd(), w * h * 4, &qh, ());
    let draw = |surface: &wl_surface::WlSurface| {
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        buffer.destroy();
    };
    draw(&surface);

    let Reply::Windows { windows } = server.request(&Request::ListWindows) else { panic!("no windows") };
    let id = windows.iter().find(|w| w.app_id == "olo.test.primary").expect("the window").id;
    server.ask(Request::MoveToWorkspace { id, index: 0, output: Some("HEADLESS-2".into()) });
    let drawn = |client: &mut Client, queue: &mut EventQueue<Client>, want: u32, what: &str| {
        let deadline = server.deadline;
        loop {
            draw(&surface);
            let before = client.synced;
            let _sync = conn.display().sync(&queue.handle(), ());
            pump_until(deadline, queue, client, what, |c| c.synced > before || c.preferred == Some(want));
            if client.preferred == Some(want) {
                return;
            }
        }
    };
    drawn(&mut client, &mut queue, 240, "2× on the second display");

    server.configure("HEADLESS-2", OutputConfig { enabled: Some(false), mirror: Some(String::new()), ..Default::default() });
    drawn(&mut client, &mut queue, 120, "1× from the display drawing it, the second switched off");
}
