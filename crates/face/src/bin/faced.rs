//! olo-faced: face unlock's service, as root, on the system bus as
//! `org.olo.Face1` (systemd starts it when it's first asked).
//!
//!   olo-faced serve [--bus ADDRESS] [--root DIR] [--models DIR] [--camera-dir DIR]
//!   olo-faced install --models DIR --pam FILE     (root)
//!   olo-faced uninstall                           (root)
//!
//! It alone opens the infrared camera, runs the models and keeps each
//! person's enrolled face (`/var/lib/olo-face/UID.json`, root's only), so
//! nothing running as the person can read the faces or skip the look.
//! Who asks is known from the bus (`GetConnectionUnixUser`): a person
//! may ask about themselves, root (sudo's and polkit's PAM module) about
//! anyone. Enrolling and forgetting take the account password (checked
//! through PAM), so something running as the person can't put its own
//! face in. The camera is opened for a look and closed after it.
//!
//! `--bus`, `--root`, `--camera-dir` are for tests (a private bus, a
//! folder for the faces, pictures for frames); `--camera-dir` exists only
//! on the command line, never in the environment.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use olo_face::{camera, emitter, look, model::Models};

const NAME: &str = "org.olo.Face1";
const PATH: &str = "/org/olo/Face1";
const INSTALLED: &str = "/usr/local/libexec/olo-faced";
const MODELS: &str = "/usr/local/share/olo/face";
const MODEL_FILES: [&str; 2] = ["yunet.onnx", "sface.onnx"];

// Debian names the module directory after the target ABI. On other
// layouts we can still look beside pam_unix.so in lib64 or lib.
fn pam_dirs() -> Vec<String> {
    let arch = match std::env::consts::ARCH {
        "x86_64" if cfg!(target_pointer_width = "32") => "x86_64-linux-gnux32",
        "x86_64" => "x86_64-linux-gnu",
        "x86" => "i386-linux-gnu",
        "aarch64" => "aarch64-linux-gnu",
        "arm" if cfg!(target_abi = "eabihf") => "arm-linux-gnueabihf",
        "arm" => "arm-linux-gnueabi",
        "powerpc64" if cfg!(target_endian = "little") => "powerpc64le-linux-gnu",
        "powerpc64" => "powerpc64-linux-gnu",
        "powerpc" => "powerpc-linux-gnu",
        "riscv64" => "riscv64-linux-gnu",
        "loongarch64" => "loongarch64-linux-gnu",
        "s390x" => "s390x-linux-gnu",
        "mips64" if cfg!(target_endian = "little") => "mips64el-linux-gnuabi64",
        "mips" if cfg!(target_endian = "little") => "mipsel-linux-gnu",
        "sparc64" => "sparc64-linux-gnu",
        _ => "",
    };
    let mut dirs = vec!["/usr/lib64/security".into()];
    if !arch.is_empty() {
        dirs.push(format!("/usr/lib/{arch}/security"));
        dirs.push(format!("/lib/{arch}/security"));
    }
    dirs.push("/usr/lib/security".into());
    dirs
}

/// Where this system's PAM finds its modules: the folder that holds
/// pam_unix.so, which every PAM has.
fn pam_module_in(root: &Path) -> Option<PathBuf> {
    pam_dirs().iter().map(|d| root.join(d.trim_start_matches('/'))).find(|d| d.join("pam_unix.so").is_file()).map(|d| d.join("pam_olo_face.so"))
}

fn pam_module() -> Result<String, String> {
    pam_module_in(Path::new("/")).map(|p| p.to_string_lossy().into_owned()).ok_or_else(|| "Couldn’t find the PAM module folder containing pam_unix.so.".into())
}
const PAM_LINE: &str = "auth       sufficient   pam_olo_face.so   # Olo: face unlock";
const UNIT_FILE: &str = "/etc/systemd/system/olo-faced.service";
const UNIT: &str = "# Olo: face unlock's service (Preferences ▸ Security).
[Unit]
Description=Olo: face unlock

