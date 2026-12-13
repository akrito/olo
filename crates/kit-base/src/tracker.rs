//! Open in Tracker, the one way every app shows a folder, or a file in its
//! folder, in Tracker — locally or on a Rex host (`rex://HOST/PATH`).
//!
//! Wherever something has a folder or file behind it (a Terminal or Rex tab's
//! working folder, a document, a picture), its context menu, and its File/Pane
//! menu where it has one, offers [`LABEL`] (command [`COMMAND`]), which calls
//! [`open`] or [`open_uri`].

use std::{
    io,
    path::{Path, PathBuf},
};

/// The item's label, the same everywhere.
pub const LABEL: &str = "Open in Tracker";
/// Its menu command.
pub const COMMAND: &str = "open-in-tracker";
/// URI prefix for a path on a Rex host.
pub const REX_SCHEME: &str = "rex://";
/// URI prefix for a path in the home of an Olo Agent Armada host, as its file manager in
/// the Armada app shows one (`armada://HOST/~/PATH`): reached through that app alone.
pub const ARMADA_SCHEME: &str = "armada://";

/// Whose a remote path is: Olo Rex's hosts (`rex://`), or Olo Agent Armada's
/// (`armada://`, a host's home, in the Armada app).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteScheme {
    #[default]
    Rex,
    Armada,
}

impl RemoteScheme {
    /// Its URI prefix.
    pub fn prefix(self) -> &'static str {
        match self {
            RemoteScheme::Rex => REX_SCHEME,
            RemoteScheme::Armada => ARMADA_SCHEME,
        }
    }
}
/// Reserved host name addressing files on this Olo desktop (`rex://local/…`).
pub const LOCAL_HOST: &str = "local";

/// A canonical path on a Rex host (`rex://HOST/PATH`), or on this desktop
/// when `host` is [`LOCAL_HOST`] (`rex://local/PATH`); or, its `scheme` said so,
/// in an Olo Agent Armada host's home (`armada://HOST/~/PATH`).
///
/// `host` is the host's label (or id) as Rex knows it; `path` is either `"~"` /
/// `"~/..."` (resolved against the host account's `$HOME`) or an absolute path
/// starting with `/` (no trailing `/` except `"/"`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RexPath {
    pub host: String,
    pub path: String,
    /// Rex's (all but the Armada app's file manager's).
    pub scheme: RemoteScheme,
}

impl RexPath {
    /// Parse a `rex://HOST/PATH` URI. Accepts `rex://HOST` (as `/`),
    /// `rex://HOST/~/sub` (keeps `~/sub`), percent-encoded host labels, and
    /// percent-encoded path characters (e.g. `%20` for spaces).
    pub fn parse(raw: &str) -> Option<Self> {
        Self::parse_with(raw, RemoteScheme::Rex)
    }

    /// [`RexPath::parse`] of either scheme: a `rex://` URI, or an `armada://` one.
    pub fn parse_remote(raw: &str) -> Option<Self> {
        Self::parse_with(raw, RemoteScheme::Rex).or_else(|| Self::parse_with(raw, RemoteScheme::Armada))
    }

    fn parse_with(raw: &str, scheme: RemoteScheme) -> Option<Self> {
        let rest = raw.trim().strip_prefix(scheme.prefix())?;
        if rest.is_empty() {
            return None;
        }
        let (host_enc, tail) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let host = percent_decode(host_enc);
        if host.is_empty() {
            return None;
        }
        let decoded_tail = percent_decode(tail);
        let path = normalize_remote_path(&decoded_tail);
        Some(Self { host, path, scheme })
    }

    /// Construct a `rex://local/…` URI for an absolute local path on this desktop.
    pub fn local(path: &Path) -> Self {
        Self::new(LOCAL_HOST, path.to_string_lossy().as_ref())
    }

    /// True if this URI refers to this local desktop (`rex://local/…`).
    pub fn is_local(&self) -> bool {
        self.scheme == RemoteScheme::Rex && self.host.eq_ignore_ascii_case(LOCAL_HOST)
    }

