//! What Mail keeps on this computer (`$XDG_DATA_HOME/olo/mail/`, or
//! `OLO_MAIL_STORE`): for each account, its mailboxes as last seen
//! (`folders.json`: each one's UIDVALIDITY and next UID, so a sync asks
//! only for what's new) and each one's newest messages as a list shows
//! them (`f-HASH.json`: who, what, when, the first words, the flags), and
//! the messages read whole (`bodies/`); the conversations snoozed
//! (`snoozed.json`) and the drafts (`drafts/`). Every file is written
//! whole and renamed into place (a reader never sees half of one), its
//! new copy made in a folder of its own so a watch of an account's
//! folder hears only the rename. The app, its service and Deskbar's
//! widget read it; the app and the service write it, an account at a
//! time ([`Store::lock`]), so what one wrote isn't lost to the other.

use std::{
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{Account, mime::Person};

/// What a mailbox is for (RFC 6154's special uses, else what it's
/// called).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Inbox,
    Sent,
    Drafts,
    /// Fastmail's Archive (`\Archive`).
    Archive,
    /// Gmail's All Mail (`\All`): every message, archived or not.
    All,
    Trash,
    Junk,
    /// Gmail's Starred and Important (`\Flagged`, `\Important`): views
    /// of what's elsewhere, never kept.
    Virtual,
    /// A folder or a label of the person's.
    #[default]
    Other,
}

/// RFC 6154's special uses, and the role each says.
const SPECIAL_USES: [(&str, Role); 8] = [
    ("\\Sent", Role::Sent),
    ("\\Drafts", Role::Drafts),
    ("\\Trash", Role::Trash),
    ("\\Junk", Role::Junk),
    ("\\All", Role::All),
    ("\\Archive", Role::Archive),
    ("\\Flagged", Role::Virtual),
    ("\\Important", Role::Virtual),
];

impl Role {
    /// Whether LIST said what the mailbox is for (a special use), not
    /// only its name: what it says comes before what a name suggests.
    pub fn said(flags: &[String]) -> bool {
        SPECIAL_USES.iter().any(|(f, _)| flags.iter().any(|x| x.eq_ignore_ascii_case(f)))
    }

    /// A mailbox's, from what LIST says of it and its name.
    pub fn of(name: &str, flags: &[String]) -> Role {
        let has = |f: &str| flags.iter().any(|x| x.eq_ignore_ascii_case(f));
        if name.eq_ignore_ascii_case("INBOX") {
            return Role::Inbox;
        }
        for (flag, role) in SPECIAL_USES {
            if has(flag) {
                return role;
            }
        }
        // (A server that doesn't say: the names programs give them, at
        // the top or right under the inbox only: a folder of the
        // person's called "Projects/Trash" is theirs, not the trash,
        // whose messages Delete for Good would take.)
        let top = name.strip_prefix("INBOX.").or_else(|| name.strip_prefix("INBOX/")).unwrap_or(name);
        if top.contains(['/', '.']) {
            return Role::Other;
        }
        // (In the languages servers name them in: `data/mail/folder-names.json`.)
        let last = top.to_lowercase();
        folder_names().iter().find(|(name, _)| *name == last).map_or(Role::Other, |(_, role)| *role)
    }
}

/// The names servers without special-use flags give their mailboxes, in
/// many languages ("Gesendet", "Entwürfe", "Corbeille"), and the role
/// each plays: `data/mail/folder-names.json`, read once.
fn folder_names() -> &'static [(String, Role)] {
    static NAMES: std::sync::OnceLock<Vec<(String, Role)>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        let all: std::collections::BTreeMap<String, serde_json::Value> = serde_json::from_str(include_str!("../../../data/mail/folder-names.json")).unwrap_or_default();
        let mut out = Vec::new();
        for (role, names) in all {
            let role = match role.as_str() {
                "sent" => Role::Sent,
                "drafts" => Role::Drafts,
                "trash" => Role::Trash,
                "junk" => Role::Junk,
                "archive" => Role::Archive,
                _ => continue,
            };
            out.extend(names.as_array().into_iter().flatten().filter_map(|n| n.as_str()).map(|n| (n.to_lowercase(), role)));
        }
        out
    })
}

/// A mailbox as last seen.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Folder {
    /// Its name as the server writes it.
    pub name: String,
    pub role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delimiter: Option<char>,
    pub validity: u32,
    pub uid_next: u32,
    /// How many messages it had (not all of them kept).
    pub exists: u32,
}

impl Folder {
    /// Its name as the person reads it: Gmail's `[Gmail]/` left out,
    /// levels with " / " between.
    pub fn shown(&self) -> String {
        if self.role == Role::Inbox {
            return "Inbox".into();
        }
        let name = self.name.strip_prefix("[Gmail]/").or_else(|| self.name.strip_prefix("[Google Mail]/")).unwrap_or(&self.name);
        let name = name.strip_prefix("INBOX.").or_else(|| name.strip_prefix("INBOX/")).unwrap_or(name);
        match self.delimiter {
            Some(d) if d != ' ' => name.split(d).collect::<Vec<_>>().join(" / "),
            _ => name.to_owned(),
        }
    }
}