[Service]
Type=dbus
BusName=org.olo.Face1
ExecStart=/usr/local/libexec/olo-faced serve
";
const ACTIVATION_FILE: &str = "/usr/share/dbus-1/system-services/org.olo.Face1.service";
const ACTIVATION: &str = "# Olo: face unlock's service, started when first asked.
[D-BUS Service]
Name=org.olo.Face1
Exec=/usr/local/libexec/olo-faced serve
User=root
SystemdService=olo-faced.service
";
const POLICY_FILE: &str = "/etc/dbus-1/system.d/org.olo.Face1.conf";
const POLICY: &str = r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-BUS Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<!-- Olo: face unlock. Root owns the name; anyone may ask (the service
     checks who's asking, and about whom). -->
<busconfig>
  <policy user="root">
    <allow own="org.olo.Face1"/>
  </policy>
  <policy context="default">
    <allow send_destination="org.olo.Face1"/>
  </policy>
</busconfig>
"#;
/// The PAM services a look stands for the password in.
const PAM_SERVICES: [(&str, &str); 2] = [("/etc/pam.d/sudo", "/usr/lib/pam.d/sudo"), ("/etc/pam.d/polkit-1", "/usr/lib/pam.d/polkit-1")];

struct Face {
    root: PathBuf,
    models_dir: PathBuf,
    fake: Option<PathBuf>,
    models: Mutex<Option<Arc<Models>>>,
    /// One look at a time (the camera is one).
    camera: Mutex<()>,
}

impl Face {
    fn models(&self) -> Result<Arc<Models>, String> {
        let mut m = self.models.lock().unwrap();
        if m.is_none() {
            *m = Some(Arc::new(Models::load(&self.models_dir)?));
        }
        Ok(m.clone().expect("loaded"))
    }

    fn file(&self, uid: u32) -> PathBuf {
        self.root.join(format!("{uid}.json"))
    }

    fn enrolled(&self, uid: u32) -> Option<look::Enrolled> {
        serde_json::from_slice(&std::fs::read(self.file(uid)).ok()?).ok()
    }

    fn emitters(&self) -> Vec<emitter::Emitter> {
        std::fs::read(self.root.join("emitters.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// The camera, open, its emitter lit if one was found for it.
    fn open(&self) -> Result<Box<dyn camera::Frames + Send>, String> {
        if let Some(dir) = &self.fake {
            return camera::open(Some(dir)).map_err(|e| e.to_string());
        }
        let dev = camera::infrared().into_iter().next().ok_or("no infrared camera")?;
        let cam = camera::Camera::open(&dev).map_err(|e| format!("{}: {e}", dev.display()))?;
        let id = camera_id(&dev);
        if let Some(e) = self.emitters().into_iter().find(|e| e.camera == id) {
            let _ = emitter::set(cam.fd(), e.unit, e.selector, &e.value);
        }
        Ok(Box::new(cam))
    }

    /// Find the camera's emitter if it isn't lit and none is known.
    fn light(&self) -> Result<(), String> {
        if self.fake.is_some() {
            return Ok(());
        }
        let dev = camera::infrared().into_iter().next().ok_or("no infrared camera")?;
        let id = camera_id(&dev);
        let mut known = self.emitters();
        if known.iter().any(|e| e.camera == id) {
            return Ok(());
        }
        let mut cam = camera::Camera::open(&dev).map_err(|e| e.to_string())?;
        let iface = camera::usb_interface(&dev).ok_or("the camera's interface")?;
        let fd = cam.fd().try_clone().map_err(|e| e.to_string())?;
        if let Some(e) = emitter::find(&fd, &mut cam, &iface, &id, &|s| tracing::info!("emitter: {s}")) {
            known.push(e);
            write_private(&self.root.join("emitters.json"), &serde_json::to_vec_pretty(&known).unwrap_or_default())?;
        }
        Ok(())
    }
}

/// A camera node's USB vendor and product ("04f2:b8b3").
fn camera_id(dev: &Path) -> String {
    let Some(iface) = camera::usb_interface(dev) else { return String::new() };
    let Some(usb) = iface.parent() else { return String::new() };
    let read = |f: &str| std::fs::read_to_string(usb.join(f)).map(|s| s.trim().to_owned()).unwrap_or_default();
    format!("{}:{}", read("idVendor"), read("idProduct"))
}

fn write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
    f.write_all(data).and_then(|_| f.sync_all()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// A user's uid, by name.
fn uid_of(user: &str) -> Option<u32> {
    let c = std::ffi::CString::new(user).ok()?;
    // SAFETY: getpwnam's entry is read at once.
    let p = unsafe { libc::getpwnam(c.as_ptr()) };
    (!p.is_null()).then(|| unsafe { (*p).pw_uid })
}

/// Whether the message's sender may ask about `user`: root, or `user`.
async fn allowed(conn: &zbus::Connection, hdr: &zbus::message::Header<'_>, user: &str) -> Result<u32, zbus::fdo::Error> {
    let sender = hdr.sender().ok_or_else(|| zbus::fdo::Error::AccessDenied("who's asking?".into()))?;
    let dbus = zbus::fdo::DBusProxy::new(conn).await?;
    let caller = dbus.get_connection_unix_user(zbus::names::BusName::Unique(sender.clone())).await?;
    let uid = uid_of(user).ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no user {user}")))?;
    if caller != 0 && caller != uid {
        return Err(zbus::fdo::Error::AccessDenied("only about yourself".into()));
    }
    Ok(uid)
}

/// `work` on a thread of its own (the camera and the models block).
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(work());
    });
    rx.recv().await.expect("the work's answer")
}

struct Service {
    face: Arc<Face>,
}

#[zbus::interface(name = "org.olo.Face1")]
impl Service {
    /// What there is for `user`, as JSON: a camera, a face enrolled.
    async fn status(&self, user: String, #[zbus(header)] hdr: zbus::message::Header<'_>, #[zbus(connection)] conn: &zbus::Connection) -> zbus::fdo::Result<String> {
        let uid = allowed(conn, &hdr, &user).await?;
        let camera = self.face.fake.is_some() || !camera::infrared().is_empty();
        let enrolled = self.face.enrolled(uid).map_or(0, |e| e.faces.len());
        Ok(serde_json::json!({ "camera": camera, "enrolled": enrolled }).to_string())
    }

    /// Look for `user`'s face for up to `timeout_ms`: "match",
    /// "no-match", "no-face", "flat", "not-enrolled", "no-camera".
    async fn verify(&self, user: String, timeout_ms: u32, #[zbus(header)] hdr: zbus::message::Header<'_>, #[zbus(connection)] conn: &zbus::Connection) -> zbus::fdo::Result<String> {
        let uid = allowed(conn, &hdr, &user).await?;
        let face = self.face.clone();
        let limit = Duration::from_millis(timeout_ms.clamp(500, 10_000) as u64);
        Ok(blocking(move || {
            let Some(enrolled) = face.enrolled(uid) else { return "not-enrolled".to_owned() };
            let _one = face.camera.lock().unwrap();
            let models = match face.models() {
                Ok(m) => m,
                Err(e) => return format!("error: {e}"),
            };
            let mut frames = match face.open() {
                Ok(f) => f,
                Err(e) => {
                    tracing::info!("verify: {e}");
                    return "no-camera".to_owned();
                }
            };
            let outcome = look::verify(&mut *frames, &models, &enrolled, limit);
            tracing::info!(uid, ?outcome, "verify");
            match outcome {
                look::Outcome::Match(_) => "match",
                look::Outcome::NoMatch(_) => "no-match",
                look::Outcome::NoFace => "no-face",
                look::Outcome::Flat => "flat",
            }
            .to_owned()
        })
        .await)
    }

    /// Enrol `user`'s face (their password first): "enrolled",
    /// "wrong-password", "no-face", "no-camera". `Progress` says how many
    /// looks so far.
    async fn enroll(
        &self,
        user: String,
        password: String,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::fdo::Result<String> {
        let uid = allowed(conn, &hdr, &user).await?;
        let face = self.face.clone();
        let user_name = user.clone();
        let (tx, rx) = async_channel::unbounded::<usize>();
        let work = blocking(move || {
            if olo_system::auth::check_password(&user, &password).is_err() {
                return "wrong-password".to_owned();
            }
            drop(password);
            let _one = face.camera.lock().unwrap();
            let models = match face.models() {
                Ok(m) => m,
                Err(e) => return format!("error: {e}"),
            };
            if let Err(e) = face.light() {
                tracing::info!("enroll: the emitter: {e}");
            }
            let mut frames = match face.open() {
                Ok(f) => f,
                Err(e) => {
                    tracing::info!("enroll: {e}");
                    return "no-camera".to_owned();
                }
            };
            match look::enrol(&mut *frames, &models, Duration::from_secs(20), &|n| {
                let _ = tx.send_blocking(n);
            }) {
                Some(e) => match write_private(&face.file(uid), &serde_json::to_vec(&e).unwrap_or_default()) {
                    Ok(()) => "enrolled".to_owned(),
                    Err(e) => format!("error: {e}"),
                },
                None => "no-face".to_owned(),
            }
        });
        let progress = async {
            while let Ok(n) = rx.recv().await {
                let _ = Service::progress(&emitter, &user_name, n as u32, look::ENROL as u32).await;
            }
        };
        let (result, ()) = futures_join(work, progress).await;
        Ok(result)
    }

    /// Forget `user`'s face (their password first).
    async fn forget(&self, user: String, password: String, #[zbus(header)] hdr: zbus::message::Header<'_>, #[zbus(connection)] conn: &zbus::Connection) -> zbus::fdo::Result<String> {
        let uid = allowed(conn, &hdr, &user).await?;
        let face = self.face.clone();
        Ok(blocking(move || {
            if olo_system::auth::check_password(&user, &password).is_err() {
                return "wrong-password".to_owned();
            }
            match std::fs::remove_file(face.file(uid)) {
                Ok(()) => "forgotten".to_owned(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => "forgotten".to_owned(),
                Err(e) => format!("error: {e}"),
            }
        })
        .await)
    }

    #[zbus(signal)]
    async fn progress(emitter: &zbus::object_server::SignalEmitter<'_>, user: &str, got: u32, of: u32) -> zbus::Result<()>;
}

/// Both futures, to their ends.
async fn futures_join<A: std::future::Future, B: std::future::Future>(a: A, b: B) -> (A::Output, B::Output) {
    let mut a = std::pin::pin!(a);
    let mut b = std::pin::pin!(b);
    let (mut ra, mut rb) = (None, None);
    std::future::poll_fn(|cx| {
        if ra.is_none()
            && let std::task::Poll::Ready(v) = a.as_mut().poll(cx)
        {
            ra = Some(v);
        }
        if rb.is_none()
            && let std::task::Poll::Ready(v) = b.as_mut().poll(cx)
        {
            rb = Some(v);
        }
        if ra.is_some() && rb.is_some() { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }
    })
    .await;
    (ra.expect("a"), rb.expect("b"))
}

fn serve(args: &[String]) -> i32 {
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let face = Arc::new(Face {
        root: arg("--root").map_or_else(|| PathBuf::from("/var/lib/olo-face"), PathBuf::from),
        models_dir: arg("--models").map_or_else(|| PathBuf::from(MODELS), PathBuf::from),
        fake: arg("--camera-dir").map(PathBuf::from),
        models: Mutex::new(None),
        camera: Mutex::new(()),
    });
    let builder = match arg("--bus") {
        Some(a) => zbus::blocking::connection::Builder::address(a.as_str()),
        None => zbus::blocking::connection::Builder::system(),
    };
    let conn = match builder.and_then(|b| b.name(NAME)).and_then(|b| b.serve_at(PATH, Service { face })).and_then(|b| b.build()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("olo-faced: {e}");
            return 1;
        }
    };
    tracing::info!("serving {NAME}");
    let _keep = conn;
    loop {
        std::thread::park();
    }
}

/// Move an earlier installation's entry ahead of the password prompt.
/// Keep the rest of the file byte for byte, including comments and tabs.
fn with_line(text: &str) -> String {
    let mut out = without_line(text);
    let mut offset = 0;
    for line in out.split_inclusive('\n') {
        let mut fields = line.split_ascii_whitespace();
        match fields.next() {
            Some("auth" | "-auth") => break,
            Some("@include") if fields.next() == Some("common-auth") => break,
            _ => offset += line.len(),
        }
    }
    if offset == out.len() && !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
        offset += 1;
    }
    out.insert_str(offset, &format!("{PAM_LINE}\n"));
    out
}

fn without_line(text: &str) -> String {
    text.split_inclusive('\n').filter(|l| l.trim_end_matches(['\r', '\n']) != PAM_LINE).collect()
}

/// A local stack takes precedence. Only install can create a local
/// copy from the vendor stack. Never edit the vendor file itself.
fn update_stack(local: &Path, vendor: Option<&Path>) -> std::io::Result<()> {
    use std::fs::{self, File};
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::fs::{MetadataExt, fchown};

    let mut file = match fs::symlink_metadata(local) {
        Ok(meta) if meta.is_file() => File::open(local)?,
        Ok(_) => return Err(std::io::Error::other("expected a regular PAM file")),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let Some(path) = vendor else { return Ok(()) };
            match File::open(path) {
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                result => result?,
            }
        }
        Err(e) => return Err(e),
    };
    let mut original = String::new();
    file.read_to_string(&mut original)?;
    let contents = if vendor.is_some() { with_line(&original) } else { without_line(&original) };
    if contents == original {
        return Ok(());
    }

    let meta = file.metadata()?;
    let mut tmp = tempfile::NamedTempFile::new_in(local.parent().unwrap())?;
    tmp.write_all(contents.as_bytes())?;
    fchown(tmp.as_file(), Some(meta.uid()), Some(meta.gid()))?;
    tmp.as_file().set_permissions(meta.permissions())?;
    tmp.as_file().sync_all()?;
    tmp.persist(local)?;
    Ok(())
}

fn install(args: &[String]) -> Result<(), String> {
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let models = PathBuf::from(arg("--models").ok_or("--models DIR")?);
    let pam = PathBuf::from(arg("--pam").ok_or("--pam FILE")?);
    let module = pam_module()?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let copy = |from: &Path, to: &str, mode: u32| -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        if let Some(d) = Path::new(to).parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let tmp = format!("{to}.olo-new");
        std::fs::copy(from, &tmp).map_err(|e| format!("{} → {to}: {e}", from.display()))?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, to).map_err(|e| format!("{to}: {e}"))
    };
    let write = |to: &str, text: &str| -> Result<(), String> {
        if let Some(d) = Path::new(to).parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        std::fs::write(to, text).map_err(|e| format!("{to}: {e}"))
    };
    copy(&exe, INSTALLED, 0o755)?;
    for m in MODEL_FILES {
        copy(&models.join(m), &format!("{MODELS}/{m}"), 0o644)?;
    }
    copy(&pam, &module, 0o755)?;
    write(UNIT_FILE, UNIT)?;
    write(ACTIVATION_FILE, ACTIVATION)?;
    write(POLICY_FILE, POLICY)?;
    // The look before the password: a service's own file (or, where only
    // the distribution's is, a copy of it in /etc, which wins).
    for (own, vendor) in PAM_SERVICES {
        update_stack(Path::new(own), Some(Path::new(vendor))).map_err(|e| format!("{own}: {e}"))?;
    }
    olo_system::systemd::reload().map_err(|e| format!("systemd: {e}"))?;
    reload_bus();
    Ok(())
}

