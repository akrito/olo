//! Cameras, in process: a V4L2 camera's stream (MJPEG decoded by
//! zune-jpeg, YUYV or NV12 converted) as BGRA frames, for a screen
//! recording's camera bubble (and, later, face sign-in's colour camera).
//!
//! Listing opens the first node of each device in video number order.
//! It asks which formats the node can capture without starting a stream.
//! USB keys use the serial if available, otherwise the port. Identical
//! model names get numbered labels. A shared name alone is ambiguous.
//! Automatic recording tries known external cameras first. Within each
//! group it tries lower video numbers first and stops at the first open.
//! With `OLO_CAMERA_FAKE=1`, only the moving test pattern is available;
//! with `OLO_CAMERA_FAKE=/a/folder`, a stand-in for each file in the
//! folder ([`Source::Folder`]), which a test plugs in and unplugs by
//! writing and removing files. Listing and opening then touch neither
//! sysfs nor a camera.
//!
//! ```no_run
//! let mut cam = olo_camera::open(None, (640, 480)).unwrap();
//! let frame = cam.frame().unwrap();
//! assert_eq!(frame.bgra.len(), (frame.width * frame.height * 4) as usize);
//! ```

use std::{
    cell::{Cell, OnceCell},
    collections::{HashMap, HashSet},
    fs::File,
    io::Read as _,
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use rustix::fs::{self, Mode, OFlags, ResolveFlags};
use v4l::{
    FourCC,
    buffer::Type,
    capability::Flags,
    format::{Colorspace, Quantization},
    io::{mmap::Stream as Mmap, traits::CaptureStream},
    video::Capture,
};

#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

/// The stand-in's id and key.
pub const FAKE: &str = "fake";

/// A camera, as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    /// "video0" (its node), or [`FAKE`]. A node's number follows the order
    /// devices were connected in, so nothing is remembered by it.
    pub id: String,
    /// What the camera is known by from one connection to the next: a USB
    /// camera's vendor and product ids and serial number
    /// ("usb-046d-085e-A1B2C3D4"), or its port when it has no serial
    /// ("usb-046d-085e-port-3-1.2"); a camera in the computer's bus and
    /// device ("platform-384000000.isp"); a virtual camera's node
    /// (v4l2loopback's); [`FAKE`] for the stand-in.
    pub key: String,
    /// Display name, numbered in key order when several cameras share a name.
    pub name: String,
}

/// The cameras there are, in the order of their nodes' numbers; the
/// stand-ins alone with `OLO_CAMERA_FAKE` ([`Source::from_env`]).
pub fn cameras() -> Vec<Info> {
    Source::from_env().cameras()
}

/// Where cameras come from: the computer, or stand-ins for tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The computer's cameras, from sysfs and `/dev`.
    Real,
    /// The one stand-in ([`FAKE`]), `OLO_CAMERA_FAKE=1`.
    One,
    /// A stand-in for each file in a folder, `OLO_CAMERA_FAKE=/a/folder`.
    /// The file's name is the camera's key and node, its first line the
    /// camera's name. A line `refuse: busy` (or `denied`, `unreadable`,
    /// `bandwidth`) makes opening it fail as a real camera would; with
    /// `refuse: frames` it opens but sends no frame until it is unplugged,
    /// or until a file `.KEY.one` is put beside it: then it sends one
    /// frame and is gone, as a camera that fails
    /// right after a picture.
    /// Removing the file unplugs the camera and ends its stream. While a
    /// stand-in streams, its file is locked (`flock`), so a second
    /// program finds it busy, and a file `.KEY.streaming` is beside it,
    /// made once the lock is taken and removed once it is let go, so a
    /// test waits for the camera's light on and off by the folder's
    /// changes (inotify).
    Folder(PathBuf),
}

impl Source {
    /// As `OLO_CAMERA_FAKE` says: unset, empty or `0` for the computer's
    /// cameras, an absolute path for that folder's stand-ins, anything
    /// else for the one stand-in.
    pub fn from_env() -> Source {
        match std::env::var_os("OLO_CAMERA_FAKE") {
            None => Source::Real,
            Some(v) if v.is_empty() || v == "0" => Source::Real,
            Some(v) if v.as_encoded_bytes().starts_with(b"/") => Source::Folder(v.into()),
            Some(_) => Source::One,
        }
    }

    /// The cameras there are, in the order of their nodes' numbers (a
    /// folder's stand-ins in the order of their files' names).
    pub fn cameras(&self) -> Vec<Info> {
        listed(&Host::real(), self)
    }

    /// Opens camera `id`, as [`open`] says.
    pub fn open(&self, id: Option<&str>, want: (u32, u32)) -> Result<Camera, Error> {
        open_on(&Host::real(), self, id, want)
    }

    /// The sizes `info`'s camera sends in the format it would stream,
    /// largest first (each opens the node for a moment, no stream).
    pub fn sizes(&self, info: &Info) -> Vec<(u32, u32)> {
        if *self != Source::Real {
            return vec![(1920, 1080), (1280, 720), (640, 480)];
        }
        let Some(f) = found(&Host::real()).into_iter().find(|f| f.info.key == info.key) else { return Vec::new() };
        let mut sizes: Vec<(u32, u32)> = f.device.enum_framesizes(FourCC::new(&f.sends)).unwrap_or_default().into_iter().flat_map(|s| s.size.to_discrete()).map(|d| (d.width, d.height)).collect();
        sizes.sort_by_key(|&(w, h)| std::cmp::Reverse(u64::from(w) * u64::from(h)));
        sizes.dedup();
        sizes
    }

    /// Calls `changed` on a thread of its own whenever a camera is
    /// connected or removed, until it returns false: from udev's
    /// `video4linux` announcements, or the folder's changes (inotify).
    /// It sleeps in between; nothing is polled.
    pub fn watch(&self, changed: impl Fn() -> bool + Send + 'static) -> std::io::Result<()> {
        match self {
            Source::Real => uevents(changed),
            Source::One => Ok(()),
            Source::Folder(dir) => folder_changes(dir, changed),
        }
    }
}

/// Why a camera couldn't be opened, or stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// No camera is connected.
    None,
    /// No camera has the key, node or name asked for, or several do.
    NotFound(String),
    /// Another program is streaming it (`EBUSY`).
    Busy { name: String },
    /// Its node's permissions refused it (`EACCES`).
    Denied { name: String, node: String },
    /// It sends only formats this crate doesn't read (H.264, Bayer).
    Unreadable { name: String, sends: Vec<String> },
    /// Its USB bus can't carry its stream beside the others (`ENOSPC`).
    Bandwidth { name: String },
    /// It was disconnected.
    Gone { name: String },
    /// Anything else, in the driver's or the decoder's words.
    Other { name: String, said: String },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::None => f.write_str("no camera"),
            Error::NotFound(said) => f.write_str(said),
            Error::Busy { name } => write!(f, "{name}: another program is using it"),
            Error::Denied { name, node } => write!(f, "{name}: not allowed to open {node}"),
            Error::Unreadable { name, sends } => write!(f, "{name}: it sends only {}, which can't be read", sends.join(", ")),
            Error::Bandwidth { name } => write!(f, "{name}: not enough USB bandwidth"),
            Error::Gone { name } => write!(f, "{name} was disconnected"),
            Error::Other { name, said } => write!(f, "{name}: {said}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Error> for String {
    fn from(e: Error) -> String {
        e.to_string()
    }
}

/// An error of the driver's for camera `info`.
fn because(e: &std::io::Error, info: &Info) -> Error {
    let name = info.name.clone();
    match e.raw_os_error() {
        Some(libc::EBUSY) => Error::Busy { name },
        Some(libc::ENOSPC) => Error::Bandwidth { name },
        Some(libc::ENODEV | libc::ENXIO) => Error::Gone { name },
        Some(libc::EACCES | libc::EPERM) => Error::Denied { name, node: format!("/dev/{}", info.id) },
        _ => Error::Other { name, said: e.to_string() },
    }
}

fn listed(host: &Host, source: &Source) -> Vec<Info> {
    match source {
        Source::Real => found(host).into_iter().map(|f| f.info).collect(),
        Source::One => vec![stand_in()],
        Source::Folder(dir) => stand_ins(dir).into_iter().map(|s| s.info).collect(),
    }
}

fn stand_in() -> Info {
    Info { id: FAKE.into(), key: FAKE.into(), name: "Test Camera".into() }
}

/// A stand-in of a folder's: its file, and how it refuses to open.
struct StandIn {
    info: Info,
    path: PathBuf,
    refuse: Option<String>,
}