    /// Resolve a `rex://local/…` URI to its local filesystem path on this desktop.
    pub fn local_path(&self) -> Option<PathBuf> {
        if !self.is_local() {
            return None;
        }
        if self.path == "~" {
            return Some(std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/")));
        }
        if let Some(rest) = self.path.strip_prefix("~/") {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
            return Some(home.join(rest));
        }
        Some(PathBuf::from(&self.path))
    }

    /// Parse a `Path` if it holds a `rex://HOST/PATH` URI.
    pub fn from_path(p: &Path) -> Option<Self> {
        p.to_str().and_then(Self::parse)
    }

    /// True if `p` is a `rex://` URI (including the bare `"rex://"` host root).
    pub fn is_rex(p: &Path) -> bool {
        p.to_str().is_some_and(|s| s.starts_with(REX_SCHEME))
    }

    /// [`RexPath::from_path`] of either scheme ([`RexPath::parse_remote`]).
    pub fn from_remote_path(p: &Path) -> Option<Self> {
        p.to_str().and_then(Self::parse_remote)
    }

    /// True if `p` is a remote URI of either scheme (`rex://`, `armada://`).
    pub fn is_remote_path(p: &Path) -> bool {
        p.to_str().is_some_and(|s| s.starts_with(REX_SCHEME) || s.starts_with(ARMADA_SCHEME))
    }

    /// The same path, of `scheme`.
    pub fn with_scheme(mut self, scheme: RemoteScheme) -> Self {
        self.scheme = scheme;
        self
    }

    /// Construct a `RexPath` from a host label and a path on that host.
    /// Every path keeps its exact characters, absolute, home-relative
    /// (`~/notes `) or relative alike: a folder's name can end in a space
    /// or a newline, and `"notes "` is not `"notes"`. Only a path with
    /// nothing but blanks in it is home, as an empty one is.
    pub fn new(host: impl Into<String>, path: impl AsRef<str>) -> Self {
        let s = path.as_ref();
        let raw = if s.trim().is_empty() { "" } else { s };
        let norm = if raw == "~" || raw.starts_with("~/") {
            normalize_remote_path(&format!("/{raw}"))
        } else if raw.starts_with('/') {
            normalize_remote_path(raw)
        } else if raw.is_empty() || raw == "." {
            "~".to_owned()
        } else {
            normalize_remote_path(&format!("/~/{raw}"))
        };
        Self { host: host.into(), path: norm, scheme: RemoteScheme::Rex }
    }

    /// Format as canonical `rex://HOST/PATH` (percent-encoding spaces and
    /// URI-breaking characters in `path` so the URI stays a single clickable token).
    pub fn to_uri(&self) -> String {
        let host = percent_encode_host(&self.host);
        let path = percent_encode_path(&self.path);
        let scheme = self.scheme.prefix();
        if path.starts_with('/') { format!("{scheme}{host}{path}") } else { format!("{scheme}{host}/{path}") }
    }

    /// Store in a `PathBuf` (used throughout Tracker's windows, history and
    /// entries).
    pub fn to_path_buf(&self) -> PathBuf {
        PathBuf::from(self.to_uri())
    }

    /// Parent directory on the same host, or `None` at `"/"`, `"~"`, or
    /// an unresolved home-relative parent (`"~/.."`, `"~/../.."`).
    pub fn parent(&self) -> Option<Self> {
        if self.path == "/" || self.path == "~" || self.path == "~/.." || self.path.ends_with("/..") {
            return None;
        }
        let trimmed = self.path.trim_end_matches('/');
        match trimmed.rfind('/') {
            Some(0) => Some(Self { host: self.host.clone(), path: "/".into(), scheme: self.scheme }),
            Some(i) => Some(Self { host: self.host.clone(), path: trimmed[..i].to_owned(), scheme: self.scheme }),
            None => None,
        }
    }

    /// Append a child segment (or relative sub-path) on the same host.
    pub fn join(&self, child: &str) -> Self {
        let child = child.trim_start_matches('/');
        if child.is_empty() {
            return self.clone();
        }
        let combined = if self.path == "/" {
            format!("/{child}")
        } else if self.path.starts_with('/') {
            format!("{}/{child}", self.path.trim_end_matches('/'))
        } else {
            format!("/{}/{child}", self.path.trim_end_matches('/'))
        };
        Self { host: self.host.clone(), path: normalize_remote_path(&combined), scheme: self.scheme }
    }

    /// Leaf name (`"/"` at root, `"~"` at home).
    pub fn file_name(&self) -> &str {
        if self.path == "/" {
            return "/";
        }
        self.path.trim_end_matches('/').rsplit('/').next().unwrap_or(&self.path)
    }

    /// Window tab title (e.g. `"olo — dev-box"`, or `"dev-box"` at root).
    pub fn window_title(&self) -> String {
        let leaf = self.file_name();
        if leaf == "/" || leaf == "~" { self.host.clone() } else { format!("{leaf} — {}", self.host) }
    }
}

fn normalize_remote_path(raw: &str) -> String {
    // Preserve leading `/~` or `/~/...` as `~` / `~/...` so the host expands `$HOME`.
    if raw == "/~" || raw == "/~/" {
        return "~".into();
    }
    if let Some(rest) = raw.strip_prefix("/~/") {
        let mut parts: Vec<&str> = Vec::new();
        for seg in rest.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    // Preserve unmatched leading `..` above `~` until the
                    // remote host expands `$HOME` (matching `fs_op.rs`).
                    if parts.last().is_some_and(|&p| p != "..") {
                        parts.pop();
                    } else {
                        parts.push("..");
                    }
                }
                s => parts.push(s),
            }
        }
        return if parts.is_empty() { "~".into() } else { format!("~/{}", parts.join("/")) };
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() { "/".into() } else { format!("/{}", parts.join("/")) }
}

