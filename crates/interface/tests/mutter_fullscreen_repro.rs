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

/// Counts `log::warn!` / `log::info!` messages for swapchain recovery assertions.
struct WarnCounter;
static OUT_OF_DATE_WARNS: AtomicUsize = AtomicUsize::new(0);
static SWAPCHAIN_CREATE_FAILS: AtomicUsize = AtomicUsize::new(0);
static SURFACE_REMADES: AtomicUsize = AtomicUsize::new(0);

impl log::Log for WarnCounter {
    fn enabled(&self, meta: &log::Metadata) -> bool {
        meta.level() <= log::Level::Info
    }
    fn log(&self, record: &log::Record) {
        let msg = record.args().to_string();
        if record.level() <= log::Level::Warn && msg.contains("Acquire failed because the surface is out of date") {
            OUT_OF_DATE_WARNS.fetch_add(1, Ordering::SeqCst);
        }
        if record.level() <= log::Level::Warn && msg.contains("the surface's swapchain can't be made") {
            SWAPCHAIN_CREATE_FAILS.fetch_add(1, Ordering::SeqCst);
        }
        if msg.contains("the window's surface was lost: made again") {
            SURFACE_REMADES.fetch_add(1, Ordering::SeqCst);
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
    /// One alternate non-linear `XRGB8888`/`ARGB8888` modifier index from `format_table`
    /// that Mutter's EGL/Cogl can import, excluding the swapchain's initial preferred modifier.
    alt_bgra_indices: Vec<u16>,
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
    fn inject_scanout_feedback(&self, include_linear_bgra: bool) -> bool {
        let Some(fb) = self.latest_feedback.lock().unwrap().clone() else {
            return false;
        };
        // Build a valid zwp_linux_dmabuf_feedback_v1 update with a scanout tranche
        // whose format/modifier subset excludes the swapchain's current tiled modifier
        // (matching what Mutter sends when a fullscreen window enters direct scanout
        // on a physical KMS plane with stricter scanout modifier support).
        let mut payload = Vec::new();
        payload.extend_from_slice(&fb.tranche_target_device);
        // Event 6: tranche_flags(flags: uint = 1 [SCANOUT])
        payload.extend_from_slice(&fb.object_id.to_ne_bytes());
        payload.extend_from_slice(&((12u32 << 16) | 6u32).to_ne_bytes());
        payload.extend_from_slice(&1u32.to_ne_bytes());
        // Event 5: tranche_formats(array)
        if include_linear_bgra && !fb.alt_bgra_indices.is_empty() {
            // Valid scanout tranche offering an alternate tiled XRGB8888/ARGB8888 modifier
            // (excludes the swapchain's current modifier -> triggers VK_ERROR_OUT_OF_DATE_KHR,
            // while letting vkCreateSwapchainKHR succeed in-place and Mutter import the dmabuf).
            let raw_len = fb.alt_bgra_indices.len() * 2;
            let padded_len = (raw_len + 3) & !3;
            let msg_size = (12 + padded_len) as u32;
            payload.extend_from_slice(&fb.object_id.to_ne_bytes());
            payload.extend_from_slice(&((msg_size << 16) | 5u32).to_ne_bytes());
            payload.extend_from_slice(&(raw_len as u32).to_ne_bytes());
            for idx in &fb.alt_bgra_indices {
                payload.extend_from_slice(&idx.to_ne_bytes());
            }
            payload.resize(payload.len() + (padded_len - raw_len), 0);
        } else {
            // Incompatible single-format tranche: causes vkCreateSwapchainKHR to fail while
            // retiring `old_swapchain`, exercising retired-swapchain cleanup + remake_surface.
            let orig_len = u32::from_ne_bytes(fb.tranche_formats[8..12].try_into().unwrap()) as usize;
            let last_idx = if orig_len >= 4 { &fb.tranche_formats[12 + orig_len - 4..12 + orig_len - 2] } else { &[0u8, 0u8] };
            payload.extend_from_slice(&fb.object_id.to_ne_bytes());
            payload.extend_from_slice(&((16u32 << 16) | 5u32).to_ne_bytes());
            payload.extend_from_slice(&2u32.to_ne_bytes());
            payload.extend_from_slice(last_idx);
            payload.extend_from_slice(&[0u8, 0u8]);
        }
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

/// Scans Wayland server->client messages for the `zwp_linux_dmabuf_feedback_v1` sequence:
/// opcode 1 (`format_table`), opcode 4 (`tranche_target_device`), opcode 6 (`tranche_flags`),
/// opcode 5 (`tranche_formats`), opcode 3 (`tranche_done`), opcode 0 (`done`).
struct FeedbackSniffer {
    pending: Vec<u8>,
    cur_id: u32,
    alt_bgra_indices: Vec<u16>,
    target_device: Option<Vec<u8>>,
    saw_flags: bool,
    formats: Option<Vec<u8>>,
    saw_tranche_done: bool,
}

impl FeedbackSniffer {
    fn new() -> Self {
        Self { pending: Vec::new(), cur_id: 0, alt_bgra_indices: Vec::new(), target_device: None, saw_flags: false, formats: None, saw_tranche_done: false }
    }

    fn read_alt_bgra_indices(fd: RawFd, size: usize) -> Vec<u16> {
        const DRM_FORMAT_XRGB8888: u32 = 0x34325258; // 'XR24'
        const DRM_FORMAT_ARGB8888: u32 = 0x34325241; // 'AR24'
        const DRM_FORMAT_MOD_LINEAR: u64 = 0;
        const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
        let mut table = vec![0u8; size];
        let mut read = 0usize;
        while read < size {
            let n = unsafe { libc::pread(fd, table[read..].as_mut_ptr().cast(), size - read, read as libc::off_t) };
            if n <= 0 {
                break;
            }
            read += n as usize;
        }
        let mut xrgb = Vec::new();
        let mut argb = Vec::new();
        for (i, entry) in table[..read].chunks_exact(16).enumerate() {
            let fmt = u32::from_ne_bytes(entry[0..4].try_into().unwrap());
            let modifier = u64::from_ne_bytes(entry[8..16].try_into().unwrap());
            if modifier == DRM_FORMAT_MOD_LINEAR || modifier == DRM_FORMAT_MOD_INVALID {
                continue;
            }
            if fmt == DRM_FORMAT_XRGB8888 {
                xrgb.push(i as u16);
            } else if fmt == DRM_FORMAT_ARGB8888 {
                argb.push(i as u16);
            }
        }
        // Pick the last tiled modifier for each format (different from the initial preferred one).
        let mut indices = Vec::new();
        if let Some(&i) = xrgb.last() {
            indices.push(i);
        }
        if let Some(&i) = argb.last() {
            indices.push(i);
        }
        indices
    }

    fn feed(&mut self, bytes: &[u8], fds: &[OwnedFd], client_fd: RawFd, state: &ProxyState) {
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

            if opcode == 1 && size == 12 && !fds.is_empty() {
                // format_table(fd, size) — each entry is 16 bytes
                let table_size = u32::from_ne_bytes(msg[8..12].try_into().unwrap()) as usize;
                if table_size >= 16 && table_size % 16 == 0 && table_size <= 1 << 20 {
                    for fd in fds {
                        let found = Self::read_alt_bgra_indices(fd.as_raw_fd(), table_size);
                        if !found.is_empty() {
                            self.alt_bgra_indices = found;
                            break;
                        }
                    }
                }
            } else if opcode == 4 && size == 20 && u32::from_ne_bytes(msg[8..12].try_into().unwrap()) == 8 {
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
                        alt_bgra_indices: self.alt_bgra_indices.clone(),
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
                                        sniffer.feed(&buf[..n], &fds, c_fd, &st_s2c);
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
    SWAPCHAIN_CREATE_FAILS.store(0, Ordering::SeqCst);
    SURFACE_REMADES.store(0, Ordering::SeqCst);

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

    // Phase 1: realistic Mutter KMS feedback (scanout tranche + fallback compositing tranche).
    // Swapchain should recover in place via `reconfigure_surface` without failing creation
    // or having to destroy/remake the VkSurfaceKHR.
    assert!(proxy.inject_scanout_feedback(true), "should have captured NVIDIA's live zwp_linux_dmabuf_feedback_v1 object");
    std::thread::sleep(Duration::from_millis(200));

    let mut bytes_after_first = 0usize;
    for i in 1..=3u32 {
        window.update(move |v, cx| {
            v.step = i;
            cx.invalidate();
        });
        std::thread::sleep(Duration::from_millis(1200));
        if i == 1 {
            bytes_after_first = proxy.client_to_server_bytes.load(Ordering::SeqCst);
        }
    }

    let phase1_warns = OUT_OF_DATE_WARNS.load(Ordering::SeqCst);
    let phase1_bytes = proxy.client_to_server_bytes.load(Ordering::SeqCst);
    let phase1_create_fails = SWAPCHAIN_CREATE_FAILS.load(Ordering::SeqCst);
    let phase1_remades = SURFACE_REMADES.load(Ordering::SeqCst);

    // Phase 2: feedback with no compatible BGRA fallback tranche, causing
    // `vkCreateSwapchainKHR` to fail while retiring `old_swapchain`.
    // Must destroy the retired swapchain cleanly (no SIGSEGV per
    // VUID-VkSwapchainCreateInfoKHR-oldSwapchain-01933) and recover via `remake_surface`.
    OUT_OF_DATE_WARNS.store(0, Ordering::SeqCst);
    assert!(proxy.inject_scanout_feedback(false), "should still have feedback object for phase 2");
    std::thread::sleep(Duration::from_millis(200));

    let mut phase2_bytes_after_first = 0usize;
    for i in 4..=6u32 {
        window.update(move |v, cx| {
            v.step = i;
            cx.invalidate();
        });
        std::thread::sleep(Duration::from_millis(1200));
        if i == 4 {
            phase2_bytes_after_first = proxy.client_to_server_bytes.load(Ordering::SeqCst);
        }
    }

    let phase2_warns = OUT_OF_DATE_WARNS.load(Ordering::SeqCst);
    let phase2_bytes = proxy.client_to_server_bytes.load(Ordering::SeqCst);
    window.close();
    std::thread::sleep(Duration::from_millis(200));
    proxy.stop.store(true, Ordering::Relaxed);

    assert_eq!(
        phase1_warns, 1,
        "phase 1: expected 1 out-of-date warning followed by clean in-place recovery, got {phase1_warns}"
    );
    assert_eq!(phase1_create_fails, 0, "phase 1: in-place reconfigure_surface should succeed with linear BGRA scanout tranche");
    assert_eq!(phase1_remades, 0, "phase 1: in-place reconfigure_surface should not need remake_surface");
    assert!(
        phase1_bytes > bytes_after_first,
        "phase 1: no Wayland commits were sent on subsequent redraws after recovery ({bytes_after_first} -> {phase1_bytes} bytes)"
    );
    assert!(
        phase2_warns <= 1,
        "phase 2: swapchain never recovered after failed swapchain recreation: logged `Acquire failed because the surface is out of date` {phase2_warns} times across 3 redraws"
    );
    assert!(
        phase2_bytes > phase2_bytes_after_first,
        "phase 2: no Wayland commits were sent after remake_surface recovery ({phase2_bytes_after_first} -> {phase2_bytes} bytes)"
    );
}