/// A message's flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Flags {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub seen: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub flagged: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub answered: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub draft: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub forwarded: bool,
}

impl Flags {
    /// As IMAP says them.
    pub fn of(words: &[String]) -> Flags {
        let has = |f: &str| words.iter().any(|w| w.eq_ignore_ascii_case(f));
        Flags { seen: has("\\Seen"), flagged: has("\\Flagged"), answered: has("\\Answered"), draft: has("\\Draft"), forwarded: has("$Forwarded") }
    }
}

/// Current summary format version. Summaries saved by older versions
/// (version 0) came from a raw prefix fetch and may need healing.
pub const SUMMARY_VERSION: u8 = 1;

/// A message as a list shows it, where it's kept (its mailbox's file).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Summary {
    pub uid: u32,
    /// Its Message-ID ("" if it has none).
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub in_reply_to: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<String>,
    pub from: Person,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<Person>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cc: Vec<Person>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reply_to: Vec<Person>,
    pub subject: String,
    /// When it was written (Unix seconds; when it came, where it doesn't
    /// say).
    pub date: i64,
    /// Its first words, on a line.
    pub snippet: String,
    pub flags: Flags,
    /// How many attachments it has, as far as was read (at least one
    /// where a message of parts was cut short before any showed).
    #[serde(skip_serializing_if = "is_zero")]
    pub attachments: u16,
    pub size: u32,
    /// Gmail's conversation and message ids.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gm_id: Option<u64>,
    /// Summary format version (0 for legacy prefix-fetched summaries).
    #[serde(skip_serializing_if = "is_zero_u8")]
    pub version: u8,
}

impl Summary {
    /// Whether this summary came from an older prefix fetch and looks
    /// truncated, so sync should re-fetch it once.
    pub fn needs_heal(&self) -> bool {
        self.version < SUMMARY_VERSION
            && (self.size >= crate::imap::SUMMARY_BYTES as u32 || (self.from.address.is_empty() && self.subject.is_empty() && self.id.is_empty()))
            && (self.subject.is_empty() || self.from.address.is_empty() || self.id.is_empty() || self.snippet.is_empty())
    }
}

fn is_zero(n: &u16) -> bool {
    *n == 0
}

fn is_zero_u8(n: &u8) -> bool {
    *n == 0
}

/// A conversation snoozed: its messages then (by Message-ID), until
/// when, and when it was snoozed (a reply after that wakes it).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snooze {
    /// Its account's id ([`Account::id`]).
    pub account: String,
    pub ids: Vec<String>,
    pub until: i64,
    pub at: i64,
    pub subject: String,
    /// The saved version of the account it was snoozed in
    /// ([`crate::servers::reach`]): woken only there, else let go of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reach: Option<String>,
}

/// A message on a server: whose (its account's id, [`Account::id`]),
/// in which mailbox, its UID there, and that mailbox's UIDVALIDITY when
/// it was (a UID names another message, or none, once that changes);
/// and its key ([`key_of`]), by which its body is kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OnServer {
    pub account: String,
    pub folder: String,
    pub uid: u32,
    pub validity: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// What the account reached when it was put there
    /// ([`crate::servers::reach`]): it's let go of only on that server,
    /// never by its numbers on one the account was moved to since.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reach: Option<String>,
}

/// A message being written, kept as it's typed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Draft {
    /// The Message-ID it will be sent with: also its file's name.
    pub id: String,
    /// The account it's from (its id, [`Account::id`]).
    pub account: String,
    /// The addresses as typed.
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub text: String,
    /// Files to send with it.
    pub attachments: Vec<PathBuf>,
    pub in_reply_to: String,
    pub references: Vec<String>,
    /// The message it forwards, whose attachments go with it: in its
    /// own account, whichever this one is sent from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forwards: Option<OnServer>,
    /// When it was last saved (Unix seconds).
    pub saved: i64,
    /// Its revision: each save's own (two in one second were one:
    /// Astra's review), and the revision its server copy is of (0: none
    /// there). Newer here than there, it's shown from here.
    #[serde(skip_serializing_if = "is_nought")]
    pub rev: u64,
    #[serde(skip_serializing_if = "is_nought")]
    pub uploaded: u64,
    /// Its copy in Drafts on a server, if it has one: in the account it
    /// was saved from (which From may since have changed), replaced or
    /// let go of there only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<OnServer>,
    /// The files a forward sends with it (their names: shown again when
    /// it's opened again, not hidden though they go: Neon's review).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub forwarded: Vec<String>,
    /// Its copies in other accounts' Drafts still to let go of (From
    /// changed, and letting go went wrong): tried again at the next save,
    /// not forgotten (Astra's review).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<OnServer>,
}

fn is_nought(n: &u64) -> bool {
    *n == 0
}

