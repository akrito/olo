//! Two programs' windows, watched with `olo_surface_sight_v1` on a
//! headless app_server, are told apart even with the same surface id.
//! Each program is a process of its own: this test's binary run again as
//! a small Wayland client (`sight_client`), which takes commands on its
//! standard input and prints each event its watches hear on a line.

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
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use olo_protocol::{Frame, Reply, Request, WindowId};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

#[allow(non_upper_case_globals, non_camel_case_types, unused_imports, dead_code, missing_docs, clippy::all)]
mod wire {
    use wayland_client::{self, protocol::*};
    pub mod __interfaces {
        use wayland_client::{backend as wayland_backend, protocol::__interfaces::*};
        wayland_scanner::generate_interfaces!("../interface/protocols/olo-surface-sight-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("../interface/protocols/olo-surface-sight-v1.xml");
}

use wire::{
    olo_surface_sight_manager_v1::OloSurfaceSightManagerV1 as Manager,
    olo_surface_sight_v1::{self as sight, OloSurfaceSightV1 as Sight},
};

const HANG_GUARD: Duration = Duration::from_secs(75);
/// The client's Wayland socket and its window's app id, when this binary
/// runs as one.
const CLIENT_SOCKET: &str = "OLO_SIGHT_TEST_SOCKET";
const CLIENT_APP: &str = "OLO_SIGHT_TEST_APP";
/// The display's scale, which the client draws at.
const CLIENT_SCALE: &str = "OLO_SIGHT_TEST_SCALE";
/// Each window's size, in points.
const SIZE: (i32, i32) = (160, 120);

struct Server {
    deadline: Instant,
    child: Child,
    log_writer: Option<JoinHandle<()>>,
    log: PathBuf,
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
        let dir = test_dir::new("sight.");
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
        // first display name.
        let server = Server { deadline, child, log_writer: Some(log_writer), log, dir, wayland: runtime.join("wayland-1"), ipc: runtime.join("olo-wayland-1.sock") };
        if listening.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_err() {
            panic!("hit the hang guard waiting for app_server's IPC listener:\n{}", server.log());
        }
        server
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn request(&self, req: &Request) -> Reply {
        let mut client = olo_protocol::Client::connect_to(&self.ipc).unwrap().answers_within(self.deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
        client.request(req).unwrap()
    }

    fn ask(&self, req: Request) {
        let reply = self.request(&req);
        assert!(matches!(reply, Reply::Ok), "{req:?} answered {reply:?}");
    }

    fn scale(&self) -> i32 {
        let Reply::Outputs { outputs } = self.request(&Request::Outputs) else { panic!("no outputs") };
        let scale = outputs.first().expect("a display").scale;
        assert_eq!(scale.fract(), 0.0, "the test draws at a whole scale");
        scale as i32
    }

    fn id(&self, app_id: &str) -> WindowId {
        let Reply::Windows { windows } = self.request(&Request::ListWindows) else { panic!("no windows") };
        windows.into_iter().find(|w| w.app_id == app_id).unwrap_or_else(|| panic!("no window {app_id}")).id
    }
}

/// A client process, as the test drives it.
struct Program {
    name: &'static str,
    deadline: Instant,
    child: Child,
    commands: ChildStdin,
    lines: mpsc::Receiver<String>,
    /// Lines read but not yet looked for.
    unread: Vec<String>,
    surface: u32,
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Program {
    fn start(server: &Server, name: &'static str) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "sight_client", "--ignored", "--nocapture", "--test-threads=1"])
            .env_clear()
            .env(CLIENT_SOCKET, &server.wayland)
            .env(CLIENT_APP, format!("olo.test.sight.{name}"))
            .env(CLIENT_SCALE, server.scale().to_string())
            // (Its buffers' file on disk, not in memory.)
            .env("TMPDIR", server.dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the test's client");
        let commands = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let mut program = Program { name, deadline: server.deadline, child, commands, lines, unread: Vec::new(), surface: 0 };
        let surface = program.wait(|l| l.strip_prefix("surface ").map(str::to_owned), "its window");
        program.surface = surface.parse().unwrap();
        program
    }

    /// The first line `find` takes, read or still to come; the lines
    /// before it are kept for later.
    fn wait<T>(&mut self, find: impl Fn(&str) -> Option<T>, what: &str) -> T {
        loop {
            if let Some(i) = self.unread.iter().position(|l| find(l).is_some()) {
                let line = self.unread.remove(i);
                return find(&line).unwrap();
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => self.unread.push(line),
                Err(_) => panic!("hit the hang guard waiting for program {} to hear {what}; it heard {:?}", self.name, self.unread),
            }
        }
    }

    /// Run `command`; what was heard until it was done stays unread.
    fn run(&mut self, command: &str) {
        writeln!(self.commands, "{command}").unwrap();
        let done = format!("done {command}");
        self.wait(|l| (l == done).then_some(()), &done);
    }

    /// Whether a line its watches heard starts with `start` (all of them
    /// in by the last command's round trip).
    fn heard(&self, start: &str) -> bool {
        self.unread.iter().any(|l| l.starts_with(start))
    }
}

#[test]
fn two_programs_windows_with_the_same_surface_id_are_watched_apart() {
    let server = Server::start();
    let mut amber = Program::start(&server, "amber");
    let mut blue = Program::start(&server, "blue");
    assert_eq!(amber.surface, blue.surface, "both programs' windows have the same surface id");
    let (amber_id, blue_id) = (server.id("olo.test.sight.amber"), server.id("olo.test.sight.blue"));
    // (In points, to fit the display, 1280 × 800 pixels, at up to 2×:
    // 640 × 400.)
    let place = |id, x| server.ask(Request::Place { id, frame: Frame { x, y: 60, width: 200, height: 170 } });
    place(amber_id, 20);
    place(blue_id, 340);

    // Each sees its own window shown.
    for p in [&mut amber, &mut blue] {
        p.run("watch");
        p.run("mark 0");
        p.run("draw");
        p.wait(|l| l.starts_with("sight 0 shown ").then_some(()), "its window shown");
    }

    // Blue's window over Amber's: only Amber's watch loses it, and Blue's
    // window is still seen.
    place(blue_id, 60);
    server.ask(Request::Activate { id: blue_id });
    amber.wait(|l| (l == "sight 0 lost Covered").then_some(()), "its window covered");
    blue.run("check 0 7");
    assert!(!blue.heard("sight 0 lost"), "Blue's watch heard Amber's window covered: {:?}", blue.unread);
    blue.wait(|l| (l == "sight 0 checked 7 1 NoWindow").then_some(()), "its window seen");

    // Amber holds four, and its fifth is too many; Blue still gets one,
    // which works.
    for n in 1..4 {
        amber.run("watch");
        assert!(!amber.heard(&format!("sight {n} ended")), "Amber's watch {n} ended: {:?}", amber.unread);
    }
    amber.run("watch");
    amber.wait(|l| (l == "sight 4 ended TooMany").then_some(()), "its fifth watch refused");
    blue.run("watch");
    blue.run("mark 1");
    blue.run("draw");
    blue.wait(|l| l.starts_with("sight 1 shown ").then_some(()), "its second watch's window shown");
    assert!(!blue.heard("sight 1 ended"), "Blue's watch ended: {:?}", blue.unread);
}

// ---- the client process ----------------------------------------------

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    shell: Option<xdg_wm_base::XdgWmBase>,
    sights: Option<Manager>,
    configured: bool,
    synced: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(c: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => c.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                "wl_shm" => c.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => c.shell = Some(registry.bind(name, 1, qh, ())),
                "olo_surface_sight_manager_v1" => c.sights = Some(registry.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Client {
    fn event(_: &mut Self, shell: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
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

impl Dispatch<wl_callback::WlCallback, ()> for Client {
    fn event(c: &mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        c.synced += 1;
    }
}

/// Each event printed as `sight N EVENT ARGS…`, reasons by name.
impl Dispatch<Sight, usize> for Client {
    fn event(_: &mut Self, _: &Sight, event: sight::Event, n: &usize, _: &Connection, _: &QueueHandle<Self>) {
        fn name<T: std::fmt::Debug>(v: WEnum<T>) -> String {
            match v {
                WEnum::Value(v) => format!("{v:?}"),
                WEnum::Unknown(u) => format!("unknown {u}"),
            }
        }
        let said = match event {
            sight::Event::Shown { tv_sec_hi, tv_sec_lo, tv_nsec, local } => format!("shown {} {tv_nsec} {local}", (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo)),
            sight::Event::Hidden { why } => format!("hidden {}", name(why)),
            sight::Event::Lost { why } => format!("lost {}", name(why)),
            sight::Event::Checked { serial, seen, why } => format!("checked {serial} {seen} {}", name(why)),
            sight::Event::Ended { why } => format!("ended {}", name(why)),
        };
        println!("sight {n} {said}");
    }
}

delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(Client: ignore Manager);

/// Wait for an event on `fd` (or the hang guard, which ends the client).
fn wait_for(fds: &mut [libc::pollfd]) {
    // SAFETY: each descriptor stays open for the whole wait.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, HANG_GUARD.as_millis() as i32) };
    if n == 0 {
        eprintln!("the sight test's client hit its hang guard");
        std::process::exit(1);
    }
}

fn pump(queue: &mut EventQueue<Client>, client: &mut Client, done: impl Fn(&Client) -> bool) {
    loop {
        queue.flush().unwrap();
        queue.dispatch_pending(client).unwrap();
        if done(client) {
            return;
        }
        if let Some(guard) = queue.prepare_read() {
            let mut fd = [libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 }];
            wait_for(&mut fd);
            guard.read().unwrap();
        }
    }
}

fn roundtrip(connection: &Connection, queue: &mut EventQueue<Client>, client: &mut Client) {
    let before = client.synced;
    let _callback = connection.display().sync(&queue.handle(), ());
    pump(queue, client, |c| c.synced > before);
}

/// The program `two_programs_…` starts twice: one window, its watches.
/// (Run only by that test, with the environment it gives.)
#[test]
#[ignore = "the client process of two_programs_windows_with_the_same_surface_id_are_watched_apart"]
fn sight_client() {
    let (Some(socket), Some(app_id), Some(scale)) = (std::env::var_os(CLIENT_SOCKET), std::env::var(CLIENT_APP).ok(), std::env::var(CLIENT_SCALE).ok()) else { return };
    let scale: i32 = scale.parse().unwrap();
    // (The test harness has begun a line naming this test: the client's
    // own lines start on the next.)
    println!();
    let connection = Connection::from_socket(UnixStream::connect(socket).unwrap()).unwrap();
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    let mut client = Client::default();
    let _registry = connection.display().get_registry(&qh, ());
    roundtrip(&connection, &mut queue, &mut client);
    let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());
    let xdg = client.shell.as_ref().unwrap().get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_app_id(app_id);
    surface.set_buffer_scale(scale);
    surface.commit();
    pump(&mut queue, &mut client, |c| c.configured);
    let file = tempfile::tempfile().unwrap();
    let (w, h) = (SIZE.0 * scale, SIZE.1 * scale);
    file.set_len((w * h * 4) as u64).unwrap();
    let pool = client.shm.as_ref().unwrap().create_pool(file.as_fd(), w * h * 4, &qh, ());
    let mut buffers = Vec::new();
    let mut draw = |queue: &EventQueue<Client>| {
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &queue.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        buffers.push(buffer);
    };
    draw(&queue);
    roundtrip(&connection, &mut queue, &mut client);
    println!("surface {}", surface.id().protocol_id());

    let mut watches: Vec<Sight> = Vec::new();
    let mut commands = BufReader::new(std::io::stdin());
    loop {
        queue.flush().unwrap();
        queue.dispatch_pending(&mut client).unwrap();
        let Some(guard) = queue.prepare_read() else { continue };
        let mut fds = [libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 }];
        // (A command already read waits in the reader's buffer.)
        if !commands.buffer().contains(&b'\n') {
            wait_for(&mut fds);
        }
        if fds[0].revents != 0 {
            guard.read().unwrap();
        } else {
            drop(guard);
        }
        if fds[1].revents == 0 && !commands.buffer().contains(&b'\n') {
            continue;
        }
        let mut line = String::new();
        if commands.read_line(&mut line).unwrap() == 0 {
            return;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        match words[..] {
            ["watch"] => watches.push(client.sights.as_ref().unwrap().get_sight(&surface, &qh, watches.len())),
            ["mark", n] => watches[n.parse::<usize>().unwrap()].mark(),
            ["check", n, serial] => watches[n.parse::<usize>().unwrap()].check(serial.parse().unwrap()),
            ["draw"] => draw(&queue),
            _ => panic!("the sight test's client was told {line:?}"),
        }
        roundtrip(&connection, &mut queue, &mut client);
        println!("done {}", line.trim());
    }
}
