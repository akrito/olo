//! Live reproduction of the Mutter popup dismissal bug (`xdg_popup.grab` serial).
//!
//! Against a private headless Mutter instance driven via `org.gnome.Mutter.RemoteDesktop`:
//! 1. Opens a fullscreen `olo_interface` window with a clickable area whose
//!    `on_click` opens a `WindowKind::Popup` (just as `MenuField` does in `olo-installer`).
//! 2. Injects a real pointer click (button press + release) through Mutter's
//!    RemoteDesktop D-Bus interface.
//! 3. Asserts the popup stays open (Mutter does NOT immediately dismiss it with
//!    `xdg_popup.popup_done`).
//! 4. Repeats via keyboard (Space key press) after closing the first popup,
//!    asserting keyboard-triggered popups also stay open under Mutter.

use std::{
    cell::Cell,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use olo_interface::{Bounds, Corner, Cx, Element, InteractiveElement as _, LocalWindow, Point, Styled as _, View, WindowHandle, WindowKind, WindowSpec, div, point, px, rgb, size};

struct PopupView {
    closed: Arc<AtomicBool>,
}

impl Drop for PopupView {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

impl View for PopupView {
    type Message = ();

    fn body(&mut self, _cx: &mut Cx<Self>) -> Element {
        div().size_full().bg(rgb(0xeeeeee))
    }
}

struct HostView {
    rendered: Arc<AtomicBool>,
    opened_count: Arc<AtomicUsize>,
    popup_closed: Arc<AtomicBool>,
    popup: Rc<Cell<Option<LocalWindow<PopupView>>>>,
}

impl View for HostView {
    type Message = ();

    fn body(&mut self, _cx: &mut Cx<Self>) -> Element {
        self.rendered.store(true, Ordering::SeqCst);
        let opened = self.opened_count.clone();
        let closed = self.popup_closed.clone();
        let popup_slot = self.popup.clone();
        div()
            .id("trigger")
            .size_full()
            .tab_stop()
            .bg(rgb(0x336698))
            .on_click(move |_ev, cx| {
                closed.store(false, Ordering::SeqCst);
                let owner = cx.window_id();
                let anchor = Bounds { origin: point(px(100.0), px(100.0)), size: size(px(200.0), px(28.0)) };
                let spec = WindowSpec {
                    kind: WindowKind::Popup { parent: owner, anchor, corner: Corner::TopLeft, offset: Point::default() },
                    ..WindowSpec::new("Test Popup", 200.0, 40.0)
                };
                let popup_closed = closed.clone();
                if let Some(handle) = cx.open_window_here(spec, move |_| PopupView { closed: popup_closed }) {
                    popup_slot.set(Some(handle));
                    opened.fetch_add(1, Ordering::SeqCst);
                }
            })
    }
}

struct MutterDriver {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    dir: PathBuf,
}

impl MutterDriver {
    fn start() -> (Self, PathBuf, String) {
        let dir = PathBuf::from(format!("/tmp/olo-mutter-popup-repro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let display = "mutter-popup-0".to_owned();
        let script = r#"
import os, subprocess, sys, time, signal
import gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

runtime_dir = sys.argv[1]
display = sys.argv[2]
socket_path = os.path.join(runtime_dir, display)
log_f = open(os.path.join(runtime_dir, "mutter.log"), "wb")
mutter = subprocess.Popen(
    ["mutter", "--headless", "--no-x11", "--virtual-monitor", "1920x1080", "--wayland-display", display],
    env={**os.environ, "XDG_RUNTIME_DIR": runtime_dir},
    stdout=subprocess.DEVNULL,
    stderr=log_f,
)
try:
    deadline = time.monotonic() + 10.0
    while not os.path.exists(socket_path):
        assert time.monotonic() < deadline, "mutter socket never appeared"
        time.sleep(0.05)

    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    (session_path,) = bus.call_sync(
        "org.gnome.Mutter.RemoteDesktop",
        "/org/gnome/Mutter/RemoteDesktop",
        "org.gnome.Mutter.RemoteDesktop",
        "CreateSession",
        None, None, Gio.DBusCallFlags.NONE, -1, None,
    ).unpack()
    bus.call_sync(
        "org.gnome.Mutter.RemoteDesktop",
        session_path,
        "org.gnome.Mutter.RemoteDesktop.Session",
        "Start",
        None, None, Gio.DBusCallFlags.NONE, -1, None,
    )
    print("READY", flush=True)
    for line in sys.stdin:
        cmd = line.strip()
        if cmd == "move":
            bus.call_sync(
                "org.gnome.Mutter.RemoteDesktop", session_path,
                "org.gnome.Mutter.RemoteDesktop.Session", "NotifyPointerMotionRelative",
                GLib.Variant("(dd)", (100.0, 100.0)), None, Gio.DBusCallFlags.NONE, -1, None,
            )
            print("OK", flush=True)
        elif cmd == "click":
            bus.call_sync(
                "org.gnome.Mutter.RemoteDesktop", session_path,
                "org.gnome.Mutter.RemoteDesktop.Session", "NotifyPointerButton",
                GLib.Variant("(ib)", (0x110, True)), None, Gio.DBusCallFlags.NONE, -1, None,
            )
            time.sleep(0.05)
            bus.call_sync(
                "org.gnome.Mutter.RemoteDesktop", session_path,
                "org.gnome.Mutter.RemoteDesktop.Session", "NotifyPointerButton",
                GLib.Variant("(ib)", (0x110, False)), None, Gio.DBusCallFlags.NONE, -1, None,
            )
            print("OK", flush=True)
        elif cmd == "tab":
            bus.call_sync(
                "org.gnome.Mutter.RemoteDesktop", session_path,
                "org.gnome.Mutter.RemoteDesktop.Session", "NotifyKeyboardKeysym",
                GLib.Variant("(ub)", (0xff09, True)), None, Gio.DBusCallFlags.NONE, -1, None,
            )
            time.sleep(0.05)
            bus.call_sync(
                "org.gnome.Mutter.RemoteDesktop", session_path,
                "org.gnome.Mutter.RemoteDesktop.Session", "NotifyKeyboardKeysym",
                GLib.Variant("(ub)", (0xff09, False)), None, Gio.DBusCallFlags.NONE, -1, None,
            )
            print("OK", flush=True)
        elif cmd == "space":
            bus.call_sync(
                "org.gnome.Mutter.RemoteDesktop", session_path,
                "org.gnome.Mutter.RemoteDesktop.Session", "NotifyKeyboardKeysym",
                GLib.Variant("(ub)", (0x0020, True)), None, Gio.DBusCallFlags.NONE, -1, None,
            )
            time.sleep(0.05)
            bus.call_sync(
                "org.gnome.Mutter.RemoteDesktop", session_path,
                "org.gnome.Mutter.RemoteDesktop.Session", "NotifyKeyboardKeysym",
                GLib.Variant("(ub)", (0x0020, False)), None, Gio.DBusCallFlags.NONE, -1, None,
            )
            print("OK", flush=True)
        elif cmd == "escape":
            bus.call_sync(
                "org.gnome.Mutter.RemoteDesktop", session_path,
                "org.gnome.Mutter.RemoteDesktop.Session", "NotifyKeyboardKeysym",
                GLib.Variant("(ub)", (0xff1b, True)), None, Gio.DBusCallFlags.NONE, -1, None,
            )
            time.sleep(0.05)
            bus.call_sync(
                "org.gnome.Mutter.RemoteDesktop", session_path,
                "org.gnome.Mutter.RemoteDesktop.Session", "NotifyKeyboardKeysym",
                GLib.Variant("(ub)", (0xff1b, False)), None, Gio.DBusCallFlags.NONE, -1, None,
            )
            print("OK", flush=True)
        elif cmd == "quit":
            break
finally:
    mutter.terminate()
    try:
        mutter.wait(timeout=2)
    except subprocess.TimeoutExpired:
        mutter.kill()
        mutter.wait()
"#;
        let mut child = Command::new("dbus-run-session")
            .args(["--", "python3", "-c", script, dir.to_str().unwrap(), &display])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn dbus-run-session + mutter + python3");
        let stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut ready = String::new();
        stdout.read_line(&mut ready).expect("read READY");
        assert_eq!(ready.trim(), "READY", "driver failed to start mutter");
        (Self { child, stdin, stdout, dir: dir.clone() }, dir, display)
    }

    fn cmd(&mut self, c: &str) {
        writeln!(self.stdin, "{c}").unwrap();
        self.stdin.flush().unwrap();
        let mut reply = String::new();
        self.stdout.read_line(&mut reply).unwrap();
        assert_eq!(reply.trim(), "OK", "driver command `{c}` failed");
    }
}

impl Drop for MutterDriver {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "quit");
        let _ = self.stdin.flush();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
#[ignore = "live: headless mutter + RemoteDesktop input"]
fn click_opened_popup_stays_open_under_mutter() {
    let (mut driver, runtime_dir, display) = MutterDriver::start();

    // SAFETY: single-threaded before starting the display thread.
    unsafe {
        std::env::set_var("XDG_RUNTIME_DIR", &runtime_dir);
        std::env::set_var("WAYLAND_DISPLAY", &display);
        std::env::remove_var("OLO_HEADLESS");
    }

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        olo_interface::run("olo.mutter-popup-repro", |_| {
            olo_interface::stay_resident();
            let _ = tx.send(());
        });
    });
    rx.recv_timeout(Duration::from_secs(10)).expect("app started");

    let rendered = Arc::new(AtomicBool::new(false));
    let opened_count = Arc::new(AtomicUsize::new(0));
    let popup_closed = Arc::new(AtomicBool::new(false));
    let rendered_c = rendered.clone();
    let opened_c = opened_count.clone();
    let closed_c = popup_closed.clone();

    let window: WindowHandle<HostView> = olo_interface::open_window(
        WindowSpec { fullscreen: true, ..WindowSpec::new("Popup Grab Repro", 1024.0, 768.0) },
        move |_| HostView { rendered: rendered_c, opened_count: opened_c, popup_closed: closed_c, popup: Rc::new(Cell::new(None)) },
    );

    // Wait for initial fullscreen configure and first frame to be committed to Mutter.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !rendered.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));

    // Phase 1: pointer click (press + release) opens a popup in `on_click`.
    // First motion wakes Mutter's virtual pointer (advertising wl_seat pointer
    // capability so the client binds wl_pointer); second motion enters the window.
    driver.cmd("move");
    std::thread::sleep(Duration::from_millis(150));
    driver.cmd("move");
    std::thread::sleep(Duration::from_millis(150));
    driver.cmd("click");

    let deadline = Instant::now() + Duration::from_secs(3);
    while opened_count.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(opened_count.load(Ordering::SeqCst), 1, "click should have opened the popup");

    // Wait for Mutter to process xdg_popup.grab and either configure or dismiss it.
    std::thread::sleep(Duration::from_millis(400));
    let dismissed_after_click = popup_closed.load(Ordering::SeqCst);

    // Close the first popup cleanly before testing keyboard opening.
    window.update(|v, cx| {
        if let Some(p) = v.popup.take() {
            p.update(cx, |_, cx| cx.close_window());
        }
    });
    std::thread::sleep(Duration::from_millis(200));

    // Phase 2: keyboard press (Tab to wake keyboard & focus trigger, then Space)
    // opens a popup using the keyboard press serial.
    driver.cmd("tab");
    std::thread::sleep(Duration::from_millis(150));
    driver.cmd("tab");
    std::thread::sleep(Duration::from_millis(150));
    driver.cmd("space");

    let deadline = Instant::now() + Duration::from_secs(3);
    while opened_count.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let opened_by_space = opened_count.load(Ordering::SeqCst) >= 2;
    std::thread::sleep(Duration::from_millis(400));
    let dismissed_after_space = popup_closed.load(Ordering::SeqCst);

    // Clean up popup before closing parent toplevel.
    window.update(|v, cx| {
        if let Some(p) = v.popup.take() {
            p.update(cx, |_, cx| cx.close_window());
        }
    });
    std::thread::sleep(Duration::from_millis(150));
    window.close();
    std::thread::sleep(Duration::from_millis(200));

    assert!(
        !dismissed_after_click,
        "Mutter immediately dismissed the click-opened popup (`xdg_popup.popup_done`) because `xdg_popup.grab` received an invalid/release serial"
    );
    assert!(opened_by_space, "Space key should have opened the popup");
    assert!(
        !dismissed_after_space,
        "Mutter immediately dismissed the Space-opened popup (`xdg_popup.popup_done`) because `xdg_popup.grab` did not receive the keyboard press serial"
    );
}