/// A revision for a save now: never one before it in this process, and
/// the time's, in nanoseconds, across processes.
pub fn new_rev() -> u64 {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    let mut last = LAST.load(std::sync::atomic::Ordering::Relaxed);
    loop {
        let next = now.max(last + 1);
        match LAST.compare_exchange(last, next, std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed) {
            Ok(_) => return next,
            Err(seen) => last = seen,
        }
    }
}

/// FNV-1a, the same in every process (Rust's own hasher isn't): the
/// files' names and the messages' keys.
pub fn fnv(parts: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            h ^= 0xff;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        for b in p.bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// A message's key: the same wherever it's kept in its account (its
/// Message-ID; one with none, its mailbox and UID), and in every process
/// (`olo-mail --show KEY`, a notification's, a widget's). `account` is
/// the account's id ([`Account::id`]): a Gmail and a Fastmail account
/// of one address are two mailboxes, their messages' keys two.
///
/// One without a Message-ID is its mailbox's, numbered as `validity`
/// says: renumbered, a new message at the old UID is another (its body
/// kept under the old key was read for it, quoted, forwarded: Astra's
/// review).
pub fn key_of(account: &str, id: &str, folder: &str, validity: u32, uid: u32) -> String {
    let account = account.to_ascii_lowercase();
    if id.is_empty() { format!("{:016x}", fnv(&[&account, folder, &validity.to_string(), &uid.to_string()])) } else { format!("{:016x}", fnv(&[&account, id])) }
}

/// Where everything is kept: `OLO_MAIL_STORE`, else Olo's data folder's.
pub fn root() -> PathBuf {
    std::env::var_os("OLO_MAIL_STORE").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| olo_xdg::data_dir().join("mail"))
}

/// Held while an account's files are read and written again.
pub struct Locked {
    _file: std::fs::File,
}

/// The most bodies kept an account; past it, the oldest read go.
const MOST_BODIES: usize = 1500;

#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

impl Default for Store {
    fn default() -> Self {
        Store::open()
    }
}

impl Store {
    pub fn open() -> Store {
        Store { root: root() }
    }