/// The stand-ins of `dir`, by their files' names. Files whose names start
/// with a dot are left out.
fn stand_ins(dir: &Path) -> Vec<StandIn> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut all: Vec<StandIn> = entries
        .take(NODES)
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let key = e.file_name().into_string().ok().filter(|k| !k.starts_with('.'))?;
            let mut text = String::new();
            File::open(e.path()).ok()?.take(ATTRIBUTE as u64).read_to_string(&mut text).ok()?;
            let mut lines = text.lines();
            let name = lines.next().map(clean).filter(|n| !n.is_empty()).unwrap_or_else(|| key.clone());
            let refuse = lines.find_map(|l| l.strip_prefix("refuse:")).map(|r| r.trim().to_owned());
            Some(StandIn { info: Info { id: key.clone(), key, name }, path: e.path(), refuse })
        })
        .collect();
    all.sort_by(|a, b| a.info.key.cmp(&b.info.key));
    all
}

/// Opens one of `dir`'s stand-ins, locking its file while it streams.
fn open_stand_in(dir: &Path, id: Option<&str>, want: (u32, u32)) -> Result<Camera, Error> {
    let all = stand_ins(dir);
    let s = match id {
        Some(id) => all.into_iter().find(|s| s.info.key == id || s.info.name == id).ok_or_else(|| Error::NotFound("no camera has that key, node or name".into()))?,
        None => all.into_iter().next().ok_or(Error::None)?,
    };
    let name = s.info.name.clone();
    match s.refuse.as_deref() {
        Some("busy") => return Err(Error::Busy { name }),
        Some("denied") => return Err(Error::Denied { name, node: s.path.display().to_string() }),
        Some("unreadable") => return Err(Error::Unreadable { name, sends: vec!["H264".into()] }),
        Some("bandwidth") => return Err(Error::Bandwidth { name }),
        _ => {}
    }
    let file = File::open(&s.path).map_err(|_| Error::Gone { name: name.clone() })?;
    if fs::flock(&file, fs::FlockOperation::NonBlockingLockExclusive).is_err() {
        return Err(Error::Busy { name });
    }
    let mark = dir.join(format!(".{}.streaming", s.info.key));
    let marker = File::create_new(&mark).map_err(|_| Error::Busy { name })?;
    let one = dir.join(format!(".{}.one", s.info.key));
    let held = Held { file: Some(file), path: s.path, mark, marker, frames: s.refuse.as_deref() != Some("frames"), one, gave_one: false };
    Ok(Camera { info: s.info, format: "fake".into(), width: want.0, height: want.1, source: Feed::Fake { started: Instant::now(), shown: 0, held: Some(held) } })
}

/// A folder's stand-in while it streams: its file, locked, where it is,
/// and the mark that says it streams ([`Source::Folder`]).
struct Held {
    file: Option<File>,
    path: PathBuf,
    mark: PathBuf,
    marker: File,
    /// It sends frames (not one with `refuse: frames`).
    frames: bool,
    /// The file that lets one frame through where it sends none, and
    /// whether it has. The fixture owns this file.
    one: PathBuf,
    gave_one: bool,
}

impl Drop for Held {
    /// The lock let go, then the mark removed: a test that sees the mark
    /// gone finds the camera free.
    fn drop(&mut self) {
        drop(self.file.take());
        if still_there(&self.marker, &self.mark) {
            let _ = std::fs::remove_file(&self.mark);
        }
    }
}

/// Whether `held`, a stand-in's file opened, is still the file at `path`.
fn still_there(held: &File, path: &Path) -> bool {
    match (held.metadata(), std::fs::symlink_metadata(path)) {
        (Ok(a), Ok(b)) => a.ino() == b.ino() && a.dev() == b.dev(),
        _ => false,
    }
}

/// Infrared cameras' formats: a camera that sends only these is never
/// listed, nor said to be unreadable.
const INFRARED: [[u8; 4]; 6] = [*b"GREY", *b"Y10 ", *b"Y12 ", *b"Y16 ", *b"Y8I ", *b"Z16 "];

/// Why no camera is listed, when a node is there that would be one: its
/// permissions refused it, or it sends only formats not read here.
fn why_none(host: &Host) -> Error {
    for node in nodes(host) {
        let name = node.name.clone().unwrap_or_else(|| node.id.clone());
        match host.open(&node) {
            Err(e) if matches!(e.raw_os_error(), Some(libc::EACCES | libc::EPERM)) => return Error::Denied { name, node: format!("/dev/{}", node.id) },
            Err(_) => {}
            Ok(device) => {
                let Ok(caps) = device.query_caps() else { continue };
                if !caps.capabilities.contains(Flags::VIDEO_CAPTURE) {
                    continue;
                }
                let sends: Vec<String> =
                    device.enum_formats().unwrap_or_default().iter().map(|f| f.fourcc.repr).filter(|f| !INFRARED.contains(f)).map(|f| String::from_utf8_lossy(&f).trim().to_owned()).collect();
                if !sends.is_empty() {
                    let name = Some(clean(&caps.card)).filter(|n| !n.is_empty()).unwrap_or(name);
                    return Error::Unreadable { name, sends };
                }
            }
        }
    }
    Error::None
}

/// udev's announcements of `video4linux` nodes added or removed.
fn uevents(changed: impl Fn() -> bool + Send + 'static) -> std::io::Result<()> {
    // SAFETY: plain socket calls on a socket of our own, with structs
    // sized as the kernel expects; the thread owns the socket after.
    let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, libc::NETLINK_KOBJECT_UEVENT) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as u16;
    // udev's group: after its rules have run, so the node's permissions are set.
    addr.nl_groups = 2;
    let bound = unsafe { libc::bind(fd, (&addr as *const libc::sockaddr_nl).cast(), std::mem::size_of::<libc::sockaddr_nl>() as u32) };
    if bound < 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e);
    }
    std::thread::Builder::new().name("camera-plugging".into()).spawn(move || {
        let mut buf = vec![0u8; 8192];
        loop {
            let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if is_camera_change(&buf[..n as usize]) && !changed() {
                break;
            }
        }
        unsafe { libc::close(fd) };
    })?;
    Ok(())
}

/// Whether a udev announcement is a `video4linux` node added or removed.
fn is_camera_change(msg: &[u8]) -> bool {
    // libudev's: a header ("libudev", a magic number, its size, then where
    // the properties are and how long), the properties after it.
    let props = if msg.starts_with(b"libudev\0") && msg.len() >= 24 {
        let at = u32::from_ne_bytes([msg[16], msg[17], msg[18], msg[19]]) as usize;
        let len = u32::from_ne_bytes([msg[20], msg[21], msg[22], msg[23]]) as usize;
        msg.get(at..at.saturating_add(len)).unwrap_or(&[])
    } else {
        msg
    };
    let has = |needle: &[u8]| props.split(|&b| b == 0).any(|p| p == needle);
    has(b"SUBSYSTEM=video4linux") && (has(b"ACTION=add") || has(b"ACTION=remove"))
}

/// A folder's files coming, going and written.
fn folder_changes(dir: &Path, changed: impl Fn() -> bool + Send + 'static) -> std::io::Result<()> {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    let fd = inotify::init(CreateFlags::CLOEXEC)?;
    inotify::add_watch(&fd, dir, WatchFlags::CREATE | WatchFlags::DELETE | WatchFlags::MOVED_FROM | WatchFlags::MOVED_TO | WatchFlags::CLOSE_WRITE)?;
    std::thread::Builder::new().name("camera-folder".into()).spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = rustix::io::read(&fd, &mut buf[..]) {
            if n > 0 && !changed() {
                break;
            }
        }
    })?;
    Ok(())
}

/// Where cameras are found: sysfs and `/dev` (folders of a test's own in
/// tests), and how many times anything in them was touched.
struct Host {
    sys: PathBuf,
    dev: PathBuf,
    devices: OnceCell<Option<File>>,
    touched: Cell<usize>,
}

/// The most bytes read of a sysfs attribute (a USB serial number takes up
/// to 378), and the most entries read of `class/video4linux` (V4L2 has 256
/// nodes).
const ATTRIBUTE: usize = 512;
const NODES: usize = 256;

impl Host {
    fn real() -> Host {
        Host::at("/sys".into(), "/dev".into())
    }

    fn at(sys: PathBuf, dev: PathBuf) -> Host {
        Host { sys, dev, devices: OnceCell::new(), touched: Cell::new(0) }
    }

