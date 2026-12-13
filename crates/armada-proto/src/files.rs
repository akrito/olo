//! Files both ways: a person's files put in an agent's own folder on the host, and what an
//! agent sends the people of its tree (kept on the host for them, shown in Olo Agent
//! Armada).
//!
//! The bytes go on a stream of their own (the connection's own means for bytes, as the keys
//! channel's): a connection to the daemon's socket, or an agent's own, says
//! `FILES {"ask":…}` first ([`FileHeader`]); the daemon answers with a [`FileAnswer`] line;
//! then come exactly the bytes said (`size`), raw, and a last answer. Over QUIC the stream
//! says `AUTH TOKEN FILES` and the header on the next line; over SSH, `olo-armadad
//! stdio-bridge --mode files` reads the header first. Either way the bridge puts the
//! person it knows into the header, whatever the app said.
//!
//! - `put`: a file of the person's, its bytes after the first answer; the last says where it
//!   is ([`FileAnswer::path`]). A person's alone.
//! - `get`: a sent item's bytes, after an answer that says how many and their SHA-256. A
//!   person's alone.
//! - `send`: a file an agent sends, on its own socket, its bytes after the first answer; the
//!   last answer is the item kept ([`FileAnswer::item`]). An agent's alone: the agent's own
//!   `oa` reads the file, as the agent, and the daemon never opens a path an agent names.
//!   With a `pin` of its own: a picture for it, or (`file`) a file put on it for the person
//!   to save ([`crate::PinFile`]).
//! - `get` by an agent: a file on a pin of its own, or of its project where it is the lead
//!   (`oa pin file --get`); nothing else of what was sent.

use serde::{Deserialize, Serialize};

use crate::UserIdentity;

#[path = "home_upload.rs"]
pub mod home_upload;

/// What a connection says first to turn into a file's stream: `FILES {header}`.
pub const FILES_HEADER: &str = "FILES";
/// The longest header (and answer) line.
pub const MAX_FILES_HEADER: usize = 16 * 1024;

/// What an agent's own folder of pasted files may hold, in all.
pub const AGENT_FILES_MAX: u64 = 4 << 30;
/// The most files one paste or drop puts on the host.
pub const PASTE_MAX_FILES: usize = 100;
/// The most files one message carries, and one press of a pin: the daemon's bound, said by
/// the app before anything is put.
pub const MESSAGE_FILES_MAX: usize = 20;
/// The most one file an agent sends may be.
pub const DELIVERY_FILE_MAX: u64 = 1 << 30;
/// What a tree's sent files may come to, in all, and how many items.
pub const DELIVERY_TREE_MAX: u64 = 4 << 30;
pub const DELIVERY_TREE_ITEMS: usize = 500;
/// What every file written leaves free on the disk the daemon's state is on.
pub const DISK_RESERVE: u64 = 2 << 30;
/// The longest note an item may have, in characters.
pub const NOTE_MAX: usize = 2000;

/// The first line of a file's stream, after [`FILES_HEADER`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileHeader {
    pub ask: FileAsk,
    /// Who asks, as the bridge it came through knows them (never the app's own word over
    /// QUIC or SSH: the bridge puts its own here).
    #[serde(default)]
    pub user: Option<UserIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum FileAsk {
    /// A person's file, put in agent `handle`'s own folder: `size` bytes follow the first
    /// answer. `name` is the file's own name; the daemon makes it safe.
    Put {
        tree_id: String,
        handle: String,
        name: String,
        size: u64,
        /// The app says [`TAKEN`] on a line once it has the file's path ([`FileAnswer::confirm`]):
        /// the file is kept only then, so a paste stopped before its answer came leaves nothing.
        /// (An older app doesn't say so, and is answered as before.)
        #[serde(default)]
        confirms: bool,
    },
    /// The bytes of an item the tree's agents sent: any, to a person; to an agent, a file
    /// on a pin of its own, or of its project where it is the lead.
    Get { tree_id: String, item_id: String },
    /// A file an agent sends to the people of its tree: `size` bytes follow the first answer.
    /// Where `pin` names one of its pins, a picture for it instead (PNG or JPEG, within
    /// the pins' limits, `PIN_PICTURE_*`): kept as that pin's, as long as it names it, and
    /// shown to nobody until `PinSet` names it.
    Send {
        name: String,
        size: u64,
        #[serde(default)]
        note: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pin: Option<String>,
        /// With `pin`: not a picture but a file put on that pin for the person to save
        /// ([`crate::PinFile`]), under its name made a key; kept as long as the pin has it,
        /// its bytes never read for what they are. (A daemon from before takes it for a
        /// picture, refused unless it is one, and one it keeps is swept unnamed: `oa` asks
        /// [`crate::DaemonStatus::pin_files`] first.)
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        file: bool,
    },
    /// A file in the home of the host's account, for a person's file manager
    /// ([`crate::folders`]): `path` relative to home, as the folders stream names it. The
    /// first answer says its size; exactly that many bytes follow, then a last answer with
    /// their SHA-256, or refused where the file changed while it was read (what came is then
    /// to be thrown away). Only a regular file in home is read: a link out of home, a
    /// device, a socket or a pipe is refused before a byte is. A person's alone.
    HomeGet { path: String },
    /// An operator's batch upload into a directory in home. After the first
    /// FileAnswer, the stream uses [home_upload]'s frames and raw file data.
    HomePut { dir: String },
}