fn percent_encode_host(host: &str) -> String {
    let mut out = String::with_capacity(host.len());
    for b in host.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if b <= 0x20 || b >= 0x7f || matches!(b, b'%' | b'#' | b'?' | b'"' | b'<' | b'>' | b'`' | b'[' | b']' | b'{' | b'}' | b'\\') {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push(b as char);
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Where Olo Rex listens for Tracker's remote filesystem requests (one per
/// Wayland display, or overridden with `OLO_REX_FILES_SOCKET` for tests).
pub fn rex_files_socket() -> PathBuf {
    if let Ok(path) = std::env::var("OLO_REX_FILES_SOCKET")
        && !path.is_empty()
    {
        return PathBuf::from(path);
    }
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
    let safe: String = display.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
    olo_xdg::runtime_dir().join(format!("olo-rex-files-{safe}.sock"))
}

/// Show `path` in Tracker (`olo-tracker --reveal PATH`): a folder in its
/// window, a file selected in its folder's, on the workspace showing (one
/// there, else a new one). Tracker starts if it isn't running.
pub fn open(path: &Path) -> io::Result<()> {
    open_uri(&path.display().to_string())
}

/// Show a local path or `rex://HOST/PATH` URI in Tracker.
pub fn open_uri(target: &str) -> io::Result<()> {
    let args = ["--reveal".to_owned(), target.to_owned()];
    if crate::instance::forward("olo.tracker", &args) {
        return Ok(());
    }
    let tracker = crate::find_program("olo-tracker").ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Tracker isn’t installed"))?;
    let mut argv = vec![tracker.into_os_string()];
    argv.extend(args.iter().map(Into::into));
    crate::open::spawn(&argv)
}

/// Where Tracker took a request. The job can still fail or be cancelled.
#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    Running,
    Started,
}

/// Move a group of local files to the Trash in one Undo step. Call this
/// from a worker. It waits for Tracker to take the request.
pub fn trash(paths: &[PathBuf]) -> io::Result<Delivery> {
    let mut args = vec!["--trash".to_owned()];
    for p in paths {
        args.push(p.to_str().ok_or_else(invalid_request)?.to_owned());
    }
    send_trash(&args)
}

/// Ask before emptying the Trash, even if Tracker has to start first.
/// Like [`trash`], this belongs on a worker.
pub fn empty_trash() -> io::Result<Delivery> {
    send_trash(&["--empty-trash".into()])
}

const TRASH_SOCKET: &str = "olo.tracker-trash-v1";

fn invalid_request() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, crate::words::tr("Use --trash with absolute local paths or --empty-trash alone."))
}