    fn touch(&self) {
        self.touched.set(self.touched.get() + 1);
    }

    /// The names in `class/video4linux`.
    fn entries(&self) -> Vec<String> {
        self.touch();
        let Ok(dir) = std::fs::read_dir(self.sys.join("class/video4linux")) else { return Vec::new() };
        dir.take(NODES).flatten().filter_map(|e| e.file_name().into_string().ok()).collect()
    }

    /// A sysfs attribute, trimmed: None when it is missing, longer than
    /// [`ATTRIBUTE`] or not UTF-8.
    fn read(&self, path: &Path) -> Option<String> {
        self.touch();
        // Open the root lazily so the stand-in never visits sysfs. A link
        // in any component of an attribute path must fail the open itself.
        let root = self.sys.join("devices");
        let relative = path.strip_prefix(&root).ok()?;
        let dir = self.devices.get_or_init(|| fs::open(&root, OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty()).ok().map(File::from)).as_ref()?;
        let fd = fs::openat2(dir, relative, OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK, Mode::empty(), ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS).ok()?;
        let mut text = String::new();
        File::from(fd).take(ATTRIBUTE as u64 + 1).read_to_string(&mut text).ok()?;
        (text.len() <= ATTRIBUTE).then(|| text.trim().to_owned())
    }

    /// Where `link` leads, when that is inside sysfs's folder `within`
    /// (`devices`, `bus`).
    fn follow(&self, link: &Path, within: &str) -> Option<PathBuf> {
        self.touch();
        let to = std::fs::canonicalize(link).ok()?;
        to.starts_with(self.sys.join(within)).then_some(to)
    }

    fn open(&self, node: &Node) -> std::io::Result<v4l::Device> {
        self.touch();
        // O_PATH pins the node without starting the driver. Check the node
        // before v4l opens it and keep the pin across that open. v4l takes
        // a path, so use the kernel's reference to this exact descriptor.
        let pin = File::from(fs::open(self.dev.join(&node.id), OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?);
        let meta = pin.metadata()?;
        if !meta.file_type().is_char_device() || meta.rdev() != node.dev {
            return Err(std::io::Error::other("not the node sysfs describes"));
        }
        v4l::Device::with_path(format!("/proc/self/fd/{}", pin.as_raw_fd()))
    }
}

/// A device's first video node, as sysfs describes it.
#[derive(Debug, PartialEq, Eq)]
struct Node {
    id: String,
    number: u32,
    /// Its device number, from `dev` ("81:0").
    dev: u64,
    key: String,
    origin: Origin,
    /// sysfs's name for it (the driver's, for a camera in the computer),
    /// cleaned.
    name: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Origin {
    Virtual,
    Usb(PathBuf),
    Other,
}

/// The first video node of each device, in the order of their numbers. A
/// node is left out when its name isn't "video" and ASCII digits, or when
/// a link of its leads out of sysfs's device tree.
fn nodes(host: &Host) -> Vec<Node> {
    let class = host.sys.join("class/video4linux");
    let mut nodes: Vec<Node> = host
        .entries()
        .into_iter()
        .filter_map(|id| {
            let digits = id.strip_prefix("video")?;
            if digits.is_empty() || digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let number = digits.parse().ok()?;
            let dir = host.follow(&class.join(&id), "devices")?;
            // (A device's other nodes are its metadata.)
            if host.read(&dir.join("index")).as_deref() != Some("0") {
                return None;
            }
            let dev = device_number(&host.read(&dir.join("dev"))?)?;
            let (key, origin) = key(host, &dir, &id)?;
            let name = host.read(&dir.join("name")).map(|n| clean(&n)).filter(|n| !n.is_empty());
            Some(Node { id, number, dev, key, origin, name })
        })
        .collect();
    nodes.sort_by_key(|n| n.number);
    nodes
}

/// "81:0" as a device number.
fn device_number(text: &str) -> Option<u64> {
    let (major, minor) = text.split_once(':')?;
    let digits = |s: &str| (!s.is_empty() && s.len() <= 9 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<u32>().ok()).flatten();
    Some(libc::makedev(digits(major)?, digits(minor)?))
}

/// Keep the device that supplied the USB key so an automatic open can
/// ask that device whether it is removable. A hub has its own answer.
fn key(host: &Host, node: &Path, id: &str) -> Option<(String, Origin)> {
    // (A virtual camera, v4l2loopback's, has no device: its node is all.)
    if node.starts_with(host.sys.join("devices/virtual")) {
        return Some((id.to_owned(), Origin::Virtual));
    }
    let top = host.sys.join("devices");
    let device = host.follow(&node.join("device"), "devices")?;
    // A USB camera's node belongs to one of its interfaces ("3-1.2:1.0"),
    // and the device it's part of ("3-1.2", named by its port) has the ids.
    // (The hub it's plugged into has ids too, further up.)
    let usb = device.ancestors().take_while(|d| d.starts_with(&top) && *d != top).find_map(|d| Some((d, host.read(&d.join("idVendor"))?)));
    if let Some((usb, vendor)) = usb {
        let product = host.read(&usb.join("idProduct"))?;
        let serial = host.read(&usb.join("serial")).map(|s| safe(&s)).filter(|s| !s.is_empty());
        let serial = serial.unwrap_or_else(|| format!("port-{}", safe(&usb.file_name().unwrap_or_default().to_string_lossy())));
        let mut key = format!("usb-{}-{}-{serial}", safe(&vendor), safe(&product));
        // (A device with a second camera: the interface it's on.)
        if let Some(i) = host.read(&device.join("bInterfaceNumber")).filter(|i| i != "00") {
            key.push_str(&format!("-if{}", safe(&i)));
        }
        return Some((key, Origin::Usb(usb.to_owned())));
    }
    let bus = host.follow(&device.join("subsystem"), "bus")?;
    Some((format!("{}-{}", safe(&bus.file_name()?.to_string_lossy()), safe(&device.file_name()?.to_string_lossy())), Origin::Other))
}

/// `text` for a key: letters, digits, '-', '.' and '_', anything else '_'.
fn safe(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_alphanumeric() || "-._".contains(c) { c } else { '_' }).collect()
}

/// A name as shown and printed: without control characters (those that
/// turn text's direction too), trimmed.
fn clean(name: &str) -> String {
    let shown = |c: &char| !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    name.chars().filter(shown).collect::<String>().trim().to_owned()
}

/// A camera listed, its node open (no stream started), and the format it
/// will send.
struct Found<D = v4l::Device> {
    info: Info,
    origin: Origin,
    // Keep the device name for matching even after the listing numbers it.
    original: String,
    device: D,
    sends: [u8; 4],
}

/// The cameras of [`nodes`], each opened and asked what it is.
fn found(host: &Host) -> Vec<Found> {
    discover(host, |node| {
        let device = host.open(node).ok()?;
        // (The handle is the node sysfs described, not another that
        // took its place in /dev.)
        if char_device(device.handle().fd()) != Some(node.dev) {
            return None;
        }
        let caps = device.query_caps().ok()?;
        // (Single-planar capture: what `open` streams.)
        if !caps.capabilities.contains(Flags::VIDEO_CAPTURE) {
            return None;
        }
        let formats = device.enum_formats().ok()?;
        let sends = supported(formats.iter().map(|d| d.fourcc.repr))?;
        Some((device, sends, caps.card))
    })
}

fn supported(formats: impl Iterator<Item = [u8; 4]> + Clone) -> Option<[u8; 4]> {
    SENT.into_iter().find(|f| formats.clone().any(|format| format == *f))
}

fn discover<D>(host: &Host, probe: impl Fn(&Node) -> Option<(D, [u8; 4], String)>) -> Vec<Found<D>> {
    let mut found: Vec<_> = nodes(host)
        .into_iter()
        .filter_map(|node| {
            let (device, sends, card) = probe(&node)?;
            let name = Some(clean(&card)).filter(|n| !n.is_empty()).or(node.name).unwrap_or_else(|| node.id.clone());
            Some(Found { original: name.clone(), info: Info { id: node.id, key: node.key, name }, origin: node.origin, device, sends })
        })
        .collect();
    number(&mut found);
    found
}

/// The device number of `fd`, when it is a character device.
fn char_device(fd: std::os::raw::c_int) -> Option<u64> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is open (its device holds it), and fstat fills `st` when
    // it returns 0.
    let st = unsafe {
        if libc::fstat(fd, st.as_mut_ptr()) != 0 {
            return None;
        }
        st.assume_init()
    };
    (st.st_mode & libc::S_IFMT == libc::S_IFCHR).then_some(st.st_rdev)
}