    pub fn at(root: impl Into<PathBuf>) -> Store {
        Store { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// An account's folder (`account`: its id, [`Account::id`]).
    pub fn dir(&self, account: &str) -> PathBuf {
        self.root.join("accounts").join(file_name(account))
    }

    /// A folder made, and those over it, for this person only (0700):
    /// what's kept is their mail.
    fn make_dir(path: &Path) -> io::Result<()> {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
    }

    /// `value` written to `path` whole: made in `.new/` beside the
    /// accounts (a name of its own each time: two writers of one file
    /// never share one), for this person only (0600), then renamed over
    /// it.
    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
        let scratch = self.root.join(".new");
        Store::make_dir(&scratch)?;
        if let Some(dir) = path.parent() {
            Store::make_dir(dir)?;
        }
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let tmp = scratch.join(format!("{}-{}", std::process::id(), COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let written = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).and_then(|mut f| f.write_all(bytes));
        written.and_then(|()| std::fs::rename(&tmp, path)).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    /// [`Store::write`], and on the disk before it says so: the file's
    /// bytes, then its name in its folder (a draft or a snooze the person
    /// was told is kept, not lost to a power cut). Mail read from a
    /// server is written without: it's read again.
    fn write_durable(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
        let scratch = self.root.join(".new");
        Store::make_dir(&scratch)?;
        let dir = path.parent().ok_or_else(|| io::Error::other("no folder"))?;
        Store::make_dir(dir)?;
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let tmp = scratch.join(format!("{}-d{}", std::process::id(), COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let written = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).and_then(|mut f| {
            f.write_all(bytes)?;
            f.sync_all()
        });
        written.and_then(|()| std::fs::rename(&tmp, path)).and_then(|()| std::fs::File::open(dir)?.sync_all()).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok())
    }

    /// A lock's file: in `locks/`, out of the folders watched (taking a
    /// lock closes a file written: in a watched folder, a wake of every
    /// window and widget for nothing at each sync).
    fn lock_file(&self, name: &str) -> io::Result<Locked> {
        let dir = self.root.join("locks");
        Store::make_dir(&dir)?;
        let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(format!("{}.lock", file_name(name))))?;
        file.lock()?;
        Ok(Locked { _file: file })
    }

    /// The account's files held for this process until it's dropped
    /// (another process's hold is waited out). Blocking: a worker's.
    pub fn lock(&self, account: &str) -> io::Result<Locked> {
        self.lock_file(account)
    }

    /// The account's files held ([`Store::lock`]), and only while they're
    /// kept as `reach`'s ([`Store::keep_reach`]): Err, nothing held, once
    /// the account was moved to another server, so a reader of the last
    /// one never writes into the new one's. None: no mark to check (a
    /// provider's account); refused for an IMAP account, which always has
    /// one.
    pub fn lock_at(&self, account: &str, reach: Option<&str>) -> Result<Locked, String> {
        let moved = || format!("{account} was moved to another server: what was read there isn’t kept");
        if reach.is_none() && account.starts_with("imap:") {
            return Err(moved());
        }
        let held = self.lock(account).map_err(|e| e.to_string())?;
        match reach {
            Some(r) if !self.reach_is(account, r) => Err(moved()),
            _ => Ok(held),
        }
    }

    /// The whole store's few files of its own (snoozes) held.
    pub fn lock_all(&self) -> io::Result<Locked> {
        self.lock_file("all")
    }

    pub fn folders(&self, account: &str) -> Vec<Folder> {
        Store::read_json(&self.dir(account).join("folders.json")).unwrap_or_default()
    }

    pub fn save_folders(&self, account: &str, folders: &[Folder]) -> io::Result<()> {
        self.write(&self.dir(account).join("folders.json"), &serde_json::to_vec(folders).map_err(io::Error::other)?)
    }

    fn folder_path(&self, account: &str, folder: &str) -> PathBuf {
        self.dir(account).join(format!("f-{:016x}.json", fnv(&[folder])))
    }

    /// A mailbox's messages as kept (by UID).
    pub fn summaries(&self, account: &str, folder: &str) -> Vec<Summary> {
        Store::read_json::<(String, Vec<Summary>)>(&self.folder_path(account, folder)).filter(|(name, _)| name == folder).map(|(_, s)| s).unwrap_or_default()
    }

    pub fn save_summaries(&self, account: &str, folder: &str, messages: &[Summary]) -> io::Result<()> {
        self.write(&self.folder_path(account, folder), &serde_json::to_vec(&(folder, messages)).map_err(io::Error::other)?)
    }

    /// A mailbox's file gone (the mailbox is).
    pub fn forget_folder(&self, account: &str, folder: &str) {
        let _ = std::fs::remove_file(self.folder_path(account, folder));
    }

    fn body_path(&self, account: &str, key: &str) -> PathBuf {
        self.dir(account).join("bodies").join(format!("{}.eml", file_name(key)))
    }

    /// A message read whole before (by its key), if it's kept.
    pub fn body(&self, account: &str, key: &str) -> Option<Vec<u8>> {
        std::fs::read(self.body_path(account, key)).ok()
    }

    /// A message read whole, kept (written as every file here is: two
    /// writers of one never share a half-written file); past
    /// [`MOST_BODIES`], the oldest go, one process at a time.
    pub fn save_body(&self, account: &str, key: &str, raw: &[u8]) -> io::Result<()> {
        let path = self.body_path(account, key);
        if let Some(dir) = path.parent() {
            Store::make_dir(dir)?;
            let _held = self.lock_file(&format!("{account} bodies"))?;
            let mut kept: Vec<(std::time::SystemTime, PathBuf)> =
                std::fs::read_dir(dir)?.flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).filter(|(_, p)| p.extension().is_some_and(|x| x == "eml")).collect();
            if kept.len() >= MOST_BODIES {
                kept.sort();
                for (_, p) in kept.iter().take(kept.len() + 1 - MOST_BODIES * 3 / 4) {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        self.write(&path, raw)
    }

    /// Give an offline body its repaired key before publishing the row.
    /// Body writes replace the file, so a reader of the old key can
    /// finish even if the new copy changes later.
    pub(crate) fn link_body(&self, account: &str, old: &str, new: &str) -> io::Result<()> {
        match std::fs::hard_link(self.body_path(account, old), self.body_path(account, new)) {
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists) => Ok(()),
            result => result,
        }
    }

    /// A message's body let go of: it changed on its server (a draft
    /// saved again keeps its Message-ID, so its key).
    pub fn forget_body(&self, account: &str, key: &str) {
        let _ = std::fs::remove_file(self.body_path(account, key));
    }

    pub fn snoozed(&self) -> Vec<Snooze> {
        Store::read_json(&self.root.join("snoozed.json")).unwrap_or_default()
    }

    pub fn save_snoozed(&self, snoozed: &[Snooze]) -> io::Result<()> {
        self.write_durable(&self.root.join("snoozed.json"), &serde_json::to_vec_pretty(snoozed).map_err(io::Error::other)?)
    }

    /// The snoozes as they are on disk: none where there's no file yet;
    /// Err where it can't be read or isn't snoozes (read as none, the
    /// next snooze wrote over every one before it: Astra's review).
    fn snoozed_strictly(&self) -> io::Result<Vec<Snooze>> {
        match std::fs::read(self.snoozed_path()) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("the snoozes can’t be read ({e})"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    /// The snoozes changed by `change`, read afresh and written again
    /// while held (the window's and the service's changes both kept,
    /// neither written over a list read before the other's). Err: the
    /// store couldn't be held or written, nothing changed. Blocking.
    pub fn change_snoozed(&self, change: impl FnOnce(&mut Vec<Snooze>)) -> io::Result<Vec<Snooze>> {
        let _held = self.lock_all()?;
        let mut all = self.snoozed_strictly()?;
        change(&mut all);
        self.save_snoozed(&all)?;
        Ok(all)
    }

    /// Where the snoozes are kept: followed for what's snoozed changing.
    pub fn snoozed_path(&self) -> PathBuf {
        self.root.join("snoozed.json")
    }

    fn drafts_dir(&self) -> PathBuf {
        self.root.join("drafts")
    }

    /// The drafts kept, the last saved first.
    pub fn drafts(&self) -> Vec<Draft> {
        let mut out: Vec<Draft> = std::fs::read_dir(self.drafts_dir()).into_iter().flatten().flatten().filter_map(|e| Store::read_json(&e.path())).collect();
        out.sort_by_key(|d: &Draft| std::cmp::Reverse(d.saved));
        out
    }

    pub fn save_draft(&self, draft: &Draft) -> io::Result<()> {
        let name = format!("{:016x}.json", fnv(&[&draft.id]));
        self.write_durable(&self.drafts_dir().join(name), &serde_json::to_vec_pretty(draft).map_err(io::Error::other)?)
    }

    /// A draft let go of (sent, or thrown away). Err: it's still there
    /// (it would be sent again: Astra's review); none there is Ok.
    pub fn remove_draft(&self, id: &str) -> io::Result<()> {
        match std::fs::remove_file(self.drafts_dir().join(format!("{:016x}.json", fnv(&[id])))) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Mail of `account` kept from now on as `reach`'s
    /// ([`crate::servers::reach`]), all under the account's lock: only
    /// while `now()` (the account's reach as saved, read inside the lock)
    /// is `reach`, so a reader of a server the account was moved from
    /// never takes the cache back. What was kept as another's, or with no
    /// mark of whose it is, is forgotten first, so an account moved to
    /// another server never shows the last one's mail as its own; the mark
    /// is written in one step. Err where any of that couldn't be done:
    /// nothing is kept then.
    pub fn keep_reach(&self, account: &str, reach: &str, now: impl FnOnce() -> Option<String>) -> Result<(), String> {
        let _held = self.lock(account).map_err(|e| e.to_string())?;
        if now().as_deref() != Some(reach) {
            return Err(format!("{account} was moved to another server: it’s read there"));
        }
        let dir = self.dir(account);
        let file = dir.join("reach");
        let unread = |e: std::io::Error| format!("what was kept of {account} couldn’t be read ({e})");
        let foreign = match std::fs::read_to_string(&file) {
            Ok(was) if was == reach => return Ok(()),
            Ok(_) => true,
            // (No mark: kept by nothing that says whose it is, so not
            // taken as this server's. Any other error reading either is
            // said, nothing changed.)
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match std::fs::read_dir(&dir) {
                Ok(mut d) => match d.next() {
                    Some(Err(e)) => return Err(unread(e)),
                    found => found.is_some(),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(e) => return Err(unread(e)),
            },
            Err(e) => return Err(unread(e)),
        };
        if foreign {
            match std::fs::remove_dir_all(&dir) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("what was kept of {account} couldn’t be let go of ({e})")),
                _ => {}
            }
        }
        Store::make_dir(&dir).map_err(|e| e.to_string())?;
        self.write(&file, reach.as_bytes()).map_err(|e| e.to_string())
    }

    /// Whether `account`'s mail is kept as `reach`'s now: no longer once
    /// the account has been moved to another server.
    pub fn reach_is(&self, account: &str, reach: &str) -> bool {
        std::fs::read_to_string(self.dir(account).join("reach")).is_ok_and(|r| r == reach)
    }

    /// What's kept of an account let go of (it's no longer set up).
    pub fn forget_account(&self, account: &str) {
        let _ = std::fs::remove_dir_all(self.dir(account));
    }

    /// The folders to follow for what's kept changing: each account's,
    /// the drafts', and the store's own (its snoozes).
    pub fn watched(&self, accounts: &[Account]) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = accounts.iter().map(|a| self.dir(&a.id())).collect();
        out.push(self.drafts_dir());
        out.push(self.root.clone());
        for p in &out {
            let _ = Store::make_dir(p);
        }
        out
    }

    /// Everything kept of `accounts`: each one's mailboxes, and each
    /// mailbox's messages. An IMAP account's only where they were kept
    /// from the server it reaches now ([`crate::servers::reach`]): moved
    /// to another, and that one not read yet, it shows none.
    pub fn load(&self, accounts: &[Account]) -> Vec<Kept> {
        accounts
            .iter()
            .map(|a| {
                let id = a.id();
                let reach = crate::servers::reach(a);
                // (Under the account's lock, as its writers write: its
                // mailboxes' numbers and their messages read as one, never
                // one numbering's with another's: Astra's and Neon's
                // reviews.)
                // (An IMAP account's mail only where it's known to be its
                // server's now: its reach read, the lock held and the mark
                // the same; else none, never another's.)
                let held = self.lock(&id);
                if a.provider == crate::Provider::Imap && (held.is_err() || reach.as_deref().is_none_or(|r| !self.reach_is(&id, r))) {
                    return Kept { account: a.clone(), folders: Vec::new(), reach };
                }
                let folders = self.folders(&id);
                let boxes = folders.into_iter().map(|f| {
                    let messages = self.summaries(&id, &f.name);
                    (f, messages)
                });
                Kept { account: a.clone(), folders: boxes.collect(), reach }
            })
            .collect()
    }
}

/// A name made safe for a file's: letters, digits and `-._@+`, the rest
/// `_`.
/// `name` (an account's id, a key) as a file's name, each name its own:
/// what isn't a letter, a digit, '-', '.', '@' or '+' written as '_'
/// and its code (so "sales=west" and "sales_west" aren't one folder:
/// Astra's review).
fn file_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '@' | '+') {
            out.push(c);
        } else {
            out.push_str(&format!("_{:x}_", u32::from(c)));
        }
    }
    out
}

/// What's kept of an account.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Kept {
    pub account: Account,
    pub folders: Vec<(Folder, Vec<Summary>)>,
    /// The saved version of the account they were read from
    /// ([`crate::servers::reach`]): what's asked of them is asked of that
    /// one, or of none.
    pub reach: Option<String>,
}