pub enum TrashRequest {
    Move(Vec<PathBuf>),
    Empty,
}

fn parse_trash(args: &[String]) -> io::Result<TrashRequest> {
    match args {
        [only] if only == "--empty-trash" => Ok(TrashRequest::Empty),
        [first, rest @ ..] if first == "--trash" && !rest.is_empty() => {
            let mut paths = Vec::with_capacity(rest.len());
            for arg in rest {
                let p = Path::new(arg);
                if !p.is_absolute() || p.file_name().is_none() || arg.contains('\0') || p.components().any(|c| c == std::path::Component::ParentDir) {
                    return Err(invalid_request());
                }
                paths.push(p.to_owned());
            }
            Ok(TrashRequest::Move(paths))
        }
        _ => Err(invalid_request()),
    }
}

/// Only Tracker handles these. Keep Trash operands off the ordinary
/// launch socket. An older Tracker would open each one as a file.
pub struct TrashLaunch(crate::instance::Launch, TrashRequest);

impl TrashLaunch {
    pub fn take(self) -> Option<TrashRequest> {
        self.0.take().then_some(self.1)
    }
}

pub fn listen_trash(proxy: crate::Proxy) {
    if let Some(listener) = crate::instance::Listener::new(TRASH_SOCKET) {
        listener.listen_with(move |launch| {
            if let Ok(request) = parse_trash(&launch.args) {
                proxy.send(TrashLaunch(launch, request));
            }
        });
    }
}

/// Tracker also calls this for command line requests, before opening
/// any windows. Never resend after a connection, even on a lost reply.
pub fn send_trash(args: &[String]) -> io::Result<Delivery> {
    parse_trash(args)?;
    let tracker = crate::instance::socket_path("olo.tracker");
    let trash = crate::instance::socket_path(TRASH_SOCKET);
    deliver(&tracker, &trash, args, || {
        let program = crate::find_program("olo-tracker").ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Tracker isn’t installed"))?;
        crate::open::spawn(&[program.into_os_string(), "--file-manager".into()])
    })
}