/// Give each camera with a shared name a distinct label. Reserve existing
/// names first so a camera called "USB Camera (1)" keeps its name.
fn number<D>(cameras: &mut [Found<D>]) {
    let mut used = HashSet::new();
    let mut next = HashMap::new();
    for c in cameras.iter() {
        if !used.insert(c.original.clone()) {
            next.insert(c.original.clone(), 1);
        }
    }
    if next.is_empty() {
        return;
    }
    let mut order: Vec<_> = cameras.iter_mut().collect();
    order.sort_by(|a, b| a.info.key.cmp(&b.info.key));
    for c in order {
        if let Some(n) = next.get_mut(&c.original) {
            loop {
                let label = format!("{} ({n})", c.original);
                *n += 1;
                if used.insert(label.clone()) {
                    c.info.name = label;
                    break;
                }
            }
        }
    }
}

/// A frame: BGRA, top row first, `width` × `height`.
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// A camera streaming.
pub struct Camera {
    pub info: Info,
    /// What it sends: "MJPG", "YUYV", "NV12", or "fake".
    pub format: String,
    pub width: u32,
    pub height: u32,
    source: Feed,
}

enum Feed {
    V4l {
        // (The stream before the device: stopped, then closed.)
        stream: Mmap<'static>,
        _device: v4l::Device,
        sends: Sends,
    },
    Fake {
        started: Instant,
        shown: u64,
        /// A folder's stand-in: its file, locked, and where it is.
        held: Option<Held>,
    },
}

/// What a camera's frames are, to turn them into BGRA.
#[derive(Clone, Copy)]
enum Sends {
    Jpeg,
    Yuyv(Yuv, Layout),
    Nv12(Yuv, Layout),
}

const MJPG: [u8; 4] = *b"MJPG";
const YUYV: [u8; 4] = *b"YUYV";
const NV12: [u8; 4] = *b"NV12";
/// The formats read, the one streamed first.
const SENT: [[u8; 4]; 3] = [MJPG, YUYV, NV12];
/// How long a frame may take before the camera is given up on.
const TIMEOUT: Duration = Duration::from_secs(3);

/// Open only the camera named by `id`, matching key, node, then unique
/// name. With no ID, try known external cameras in numeric node order,
/// then the rest in numeric order. A frame error never switches cameras.
/// `OLO_CAMERA_FAKE` gives stand-ins instead ([`Source::from_env`]). The
/// stream uses the size nearest `want` at 30 frames a second, preferring
/// MJPEG, then YUYV, then NV12. Without a camera to open, the error says
/// why: none connected, or one there that can't be opened or read.
pub fn open(id: Option<&str>, want: (u32, u32)) -> Result<Camera, Error> {
    Source::from_env().open(id, want)
}

fn open_on(host: &Host, source: &Source, id: Option<&str>, want: (u32, u32)) -> Result<Camera, Error> {
    match source {
        Source::Real => {}
        Source::One => return Ok(Camera { info: stand_in(), format: "fake".into(), width: want.0, height: want.1, source: Feed::Fake { started: Instant::now(), shown: 0, held: None } }),
        Source::Folder(dir) => return open_stand_in(dir, id, want),
    }
    start(host, found(host), id, orientation, |f| stream(f, want))
}

fn orientation(device: &v4l::Device) -> Option<u32> {
    let control = device.control(v4l::v4l_sys::V4L2_CID_CAMERA_ORIENTATION).ok()?;
    let v4l::control::Value::Integer(value) = control.value else { return None };
    value.try_into().ok()
}

/// Either signal can identify a separate camera. A laptop's built-in
/// camera can use USB too, so a conflicting signal rules out priority.
fn external<D>(host: &Host, camera: &Found<D>, orientation: &impl Fn(&D) -> Option<u32>) -> bool {
    use v4l::v4l_sys::{V4L2_CAMERA_ORIENTATION_BACK, V4L2_CAMERA_ORIENTATION_EXTERNAL, V4L2_CAMERA_ORIENTATION_FRONT};
    let removable = match &camera.origin {
        Origin::Virtual => return false,
        Origin::Usb(path) => host.read(&path.join("removable")),
        Origin::Other => None,
    };
    match (orientation(&camera.device), removable.as_deref()) {
        (Some(V4L2_CAMERA_ORIENTATION_FRONT | V4L2_CAMERA_ORIENTATION_BACK), _) | (_, Some("fixed")) => false,
        (Some(V4L2_CAMERA_ORIENTATION_EXTERNAL), _) | (_, Some("removable")) => true,
        _ => false,
    }
}

/// The first of `found` that `open` opens: `id` alone, or with none,
/// known external cameras first. Without one, the first error, or why
/// none is there.
fn start<D, T>(host: &Host, mut found: Vec<Found<D>>, id: Option<&str>, orientation: impl Fn(&D) -> Option<u32>, mut open: impl FnMut(Found<D>) -> Result<T, Error>) -> Result<T, Error> {
    if let Some(id) = id {
        let i = choose(&found, id).map_err(Error::NotFound)?;
        found = vec![found.swap_remove(i)];
    } else {
        // Read each control at most once and preserve node order within each group.
        found.sort_by_cached_key(|f| !external(host, f, &orientation));
    }
    if found.is_empty() {
        return Err(why_none(host));
    }
    let mut first = None;
    for f in found {
        match open(f) {
            Ok(c) => return Ok(c),
            Err(e) => {
                first.get_or_insert(e);
            }
        }
    }
    Err(first.unwrap_or(Error::None))
}

/// Which of `cameras` is `id`: the one with that key, else that node, else
/// that name. An error never repeats `id`, which can hold a serial number.
fn choose<D>(cameras: &[Found<D>], id: &str) -> Result<usize, String> {
    let by = |is: fn(&Found<D>, &str) -> bool| -> Vec<usize> { (0..cameras.len()).filter(|&i| is(&cameras[i], id)).collect() };
    for matched in [by(|c, id| c.info.key == id), by(|c, id| c.info.id == id), by(|c, id| c.original == id || c.info.name == id)] {
        match matched[..] {
            [] => {}
            [i] => return Ok(i),
            _ => {
                let nodes: Vec<&str> = matched.iter().map(|&i| cameras[i].info.id.as_str()).collect();
                return Err(format!("{} cameras answer to that; choose one by its node ({})", nodes.len(), nodes.join(", ")));
            }
        }
    }
    Err("no camera has that key, node or name".into())
}

fn stream(found: Found, want: (u32, u32)) -> Result<Camera, Error> {
    let Found { info, device, sends: fourcc, .. } = found;
    let other = |said: String| Error::Other { name: info.name.clone(), said };
    let (w, h) = nearest(&device, fourcc, want);
    let mut fmt = device.format().map_err(|e| because(&e, &info))?;
    (fmt.width, fmt.height, fmt.fourcc) = (w, h, FourCC::new(&fourcc));
    let set = device.set_format(&fmt).map_err(|e| because(&e, &info))?;
    if set.fourcc.repr != fourcc {
        return Err(other(format!("it wouldn't send {}", String::from_utf8_lossy(&fourcc))));
    }
    let sends = match fourcc {
        MJPG => Sends::Jpeg,
        YUYV => Sends::Yuyv(Yuv::of(&set), Layout::of(false, set.width, set.height, set.stride).map_err(other)?),
        _ => Sends::Nv12(Yuv::of(&set), Layout::of(true, set.width, set.height, set.stride).map_err(other)?),
    };
    let _ = device.set_params(&v4l::video::capture::Parameters::with_fps(30));
    let mut stream = Mmap::with_buffers(&device, Type::VideoCapture, 4).map_err(|e| because(&e, &info))?;
    stream.set_timeout(TIMEOUT);
    Ok(Camera { info, format: String::from_utf8_lossy(&fourcc).into_owned(), width: set.width, height: set.height, source: Feed::V4l { stream, _device: device, sends } })
}

/// The size `fourcc` comes in nearest `want` (by area, larger preferred).
fn nearest(device: &v4l::Device, fourcc: [u8; 4], want: (u32, u32)) -> (u32, u32) {
    let sizes: Vec<(u32, u32)> = device.enum_framesizes(FourCC::new(&fourcc)).unwrap_or_default().into_iter().flat_map(|s| s.size.to_discrete()).map(|d| (d.width, d.height)).collect();
    pick(&sizes, want)
}