fn remove_models(dir: &Path) -> std::io::Result<()> {
    use std::io::ErrorKind;

    // The administrator may have replaced the model directory with a link.
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if !meta.is_dir() => return Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        _ => {}
    }
    for name in MODEL_FILES {
        match std::fs::remove_file(dir.join(name)) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    match std::fs::remove_dir(dir) {
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty) => Ok(()),
        result => result,
    }
}

fn uninstall() -> Result<(), String> {
    for (own, _) in PAM_SERVICES {
        update_stack(Path::new(own), None).map_err(|e| format!("{own}: {e}"))?;
    }
    let _ = olo_system::systemd::start_stop("olo-faced.service", false);
    // Older versions always installed in lib64. A distribution upgrade
    // can also move pam_unix.so while leaving our module behind.
    let modules: Vec<_> = pam_dirs().into_iter().map(|dir| format!("{dir}/pam_olo_face.so")).collect();
    for f in [UNIT_FILE, ACTIVATION_FILE, POLICY_FILE, INSTALLED].into_iter().chain(modules.iter().map(String::as_str)) {
        match std::fs::remove_file(f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{f}: {e}")),
            _ => {}
        }
    }
    finish_uninstall(Path::new(MODELS), olo_system::systemd::reload, reload_bus)
}

fn finish_uninstall(dir: &Path, reload_units: impl FnOnce() -> olo_system::Result<()>, reload_policy: impl FnOnce()) -> Result<(), String> {
    // The unit and bus files are already gone. Both services need to
    // read their configuration again even if a model could not be removed.
    let models = remove_models(dir);
    let units = reload_units();
    reload_policy();
    units.map_err(|e| format!("systemd: {e}"))?;
    models.map_err(|e| format!("{}: {e}", dir.display()))
}