impl Draft {
    /// Its words as a message from `from`, to read it by (its files
    /// named only: they're read when it's sent).
    pub fn outgoing(&self, from: &str) -> crate::compose::Outgoing {
        crate::compose::Outgoing {
            from: Person { name: String::new(), address: from.to_owned() },
            to: crate::mime::addresses(&self.to),
            cc: crate::mime::addresses(&self.cc),
            bcc: crate::mime::addresses(&self.bcc),
            subject: self.subject.clone(),
            text: self.text.clone(),
            in_reply_to: self.in_reply_to.clone(),
            references: self.references.clone(),
            id: self.id.clone(),
            date: self.saved,
            ..Default::default()
        }
    }

    /// It as its account's Drafts would list it, sent from `from`: kept
    /// here only, so with no UID.
    pub fn summary(&self, from: &str) -> Summary {
        let words: Vec<&str> = self.text.split_whitespace().collect();
        Summary {
            uid: 0,
            id: self.id.clone(),
            in_reply_to: self.in_reply_to.clone(),
            references: self.references.clone(),
            from: Person { name: String::new(), address: from.to_owned() },
            to: crate::mime::addresses(&self.to),
            cc: crate::mime::addresses(&self.cc),
            subject: self.subject.clone(),
            date: self.saved,
            snippet: words.join(" ").chars().take(200).collect(),
            flags: Flags { seen: true, draft: true, ..Flags::default() },
            attachments: self.attachments.len().min(usize::from(u16::MAX)) as u16,
            ..Summary::default()
        }
    }
}