fn deliver(tracker: &Path, trash: &Path, args: &[String], start: impl FnOnce() -> io::Result<()>) -> io::Result<Delivery> {
    use std::{
        os::unix::net::UnixStream,
        time::{Duration, Instant},
    };

    fn connect(path: &Path) -> io::Result<Option<UnixStream>> {
        match UnixStream::connect(path) {
            Ok(socket) => Ok(Some(socket)),
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => Ok(None),
            Err(e) => Err(e),
        }
    }
    let (socket, delivery) = if let Some(socket) = connect(trash)? {
        (socket, Delivery::Running)
    } else if connect(tracker)?.is_some() {
        return Err(io::Error::other(crate::words::tr("Tracker is running from before this update. Quit it and try again.")));
    } else {
        start()?;
        const START_GUARD: Duration = Duration::from_secs(30);
        let deadline = Instant::now() + START_GUARD;
        loop {
            if let Some(socket) = connect(trash)? {
                break (socket, Delivery::Started);
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    socket.set_write_timeout(Some(crate::instance::TAKEN_WITHIN))?;
    if !crate::instance::send_on(socket, args) {
        return Err(io::Error::other(crate::words::tr("Tracker didn’t confirm the request. Check the Trash before trying again.")));
    }
    Ok(delivery)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_tracker_never_receives_paths_and_a_lost_answer_never_repeats_a_move() {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            os::unix::net::UnixListener,
            time::Duration,
        };

        const HANG_GUARD: Duration = Duration::from_secs(75);
        let scratch = crate::test_dir::new("tr");
        let old = scratch.path().join("old");
        let new = scratch.path().join("new");
        let ready = UnixListener::bind(&old).unwrap();
        let args = ["--trash".into(), "/notes and photos".into()];
        let no_launch = || panic!("a running Tracker must never start another copy");
        assert!(deliver(&old, &new, &args, no_launch).is_err());
        ready.set_nonblocking(true).unwrap();
        let (mut old_client, _) = ready.accept().unwrap();
        old_client.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let mut sent = Vec::new();
        old_client.read_to_end(&mut sent).unwrap();
        assert!(sent.is_empty());

        let listen = UnixListener::bind(&new).unwrap();
        listen.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            for acknowledge in [false, true] {
                let deadline = std::time::Instant::now() + HANG_GUARD;
                let mut s = loop {
                    match listen.accept() {
                        Ok((s, _)) => break s,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                        Err(e) => panic!("waiting for a Trash request: {e}"),
                    }
                };
                s.set_read_timeout(Some(HANG_GUARD)).unwrap();
                writeln!(s, "olo-instance 2").unwrap();
                let mut line = String::new();
                BufReader::new(&s).read_line(&mut line).unwrap();
                let launch: crate::instance::Launch = serde_json::from_str(&line).unwrap();
                assert_eq!(launch.args, ["--trash", "/notes and photos"]);
                if acknowledge {
                    writeln!(s, "ok").unwrap();
                }
            }
        });
        assert!(deliver(&old, &new, &args, no_launch).is_err());
        assert_eq!(deliver(&old, &new, &args, no_launch).unwrap(), Delivery::Running);
        server.join().unwrap();
    }

    #[test]
    fn rex_path_roundtrip_parent_and_join() {
        let p = RexPath::parse("rex://dev-box/home/dev/src/olo/").unwrap();
        assert_eq!(p.host, "dev-box");
        assert_eq!(p.path, "/home/dev/src/olo");
        assert_eq!(p.to_uri(), "rex://dev-box/home/dev/src/olo");
        assert_eq!(p.file_name(), "olo");
        assert_eq!(p.window_title(), "olo — dev-box");

        let up = p.parent().unwrap();
        assert_eq!(up.to_uri(), "rex://dev-box/home/dev/src");
        assert_eq!(up.join("../notes/a.md").to_uri(), "rex://dev-box/home/dev/notes/a.md");

        let root = RexPath::parse("rex://dev-box").unwrap();
        assert_eq!(root.path, "/");
        assert_eq!(root.parent(), None);
        assert_eq!(root.window_title(), "dev-box");
        assert_eq!(root.join("etc").to_uri(), "rex://dev-box/etc");

        let home = RexPath::parse("rex://my%20server/~/work").unwrap();
        assert_eq!(home.host, "my server");
        assert_eq!(home.path, "~/work");
        assert_eq!(home.to_uri(), "rex://my%20server/~/work");
        assert_eq!(RexPath::parse(&home.to_uri()), Some(home));

        // Arbitrary non-home remote paths (e.g. /var/tmp) and local desktop URIs (with spaces).
        let var_tmp = RexPath::new("dev-box", "/var/tmp/olo-qa-rex-tr");
        assert_eq!(var_tmp.to_uri(), "rex://dev-box/var/tmp/olo-qa-rex-tr");
        assert!(!var_tmp.is_local());
        assert_eq!(var_tmp.local_path(), None);

        let local = RexPath::local(Path::new("/home/alice/Pictures/my shot 1.png"));
        assert!(local.is_local());
        assert_eq!(local.to_uri(), "rex://local/home/alice/Pictures/my%20shot%201.png");
        let parsed_local = RexPath::parse(&local.to_uri()).unwrap();
        assert_eq!(parsed_local.local_path(), Some(PathBuf::from("/home/alice/Pictures/my shot 1.png")));

        // Non-ASCII UTF-8 bytes percent-encode and round-trip without Latin-1 mojibake.
        let utf8 = RexPath::new("dev-box", "/home/dev/café/résumé.txt");
        assert_eq!(utf8.to_uri(), "rex://dev-box/home/dev/caf%C3%A9/r%C3%A9sum%C3%A9.txt");
        assert_eq!(RexPath::parse(&utf8.to_uri()), Some(utf8));

        // Unmatched leading `..` above `~` stay intact until the host expands `$HOME`.
        let above_home = RexPath::parse("rex://dev-box/~/../shared").unwrap();
        assert_eq!(above_home.path, "~/../shared");
        assert_eq!(above_home.to_uri(), "rex://dev-box/~/../shared");
        assert_eq!(above_home.parent().unwrap().path, "~/..");
        assert_eq!(above_home.parent().unwrap().parent(), None);

        let home_only = RexPath::new("dev-box", "~");
        assert_eq!(home_only.join("..").path, "~/..");
        assert_eq!(home_only.join("../shared").path, "~/../shared");
        assert_eq!(home_only.join("work/../notes").path, "~/notes");
        assert_eq!(home_only.join("work/../../other").path, "~/../other");
        assert_eq!(RexPath::new("dev-box", "~/../../etc").path, "~/../../etc");
    }

    /// Each of `paths` made on a host, written as a URI and read back: the
    /// same path, character for character.
    fn round_trips(paths: &[&str]) {
        for path in paths {
            let made = RexPath::new("dev-box", path);
            let back = RexPath::parse(&made.to_uri()).unwrap_or_else(|| panic!("{path:?}: {} unreadable", made.to_uri()));
            assert_eq!(back, made, "{path:?} → {}", made.to_uri());
            assert!(!made.to_uri().contains(' '), "{path:?}: a space in {}", made.to_uri());
        }
    }

    #[test]
    fn names_keep_their_spaces_in_every_kind_of_path() {
        // A folder whose name ends in a space, absolute and home-relative.
        assert_eq!(RexPath::new("dev-box", "/home/dev/notes ").path, "/home/dev/notes ");
        assert_eq!(RexPath::new("dev-box", "~/notes ").path, "~/notes ");
        assert_eq!(RexPath::new("dev-box", "~/notes /draft.md").path, "~/notes /draft.md");
        assert_eq!(RexPath::new("dev-box", "notes ").path, "~/notes ");
        assert_eq!(RexPath::new("dev-box", " lead").path, "~/ lead");
        assert_eq!(RexPath::new("dev-box", "~/two  spaces/x\n").path, "~/two  spaces/x\n");
        // Its child, its parent and its name keep it too.
        let dir = RexPath::new("dev-box", "~/notes ");
        assert_eq!(dir.join("a.md").path, "~/notes /a.md");
        assert_eq!(dir.join("a.md").parent(), Some(dir.clone()));
        assert_eq!(dir.file_name(), "notes ");
        assert_eq!(dir.window_title(), "notes  — dev-box");
        assert_eq!(dir.to_uri(), "rex://dev-box/~/notes%20");
        // Nothing but blanks is home, as nothing is.
        assert_eq!(RexPath::new("dev-box", "").path, "~");
        assert_eq!(RexPath::new("dev-box", "   ").path, "~");
        assert_eq!(RexPath::new("dev-box", ".").path, "~");

        round_trips(&[
            "/home/dev/notes ",
            "/home/dev/ notes/ x ",
            "~/notes ",
            "~/my folder/my file.txt",
            "~/café /résumé .txt",
            "/srv/日本語 フォルダ/ファイル ",
            "~/../shared",
            "~/../shared /a b",
            "~/../../etc",
            "~",
            "/",
            "/a%20b/100%",
            "/tab\there/new\nline",
        ]);
    }

    #[test]
    fn a_home_relative_parent_above_home_waits_for_the_host() {
        let shared = RexPath::new("dev-box", "~/../shared");
        assert_eq!(shared.path, "~/../shared");
        assert_eq!(shared.to_uri(), "rex://dev-box/~/../shared");
        assert_eq!(shared.join("team ").path, "~/../shared/team ");
        assert_eq!(shared.join("team ").parent(), Some(shared.clone()));
        // A `..` that has a name to take stays inside home.
        assert_eq!(RexPath::new("dev-box", "~/work/../../shared").path, "~/../shared");
        assert_eq!(RexPath::parse("rex://dev-box/~/work/../../shared").unwrap(), shared);
    }
}