/// Of `sizes`, the one nearest `want`: the smallest at least as big, else
/// the biggest.
fn pick(sizes: &[(u32, u32)], want: (u32, u32)) -> (u32, u32) {
    let area = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
    sizes.iter().copied().filter(|&(w, h)| w >= want.0 && h >= want.1).min_by_key(|&s| area(s)).or_else(|| sizes.iter().copied().max_by_key(|&s| area(s))).unwrap_or(want)
}

impl Camera {
    /// The next frame, waiting for it (a real camera paces itself; the
    /// stand-in sleeps till its next 30th of a second).
    pub fn frame(&mut self) -> Result<Frame, Error> {
        let (width, height) = (self.width, self.height);
        let other = |said: String| Error::Other { name: self.info.name.clone(), said };
        match &mut self.source {
            Feed::V4l { stream, sends, .. } => {
                let sends = *sends;
                let (bytes, meta) = CaptureStream::next(stream).map_err(|e| because(&e, &self.info))?;
                let data = &bytes[..(meta.bytesused as usize).min(bytes.len())];
                match sends {
                    Sends::Jpeg => jpeg(data).map_err(other),
                    Sends::Yuyv(m, l) => Ok(Frame { width, height, bgra: yuyv(data, l, m).map_err(other)? }),
                    Sends::Nv12(m, l) => Ok(Frame { width, height, bgra: nv12(data, l, m).map_err(other)? }),
                }
            }
            Feed::Fake { started, shown, held } => {
                if let Some(Held { file: Some(file), path, frames: false, one, gave_one, .. }) = held {
                    if *gave_one {
                        return Err(Error::Gone { name: self.info.name.clone() });
                    }
                    // (A frame time at a time, looking for the unplug, or
                    // the one frame a test lets through.)
                    while still_there(file, path) {
                        if std::fs::symlink_metadata(&*one).is_ok_and(|m| m.is_file()) {
                            *gave_one = true;
                            return Ok(Frame { width, height, bgra: pattern(width, height, started.elapsed().as_secs_f32()) });
                        }
                        std::thread::sleep(Duration::from_secs_f64(1.0 / 30.0));
                    }
                }
                if let Some(Held { file: Some(file), path, .. }) = held
                    && !still_there(file, path)
                {
                    return Err(Error::Gone { name: self.info.name.clone() });
                }
                *shown += 1;
                let due = *started + Duration::from_secs_f64(*shown as f64 / 30.0);
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
                Ok(Frame { width, height, bgra: pattern(width, height, started.elapsed().as_secs_f32()) })
            }
        }
    }
}

/// The most pixels a frame may have (8K's), and the longest side of a JPEG.
const MOST_PIXELS: usize = 7680 * 4320;
const MOST_SIDE: usize = 8192;

/// An MJPEG frame decoded.
fn jpeg(data: &[u8]) -> Result<Frame, String> {
    use zune_core::{colorspace::ColorSpace, options::DecoderOptions};
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA).set_max_width(MOST_SIDE).set_max_height(MOST_SIDE);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(data, options);
    d.decode_headers().map_err(|e| format!("a frame that isn't a JPEG: {e:?}"))?;
    let (w, h) = d.dimensions().ok_or("a JPEG without a size")?;
    if w == 0 || h == 0 || w * h > MOST_PIXELS {
        return Err(format!("a JPEG of {w} × {h}"));
    }
    let bgra = d.decode().map_err(|e| format!("a frame that isn't a JPEG: {e:?}"))?;
    if bgra.len() != w * h * 4 {
        return Err("a JPEG cut short".into());
    }
    Ok(Frame { width: w as u32, height: h as u32, bgra })
}

/// A YUYV or NV12 frame's layout, checked before anything is allocated:
/// `width` × `height` pixels, `stride` bytes a row (of the luma plane, for
/// NV12), and the bytes a frame must have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    width: usize,
    height: usize,
    stride: usize,
    needs: usize,
}

impl Layout {
    /// For YUYV (`nv12` false) or NV12 (true), with the driver's `stride`
    /// (0: rows packed). Both take pixels in pairs across, NV12 down too.
    fn of(nv12: bool, width: u32, height: u32, stride: u32) -> Result<Layout, String> {
        let (w, h) = (width as usize, height as usize);
        if w == 0 || h == 0 || w % 2 == 1 || (nv12 && h % 2 == 1) {
            return Err(format!("frames of {width} × {height}"));
        }
        if w.checked_mul(h).is_none_or(|n| n > MOST_PIXELS) {
            return Err(format!("frames too big ({width} × {height})"));
        }
        let packed = if nv12 { w } else { w * 2 };
        let stride = match stride as usize {
            0 => packed,
            s if s < packed => return Err(format!("rows of {s} bytes, too short for {width} pixels")),
            s => s,
        };
        // (NV12: the luma plane's rows, then a row of U and V for each two.
        // The last row has no padding to be read.)
        let rows = if nv12 { h + h / 2 } else { h };
        let needs = stride.checked_mul(rows - 1).and_then(|n| n.checked_add(packed)).filter(|&n| n <= MOST_PIXELS * 4).ok_or_else(|| format!("rows of {stride} bytes, too long"))?;
        Ok(Layout { width: w, height: h, stride, needs })
    }

    /// An error for a frame cut short, which would otherwise show its end
    /// as white.
    fn whole(self, data: &[u8]) -> Result<(), String> {
        if data.len() < self.needs { Err(format!("a frame cut short ({} bytes of {})", data.len(), self.needs)) } else { Ok(()) }
    }
}

/// How YCbCr becomes RGB: BT.601's or BT.709's weights, over the limited
/// range (16 to 235) or the full one, in 8.8 fixed point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Yuv {
    /// Luma's scale, and its black.
    y: i32,
    black: i32,
    /// V's weight in red, U's and V's in green, U's in blue.
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

impl Yuv {
    const BT601: Yuv = Yuv { y: 298, black: 16, rv: 409, gu: 100, gv: 208, bu: 516 };
    const BT709: Yuv = Yuv { y: 298, black: 16, rv: 459, gu: 55, gv: 136, bu: 541 };
    const BT601_FULL: Yuv = Yuv { y: 256, black: 0, rv: 359, gu: 88, gv: 183, bu: 454 };
    const BT709_FULL: Yuv = Yuv { y: 256, black: 0, rv: 403, gu: 48, gv: 120, bu: 475 };

    /// As the driver says with the format, and V4L2's defaults where it
    /// leaves them: BT.709's weights for that colour space and BT.601's for
    /// the others, the full range for JPEG's and the limited for the others.
    fn of(f: &v4l::Format) -> Yuv {
        let hd = matches!(f.colorspace, Colorspace::Rec709);
        let full = match f.quantization {
            Quantization::FullRange => true,
            Quantization::LimitedRange => false,
            Quantization::Default => matches!(f.colorspace, Colorspace::JPEG),
        };
        match (hd, full) {
            (false, false) => Yuv::BT601,
            (true, false) => Yuv::BT709,
            (false, true) => Yuv::BT601_FULL,
            (true, true) => Yuv::BT709_FULL,
        }
    }

    /// One pixel, into `o`'s blue, green and red.
    fn bgra(self, y: u8, u: u8, v: u8, o: &mut [u8]) {
        let c = self.y * (i32::from(y) - self.black);
        let (d, e) = (i32::from(u) - 128, i32::from(v) - 128);
        let clip = |x: i32| ((x + 128) >> 8).clamp(0, 255) as u8;
        o[0] = clip(c + self.bu * d);
        o[1] = clip(c - self.gu * d - self.gv * e);
        o[2] = clip(c + self.rv * e);
    }
}

/// YUYV (4:2:2: Y, U, Y, V for each two pixels) to BGRA.
fn yuyv(data: &[u8], l: Layout, m: Yuv) -> Result<Vec<u8>, String> {
    l.whole(data)?;
    let mut out = vec![255u8; l.width * l.height * 4];
    for (line, row) in data.chunks(l.stride).zip(out.chunks_exact_mut(l.width * 4)) {
        for (quad, o) in line[..l.width * 2].as_chunks::<4>().0.iter().zip(row.as_chunks_mut::<8>().0) {
            m.bgra(quad[0], quad[1], quad[3], &mut o[..4]);
            m.bgra(quad[2], quad[1], quad[3], &mut o[4..]);
        }
    }
    Ok(out)
}

