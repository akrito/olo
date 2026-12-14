//! Live reproduction of the fullscreen Wayland / NVIDIA freeze (`VK_ERROR_OUT_OF_DATE_KHR`).
//!
//! Against a private headless Mutter 51.2 instance (using a transparent Unix
//! socket relay in front of Mutter's Wayland socket):
//! 1. Opens a fullscreen `olo_interface` window (exactly as `olo-installer` does)
//!    and verifies that frames are drawn and committed normally.
//! 2. Injects a `zwp_linux_dmabuf_feedback_v1` scanout tranche update
//!    (`tranche_flags = SCANOUT`, `tranche_done`, `done`) on the live swapchain's
//!    surface feedback object — the same Wayland event Mutter sends on a physical
//!    KMS monitor when a fullscreen window enters/leaves direct scanout, with no
//!    window size change.
//! 3. Triggers subsequent UI redraws and asserts that the renderer recovers
//!    (reconfigures the swapchain and presents the new frames) instead of getting
//!    permanently stuck in `Acquire failed because the surface is out of date`.

use std::{
    collections::VecDeque,
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use olo_interface::{Cx, Element, ParentElement as _, Styled as _, View, WindowHandle, WindowSpec, div, px, rgb};

struct Counter {
    step: u32,
}

impl View for Counter {
    type Message = ();

    fn body(&mut self, _cx: &mut Cx<Self>) -> Element {
        let color = if self.step % 2 == 0 { 0x336698 } else { 0x986633 };
        div().size_full().bg(rgb(0x336698)).child(div().w(px(120.0)).h(px(40.0)).bg(rgb(color)))
    }
}

/// Counts `log::warn!` messages containing "Acquire failed because the surface is out of date".
struct WarnCounter;
static OUT_OF_DATE_WARNS: AtomicUsize = AtomicUsize::new(0);

impl log::Log for WarnCounter {
    fn enabled(&self, meta: &log::Metadata) -> bool {
        meta.level() <= log::Level::Info
    }
    fn log(&self, record: &log::Record) {
        let msg = record.args().to_string();
        if record.level() <= log::Level::Warn && msg.contains("Acquire failed because the surface is out of date") {
            OUT_OF_DATE_WARNS.fetch_add(1, Ordering::SeqCst);
        }
        eprintln!("[{}] {}: {}", record.level(), record.target(), msg);
    }
    fn flush(&self) {}
}

struct MutterGuard {
    child: Child,
    dir: PathBuf,
}

impl Drop for MutterGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn start_headless_mutter() -> (MutterGuard, PathBuf, PathBuf) {
    let dir = PathBuf::from(format!("/tmp/olo-mutter-repro-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let real_display = "mutter-real-0";
    let log = std::fs::File::create(dir.join("mutter.log")).unwrap();
    let child = Command::new("dbus-run-session")
        .args(["--", "mutter", "--headless", "--no-x11", "--virtual-monitor", "1920x1080", "--wayland-display", real_display])
        .env("XDG_RUNTIME_DIR", &dir)
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .spawn()
        .expect("spawn headless mutter");
    let real_socket = dir.join(real_display);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !real_socket.exists() {
        assert!(Instant::now() < deadline, "mutter socket never appeared");
        std::thread::sleep(Duration::from_millis(50));
    }
    let guard = MutterGuard { child, dir: dir.clone() };
    (guard, dir, real_socket)
}

/// Raw `recvmsg` passing both bytes and `SCM_RIGHTS` file descriptors.
fn recv_with_fds(fd: RawFd, buf: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    let mut cmsg_buf = [0u8; 1024];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast();
    msg.msg_controllen = cmsg_buf.len();
    let n = unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut fds = Vec::new();
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data_len = (*cmsg).cmsg_len - libc::CMSG_LEN(0) as usize;
                let count = data_len / std::mem::size_of::<RawFd>();
                let ptr = libc::CMSG_DATA(cmsg) as *const RawFd;
                for i in 0..count {
                    fds.push(OwnedFd::from_raw_fd(ptr.add(i).read_unaligned()));
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    Ok((n as usize, fds))
}

/// Raw `sendmsg` forwarding bytes and optional `SCM_RIGHTS` file descriptors.
fn send_with_fds(fd: RawFd, mut data: &[u8], fds: &[OwnedFd]) -> io::Result<()> {
    let raw_fds: Vec<RawFd> = fds.iter().map(|f| f.as_raw_fd()).collect();
    let mut sent_fds = raw_fds.is_empty();
    while !data.is_empty() {
        let mut iov = libc::iovec { iov_base: data.as_ptr() as *mut _, iov_len: data.len() };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        let mut cmsg_buf = vec![0u8; unsafe { libc::CMSG_SPACE((raw_fds.len() * std::mem::size_of::<RawFd>()) as u32) } as usize];
        if !sent_fds {
            msg.msg_control = cmsg_buf.as_mut_ptr().cast();
            msg.msg_controllen = cmsg_buf.len();
            unsafe {
                let cmsg = libc::CMSG_FIRSTHDR(&msg);
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN((raw_fds.len() * std::mem::size_of::<RawFd>()) as u32) as usize;
                std::ptr::copy_nonoverlapping(raw_fds.as_ptr().cast::<u8>(), libc::CMSG_DATA(cmsg), raw_fds.len() * std::mem::size_of::<RawFd>());
            }
        }
        let n = unsafe { libc::sendmsg(fd, &msg, libc::MSG_NOSIGNAL) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        sent_fds = true;
        data = &data[n as usize..];
    }
    Ok(())
}

/// Captured live `zwp_linux_dmabuf_feedback_v1` messages for the swapchain's surface.
#[derive(Clone)]
struct CapturedFeedback {
    client_fd: RawFd,
    object_id: u32,
    tranche_target_device: Vec<u8>,
    tranche_formats: Vec<u8>,
}

struct ProxyState {
    /// Most recent feedback sequence seen from Mutter (the swapchain keeps the last one alive).
    latest_feedback: Mutex<Option<CapturedFeedback>>,
    /// Queued bytes to inject into a client socket on the server->client thread.
    inject: Mutex<VecDeque<(RawFd, Vec<u8>)>>,
    /// Total client->server messages observed after `counting` is enabled (buffer attaches/commits).
    client_to_server_bytes: AtomicUsize,
    stop: AtomicBool,
}

impl ProxyState {
    fn inject_scanout_feedback(&self) -> bool {
        let Some(fb) = self.latest_feedback.lock().unwrap().clone() else {
            return false;
        };
        // Build a valid zwp_linux_dmabuf_feedback_v1 update with a scanout tranche
        // whose format/modifier subset excludes the swapchain's current modifier
        // (matching what Mutter sends when a fullscreen window enters direct scanout
        // on a physical KMS plane with stricter scanout modifier support).
        let mut payload = Vec::new();
        payload.extend_from_slice(&fb.tranche_target_device);
        // Event 6: tranche_flags(flags: uint = 1 [SCANOUT])
        payload.extend_from_slice(&fb.object_id.to_ne_bytes());
        payload.extend_from_slice(&((12u32 << 16) | 6u32).to_ne_bytes());
        payload.extend_from_slice(&1u32.to_ne_bytes());
        // Event 5: tranche_formats(array) — only 1 index (2 bytes, padded to 4 -> 16-byte msg)
        // using the last format index in the original tranche (linear/fallback), not the tiled one.
        let orig_len = u32::from_ne_bytes(fb.tranche_formats[8..12].try_into().unwrap()) as usize;
        let last_idx = if orig_len >= 4 { &fb.tranche_formats[12 + orig_len - 4..12 + orig_len - 2] } else { &[0u8, 0u8] };
        payload.extend_from_slice(&fb.object_id.to_ne_bytes());
        payload.extend_from_slice(&((16u32 << 16) | 5u32).to_ne_bytes());
        payload.extend_from_slice(&2u32.to_ne_bytes());
        payload.extend_from_slice(last_idx);
        payload.extend_from_slice(&[0u8, 0u8]);
        // Event 3: tranche_done()
        payload.extend_from_slice(&fb.object_id.to_ne_bytes());
        payload.extend_from_slice(&((8u32 << 16) | 3u32).to_ne_bytes());
        // Event 0: done()
        payload.extend_from_slice(&fb.object_id.to_ne_bytes());
        payload.extend_from_slice(&((8u32 << 16) | 0u32).to_ne_bytes());
        self.inject.lock().unwrap().push_back((fb.client_fd, payload));
        true
    }
}

/// Scans Wayland server->client messages for the `zwp_linux_dmabuf_feedback_v1` tranche sequence:
/// opcode 4 (`tranche_target_device`), opcode 6 (`tranche_flags`), opcode 5 (`tranche_formats`),
/// opcode 3 (`tranche_done`), opcode 0 (`done`) on the same object id.
struct FeedbackSniffer {
    pending: Vec<u8>,
    cur_id: u32,
    target_device: Option<Vec<u8>>,
    saw_flags: bool,
    formats: Option<Vec<u8>>,
    saw_tranche_done: bool,
}

impl FeedbackSniffer {
    fn new() -> Self {
        Self { pending: Vec::new(), cur_id: 0, target_device: None, saw_flags: false, formats: None, saw_tranche_done: false }
    }

    fn feed(&mut self, bytes: &[u8], client_fd: RawFd, state: &ProxyState) {
        self.pending.extend_from_slice(bytes);
        while self.pending.len() >= 8 {
            let obj_id = u32::from_ne_bytes(self.pending[0..4].try_into().unwrap());
            let word1 = u32::from_ne_bytes(self.pending[4..8].try_into().unwrap());
            let opcode = word1 & 0xffff;
            let size = (word1 >> 16) as usize;
            if size < 8 {
                self.pending.clear();
                break;
            }
            if self.pending.len() < size {
                break;
            }
            let msg = self.pending[..size].to_vec();
            self.pending.drain(..size);

            if opcode == 4 && size == 20 && u32::from_ne_bytes(msg[8..12].try_into().unwrap()) == 8 {
                // tranche_target_device(array[8])
                self.cur_id = obj_id;
                self.target_device = Some(msg);
                self.saw_flags = false;
                self.formats = None;
                self.saw_tranche_done = false;
            } else if obj_id == self.cur_id && opcode == 6 && size == 12 && self.target_device.is_some() {
                // tranche_flags(uint)
                self.saw_flags = true;
            } else if obj_id == self.cur_id && opcode == 5 && self.saw_flags {
                // tranche_formats(array)
                self.formats = Some(msg);
            } else if obj_id == self.cur_id && opcode == 3 && size == 8 && self.formats.is_some() {
                // tranche_done()
                self.saw_tranche_done = true;
            } else if obj_id == self.cur_id && opcode == 0 && size == 8 && self.saw_tranche_done {
                // done()
                if let (Some(td), Some(fmts)) = (self.target_device.take(), self.formats.take()) {
                    *state.latest_feedback.lock().unwrap() = Some(CapturedFeedback {
                        client_fd,
                        object_id: obj_id,
                        tranche_target_device: td,
                        tranche_formats: fmts,
                    });
                }
                self.saw_flags = false;
                self.saw_tranche_done = false;
            }
        }
    }
}

fn start_wayland_proxy(proxy_socket: PathBuf, real_socket: PathBuf) -> Arc<ProxyState> {
    let listener = UnixListener::bind(&proxy_socket).expect("bind proxy socket");
    listener.set_nonblocking(true).unwrap();
    let state = Arc::new(ProxyState {
        latest_feedback: Mutex::new(None),
        inject: Mutex::new(VecDeque::new()),
        client_to_server_bytes: AtomicUsize::new(0),
        stop: AtomicBool::new(false),
    });
    let st = state.clone();
    std::thread::spawn(move || {
        while !st.stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((client, _)) => {
                    let server = UnixStream::connect(&real_socket).expect("connect to real mutter");
                    let c_fd = client.as_raw_fd();
                    let s_fd = server.as_raw_fd();
                    let st_c2s = st.clone();
                    let st_s2c = st.clone();
                    let client2 = client.try_clone().unwrap();
                    let server2 = server.try_clone().unwrap();
                    // Client -> Server
                    std::thread::spawn(move || {
                        let _keep = (client2, server2);
                        let mut buf = [0u8; 65536];
                        while !st_c2s.stop.load(Ordering::Relaxed) {
                            match recv_with_fds(c_fd, &mut buf) {
                                Ok((0, _)) | Err(_) => break,
                                Ok((n, fds)) => {
                                    st_c2s.client_to_server_bytes.fetch_add(n, Ordering::SeqCst);
                                    if send_with_fds(s_fd, &buf[..n], &fds).is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    });
                    // Server -> Client (with feedback sniffer + injection)
                    std::thread::spawn(move || {
                        let _keep = (client, server);
                        let mut buf = [0u8; 65536];
                        let mut sniffer = FeedbackSniffer::new();
                        let mut pfd = libc::pollfd { fd: s_fd, events: libc::POLLIN, revents: 0 };
                        while !st_s2c.stop.load(Ordering::Relaxed) {
                            // Flush any injected events for this client connection.
                            {
                                let mut q = st_s2c.inject.lock().unwrap();
                                let mut i = 0;
                                while i < q.len() {
                                    if q[i].0 == c_fd {
                                        let (_, payload) = q.remove(i).unwrap();
                                        let _ = send_with_fds(c_fd, &payload, &[]);
                                    } else {
                                        i += 1;
                                    }
                                }
                            }
                            let r = unsafe { libc::poll(&mut pfd, 1, 10) };
                            if r > 0 && (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                                match recv_with_fds(s_fd, &mut buf) {
                                    Ok((0, _)) | Err(_) => break,
                                    Ok((n, fds)) => {
                                        sniffer.feed(&buf[..n], c_fd, &st_s2c);
                                        if send_with_fds(c_fd, &buf[..n], &fds).is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    state
}

#[test]
#[ignore = "live: headless mutter + NVIDIA Vulkan GPU"]
fn fullscreen_window_recovers_after_dmabuf_feedback_out_of_date() {
    let _ = log::set_logger(&WarnCounter);
    log::set_max_level(log::LevelFilter::Info);
    OUT_OF_DATE_WARNS.store(0, Ordering::SeqCst);

    let (_mutter, runtime_dir, real_socket) = start_headless_mutter();
    let proxy_display = "olo-proxy-0";
    let proxy = start_wayland_proxy(runtime_dir.join(proxy_display), real_socket);

    // SAFETY: single-threaded before starting the display thread.
    unsafe {
        std::env::set_var("XDG_RUNTIME_DIR", &runtime_dir);
        std::env::set_var("WAYLAND_DISPLAY", proxy_display);
        std::env::remove_var("OLO_HEADLESS");
    }

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        olo_interface::run("olo.mutter-repro", |_| {
            olo_interface::stay_resident();
            let _ = tx.send(());
        });
    });
    rx.recv_timeout(Duration::from_secs(10)).expect("app started");

    let window: WindowHandle<Counter> =
        olo_interface::open_window(WindowSpec { fullscreen: true, ..WindowSpec::new("Mutter Repro", 1024.0, 768.0) }, |_| Counter { step: 0 });

    // Wait for initial fullscreen configure and first frame.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(OUT_OF_DATE_WARNS.load(Ordering::SeqCst), 0, "no out-of-date before feedback update");

    // Inject the exact scanout tranche feedback update Mutter sends on a physical KMS display.
    assert!(proxy.inject_scanout_feedback(), "should have captured NVIDIA's live zwp_linux_dmabuf_feedback_v1 object");
    std::thread::sleep(Duration::from_millis(200));

    // Now drive several UI redraws (simulating clicking/interacting with the installer).
    // With the bug: every redraw hits VK_ERROR_OUT_OF_DATE_KHR forever, never presents,
    // and sends nothing further to the compositor.
    // Once fixed: at most the first acquire triggers a swapchain reconfigure, and all
    // subsequent frames acquire and present cleanly.
    let mut bytes_after_first = 0usize;
    for i in 1..=5u32 {
        window.update(move |v, cx| {
            v.step = i;
            cx.invalidate();
        });
        std::thread::sleep(Duration::from_millis(1200));
        if i == 1 {
            bytes_after_first = proxy.client_to_server_bytes.load(Ordering::SeqCst);
        }
    }

    let warns = OUT_OF_DATE_WARNS.load(Ordering::SeqCst);
    let bytes_after_all = proxy.client_to_server_bytes.load(Ordering::SeqCst);
    window.close();
    std::thread::sleep(Duration::from_millis(200));
    proxy.stop.store(true, Ordering::Relaxed);

    assert!(
        warns <= 1,
        "swapchain never recovered after zwp_linux_dmabuf_feedback_v1 update: logged `Acquire failed because the surface is out of date` {warns} times across 5 redraws"
    );
    assert!(
        bytes_after_all > bytes_after_first,
        "no Wayland commits were sent on subsequent redraws after recovery ({bytes_after_first} -> {bytes_after_all} bytes)"
    );
}