/// What the app says on a put's stream once it has the file's path.
pub const TAKEN: &str = "taken";

/// A digest as FILES says it, in lowercase hexadecimal.
pub fn digest_hex(digest: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The daemon's answer on a file's stream: whether it goes on (`ok`), or why not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAnswer {
    pub ok: bool,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    /// Where a file put is, on the host: where its agent sees it too.
    #[serde(default)]
    pub path: Option<String>,
    /// On a put's answer with its path, to an app that confirms: the file is kept once the
    /// app says [`TAKEN`], which the next answer says (taken away if the stream ends first).
    #[serde(default)]
    pub confirm: bool,
    /// How many bytes, and their SHA-256 (lower-case hex): of what was put, or of what
    /// follows a `get`'s first answer.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sha256: Option<String>,
    /// The item a `send` made, or a `get`'s.
    #[serde(default)]
    pub item: Option<Delivery>,
}

impl FileAnswer {
    pub fn go_on() -> Self {
        Self { ok: true, ..Self::default() }
    }

    pub fn refused(code: impl Into<String>, why: impl Into<String>) -> Self {
        Self { ok: false, code: Some(code.into()), error: Some(why.into()), ..Self::default() }
    }

    /// Why it was refused, as said; or that nothing was said.
    pub fn why(&self) -> String {
        self.error.clone().unwrap_or_else(|| /* words */ "the host said no more".into())
    }
}

/// What a sent item is. Files are the first kind; one this build doesn't know
/// is `Other`, shown and removed but not saved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryKind {
    #[default]
    File,
    #[serde(other)]
    Other,
}

/// Whose an item is, and so how long it lives: sent to the people of the tree (`oa file
/// send`: kept till a person, the tree's lead or its sender removes it, or it is older than
/// the tree's `retention_days`), or a pin's on the tree's Agent Pins (as long as that pin
/// names it: ARMADA-HOST-3 C), a picture or (`file`, its key) a file for the person to
/// save (ARMADA-HOST-3 F). One store for all, and the same way to save one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "of")]
pub enum DeliveryOwner {
    #[default]
    Sent,
    Pin {
        name: String,
        /// A file's key on the pin ([`crate::PinFile::key`]); none: a picture (every pin's
        /// item before files could be put on one). (A build from before reads a file's item
        /// as an unnamed picture, and sweeps it after ten minutes.)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<String>,
    },
}

impl DeliveryOwner {
    pub fn is_sent(&self) -> bool {
        matches!(self, DeliveryOwner::Sent)
    }

    /// Whether it is a picture of pin `pin`'s (any pin's, where none).
    pub fn is_picture_of(&self, pin: Option<&str>) -> bool {
        matches!(self, DeliveryOwner::Pin { name, file: None } if pin.is_none_or(|p| p == name))
    }

    /// The pin it is a file of, and its key there.
    pub fn pin_file(&self) -> Option<(&str, &str)> {
        match self {
            DeliveryOwner::Pin { name, file: Some(key) } => Some((name, key)),
            _ => None,
        }
    }
}

/// An item an agent sent the people of its tree, kept by the daemon as long as its owner
/// keeps it ([`DeliveryOwner`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub item_id: String,
    pub tree_id: String,
    #[serde(default)]
    pub kind: DeliveryKind,
    /// Who sent it: the agent's handle as it was then, and its id.
    pub from_handle: String,
    #[serde(default)]
    pub from_agent_id: Option<String>,
    pub at_ms: i64,
    /// Its name as the agent gave it ([`shown_name`]): shown whole, saved as
    /// [`safe_name`] makes it.
    pub name: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default)]
    pub note: String,
    /// Sent to the people (every item from before pins could hold one), or a pin's.
    #[serde(default)]
    pub owner: DeliveryOwner,
    /// A pin's picture: its pixels, as its header says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixels: Option<(u32, u32)>,
}