/// Drafts kept only here (saved with no way to their server, or before it
/// had them) put in their account's Drafts as the server's are: listed
/// and counted there, found by a search, in the conversation they answer.
/// (Only here, they were in no list: Astra's review.) One with a copy on
/// a server is the server's already, and one whose Message-ID its Drafts
/// lists, too.
pub fn add_local_drafts(kept: &mut [Kept], drafts: &[Draft]) {
    // (Kept only here, or saved here since its copy there was: edited
    // offline, the server's older words were what Drafts showed: Astra's
    // and Neon's reviews.)
    for d in drafts.iter().filter(|d| d.server.is_none() || d.rev > d.uploaded) {
        // (Its account by its id; a draft of before ids, by its address,
        // where only one account has it: Astra's review.)
        let at = kept.iter().position(|k| k.account.is(&d.account)).or_else(|| {
            let by_address: Vec<usize> = kept.iter().enumerate().filter(|(_, k)| k.account.address.eq_ignore_ascii_case(&d.account)).map(|(i, _)| i).collect();
            (by_address.len() == 1).then(|| by_address[0])
        });
        let Some(k) = at.map(|i| &mut kept[i]) else { continue };
        let from = k.account.address.clone();
        // (No Drafts listed yet (offline the first time): one shown here.)
        if !k.folders.iter().any(|(f, _)| f.role == Role::Drafts) {
            k.folders.push((Folder { name: "Drafts".into(), role: Role::Drafts, delimiter: None, validity: 0, uid_next: 0, exists: 0 }, Vec::new()));
        }
        let Some((_, listed)) = k.folders.iter_mut().find(|(f, _)| f.role == Role::Drafts) else { continue };
        // (Its server copy's summary, older than what's here, in its
        // place; one only here beside a copy there of its id: that one.)
        if d.server.is_some() {
            listed.retain(|s| s.id != d.id);
        }
        if !listed.iter().any(|s| s.id == d.id) {
            listed.push(d.summary(&from));
        }
    }
}