/// NV12 (4:2:0: the luma plane, then U and V interleaved, a pair for each
/// 2 × 2 pixels) to BGRA, two pixels at a time as YUYV's are: indexed a
/// pixel at a time it took three times as long (5.4 ms a 1920 × 1080
/// frame on an M1 Pro core, against 1.8).
fn nv12(data: &[u8], l: Layout, m: Yuv) -> Result<Vec<u8>, String> {
    l.whole(data)?;
    let mut out = vec![255u8; l.width * l.height * 4];
    let (luma, chroma) = data.split_at(l.stride * l.height);
    for (y, row) in out.chunks_exact_mut(l.width * 4).enumerate() {
        let luma = &luma[y * l.stride..][..l.width];
        let uv = &chroma[y / 2 * l.stride..][..l.width];
        for ((ys, uv), o) in luma.as_chunks::<2>().0.iter().zip(uv.as_chunks::<2>().0).zip(row.as_chunks_mut::<8>().0) {
            m.bgra(ys[0], uv[0], uv[1], &mut o[..4]);
            m.bgra(ys[1], uv[0], uv[1], &mut o[4..]);
        }
    }
    Ok(out)
}

/// The stand-in's picture at `t` seconds: a soft gradient, a disc going
/// round, a bar sweeping (motion, so a recording has something to show).
fn pattern(w: u32, h: u32, t: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    let (cx, cy) = (w as f32 * (0.5 + 0.25 * (t * 1.7).cos()), h as f32 * (0.5 + 0.25 * (t * 1.7).sin()));
    let r = w.min(h) as f32 * 0.16;
    let bar = (t * 0.5).fract() * w as f32;
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32, y as f32);
            let mut c = [(60.0 + 120.0 * fx / w as f32) as u8, (90.0 + 60.0 * fy / h as f32) as u8, 150u8];
            if (fx - cx).hypot(fy - cy) < r {
                c = [70, 170, 250];
            }
            if (fx - bar).abs() < 3.0 {
                c = [240, 240, 240];
            }
            out.extend_from_slice(&[c[2], c[1], c[0], 255]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A sysfs and a /dev of a test's own, in a private folder.
    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Fixture {
            let dir = test_dir::new("olo-camera-");
            for d in ["sys/class/video4linux", "sys/bus/platform", "dev"] {
                std::fs::create_dir_all(dir.path().join(d)).unwrap();
            }
            Fixture { dir }
        }

        fn path(&self, p: &str) -> PathBuf {
            self.dir.path().join(p)
        }

        fn host(&self) -> Host {
            Host::at(self.path("sys").canonicalize().unwrap(), self.path("dev").canonicalize().unwrap())
        }

        fn file(&self, p: &str, text: &str) {
            std::fs::create_dir_all(self.path(p).parent().unwrap()).unwrap();
            std::fs::write(self.path(p), format!("{text}\n")).unwrap();
        }

        /// A USB device on `port` of the hub, with a camera on interface
        /// `interface`; the interface's folder.
        fn usb(&self, port: &str, serial: Option<&str>, interface: &str) -> String {
            let d = format!("sys/devices/pci0000:00/usb3/{port}");
            self.file(&format!("{d}/idVendor"), "046d");
            self.file(&format!("{d}/idProduct"), "085e");
            if let Some(serial) = serial {
                self.file(&format!("{d}/serial"), serial);
            }
            let i = format!("{d}/{port}:1.{}", interface.parse::<u32>().unwrap());
            self.file(&format!("{i}/bInterfaceNumber"), interface);
            i
        }

        /// Node `n` of `device` (a folder in the fixture), listed in
        /// `class/video4linux` as `listed`.
        fn node(&self, listed: &str, n: u32, device: &str, index: u32, name: Option<&str>) {
            self.node_in(listed, n, device, device, index, name);
        }

        /// The same, the node's folder in `in_`'s.
        fn node_in(&self, listed: &str, n: u32, in_: &str, device: &str, index: u32, name: Option<&str>) {
            let d = format!("{in_}/video4linux/video{n}");
            self.file(&format!("{d}/index"), &index.to_string());
            self.file(&format!("{d}/dev"), &format!("81:{n}"));
            if let Some(name) = name {
                self.file(&format!("{d}/name"), name);
            }
            symlink(self.path(device), self.path(&format!("{d}/device"))).unwrap();
            symlink(self.path(&d), self.path(&format!("sys/class/video4linux/{listed}"))).unwrap();
        }
    }

    #[test]
    fn sysfs_gives_each_camera_its_node_and_key() {
        let s = Fixture::new();
        // (The hub has ids too.)
        s.file("sys/devices/pci0000:00/usb3/idVendor", "1d6b");
        // The FaceTime camera in the computer, and its metadata node.
        let isp = "sys/devices/platform/soc/384000000.isp";
        std::fs::create_dir_all(s.path(isp)).unwrap();
        symlink(s.path("sys/bus/platform"), s.path(&format!("{isp}/subsystem"))).unwrap();
        s.node("video0", 0, isp, 0, Some("apple-isp"));
        s.node("video1", 1, isp, 1, None);
        // A webcam with a serial number, then the same webcam in another
        // port; the same model without one; a laptop's camera on its second
        // interface; a camera whose name has control characters in it.
        s.node("video2", 2, &s.usb("3-1", Some("A1B2 C3D4"), "00"), 0, None);
        s.node("video6", 6, &s.usb("3-4", Some("A1B2 C3D4"), "00"), 0, None);
        s.node("video4", 4, &s.usb("3-2", None, "00"), 0, None);
        s.node("video8", 8, &s.usb("3-3", Some("0001"), "02"), 0, None);
        s.node("video10", 10, &s.usb("3-5", None, "00"), 0, Some("USB\u{7}\u{061c} Cam\u{202e}era\u{1b}\u{2028}\u{2029}!"));
        // Not taken: names that aren't "video" and ASCII digits, a node in
        // class/video4linux that leads out of sysfs, and a node whose
        // device does.
        let elsewhere = "elsewhere/3-6:1.0";
        std::fs::create_dir_all(s.path(elsewhere)).unwrap();
        s.node("video+3", 3, &s.usb("3-7", None, "00"), 0, None);
        s.node("video\u{0663}", 13, &s.usb("3-8", None, "00"), 0, None);
        s.node("video12", 12, elsewhere, 0, None);
        s.node_in("video14", 14, &s.usb("3-9", None, "00"), elsewhere, 0, None);
        let listed: Vec<(String, String, Option<String>)> = nodes(&s.host()).into_iter().map(|n| (n.id, n.key, n.name)).collect();
        let want = |id: &str, key: &str, name: Option<&str>| (id.to_owned(), key.to_owned(), name.map(str::to_owned));
        assert_eq!(
            listed,
            [
                want("video0", "platform-384000000.isp", Some("apple-isp")),
                want("video2", "usb-046d-085e-A1B2_C3D4", None),
                want("video4", "usb-046d-085e-port-3-2", None),
                want("video6", "usb-046d-085e-A1B2_C3D4", None),
                want("video8", "usb-046d-085e-0001-if02", None),
                want("video10", "usb-046d-085e-port-3-5", Some("USB Camera!")),
            ]
        );
        assert_eq!(nodes(&s.host())[1].dev, libc::makedev(81, 2));
    }

    #[test]
    fn camera_listing_never_opens_link_targets() {
        use rustix::fs::inotify::{self, CreateFlags, WatchFlags};

        let outside = test_dir::new("outside-camera");
        let target = outside.path().join("not-a-camera");
        std::fs::write(&target, "OTHER").unwrap();
        let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
        inotify::add_watch(&watch, &target, WatchFlags::OPEN).unwrap();

        let s = Fixture::new();
        s.node("video0", 0, &s.usb("3-1", None, "00"), 0, None);
        symlink(&target, s.path("sys/devices/pci0000:00/usb3/3-1/serial")).unwrap();
        symlink(&target, s.path("dev/video0")).unwrap();
        let host = s.host();
        assert_eq!(nodes(&host)[0].key, "usb-046d-085e-port-3-1");
        assert!(listed(&host, &Source::Real).is_empty());
        let mut events = [0u8; 256];
        assert_eq!(rustix::io::read(&watch, &mut events[..]), Err(rustix::io::Errno::AGAIN));
    }

    #[test]
    fn the_stand_in_alone_touches_no_camera() {
        // A sysfs with a camera in it, which the stand-in mustn't read.
        let s = Fixture::new();
        s.node("video0", 0, &s.usb("3-1", Some("A1B2"), "00"), 0, Some("USB Camera"));
        let host = s.host();
        assert_eq!(listed(&host, &Source::One), [stand_in()]);
        for id in [None, Some("video0"), Some("usb-046d-085e-A1B2"), Some("USB Camera"), Some("anything")] {
            let cam = open_on(&host, &Source::One, id, (320, 240)).unwrap();
            assert_eq!((cam.info.key.as_str(), cam.format.as_str()), (FAKE, "fake"), "{id:?}");
        }
        assert_eq!(host.touched.get(), 0, "sysfs or /dev touched with the stand-in on");
        // It streams, and moves.
        let mut cam = open_on(&host, &Source::One, None, (320, 240)).unwrap();
        let (a, b) = (cam.frame().unwrap(), cam.frame().unwrap());
        assert_eq!(a.bgra.len(), 320 * 240 * 4);
        assert_ne!(a.bgra, b.bgra, "it moves");
        // (The count counts: without the stand-in, the same listing reads
        // sysfs, and finds no device in this /dev.)
        assert!(listed(&host, &Source::Real).is_empty());
        assert!(host.touched.get() > 0);
    }

    #[test]
    fn a_stand_in_never_writes_through_or_removes_another_marker() {
        let s = Fixture::new();
        s.file("cams/a", "Test Camera");
        let source = Source::Folder(s.path("cams"));
        let mark = s.path("cams/.a.streaming");
        s.file("other", "untouched");
        symlink(s.path("other"), &mark).unwrap();
        assert!(source.open(Some("a"), (320, 240)).is_err());
        assert_eq!(std::fs::read(s.path("other")).unwrap(), b"untouched\n");
        std::fs::remove_file(&mark).unwrap();
        let camera = source.open(Some("a"), (320, 240)).unwrap();
        std::fs::remove_file(&mark).unwrap();
        std::fs::write(&mark, b"replacement").unwrap();
        drop(camera);
        assert_eq!(std::fs::read(mark).unwrap(), b"replacement");
    }

    #[test]
    fn recording_camera_prefers_external_streams_only_at_start() {
        let s = Fixture::new();
        let host = s.host();
        let usb = |n, removable: &str, name| {
            let port = format!("3-1.{n}");
            let interface = s.usb(&port, None, "00");
            s.file(&format!("sys/devices/pci0000:00/usb3/{port}/removable"), removable);
            s.node(&format!("video{n}"), n, &interface, 0, Some(name));
        };
        s.file("sys/devices/pci0000:00/usb3/idVendor", "1d6b");
        s.file("sys/devices/pci0000:00/usb3/removable", "fixed");
        let record = |works: &[u32]| {
            let devices = discover(&host, |node| {
                let format = if node.number == 1 { *b"JUNK" } else { NV12 };
                Some((node.number, supported([format].into_iter())?, String::new()))
            });
            let mut tried = Vec::new();
            let orientation = |n: &u32| match n {
                4 => Some(0),
                5 => Some(1),
                6 | 7 | 10 => Some(2),
                8 => Some(99),
                _ => None,
            };
            let opened = start(&host, devices, None, orientation, |f| {
                tried.push(f.device);
                works.contains(&f.device).then_some(f.device).ok_or_else(|| Error::Busy { name: f.info.name.clone() })
            });
            (opened.ok(), tried)
        };
        usb(0, "fixed", "External Webcam");
        assert_eq!(record(&[0]), (Some(0), vec![0]));
        usb(1, "removable", "Unsupported");
        usb(2, "removable", "Built in");
        s.file("sys/devices/pci0000:00/usb3/3-1.2/3-1.2:1.0/removable", "fixed");
        usb(3, "unknown", "External USB Camera");
        usb(4, "removable", "Front");
        usb(5, "removable", "Back");
        usb(6, "fixed", "Conflicting");
        s.node("video7", 7, "sys/devices/virtual", 0, Some("External"));
        usb(8, "invalid", "Webcam");
        assert_eq!(record(&[0, 2]), (Some(2), vec![2]));
        s.file("sys/devices/pci0000:00/usb3/3-1.2/removable", "unknown");
        assert_eq!(record(&[0, 2, 3, 4, 5, 6, 7, 8]), (Some(0), vec![0]));
        s.file("sys/devices/pci0000:00/usb3/3-1.2/removable", "removable");
        let isp = "sys/devices/platform/isp";
        std::fs::create_dir_all(s.path(isp)).unwrap();
        symlink(s.path("sys/bus/platform"), s.path(&format!("{isp}/subsystem"))).unwrap();
        s.node("video10", 10, isp, 0, Some("Camera"));
        assert_eq!(record(&[0, 2, 10]), (Some(2), vec![2]));
        assert_eq!(record(&[0, 10]), (Some(10), vec![2, 10]));
        assert_eq!(record(&[0]), (Some(0), vec![2, 10, 0]));
        assert_eq!(record(&[]), (None, vec![2, 10, 0, 3, 4, 5, 6, 7, 8]));
        s.file("sys/devices/pci0000:00/usb3/3-1.0/removable", "removable");
        s.file("sys/devices/pci0000:00/usb3/3-1.2/removable", "fixed");
        assert_eq!(record(&[0, 2]), (Some(0), vec![0]));
    }

    #[test]
    fn recording_camera_is_chosen_by_key_then_node_then_name() {
        let s = Fixture::new();
        for (n, name) in [(0, "USB Camera"), (2, "USB Camera"), (4, "USB Camera (1)"), (6, "video0"), (8, "usb-046d-085e-SERIAL2")] {
            let usb = s.usb(&format!("3-{n}"), Some(&format!("SERIAL{n}")), "00");
            s.node(&format!("video{n}"), n, &usb, 0, Some(name));
        }
        let host = s.host();
        s.file("sys/devices/pci0000:00/usb3/3-2/removable", "removable");
        let list = || discover(&host, |n| Some((n.number, NV12, String::new())));
        let open = |id: &str| start(&host, list(), Some(id), |_| panic!("explicit choice queried orientation"), |f| Ok(f.device));
        let two = open("USB Camera").unwrap_err().to_string();
        assert!(two.contains("video0, video2") && !two.contains("SERIAL"), "{two}");
        assert_eq!(open("usb-046d-085e-SERIAL2"), Ok(2));
        assert_eq!(open("usb-046d-085e-SERIAL0"), Ok(0));
        assert_eq!(open("video0"), Ok(0));
        assert_eq!(open("USB Camera (1)"), Ok(4));
        assert_eq!(list().iter().take(3).map(|f| (f.device, f.info.name.as_str())).collect::<Vec<_>>(), [(0, "USB Camera (2)"), (2, "USB Camera (3)"), (4, "USB Camera (1)")]);
        assert_eq!(open("USB Camera (2)"), Ok(0));
        assert_eq!(open("USB Camera (3)"), Ok(2));
        let none = open("usb-046d-085e-SERIAL9").unwrap_err().to_string();
        assert!(!none.contains("SERIAL"), "{none}");
        let busy = start(&host, list(), Some("video0"), |_| None, |f| if f.device == 0 { Err(Error::Busy { name: f.info.name.clone() }) } else { Ok(f.device) });
        assert_eq!(busy.unwrap_err(), Error::Busy { name: "USB Camera (2)".into() });
    }

    /// The pixel at (`x`, `y`) of a BGRA frame `w` wide, as blue, green, red.
    fn px(out: &[u8], w: usize, x: usize, y: usize) -> [u8; 3] {
        out[(y * w + x) * 4..][..3].try_into().unwrap()
    }

    fn near(got: [u8; 3], want: [u8; 3]) -> bool {
        got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 3)
    }

    #[test]
    fn yuyv_rows_padded_and_the_driver_s_colours() {
        // Two rows of 2 pixels, each row 8 bytes: 4 of pixels, 4 of junk.
        // Black and white, then red.
        let frame = [16, 128, 235, 128, 0xee, 0xee, 0xee, 0xee, 81, 90, 81, 240];
        let out = yuyv(&frame, Layout::of(false, 2, 2, 8).unwrap(), Yuv::BT601).unwrap();
        assert_eq!([px(&out, 2, 0, 0), px(&out, 2, 1, 0)], [[0, 0, 0], [255, 255, 255]]);
        assert!(near(px(&out, 2, 0, 1), [0, 0, 255]) && near(px(&out, 2, 1, 1), [0, 0, 255]), "{out:?}");
        assert!(out.chunks(4).all(|p| p[3] == 255));
        // Red as each colour space and range the driver can give sends it,
        // read with the weights and range the format says.
        for (colorspace, quantization, yuv) in [
            (Colorspace::SMPTE170M, Quantization::Default, [81, 90, 240]),
            (Colorspace::Rec709, Quantization::Default, [63, 102, 240]),
            (Colorspace::Rec709, Quantization::FullRange, [54, 99, 255]),
            (Colorspace::SMPTE170M, Quantization::FullRange, [76, 85, 255]),
            (Colorspace::JPEG, Quantization::Default, [76, 85, 255]),
        ] {
            let mut f = v4l::Format::new(2, 2, FourCC::new(&NV12));
            (f.colorspace, f.quantization) = (colorspace, quantization);
            let [y, u, v] = yuv;
            let out = nv12(&[y, y, y, y, u, v], Layout::of(true, 2, 2, 0).unwrap(), Yuv::of(&f)).unwrap();
            assert!(near(px(&out, 2, 1, 1), [0, 0, 255]), "{colorspace:?} {quantization:?}: {:?}", px(&out, 2, 1, 1));
        }
        // (Full range reaches 0 and 255.)
        let full = nv12(&[0, 255, 0, 255, 128, 128], Layout::of(true, 2, 2, 0).unwrap(), Yuv::BT709_FULL).unwrap();
        assert_eq!([px(&full, 2, 0, 0), px(&full, 2, 1, 0)], [[0, 0, 0], [255, 255, 255]]);
    }

    #[test]
    fn nv12_colours_in_their_places() {
        // A 4 × 4 frame as Apple silicon's camera sends it: the luma plane,
        // then U and V for each 2 × 2 block. Red, blue on top; green, grey
        // below. Rows are 6 bytes for 4 pixels: the 2 over are junk.
        #[rustfmt::skip]
        let frame = [
            81, 81, 41, 41, 0xee, 0xee,
            81, 81, 41, 41, 0xee, 0xee,
            145, 145, 126, 126, 0xee, 0xee,
            145, 145, 126, 126, 0xee, 0xee,
            90, 240, 240, 110, 0xee, 0xee,
            54, 34, 128, 128, 0xee, 0xee,
        ];
        let out = nv12(&frame, Layout::of(true, 4, 4, 6).unwrap(), Yuv::BT601).unwrap();
        // (Blue, green, red.)
        for (x, y, want) in
            [(0, 0, [0, 0, 255]), (1, 1, [0, 0, 255]), (2, 0, [255, 0, 0]), (3, 1, [255, 0, 0]), (0, 2, [0, 255, 0]), (1, 3, [0, 255, 0]), (2, 2, [128, 128, 128]), (3, 3, [128, 128, 128])]
        {
            assert!(near(px(&out, 4, x, y), want), "({x}, {y}): {:?}, not {want:?}", px(&out, 4, x, y));
        }
    }

    #[test]
    fn frames_a_camera_cant_send_are_errors() {
        // Sizes and rows no frame can have, refused before anything is
        // allocated for them.
        for (nv12, w, h, stride) in
            [(false, 0, 480, 0), (false, 640, 0, 0), (false, 641, 480, 0), (true, 641, 480, 0), (true, 640, 481, 0), (false, 640, 480, 1279), (false, 1 << 16, 1 << 16, 0), (false, 640, 480, u32::MAX)]
        {
            assert!(Layout::of(nv12, w, h, stride).is_err(), "{w} × {h}, {stride} a row");
        }
        assert!(Layout::of(false, 640, 481, 0).is_ok(), "YUYV takes pixels in pairs across only");
        // A frame cut short is an error, never a picture with white below.
        let yuyv_2x2 = Layout::of(false, 2, 2, 8).unwrap();
        assert!(yuyv(&[16, 128, 235, 128, 0, 0, 0, 0, 81, 90], yuyv_2x2, Yuv::BT601).is_err());
        assert!(nv12(&[16, 16, 16, 16, 128], Layout::of(true, 2, 2, 0).unwrap(), Yuv::BT601).is_err());
        // (Its last row needn't have its padding.)
        assert!(yuyv(&[16, 128, 235, 128, 0, 0, 0, 0, 81, 90, 81, 240], yuyv_2x2, Yuv::BT601).is_ok());
    }

    #[test]
    fn picks_the_nearest_size() {
        let sizes = [(1920, 1080), (1280, 720), (640, 480), (320, 240)];
        assert_eq!(pick(&sizes, (640, 480)), (640, 480));
        assert_eq!(pick(&sizes, (600, 400)), (640, 480));
        assert_eq!(pick(&sizes, (4000, 3000)), (1920, 1080));
        assert_eq!(pick(&[], (640, 480)), (640, 480));
    }

    #[test]
    fn jpeg_frames_decode() {
        // An 8 × 8 red square, as a camera's MJPEG frame would be one.
        let f = jpeg(&RED_8X8).unwrap();
        assert_eq!((f.width, f.height), (8, 8));
        assert!(f.bgra[2] > 190 && f.bgra[0] < 70, "{:?}", &f.bgra[..4]);
    }

    /// An 8 × 8 JPEG of red (220, 20, 30), made with PIL.
    #[rustfmt::skip]
    const RED_8X8: [u8; 634] = [255, 216, 255, 224, 0, 16, 74, 70, 73, 70, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0, 255, 219, 0, 67, 0, 3, 2, 2, 3, 2, 2, 3, 3, 3, 3, 4, 3, 3, 4, 5, 8, 5, 5, 4, 4, 5, 10, 7, 7, 6, 8, 12, 10, 12, 12, 11, 10, 11, 11, 13, 14, 18, 16, 13, 14, 17, 14, 11, 11, 16, 22, 16, 17, 19, 20, 21, 21, 21, 12, 15, 23, 24, 22, 20, 24, 18, 20, 21, 20, 255, 219, 0, 67, 1, 3, 4, 4, 5, 4, 5, 9, 5, 5, 9, 20, 13, 11, 13, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 255, 192, 0, 17, 8, 0, 8, 0, 8, 3, 1, 34, 0, 2, 17, 1, 3, 17, 1, 255, 196, 0, 31, 0, 0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 255, 196, 0, 181, 16, 0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125, 1, 2, 3, 0, 4, 17, 5, 18, 33, 49, 65, 6, 19, 81, 97, 7, 34, 113, 20, 50, 129, 145, 161, 8, 35, 66, 177, 193, 21, 82, 209, 240, 36, 51, 98, 114, 130, 9, 10, 22, 23, 24, 25, 26, 37, 38, 39, 40, 41, 42, 52, 53, 54, 55, 56, 57, 58, 67, 68, 69, 70, 71, 72, 73, 74, 83, 84, 85, 86, 87, 88, 89, 90, 99, 100, 101, 102, 103, 104, 105, 106, 115, 116, 117, 118, 119, 120, 121, 122, 131, 132, 133, 134, 135, 136, 137, 138, 146, 147, 148, 149, 150, 151, 152, 153, 154, 162, 163, 164, 165, 166, 167, 168, 169, 170, 178, 179, 180, 181, 182, 183, 184, 185, 186, 194, 195, 196, 197, 198, 199, 200, 201, 202, 210, 211, 212, 213, 214, 215, 216, 217, 218, 225, 226, 227, 228, 229, 230, 231, 232, 233, 234, 241, 242, 243, 244, 245, 246, 247, 248, 249, 250, 255, 196, 0, 31, 1, 0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 255, 196, 0, 181, 17, 0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119, 0, 1, 2, 3, 17, 4, 5, 33, 49, 6, 18, 65, 81, 7, 97, 113, 19, 34, 50, 129, 8, 20, 66, 145, 161, 177, 193, 9, 35, 51, 82, 240, 21, 98, 114, 209, 10, 22, 36, 52, 225, 37, 241, 23, 24, 25, 26, 38, 39, 40, 41, 42, 53, 54, 55, 56, 57, 58, 67, 68, 69, 70, 71, 72, 73, 74, 83, 84, 85, 86, 87, 88, 89, 90, 99, 100, 101, 102, 103, 104, 105, 106, 115, 116, 117, 118, 119, 120, 121, 122, 130, 131, 132, 133, 134, 135, 136, 137, 138, 146, 147, 148, 149, 150, 151, 152, 153, 154, 162, 163, 164, 165, 166, 167, 168, 169, 170, 178, 179, 180, 181, 182, 183, 184, 185, 186, 194, 195, 196, 197, 198, 199, 200, 201, 202, 210, 211, 212, 213, 214, 215, 216, 217, 218, 226, 227, 228, 229, 230, 231, 232, 233, 234, 242, 243, 244, 245, 246, 247, 248, 249, 250, 255, 218, 0, 12, 3, 1, 0, 2, 17, 3, 17, 0, 63, 0, 240, 42, 40, 162, 191, 50, 63, 208, 131, 255, 217];
}