/// The bus reads its policy again (the new name's).
fn reload_bus() {
    if let Ok(c) = zbus::blocking::Connection::system() {
        let _ = c.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "ReloadConfig", &());
    }
}

fn main() {
    olo_crash::install();
    tracing_subscriber_init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("serve") => serve(&args[1..]),
        Some("install") => match install(&args[1..]) {
            Ok(()) => 0,
            Err(e) => {
                println!("error: {e}");
                1
            }
        },
        Some("uninstall") => match uninstall() {
            Ok(()) => 0,
            Err(e) => {
                println!("error: {e}");
                1
            }
        },
        _ => {
            eprintln!("usage: olo-faced serve [--bus ADDRESS] [--root DIR] [--models DIR] [--camera-dir DIR] | install --models DIR --pam FILE | uninstall");
            2
        }
    };
    std::process::exit(code);
}

/// Its log to stderr (the journal, under systemd).
fn tracing_subscriber_init() {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())).with_target(false).try_init();
}

#[cfg(test)]
#[path = "../../../../tools/dev/test_dir.rs"]
mod test_dir;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_leaves_other_files_alone() {
        use std::fs;

        let root = test_dir::new("face-");
        let dir = root.path().join(MODELS.trim_start_matches('/'));
        fs::create_dir_all(&dir).unwrap();
        for name in ["yunet.onnx", "sface.onnx"] {
            fs::write(dir.join(name), b"model").unwrap();
        }
        let extra = dir.join("local.onnx");
        fs::write(&extra, b"keep").unwrap();
        remove_models(&dir).unwrap();
        assert_eq!(fs::read(&extra).expect("Remove deleted a local model"), b"keep");
        assert!(!dir.join("yunet.onnx").exists());
        assert!(!dir.join("sface.onnx").exists());