impl Default for Account {
    fn default() -> Self {
        Account { provider: crate::Provider::Gmail, address: String::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (Store, PathBuf) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = PathBuf::from(format!("/var/tmp/olo-mail-store-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        (Store::at(&dir), dir)
    }

    #[test]
    fn roles_and_names() {
        let f = |name: &str, flags: &[&str]| Role::of(name, &flags.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(f("INBOX", &[]), Role::Inbox);
        assert_eq!(f("[Gmail]/Sent Mail", &["\\HasNoChildren", "\\Sent"]), Role::Sent);
        assert_eq!(f("[Gmail]/All Mail", &["\\All"]), Role::All);
        assert_eq!(f("[Gmail]/Starred", &["\\Flagged"]), Role::Virtual);
        assert_eq!(f("Archive", &["\\Archive"]), Role::Archive);
        assert_eq!(f("INBOX.Spam", &[]), Role::Junk);
        assert_eq!(f("Receipts", &[]), Role::Other);
        // (A name's role at the top or under the inbox only: a folder of
        // the person's named so is theirs.)
        assert_eq!(f("Trash", &[]), Role::Trash);
        assert_eq!(f("Projects/Trash", &[]), Role::Other);
        assert_eq!(f("Projects.Bin", &[]), Role::Other);
        // (A German or French server that says no special use: its names.)
        assert_eq!(f("Gesendete Objekte", &[]), Role::Sent);
        assert_eq!(f("INBOX.Entwürfe", &[]), Role::Drafts);
        assert_eq!(f("Corbeille", &[]), Role::Trash);
        assert!(Role::said(&["\\HasNoChildren".into(), "\\Trash".into()]) && !Role::said(&["\\HasNoChildren".into()]));
        let folder = |name: &str, d: Option<char>| Folder { name: name.into(), delimiter: d, ..Folder::default() }.shown();
        assert_eq!(folder("[Gmail]/Sent Mail", Some('/')), "Sent Mail");
        assert_eq!(folder("Work/Projects", Some('/')), "Work / Projects");
        assert_eq!(folder("INBOX.Receipts", Some('.')), "Receipts");
        assert_eq!(Flags::of(&["\\Seen".into(), "$Forwarded".into()]), Flags { seen: true, forwarded: true, ..Flags::default() });
    }

    #[test]
    fn summary_needs_heal() {
        let truncated = Summary { uid: 1, size: 69_616, ..Summary::default() };
        assert!(truncated.needs_heal());
        let healed_no_subject = Summary { uid: 2, id: "x@y".into(), from: Person::new("", "a@b"), snippet: "hi".into(), size: 20_000, version: SUMMARY_VERSION, ..Summary::default() };
        assert!(!healed_no_subject.needs_heal());
        let small_complete = Summary { uid: 3, id: "s@y".into(), from: Person::new("", "s@y"), subject: "Small".into(), snippet: "Tiny".into(), size: 300, ..Summary::default() };
        assert!(!small_complete.needs_heal());
        let small_empty = Summary { uid: 4, size: 300, ..Summary::default() };
        assert!(small_empty.needs_heal());
    }

    /// Kept and read back; another name's file isn't a mailbox's; keys
    /// the same for the same message, whatever its mailbox.
    #[test]
    fn names_keys_and_snoozes_kept_apart() {
        // A message without a Message-ID is its mailbox's numbering's: a
        // new one at its UID after renumbering is another message.
        let ada = "gmail:ada@example.com";
        assert_ne!(key_of(ada, "", "INBOX", 1, 3), key_of(ada, "", "INBOX", 2, 3));
        // Two accounts' names that differ by a character the disk can't
        // have: two folders.
        assert_ne!(file_name("fastmail:sales=west@x.example"), file_name("fastmail:sales_west@x.example"));
        assert_eq!(file_name("fastmail:Ada@x.example"), file_name("fastmail:ada@x.example"));
        // Snoozes that can't be read aren't written over by the next one.
        let (s, dir) = store();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(s.snoozed_path(), b"{not snoozes").unwrap();
        assert!(s.change_snoozed(|all| all.push(Snooze { account: ada.into(), ids: vec!["x@y".into()], until: 9, ..Snooze::default() })).is_err());
        assert_eq!(std::fs::read(s.snoozed_path()).unwrap(), b"{not snoozes");
        // None yet: a first one kept.
        std::fs::remove_file(s.snoozed_path()).unwrap();
        assert_eq!(s.change_snoozed(|all| all.push(Snooze { account: ada.into(), ids: vec!["x@y".into()], until: 9, ..Snooze::default() })).unwrap().len(), 1);
        // A draft let go of, and one that isn't there: both Ok.
        let d = Draft { id: "d@x".into(), account: ada.into(), rev: new_rev(), ..Draft::default() };
        s.save_draft(&d).unwrap();
        assert!(s.remove_draft("d@x").is_ok() && s.remove_draft("d@x").is_ok());
        assert!(new_rev() < new_rev());
        // (An IMAP account always has a saved version: none named, its
        // files aren't held, so nothing read or written blind.)
        assert!(s.lock_at("imap:ada@example.org", None).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn kept_and_read_back() {
        use std::os::unix::fs::PermissionsExt as _;
        let (s, dir) = store();
        let account = Account { provider: crate::Provider::Gmail, address: "Ada@Example.com".into() };
        let ada = &account.id();
        assert_eq!(ada, "gmail:ada@example.com");
        let folders = vec![Folder { name: "INBOX".into(), role: Role::Inbox, validity: 7, uid_next: 4, exists: 3, delimiter: Some('/') }];
        s.save_folders(ada, &folders).unwrap();
        assert_eq!(s.folders("GMAIL:ada@example.com"), folders);
        let m = Summary { uid: 3, id: "x@y".into(), subject: "Hi".into(), from: Person::new("Bob", "bob@example.org"), flags: Flags { seen: true, ..Flags::default() }, ..Summary::default() };
        s.save_summaries(ada, "INBOX", std::slice::from_ref(&m)).unwrap();
        assert_eq!(s.summaries(ada, "INBOX"), std::slice::from_ref(&m));
        assert!(s.summaries(ada, "Other").is_empty());
        let kept = s.load(std::slice::from_ref(&account));
        assert_eq!(kept[0].folders, [(folders[0].clone(), vec![m])]);
        assert_eq!(key_of(ada, "x@y", "INBOX", 0, 3), key_of("gmail:ada@example.com", "x@y", "[Gmail]/All Mail", 0, 9));
        assert_ne!(key_of(ada, "", "INBOX", 0, 3), key_of(ada, "", "INBOX", 0, 4));
        // (The same address at Fastmail: another mailbox, kept apart.)
        let fastmail = Account { provider: crate::Provider::Fastmail, address: "ada@example.com".into() };
        assert!(s.load(std::slice::from_ref(&fastmail))[0].folders.is_empty());
        assert_ne!(key_of(&fastmail.id(), "x@y", "", 0, 0), key_of(ada, "x@y", "", 0, 0));
        s.save_body(ada, "k1", b"raw").unwrap();
        assert_eq!(s.body(ada, "k1").as_deref(), Some(&b"raw"[..]));
        s.forget_body(ada, "k1");
        assert_eq!(s.body(ada, "k1"), None);
        let d = Draft { id: "d1@example.com".into(), account: ada.into(), subject: "Draft".into(), saved: 5, ..Draft::default() };
        s.save_draft(&d).unwrap();
        assert_eq!(s.drafts(), [d]);
        s.remove_draft("d1@example.com").unwrap();
        assert!(s.drafts().is_empty());
        // (Nothing left half written, nor a lock, in the account's own
        // folder, which windows watch; what's kept is the person's own.)
        assert!(std::fs::read_dir(s.dir(ada)).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains(".new") && !e.file_name().to_string_lossy().contains("lock")));
        let _l = s.lock(ada).unwrap();
        assert!(std::fs::read_dir(s.dir(ada)).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains("lock")));
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&s.dir(ada)), mode(&s.dir(ada).join("folders.json"))), (0o700, 0o600));
        // (Snoozes changed under the store's hold: each change kept.)
        let a = Snooze { account: ada.into(), ids: vec!["a".into()], until: 10, ..Snooze::default() };
        let b = Snooze { ids: vec!["b".into()], ..a.clone() };
        s.change_snoozed(|all| all.push(a.clone())).unwrap();
        s.change_snoozed(|all| all.push(b.clone())).unwrap();
        assert_eq!(s.change_snoozed(|all| all.retain(|x| x.ids != a.ids)).unwrap(), [b]);
        // (An account moved to another server: what was kept of the old
        // one is forgotten, never shown as the new one's; the same server
        // keeps it. keep_reach holds the account itself.)
        drop(_l);
        let one = || Some("imap.one.example:993:Tls:ada".to_owned());
        // (Its mark unreadable (here, a folder): said, nothing changed.)
        let mark = s.dir(ada).join("reach");
        std::fs::create_dir_all(&mark).unwrap();
        assert!(s.keep_reach(ada, "imap.one.example:993:Tls:ada", one).is_err());
        assert_eq!(s.folders(ada), folders);
        std::fs::remove_dir(&mark).unwrap();
        // (Kept with no mark of whose it is: not taken as this server's.)
        s.keep_reach(ada, "imap.one.example:993:Tls:ada", one).unwrap();
        assert!(s.folders(ada).is_empty());
        s.save_folders(ada, &folders).unwrap();
        s.keep_reach(ada, "imap.one.example:993:Tls:ada", one).unwrap();
        assert_eq!(s.folders(ada), folders);
        // (A reader of the server before, late: refused, the new one's
        // mail kept.)
        assert!(s.keep_reach(ada, "imap.one.example:993:Tls:ada", || Some("imap.two.example:993:Tls:ada".into())).is_err());
        assert_eq!(s.folders(ada), folders);
        s.keep_reach(ada, "imap.two.example:993:Tls:ada", || Some("imap.two.example:993:Tls:ada".into())).unwrap();
        assert!(s.folders(ada).is_empty());
        assert!(s.reach_is(ada, "imap.two.example:993:Tls:ada") && !s.reach_is(ada, "imap.one.example:993:Tls:ada"));
        // (A reader of the server before writes nothing into the new one's.)
        assert!(s.lock_at(ada, Some("imap.one.example:993:Tls:ada")).is_err());
        // (Each hold let go of before the next: a second hold waits for
        // the first, in this process too.)
        drop(s.lock_at(ada, Some("imap.two.example:993:Tls:ada")).unwrap());
        drop(s.lock_at(ada, None).unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }
}