/// A file a person pasted into an agent's own folder, as `oa file pasted` lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastedFile {
    pub name: String,
    pub size: u64,
    /// When it arrived (its file's last change).
    pub at_ms: i64,
}

/// Whether `c` hides or reorders what is shown: a control character, a mark that turns
/// text's direction ("report\u{202e}fdp.exe" shows "reportexe.pdf"), or a space of no width
/// (two names that read the same are the same). The app holds a pin's command to it too:
/// one that holds any isn't offered to copy.
pub fn hidden(c: char) -> bool {
    // (Not the joiners U+200C and U+200D: they shape Persian and Hindi words and join
    // emoji, as people write them.)
    c.is_control() || matches!(c, '\u{200b}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// `name` as it may be shown: whole, but with nothing [`hidden`] in it (each made
/// \u{fffd}, seen) and of 1 KiB at most.
pub fn shown_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        let c = if hidden(c) { '\u{fffd}' } else { c };
        if out.len() + c.len_utf8() > 1024 {
            break;
        }
        out.push(c);
    }
    out
}

/// An agent's `note` as kept, to be shown in a person's terminal or window: its lines, with
/// nothing [`hidden`] in them (an escape a terminal would act on, its title or its
/// clipboard, among them), trimmed; a line's end as written on any system kept as one.
pub fn shown_note(note: &str) -> String {
    note.trim().replace("\r\n", "\n").chars().map(|c| if c == '\n' || !hidden(c) { c } else { '\u{fffd}' }).collect()
}

/// `name` as a file on a pin keeps it: [`safe_name`], with no dot to begin it (`.env`:
/// `env`), "file" where nothing is left. A bare name: no folder, nothing hidden, never
/// one that a folder's listing hides.
pub fn bare_name(name: &str) -> String {
    let safe = safe_name(name);
    let bare = safe.trim_start_matches('.').trim_start();
    if bare.is_empty() { "file".into() } else { bare.to_owned() }
}

/// `name` as one file's name in a folder: its last part only (nothing before a `/`), none
/// of [`shown_name`]'s hidden characters, never `.` or `..` or empty (`file`), and 255
/// bytes at most, its ending kept.
pub fn safe_name(name: &str) -> String {
    let last = name.rsplit('/').next().unwrap_or_default();
    let shown = shown_name(last);
    let trimmed = shown.trim();
    let one = if trimmed.is_empty() || trimmed == "." || trimmed == ".." { "file" } else { trimmed };
    numbered(one, 1)
}

/// The `n`th name to try for `name` in a folder where it is taken: `name` itself, then
/// "name 2.ext", "name 3.ext", … each of 255 bytes at most (the stem cut on a character's
/// edge, the ending kept where it fits).
pub fn numbered(name: &str, n: u32) -> String {
    const MOST: usize = 255;
    let suffix = if n <= 1 { String::new() } else { format!(" {n}") };
    let (stem, ext) = match name.rfind('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name, ""),
    };
    let room = MOST.saturating_sub(suffix.len());
    let (stem, ext) = if ext.len() < room / 2 { (stem, ext) } else { (name, "") };
    let cut = |s: &str, most: usize| -> String {
        let mut end = most.min(s.len());
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s[..end].to_owned()
    };
    format!("{}{suffix}{ext}", cut(stem, room - ext.len()))
}

/// `path` as a shell reads it back as one word: as it is where it holds nothing a shell
/// treats as its own, else between single quotes.
pub fn sh_quote(path: &str) -> String {
    let plain = !path.is_empty() && path.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | ',' | ':' | '@' | '%' | '='));
    if plain { path.to_owned() } else { format!("'{}'", path.replace('\'', "'\\''")) }
}

/// How many bytes, as a person reads it: "800 KB", "12.4 MB", "3.9 GB" (as Rex says them).
pub fn size_said(bytes: u64) -> String {
    let b = bytes as f64;
    if bytes >= 1_000_000_000 {
        format!("{:.1}\u{a0}GB", b / 1e9)
    } else if bytes >= 1_000_000 {
        format!("{:.1}\u{a0}MB", b / 1e6)
    } else if bytes >= 1000 {
        format!("{}\u{a0}KB", bytes.div_ceil(1000))
    } else if bytes == 1 {
        "1\u{a0}byte".to_owned()
    } else {
        format!("{bytes}\u{a0}bytes")
    }
}