        fs::remove_file(extra).unwrap();
        remove_models(&dir).unwrap();
        assert!(!dir.exists());
        remove_models(&dir).unwrap();

        let other = root.path().join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("sface.onnx"), b"keep").unwrap();
        std::os::unix::fs::symlink(&other, &dir).unwrap();
        remove_models(&dir).unwrap();
        assert!(dir.is_symlink());
        assert_eq!(fs::read(other.join("sface.onnx")).unwrap(), b"keep");

        // A directory in place of a model makes unlink fail even as root.
        let blocked = root.path().join("blocked");
        fs::create_dir_all(blocked.join("yunet.onnx")).unwrap();
        let (mut units, mut policy) = (false, false);
        let result = finish_uninstall(
            &blocked,
            || {
                units = true;
                Ok(())
            },
            || policy = true,
        );
        assert!(result.is_err());
        assert!(units && policy, "model removal failed before the service definitions were reloaded");
    }

    #[test]
    fn the_pam_module_goes_where_this_systems_pam_looks() {
        for dir in [
            "usr/lib64/security",
            "usr/lib/security",
            #[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
            "usr/lib/x86_64-linux-gnu/security",
            #[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
            "lib/x86_64-linux-gnu/security",
            #[cfg(target_arch = "aarch64")]
            "usr/lib/aarch64-linux-gnu/security",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let folder = root.join(dir);
            std::fs::create_dir_all(&folder).unwrap();
            assert_eq!(pam_module_in(root), None);
            std::fs::write(folder.join("pam_unix.so"), b"").unwrap();
            assert_eq!(pam_module_in(root), Some(folder.join("pam_olo_face.so")));
        }
    }

    #[test]
    fn pam_lines_in_and_out() {
        let sudo = "#%PAM-1.0\nauth       include      system-auth\naccount    include      system-auth\n";
        let with = with_line(sudo);
        assert_eq!(with.lines().nth(1), Some(PAM_LINE));
        assert_eq!(with_line(&with), with);
        assert_eq!(without_line(&with), sudo);
        // Debian's and Ubuntu's: no auth line of its own, only the include,
        // and an install that had put the line last, after it.
        let debian = "#%PAM-1.0\nsession    required   pam_limits.so\n@include common-auth\n@include common-account\n";
        let with = with_line(debian);
        assert_eq!(with.lines().nth(2), Some(PAM_LINE));
        assert_eq!(with_line(&(debian.to_owned() + PAM_LINE + "\n")), with);
        assert_eq!(without_line(&with), debian);
    }

    #[test]
    fn install_and_remove_preserve_the_administrators_stack() {
        use std::fs;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let tmp = tempfile::tempdir().unwrap();
        let vendor = tmp.path().join("vendor");
        let local = tmp.path().join("sudo");
        let header = "# pam_olo_face.so was installed manually\n@include common-auth-extra\n";
        let auth = "  @include\tcommon-auth\nauth optional pam_olo_face.so # local\n";
        let original = format!("{header}{auth}");
        fs::write(&vendor, format!("{original}{PAM_LINE}\n")).unwrap();
        fs::set_permissions(&vendor, fs::Permissions::from_mode(0o640)).unwrap();
        update_stack(&local, Some(&vendor)).unwrap();
        let before = fs::metadata(&local).unwrap();
        assert_eq!(before.mode() & 0o777, 0o640);
        assert_eq!(fs::read_to_string(&local).unwrap(), format!("{header}{PAM_LINE}\n{auth}"));
        update_stack(&local, Some(&vendor)).unwrap();
        assert_eq!(before.ino(), fs::metadata(&local).unwrap().ino());
        let admin = "auth sufficient pam_olo_face.so # added locally";
        fs::write(&local, format!("{original}{PAM_LINE}\n{admin}")).unwrap();
        update_stack(&local, None).unwrap();
        assert_eq!(fs::read_to_string(&local).unwrap(), format!("{original}{admin}"));
        assert_eq!(fs::read_to_string(&vendor).unwrap(), format!("{original}{PAM_LINE}\n"));
    }
}
