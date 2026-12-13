//! Where the pool keeps itself: `pool.vault` in the config directory,
//! sealed as Passwords seals its store ("TABP", a format byte, a 24-byte
//! nonce, then the JSON sealed with XChaCha20-Poly1305, the header as
//! associated data). The key is 32 random bytes in the login keyring,
//! which PAM unlocks at login, so the gateway can work (and save the
//! sign-ins its providers rotate) without asking; `OLO_POOL_KEYFILE`
//! keeps the key in a file instead (tests).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::model::{Account, Credential, PendingRemoteClaim, Provider, RemoteClaimRecord};

const MAGIC: &[u8; 4] = b"TABP";
/// The sidecar's ([`LATER`]): never taken for the vault, nor the vault for it.
const LATER_MAGIC: &[u8; 4] = b"TABL";
const FORMAT: u8 = 1;
pub const OWNERS: &str = "pool.accounts";
const OWNER_MAGIC: &[u8; 4] = b"OAPN";
// (Kept with every other secret of Olo's, which Backup takes along.)
#[cfg(feature = "desktop")]
const KEY_ATTRS: &[(&str, &str)] = olo_system::secrets::POOL_KEY.attributes;

fn default_true() -> bool {
    true
}

/// Everything kept: the accounts and, by account id, their sign-ins.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Saved {
    pub accounts: Vec<Account>,
    pub credentials: BTreeMap<String, Credential>,
    /// Recent keeper-side delegated claim outcomes keyed by `op_id`.
    #[serde(default)]
    pub remote_claims: Vec<RemoteClaimRecord>,
    /// Unreconciled borrower-side delegated claims (persisted before dispatch).
    #[serde(default)]
    pub pending_remote_claims: Vec<PendingRemoteClaim>,
    /// True until a v2+ desktop confirms delegation (`carried.host_claims == true`
    /// or an `Ask::Redeem`). Defaults to `true` when deserializing a legacy v1
    /// vault without this field so a v2 host never double-claims beside a v1
    /// desktop; fresh in-memory `Saved::default()` starts `false`.
    #[serde(default = "default_true")]
    pub legacy_desktop_claims: bool,
    /// The person's "Never use usage credits": with every account's
    /// allowance out and no reset to claim, the pool says so (a 429 with
    /// the soonest reset) rather than turn to an account its provider
    /// answers from paid usage credits it's known to (`schedule::pick_paid`).
    /// Kept in the sidecar ([`Later`]), which a pool from before it never
    /// writes: a rollback's save of the vault can't drop it (Astra's review,
    /// 2026-11-28, #25); read from the vault too, where an earlier build of
    /// this kept it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub never_credits: bool,
}

pub fn path() -> PathBuf {
    olo_xdg::config_dir().join("pool.vault")
}

/// Beside the vault, sealed as it is with its key: what a pool from before
/// Antigravity can't read, Antigravity's accounts, their sign-ins and their
/// claims ([`Later`]). So a rollback to one of those opens `pool.vault` as
/// it always did (one `"agy"` in its accounts and the whole vault was
/// "damaged" to it: Astra's review, 2026-11-28, #18), and leaves this
/// alone, for the next upgrade to find again whole.
pub const LATER: &str = "pool-later.vault";

/// Whether there's anything kept at `vault` (it, or its sidecar).
pub fn exists_at(vault: &Path) -> bool {
    kept_at(vault).unwrap_or(true)
}

/// [`exists_at`], said only where it's known: an error where the folder
/// can't be looked in (its permissions, a mount gone), never taken for
/// nothing kept there (Astra's second review, 2026-11-28, #14: both
/// `exists()` said no, an empty pool was opened, and its first save went
/// over the vault).
pub fn kept_at(vault: &Path) -> Result<bool, String> {
    for file in [vault.to_path_buf(), vault.with_file_name(LATER)] {
        match std::fs::symlink_metadata(&file) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(false)
}

/// What goes in the sidecar ([`LATER`]): each Antigravity account, its
/// sign-in, a claim of its delegated and not yet settled, a keeper's record
/// of a claim made for it (with its account: the two files are written one
/// after the other, and a claim's intent and its outcome split between them
/// was told "unclear" again after a crash between; Astra's review,
/// 2026-11-28, #5), and the person's spending preference.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Later {
    #[serde(default)]
    accounts: Vec<Account>,
    #[serde(default)]
    credentials: BTreeMap<String, Credential>,
    #[serde(default)]
    pending_remote_claims: Vec<PendingRemoteClaim>,
    #[serde(default)]
    remote_claims: Vec<RemoteClaimRecord>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    never_credits: bool,
}

impl Later {
    fn is_empty(&self) -> bool {
        self.accounts.is_empty() && self.credentials.is_empty() && self.pending_remote_claims.is_empty() && self.remote_claims.is_empty() && !self.never_credits
    }
}

/// Whether a pool from before Antigravity reads `p` (its `Provider` had
/// Claude and Codex alone).
fn read_before_later(p: Provider) -> bool {
    matches!(p, Provider::Claude | Provider::Codex)
}

/// `saved` as kept: what a pool from before Antigravity reads (the vault),
/// and the rest (the sidecar).
fn split(saved: &Saved) -> (Saved, Later) {
    let mut base = Saved { legacy_desktop_claims: saved.legacy_desktop_claims, ..Saved::default() };
    let mut later = Later { never_credits: saved.never_credits, ..Later::default() };
    for a in &saved.accounts {
        if read_before_later(a.provider) {
            base.accounts.push(a.clone());
        } else {
            later.accounts.push(a.clone());
        }
    }
    for (id, c) in &saved.credentials {
        if later.accounts.iter().any(|a| a.id == *id) {
            later.credentials.insert(id.clone(), c.clone());
        } else {
            base.credentials.insert(id.clone(), c.clone());
        }
    }
    for c in &saved.pending_remote_claims {
        if read_before_later(c.provider) {
            base.pending_remote_claims.push(c.clone());
        } else {
            later.pending_remote_claims.push(c.clone());
        }
    }
    for r in &saved.remote_claims {
        if r.account.as_deref().is_some_and(|id| later.accounts.iter().any(|a| a.id == id)) {
            later.remote_claims.push(r.clone());
        } else {
            base.remote_claims.push(r.clone());
        }
    }
    (base, later)
}

/// The vault's `base` and its sidecar's `later` as one, as they were kept.
/// A row in both (a vault from before the sidecar, whose save moving it
/// over got as far as the sidecar: written first, so the newer) is the
/// sidecar's, its account and its sign-in together, never one's account
/// with the other's sign-in (Astra's review, 2026-11-28, #6: one paused, or
/// signed in as another, came back as it was). A sign-in in the vault with
/// no row there (a copy from before the sidecar, finishing as it hands
/// over, renewed one into it) is the one lasting longer, while the
/// sidecar's is of the sign-in that copy renewed: one signed in anew since
/// (`Account::login`, which a copy from before never sets) is the
/// sidecar's whatever the other lasts (Astra's second review, #12: A's
/// renewal, written so after B's sign-in, came back as B's).
fn joined(mut base: Saved, later: Later) -> Saved {
    let mut moved = Vec::new();
    let signed_anew: Vec<String> = later.accounts.iter().filter(|a| a.login != 0).map(|a| a.id.clone()).collect();
    for a in later.accounts {
        match base.accounts.iter_mut().find(|b| b.id == a.id) {
            Some(b) => {
                moved.push(a.id.clone());
                *b = a;
            }
            None => base.accounts.push(a),
        }
    }
    for (id, c) in later.credentials {
        match base.credentials.get(&id) {
            Some(b) if !moved.contains(&id) && !signed_anew.contains(&id) && b.expires_at.unwrap_or(i64::MIN) > c.expires_at.unwrap_or(i64::MIN) => {}
            _ => {
                base.credentials.insert(id, c);
            }
        }
    }
    for c in later.pending_remote_claims {
        if !base.pending_remote_claims.iter().any(|b| b.op_id == c.op_id) {
            base.pending_remote_claims.push(c);
        }
    }
    for r in later.remote_claims {
        match base.remote_claims.iter_mut().find(|b| b.op_id == r.op_id) {
            Some(b) => *b = r,
            None => base.remote_claims.push(r),
        }
    }
    base.never_credits |= later.never_credits;
    base
}

/// The most a vault's file holds: thousands of accounts' rows and sign-ins
/// are a few megabytes.
const MOST: u64 = 64 << 20;

/// What the file at `path` holds, if it's there: a plain file no bigger
/// than [`MOST`], opened without waiting (a pipe put there can't hold the
/// opener) and read no further. `Err(Ok(e))`: couldn't be read now (try
/// again); `Err(Err(e))`: never a vault's (set aside).
fn read_file(path: &Path) -> Result<Option<Vec<u8>>, Result<String, String>> {
    read_checked(path, false)
}

fn read_checked(path: &Path, private: bool) -> Result<Option<Vec<u8>>, Result<String, String>> {
    use std::{
        io::Read as _,
        os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    };
    let flags = libc::O_NONBLOCK | libc::O_CLOEXEC | if private { libc::O_NOFOLLOW } else { 0 };
    let file = match std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Ok(format!("Couldn’t read the pool: {e}"))),
    };
    let meta = file.metadata().map_err(|e| Ok(format!("Couldn’t read the pool: {e}")))?;
    // Check the open file. A rename after a pathname check could swap it.
    // SAFETY: geteuid takes no arguments and has no preconditions.
    if private && (meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() }) {
        return Err(Ok("The ownership record is not private.".into()));
    }
    if !meta.is_file() {
        return Err(Err(format!("{} isn’t a vault (not a plain file)", path.display())));
    }
    // (Bigger than the pool reads: kept as it is, never set aside, and
    // said; a writer from before the limit may have made it so. Astra's
    // second review, 2026-11-28, #13.)
    let too_big = || Ok(format!("{} is bigger than the pool reads ({} MB at most): it’s kept as it is", path.display(), MOST >> 20));
    if meta.len() > MOST {
        return Err(too_big());
    }
    let mut b = Vec::new();
    file.take(MOST + 1).read_to_end(&mut b).map_err(|e| Ok(format!("Couldn’t read the pool: {e}")))?;
    if b.len() as u64 > MOST {
        return Err(too_big());
    }
    Ok(Some(b))
}

/// `path` moved aside as unreadable, under a name of its own that no other
/// takes (never one set aside before: a second in the same second wrote
/// over the first, Astra's review, 2026-11-28, #22).
pub(crate) fn set_aside(path: &Path) -> Result<PathBuf, String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for n in 0u32..1000 {
        let aside = path.with_file_name(format!("{name}.unreadable-{}-{}-{n}", crate::model::now(), std::process::id()));
        match rename_new(path, &aside) {
            Ok(()) => return Ok(aside),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Couldn’t set aside the unreadable {name}: {e}")),
        }
    }
    Err(format!("Couldn’t set aside the unreadable {name}"))
}

/// `from` renamed `to`, never over what's there (`AlreadyExists` then):
/// `renameat2`'s `RENAME_NOREPLACE`, or where a filesystem hasn't that, a
/// second link made and the first taken away.
pub(crate) fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    let f = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let t = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: two NUL-ended paths, alive for the call.
    if unsafe { libc::renameat2(libc::AT_FDCWD, f.as_ptr(), libc::AT_FDCWD, t.as_ptr(), libc::RENAME_NOREPLACE) } == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    if e.raw_os_error() != Some(libc::EINVAL) {
        return Err(e);
    }
    std::fs::hard_link(from, to)?;
    // (`from` replaced between the two by another writer: its file left
    // where it is, never unlinked for the one linked; Astra's second
    // review, #40.)
    let same = |a: &Path, b: &Path| -> std::io::Result<bool> {
        use std::os::unix::fs::MetadataExt as _;
        let (a, b) = (std::fs::symlink_metadata(a)?, std::fs::symlink_metadata(b)?);
        Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
    };
    if !same(from, to)? {
        let _ = std::fs::remove_file(to);
        return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "it was replaced as it was moved"));
    }
    std::fs::remove_file(from)
}

/// Beside the store, put there by a backup imported on another computer
/// (Preferences' `backup.rs` names it too): its accounts are paused as
/// it's next opened.
pub const ARRIVED: &str = "pool-arrived.json";

/// The same for the sidecar's accounts alone, put there before its files:
/// taken away only once they're paused, never by a pool from before the
/// sidecar, which pauses the vault's and takes [`ARRIVED`] away (Astra's
/// second review, 2026-11-28, #9).
pub const LATER_ARRIVED: &str = "pool-later-arrived.json";

/// Beside the store once Preferences put it back from a backup: a pool
/// running then opens it again rather than save its own over it with the
/// key it opened before; one opening it takes this away (Astra's second
/// review, 2026-11-28, #17).
pub const RESTORED: &str = "pool-restored.json";

fn keyfile() -> Option<PathBuf> {
    let named = std::env::var_os("OLO_POOL_KEYFILE").map(PathBuf::from);
    // (On a Rex host there is no login keyring: the key is a file
    // beside the vault, the account's alone, as the vault is.)
    #[cfg(not(feature = "desktop"))]
    let named = named.or_else(|| Some(path().with_extension("key")));
    named
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("random bytes");
    b
}

/// A new account id: 16 hex digits.
pub fn new_id() -> String {
    random::<8>().iter().map(|b| format!("{b:02x}")).collect()
}

/// A random (version 4) UUID.
pub fn new_uuid() -> String {
    let mut b = random::<16>();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// The key: from the key `file` ([`keyfile`]) or the login keyring; made
/// (and kept) when there is none and nothing sealed yet.
fn key(file: Option<PathBuf>, sealed_exists: bool) -> Result<Zeroizing<[u8; 32]>, String> {
    let missing = || "The pool’s key is missing from the login keyring, so its accounts can’t be opened.".to_owned();
    let mut bytes = match file {
        Some(file) => match read_key(&file) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !sealed_exists => {
                let k = Zeroizing::new(random::<32>().to_vec());
                write_private(&file, &k).map_err(|e| format!("Couldn’t keep the key: {e}"))?;
                k
            }
            Err(_) if sealed_exists => return Err(missing()),
            Err(e) => return Err(format!("Couldn’t read the key: {e}")),
        },
        #[cfg(not(feature = "desktop"))]
        None => unreachable!("a host's pool always has a key file"),
        #[cfg(feature = "desktop")]
        None => match olo_system::secrets::lookup(KEY_ATTRS) {
            Ok(Some(b)) => Zeroizing::new(b),
            Ok(None) if sealed_exists => return Err(missing()),
            Ok(None) => {
                let k = Zeroizing::new(random::<32>().to_vec());
                olo_system::secrets::store(olo_system::secrets::POOL_KEY.label, KEY_ATTRS, &k).map_err(|e| format!("Couldn’t keep the key in the login keyring: {e}"))?;
                k
            }
            Err(e) => return Err(format!("Couldn’t reach the login keyring: {e}")),
        },
    };
    let key: [u8; 32] = bytes.as_slice().try_into().map_err(|_| "The pool’s key is damaged.".to_owned())?;
    bytes.zeroize();
    Ok(Zeroizing::new(key))
}

/// The key file's bytes: a plain file opened without waiting (a pipe put
/// there can't hold the opener) and read no further than one byte past a
/// key (Astra's second review, 2026-11-28, #15: a pipe stalled the host
/// and a big file was read whole before its length was refused).
fn read_key(file: &Path) -> std::io::Result<Zeroizing<Vec<u8>>> {
    use std::{io::Read as _, os::unix::fs::OpenOptionsExt as _};
    let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(file)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "not a plain file"));
    }
    let mut b = Zeroizing::new(Vec::with_capacity(33));
    f.take(33).read_to_end(&mut b)?;
    Ok(b)
}

/// Write `bytes` to `path` readable only by us, replacing it whole.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::{
        io::Write,
        os::unix::fs::OpenOptionsExt,
        sync::atomic::{AtomicU64, Ordering},
    };
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("pool");
    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{name}.{pid}.{seq}.tmp"));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn seal(key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
    seal_as(MAGIC, key, plain)
}

fn seal_as(magic: &[u8; 4], key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
    let nonce = random::<24>();
    let mut header = magic.to_vec();
    header.push(FORMAT);
    let sealed = XChaCha20Poly1305::new(key.into()).encrypt(&XNonce::from(nonce), Payload { msg: plain, aad: &header }).expect("sealing");
    let mut out = header;
    out.extend_from_slice(&nonce);
    out.extend(sealed);
    out
}

fn open(key: &[u8; 32], bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    open_as(MAGIC, key, bytes)
}

fn open_as(magic: &[u8; 4], key: &[u8; 32], bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    let damaged = || "The pool’s file is damaged.".to_owned();
    if bytes.len() < 5 + 24 || &bytes[..4] != magic || bytes[4] != FORMAT {
        return Err(damaged());
    }
    let (header, rest) = bytes.split_at(5);
    let (nonce, sealed) = rest.split_at(24);
    XChaCha20Poly1305::new(key.into())
        .decrypt(&XNonce::try_from(nonce).map_err(|_| damaged())?, Payload { msg: sealed, aad: header })
        .map(Zeroizing::new)
        .map_err(|_| "The pool’s file can’t be opened with its key.".to_owned())
}

/// The sealed store, with its key (opened once).
pub struct Store {
    path: PathBuf,
    key: Zeroizing<[u8; 32]>,
}

impl Store {
    /// Construct a store at `path` with an explicit key (for isolated tests
    /// without touching the login keyring or process environment).
    pub fn with_key(path: PathBuf, key: [u8; 32]) -> Store {
        Store { path, key: Zeroizing::new(key) }
    }

    /// Open (blocks on the keyring): the store and what it holds.
    pub fn open() -> Result<(Store, Saved), String> {
        Store::open_at(path())
    }

    pub fn open_at(path: PathBuf) -> Result<(Store, Saved), String> {
        Store::open_keyed(path, keyfile())
    }

    /// [`Store::open_at`], its key in `file` (the login keyring's, `None`).
    fn open_keyed(path: PathBuf, file: Option<PathBuf>) -> Result<(Store, Saved), String> {
        // (Either file there means a key was made: never a new one, which
        // would set the sidecar aside as unreadable and open an empty pool;
        // Astra's and Neon's reviews, 2026-11-28.)
        let sealed = exists_at(&path) || ownership_present(&path) || (path == self::path() && crate::clients::accounts_required().unwrap_or(true));
        let key = key(file, sealed)?;
        Store::opened(path, key)
    }

    /// [`Store::open_at`], with its key.
    fn opened(path: PathBuf, key: Zeroizing<[u8; 32]>) -> Result<(Store, Saved), String> {
        let store = Store { path, key };
        let base = store.read_base()?;
        // (A sidecar that can't be opened, one from another computer whose
        // key didn't come with it, is set aside whole, never written over;
        // one that can't be read now is tried again, never set aside.)
        let mut quarantined = false;
        let later = match store.read_later() {
            Ok(later) => later,
            Err(Ok(e)) => return Err(e),
            Err(Err(e)) => {
                let aside = store.set_aside_later()?;
                quarantined = true;
                tracing::warn!("pool: Antigravity's accounts' file can't be opened ({e}): set aside as {}; usage credits never used until the person says otherwise", aside.display());
                // (The person's "Never Use Usage Credits" was in it: not
                // known now, so the safe way, never, until they set it
                // again, as Pool ▸ Never Use Usage Credits shows; Astra's
                // second review, 2026-11-28, #16: it came back off, and
                // paid fallback with it.)
                Later { never_credits: true, ..Later::default() }
            }
        };
        let mut saved = joined(base, later);
        // (That kept at once: opened again before any other save, it's still
        // never; Astra's and Neon's third reviews, 2026-11-29, #18 and #7:
        // the next opening found no sidecar, and the preference off.)
        if quarantined {
            store.save(&saved)?;
        }
        // Brought from another computer by a backup (Preferences ▸ Backup
        // leaves this beside it): its accounts are paused here till the
        // person turns them on. Their sign-ins renew themselves, and two
        // computers renewing one would sign each other out.
        let arrived = store.path.with_file_name(ARRIVED);
        if arrived.exists() {
            for a in &mut saved.accounts {
                a.enabled = false;
            }
            store.save(&saved)?;
            let _ = std::fs::remove_file(&arrived);
            tracing::info!(accounts = saved.accounts.len(), "pool: from another computer, its accounts paused");
        }
        let later_arrived = store.path.with_file_name(LATER_ARRIVED);
        if later_arrived.exists() {
            for a in saved.accounts.iter_mut().filter(|a| !read_before_later(a.provider)) {
                a.enabled = false;
            }
            store.save(&saved)?;
            let _ = std::fs::remove_file(&later_arrived);
            tracing::info!("pool: from another computer, its Antigravity accounts paused");
        }
        // (Opened as it was put back: nothing to open again.)
        let _ = std::fs::remove_file(store.path.with_file_name(RESTORED));
        Ok((store, saved))
    }

    /// Whether the store was put back from a backup since it was opened
    /// ([`RESTORED`]).
    pub fn restored(&self) -> bool {
        self.path.with_file_name(RESTORED).exists()
    }

    /// Seal and write `saved` (blocks on the disk: call it off the UI and
    /// async threads): what a pool from before Antigravity reads in the
    /// vault, the rest in its sidecar ([`LATER`]), written first (each
    /// whole; an account is in one or the other, so either kept alone is
    /// that account's as it was), and gone where it holds nothing.
    pub fn save(&self, saved: &Saved) -> Result<(), String> {
        let (base, later) = split(saved);
        // (Both sealed, and each measured against what the pool reads,
        // before either is written: never a vault saved that its next
        // opening would refuse; Astra's second review, 2026-11-28, #13.)
        let later = if later.is_empty() {
            None
        } else {
            let plain = Zeroizing::new(serde_json::to_vec(&later).map_err(|e| e.to_string())?);
            Some(seal_as(LATER_MAGIC, &self.key, &plain))
        };
        let plain = Zeroizing::new(serde_json::to_vec(&base).map_err(|e| e.to_string())?);
        let base = seal(&self.key, &plain);
        if later.as_ref().map_or(0, Vec::len).max(base.len()) as u64 > MOST {
            return Err(format!("Couldn’t save the pool: its accounts have grown bigger than it keeps ({} MB at most).", MOST >> 20));
        }
        match later {
            None => match std::fs::remove_file(self.later_path()) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("Couldn’t save the pool: {e}")),
                _ => {}
            },
            Some(sealed) => write_private(&self.later_path(), &sealed).map_err(|e| format!("Couldn’t save the pool: {e}"))?,
        }
        write_private(&self.path, &base).map_err(|e| format!("Couldn’t save the pool: {e}"))?;
        let dir = self.path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(|e| format!("Couldn’t sync the pool directory: {e}"))?;
        Ok(())
    }

    /// What the file holds now (another copy of the pool, the one an
    /// upgrade handed over to or from, may have written it since), its
    /// sidecar's with it.
    pub fn read(&self) -> Result<Saved, String> {
        let base = self.read_base()?;
        let later = self.read_later().map_err(|e| e.unwrap_or_else(|e| e))?;
        Ok(joined(base, later))
    }

    /// What the vault holds (nothing, where there's none yet: a save
    /// writes the sidecar first, and only the sidecar may be there), as
    /// opening it and reading it again both take it.
    fn read_base(&self) -> Result<Saved, String> {
        let Some(bytes) = read_file(&self.path).map_err(|e| e.unwrap_or_else(|e| e))? else { return Ok(Saved::default()) };
        let plain = open(&self.key, &bytes)?;
        serde_json::from_slice(&plain).map_err(|_| "The pool’s file is damaged.".to_owned())
    }

    /// The sidecar beside the vault ([`LATER`]).
    fn later_path(&self) -> PathBuf {
        self.path.with_file_name(LATER)
    }

    /// The sidecar that couldn't be opened set aside, and where. What was
    /// moved is looked at again: a sidecar that opens, put there since it
    /// was read (a restore's), goes back, and opening is tried again,
    /// never the good one set aside for the bad one read (Astra's second
    /// review, 2026-11-28, #40).
    fn set_aside_later(&self) -> Result<PathBuf, String> {
        let aside = set_aside(&self.later_path())?;
        let good = matches!(read_file(&aside), Ok(Some(b)) if open_as(LATER_MAGIC, &self.key, &b).ok().is_some_and(|plain| serde_json::from_slice::<Later>(&plain).is_ok()));
        if good {
            let _ = rename_new(&aside, &self.later_path());
            return Err("Antigravity’s accounts’ file changed as it was opened; it’s opened again.".into());
        }
        Ok(aside)
    }

    /// What the sidecar holds (nothing, where there's none). `Err(Ok(e))`:
    /// it couldn't be read now (a permission, the disk: tried again);
    /// `Err(Err(e))`: what's there isn't a sidecar of this key's (not a
    /// plain file, too big, another key's or damaged: set aside).
    fn read_later(&self) -> Result<Later, Result<String, String>> {
        let Some(bytes) = read_file(&self.later_path())? else { return Ok(Later::default()) };
        let plain = open_as(LATER_MAGIC, &self.key, &bytes).map_err(Err)?;
        serde_json::from_slice(&plain).map_err(|_| Err("The pool’s file is damaged.".to_owned()))
    }

    /// Account `id`'s sign-in `renewed` (from `prior`, of the sign-in made
    /// as `login`, `Account::login`) written in, the rest of the file as it
    /// is: what a copy of the pool finishing its last requests keeps (the
    /// new one owns everything else), with the store's lock held. Only while
    /// the file still has `prior` for that very sign-in: one the new copy
    /// signed in anew meanwhile (as another account or the same, with or
    /// without an email), renewed itself, or removed, is left as the new
    /// copy has it (Neon's and Astra's second reviews, 2026-11-28, #4 and
    /// #11: the email alone let a new sign-in of the same account, or one
    /// with no email, be written over). Whether it was written.
    pub fn put_credential(&self, id: &str, prior: &Credential, renewed: &Credential, login: i64) -> Result<bool, String> {
        let mut saved = self.read()?;
        let Some(a) = saved.accounts.iter().find(|a| a.id == id) else { return Ok(false) };
        if a.login != login {
            return Ok(false);
        }
        match saved.credentials.get(id) {
            Some(c) if c.access == prior.access && c.refresh == prior.refresh => {}
            _ => return Ok(false),
        }
        saved.credentials.insert(id.to_owned(), renewed.clone());
        self.save(&saved)?;
        Ok(true)
    }

    /// Where the store's lock is ([`lock_at`]): asked of the store, then
    /// waited for without it.
    pub fn lock_path(&self) -> PathBuf {
        self.path.with_extension("lock")
    }
}

/// The longest the store's lock is waited for: twice what a renewal under
/// it may take (`upstream::refresh`'s own limit). Whoever holds it longer
/// is stuck, and waiting on would stick this copy with it.
pub const LOCK_WAIT: Duration = Duration::from_secs(60);

/// The store's lock, held while a sign-in is renewed or written: two
/// copies of the pool live at once (an upgrade handing over) never renew
/// one twice, which would sign it out where the provider rotates its
/// refresh token. Each opening of the file is a holder of its own, two
/// tasks of one copy as much as two copies. Blocks (off the async
/// threads), for `LOCK_WAIT` at most: `None` then, as when the file can't
/// be opened, and the work goes on without it.
///
/// Never waited for with the pool's `store` held: whoever holds the lock
/// takes the store next (to read the file, to write it), so the two would
/// wait on each other for good. That hung Ben's pool (2026-11-18: a
/// renewal held the lock and wanted the store to save, a request held the
/// store and wanted the lock; every request after waited behind them).
pub fn lock_at(path: &Path) -> Option<std::fs::File> {
    lock_within(path, LOCK_WAIT)
}

/// [`lock_at`], waiting `wait` at most.
pub fn lock_within(path: &Path, wait: Duration) -> Option<std::fs::File> {
    use std::os::fd::AsRawFd as _;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path).ok()?;
    let began = std::time::Instant::now();
    let mut nap = Duration::from_millis(1);
    loop {
        // SAFETY: flock on a file we hold open.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Some(f);
        }
        let e = std::io::Error::last_os_error();
        match e.kind() {
            // Held: a renewal under way, which answers within seconds.
            std::io::ErrorKind::WouldBlock => {}
            std::io::ErrorKind::Interrupted => continue,
            _ => {
                tracing::warn!("pool: the store's lock can't be taken ({e}); going on without it");
                return None;
            }
        }
        if began.elapsed() >= wait {
            tracing::warn!("pool: the store's lock was held for {:?}: whoever holds it is stuck; going on without it", began.elapsed());
            return None;
        }
        #[cfg(test)]
        drop(tests::RELEASE_ON_RETRY.take());
        std::thread::sleep(nap);
        nap = (nap * 2).min(Duration::from_millis(40));
    }
}

pub(crate) fn ownership_present(vault: &Path) -> bool {
    !matches!(std::fs::symlink_metadata(vault.with_file_name(OWNERS)), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

// Do not open the proxy vault or create a key while checking ownership.
// A newer record belongs to the program that wrote it. Never set it aside.
pub(crate) fn ownership() -> Result<Option<Zeroizing<Vec<u8>>>, crate::ownership::Hold> {
    use crate::ownership::Hold;
    let vault = path();
    if !ownership_present(&vault) {
        return Ok(None);
    }
    let _lock = lock_at(&vault.with_extension("lock")).ok_or(Hold::Unreadable)?;
    let store = Store { path: vault, key: key(keyfile(), true).map_err(|_| Hold::Unreadable)? };
    store.read_ownership()?.map(Some).ok_or(Hold::Missing)
}

impl Store {
    pub(crate) fn read_ownership(&self) -> Result<Option<Zeroizing<Vec<u8>>>, crate::ownership::Hold> {
        use crate::ownership::Hold;
        let file = self.path.with_file_name(OWNERS);
        let Some(bytes) = read_checked(&file, true).map_err(|_| Hold::Unreadable)? else { return Ok(None) };
        if !bytes.starts_with(OWNER_MAGIC) || bytes.get(4) != Some(&FORMAT) {
            return Err(Hold::Unknown);
        }
        open_as(OWNER_MAGIC, &self.key, &bytes).map(Some).map_err(|_| Hold::Unreadable)
    }

    pub(crate) fn write_ownership(&self, doc: &[u8]) -> Result<(), String> {
        self.write_ownership_io(doc).map_err(|e| e.to_string())
    }

    pub(crate) fn write_ownership_io(&self, doc: &[u8]) -> std::io::Result<()> {
        let file = self.path.with_file_name(OWNERS);
        #[cfg(test)]
        if let Some(kind) = tests::WRITE_ERRORS.with(|errors| errors.borrow_mut().pop()) {
            return Err(kind.into());
        }
        let bytes = seal_as(OWNER_MAGIC, &self.key, doc);
        if bytes.len() as u64 > MOST {
            return Err(std::io::Error::other("The pool ownership record is too large."));
        }
        write_private(&file, &bytes)?;
        std::fs::File::open(file.parent().unwrap())?.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Provider;

    const HANG_GUARD: Duration = Duration::from_secs(75);

    // Only the thread testing contention holds a file here. Release
    // it after the first failed flock, before the waiter retries.
    thread_local! {
        pub(super) static WRITE_ERRORS: std::cell::RefCell<Vec<std::io::ErrorKind>> = const { std::cell::RefCell::new(Vec::new()) };
        pub(super) static RELEASE_ON_RETRY: std::cell::Cell<Option<std::fs::File>> = const { std::cell::Cell::new(None) };
    }

    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[test]
    fn the_stores_lock_is_given_up_on() {
        let dir = scratch();
        let at = dir.path().join("pool.lock");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let held = lock_within(&at, Duration::ZERO).expect("the free lock should be available");
            assert!(lock_within(&at, Duration::ZERO).is_none(), "an expired wait took a held lock");
            RELEASE_ON_RETRY.set(Some(held));
            let got = lock_within(&at, Duration::from_secs(20 * 60));
            tx.send(got.is_some()).unwrap();
        });
        assert!(rx.recv_timeout(HANG_GUARD).expect("the store lock waiter hung"), "the waiter missed the release");
    }

    #[test]
    fn seals_and_opens() {
        let dir = scratch();
        // SAFETY: tests in this crate that touch the environment set the
        // same value.
        unsafe { std::env::set_var("OLO_POOL_KEYFILE", dir.path().join("key")) };
        let path = dir.path().join("pool.vault");
        let (store, saved) = Store::open_at(path.clone()).unwrap();
        assert!(saved.accounts.is_empty());
        let mut s = Saved::default();
        s.accounts.push(Account::new("a1".into(), "Work".into(), Provider::Claude));
        s.credentials.insert("a1".into(), Credential { access: "tok-secret".into(), refresh: None, expires_at: None, account_id: None });
        store.save(&s).unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("tok-secret"));
        let (_, back) = Store::open_at(path.clone()).unwrap();
        assert_eq!(back.accounts[0].name, "Work");
        assert_eq!(back.credentials["a1"].access, "tok-secret");
        // A damaged file says so rather than starting empty.
        let mut bad = raw.clone();
        let n = bad.len();
        bad[n - 1] ^= 1;
        std::fs::write(&path, bad).unwrap();
        assert!(Store::open_at(path.clone()).is_err());

        // From another computer: its accounts come in paused, once.
        store.save(&s).unwrap();
        std::fs::write(dir.path().join(ARRIVED), b"{}").unwrap();
        let (_, here) = Store::open_at(path.clone()).unwrap();
        assert!(!here.accounts[0].enabled);
        assert!(!dir.path().join(ARRIVED).exists());
        let (store, mut again) = Store::open_at(path.clone()).unwrap();
        again.accounts[0].enabled = true;
        store.save(&again).unwrap();
        assert!(Store::open_at(path).unwrap().1.accounts[0].enabled, "turned on again, it stays on");
    }

    /// The vault as a pool from before Antigravity reads it: its
    /// `Provider` had Claude and Codex alone, and it took no other field
    /// as an error (no `deny_unknown_fields`), as c0e75792c's `store.rs`
    /// and `model.rs` have them.
    mod before_later {
        use std::collections::BTreeMap;

        #[derive(serde::Deserialize, Debug, PartialEq)]
        pub enum Provider {
            #[serde(rename = "claude")]
            Claude,
            #[serde(rename = "codex")]
            Codex,
        }

        #[derive(serde::Deserialize)]
        pub struct Account {
            pub id: String,
            pub provider: Provider,
        }

        #[derive(serde::Deserialize)]
        pub struct Pending {
            #[allow(dead_code)]
            pub provider: Provider,
        }

        #[derive(serde::Deserialize)]
        pub struct Saved {
            pub accounts: Vec<Account>,
            pub credentials: BTreeMap<String, serde_json::Value>,
            #[serde(default)]
            pub pending_remote_claims: Vec<Pending>,
        }
    }

    /// Antigravity's accounts, their sign-ins and their claims kept in the
    /// sidecar, so a rollback to a pool from before them reads the vault
    /// (Astra's review, 2026-11-28, #18: one `agy` and the whole vault was
    /// damaged to it); the next upgrade has them all back; nothing kept
    /// where there's none of them; a sidecar that can't be opened set
    /// aside, never written over; and a vault from before the sidecar, its
    /// Antigravity accounts in it, read and moved over at the next save.
    #[test]
    fn antigravity_is_kept_where_an_older_pool_never_reads_it() {
        let dir = scratch();
        let path = dir.path().join("pool.vault");
        let later = dir.path().join(LATER);
        let store = Store::with_key(path.clone(), [9; 32]);
        let cred = |t: &str, exp: i64| Credential { access: t.into(), refresh: Some(format!("{t}-refresh")), expires_at: Some(exp), account_id: None };
        let pending =
            |provider, op: &str| PendingRemoteClaim { provider, keeper: "build".into(), op_id: op.into(), account: None, credit: None, family: String::new(), at: 1, tried_at: 1, asked_ms: 0 };
        let mut s = Saved::default();
        s.accounts.push(Account::new("c1".into(), "Work".into(), Provider::Claude));
        s.accounts.push(Account::new("g1".into(), "Google".into(), Provider::Antigravity));
        s.accounts.push(Account::new("x1".into(), "ChatGPT".into(), Provider::Codex));
        s.credentials.insert("c1".into(), cred("claude", 10));
        s.credentials.insert("g1".into(), cred("ya29", 10));
        s.credentials.insert("x1".into(), cred("codex", 10));
        s.pending_remote_claims = vec![pending(Provider::Claude, "op-c"), pending(Provider::Antigravity, "op-g")];
        store.save(&s).unwrap();
        assert!(later.exists(), "no sidecar for Antigravity's");
        // A pool from before reads the vault, with none of Antigravity's in it.
        let plain = open(&store.key, &std::fs::read(&path).unwrap()).unwrap();
        let old: before_later::Saved = serde_json::from_slice(&plain).expect("a pool from before Antigravity couldn't read the vault");
        assert_eq!(old.accounts.iter().map(|a| (a.id.as_str(), &a.provider)).collect::<Vec<_>>(), [("c1", &before_later::Provider::Claude), ("x1", &before_later::Provider::Codex)]);
        assert!(!old.credentials.contains_key("g1") && old.pending_remote_claims.len() == 1);
        // This one reads it all back, in the same order of each provider's.
        let back = store.read().unwrap();
        assert_eq!(back.accounts.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["c1", "x1", "g1"]);
        assert_eq!((back.credentials.len(), back.pending_remote_claims.len()), (3, 2));
        assert_eq!(back.credentials["g1"].access, "ya29");
        // A pool from before writes the vault (one more of its own): the
        // sidecar's left as it was, and the next upgrade has both.
        let mut old_writes: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        old_writes["accounts"].as_array_mut().unwrap().push(serde_json::to_value(Account::new("c2".into(), "Home".into(), Provider::Claude)).unwrap());
        write_private(&path, &seal(&store.key, &serde_json::to_vec(&old_writes).unwrap())).unwrap();
        let both = Store::opened(path.clone(), Zeroizing::new([9; 32])).unwrap().1;
        assert_eq!(both.accounts.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["c1", "x1", "c2", "g1"]);
        // Antigravity's gone: no sidecar left.
        let mut none = both.clone();
        none.accounts.retain(|a| a.provider != Provider::Antigravity);
        none.credentials.remove("g1");
        none.pending_remote_claims.retain(|c| c.provider != Provider::Antigravity);
        store.save(&none).unwrap();
        assert!(!later.exists(), "a sidecar of nothing kept");
        // A vault from before the sidecar (Antigravity's in it), and a copy
        // from then finishing beside this one, renewing into the vault: read
        // whole, the longer-lasting sign-in kept, and moved over as it's saved.
        let mut before = s.clone();
        before.credentials.insert("g1".into(), cred("ya29-renewed", 20));
        write_private(&path, &seal(&store.key, &serde_json::to_vec(&before).unwrap())).unwrap();
        let mut stale = Later::default();
        stale.credentials.insert("g1".into(), cred("ya29", 10));
        write_private(&later, &seal_as(LATER_MAGIC, &store.key, &serde_json::to_vec(&stale).unwrap())).unwrap();
        let read = store.read().unwrap();
        assert_eq!(read.credentials["g1"].access, "ya29-renewed", "the older sign-in taken over the renewed one");
        store.save(&read).unwrap();
        let plain = open(&store.key, &std::fs::read(&path).unwrap()).unwrap();
        assert!(serde_json::from_slice::<before_later::Saved>(&plain).is_ok(), "not moved over");
        // A sidecar sealed with another key (from another computer, its key
        // left behind): set aside whole; the vault opens.
        let other = dir.path().join("other");
        std::fs::create_dir(&other).unwrap();
        write_private(&other.join(LATER), &seal_as(LATER_MAGIC, &[1; 32], &serde_json::to_vec(&stale).unwrap())).unwrap();
        let (st, opened) = Store::opened(other.join("pool.vault"), Zeroizing::new([9; 32])).unwrap();
        assert!(opened.accounts.is_empty());
        let aside = std::fs::read_dir(&other).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with("pool-later.vault.unreadable-"));
        assert!(aside, "an unreadable sidecar wasn't set aside");
        // (What's there now is this computer's own, kept at once with usage
        // credits never used: Astra's and Neon's third reviews, #18 and #7.)
        let (_, again) = Store::opened(other.join("pool.vault"), Zeroizing::new([9; 32])).unwrap();
        assert!(
            again.never_credits && std::fs::read_dir(&other).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("pool-later.vault.unreadable-")).count() == 1,
            "the sidecar kept since set aside too"
        );
        st.save(&opened).unwrap();
        assert!(std::fs::read_dir(&other).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with("pool-later.vault.unreadable-")), "set aside, then written over");
    }

    fn scratch() -> tempfile::TempDir {
        crate::test_dir::new("olo-pool-store-")
    }

    fn sidecar(at: &Path, key: &[u8; 32], later: &Later) {
        write_private(&at.join(LATER), &seal_as(LATER_MAGIC, key, &serde_json::to_vec(later).unwrap())).unwrap();
    }

    fn agy(id: &str) -> Later {
        let mut later = Later::default();
        later.accounts.push(Account::new(id.into(), "Google".into(), Provider::Antigravity));
        later.credentials.insert(id.into(), Credential { access: "ya29".into(), refresh: Some("1//r".into()), expires_at: Some(10), account_id: None });
        later
    }

    fn set_aside_here(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("pool-later.vault.unreadable-")).collect();
        v.sort();
        v
    }

    /// The sidecar alone (a save's first rename made, its second not yet):
    /// with its key missing, opening says so and makes none (a new key
    /// set the sidecar aside as unreadable and opened an empty pool:
    /// Astra's review, 2026-11-28, #21, Neon's, #2); with it, opening and
    /// reading again both take the vault as empty.
    #[test]
    fn a_sidecar_alone_is_opened_with_its_key_and_never_a_new_one() {
        let dir = scratch();
        let (path, keyfile) = (dir.path().join("pool.vault"), dir.path().join("key"));
        sidecar(dir.path(), &[9; 32], &agy("g1"));
        let Err(e) = Store::open_keyed(path.clone(), Some(keyfile.clone())) else { panic!("opened without its key") };
        assert!(e.contains("missing"), "{e}");
        assert!(!keyfile.exists(), "a new key made, with something sealed there");
        assert!(dir.path().join(LATER).exists() && set_aside_here(dir.path()).is_empty(), "the sidecar set aside");
        write_private(&keyfile, &[9; 32]).unwrap();
        let (st, saved) = Store::open_keyed(path, Some(keyfile)).unwrap();
        assert_eq!(saved.accounts.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["g1"]);
        assert_eq!(st.read().unwrap().credentials["g1"].access, "ya29", "read again, the vault not there yet");
    }

    /// A sidecar that can't be read now (its permissions) is tried again,
    /// never set aside; one that's no file of a vault's (a pipe) is set
    /// aside without the opener waiting on it; and two set aside are two
    /// files, never one over the other (Astra's review, 2026-11-28, #22).
    #[test]
    fn only_a_sidecar_that_isnt_one_is_set_aside() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = scratch();
        let path = dir.path().join("pool.vault");
        let later = dir.path().join(LATER);
        sidecar(dir.path(), &[9; 32], &agy("g1"));
        std::fs::set_permissions(&later, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&later).is_err() {
            let Err(e) = Store::opened(path.clone(), Zeroizing::new([9; 32])) else { panic!("opened a sidecar it couldn't read") };
            assert!(e.contains("Couldn’t read"), "{e}");
            assert!(later.exists() && set_aside_here(dir.path()).is_empty(), "a sidecar that couldn't be read now set aside");
        }
        std::fs::set_permissions(&later, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(Store::opened(path.clone(), Zeroizing::new([9; 32])).unwrap().1.accounts.len(), 1);
        // A pipe where the sidecar goes: opened without waiting, set aside.
        std::fs::remove_file(&later).unwrap();
        let c = std::ffi::CString::new(later.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-ended path, alive for the call.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let at = path.clone();
        std::thread::spawn(move || tx.send(Store::opened(at, Zeroizing::new([9; 32])).map(|(_, s)| s.accounts.len())));
        let opened = rx.recv_timeout(HANG_GUARD).expect("the opener waited on a pipe");
        assert_eq!(opened, Ok(0));
        assert_eq!(set_aside_here(dir.path()).len(), 1);
        // Another key's, twice in a second: two set aside.
        for _ in 0..2 {
            sidecar(dir.path(), &[1; 32], &agy("g2"));
            Store::opened(path.clone(), Zeroizing::new([9; 32])).unwrap();
        }
        assert_eq!(set_aside_here(dir.path()).len(), 3, "one set aside over another");
    }

    /// A row in both files (a vault from before the sidecar whose save
    /// moving it over wrote the sidecar and not the vault) comes back as
    /// the sidecar has it, its account with its own sign-in: never the
    /// vault's row (on again after a pause, or another's email) with the
    /// sidecar's sign-in, or the other way about (Astra's review,
    /// 2026-11-28, #6).
    #[test]
    fn a_row_moved_over_halfway_comes_back_whole() {
        let dir = scratch();
        let path = dir.path().join("pool.vault");
        let store = Store::with_key(path.clone(), [9; 32]);
        let mut before = Saved::default();
        let mut a = Account::new("g1".into(), "Google".into(), Provider::Antigravity);
        a.email = Some("a@example.com".into());
        before.accounts.push(a.clone());
        before.credentials.insert("g1".into(), Credential { access: "ya29-a".into(), refresh: Some("1//a".into()), expires_at: Some(100), account_id: None });
        write_private(&path, &seal(&store.key, &serde_json::to_vec(&before).unwrap())).unwrap();
        // Paused and signed in again as b, its sign-in lasting less: the
        // sidecar written, the vault not.
        let mut later = Later::default();
        a.enabled = false;
        a.email = Some("b@example.com".into());
        later.accounts.push(a);
        later.credentials.insert("g1".into(), Credential { access: "ya29-b".into(), refresh: Some("1//b".into()), expires_at: Some(50), account_id: None });
        sidecar(dir.path(), &[9; 32], &later);
        for read in [store.read().unwrap(), Store::opened(path.clone(), Zeroizing::new([9; 32])).unwrap().1] {
            let g = &read.accounts.iter().find(|a| a.id == "g1").unwrap();
            assert_eq!((g.enabled, g.email.as_deref()), (false, Some("b@example.com")), "the vault's row kept");
            assert_eq!(read.credentials["g1"].access, "ya29-b", "the sign-in of another row's");
        }
    }

    /// A keeper's record of a claim made for an Antigravity account is kept
    /// with its account, in the sidecar (its intent and outcome split
    /// between the two files was "unclear" again after a crash between
    /// their writes: Astra's review, 2026-11-28, #5), others' in the vault;
    /// and "Never use usage credits" is kept where a rollback's save of the
    /// vault can't drop it (#25).
    #[test]
    fn what_goes_with_antigravity_is_kept_with_it() {
        let dir = scratch();
        let path = dir.path().join("pool.vault");
        let store = Store::with_key(path.clone(), [9; 32]);
        let record = |op: &str, account: Option<&str>| RemoteClaimRecord { op_id: op.into(), at: 1, account: account.map(str::to_owned), result: None, error_kind: None, error: None };
        let mut s = Saved::default();
        s.accounts.push(Account::new("c1".into(), "Work".into(), Provider::Claude));
        s.accounts.push(Account::new("g1".into(), "Google".into(), Provider::Antigravity));
        s.remote_claims = vec![record("op-c", Some("c1")), record("op-g", Some("g1")), record("op-none", None)];
        s.never_credits = true;
        store.save(&s).unwrap();
        let base: Saved = serde_json::from_slice(&open(&store.key, &std::fs::read(&path).unwrap()).unwrap()).unwrap();
        assert_eq!(base.remote_claims.iter().map(|r| r.op_id.as_str()).collect::<Vec<_>>(), ["op-c", "op-none"]);
        let later: Later = serde_json::from_slice(&open_as(LATER_MAGIC, &store.key, &std::fs::read(dir.path().join(LATER)).unwrap()).unwrap()).unwrap();
        assert_eq!(later.remote_claims.iter().map(|r| r.op_id.as_str()).collect::<Vec<_>>(), ["op-g"]);
        let back = store.read().unwrap();
        assert_eq!(back.remote_claims.len(), 3);
        assert!(back.never_credits);
        // A pool from before it saves the vault (without what it doesn't
        // know): the preference stays.
        let mut old = base.clone();
        old.never_credits = false;
        write_private(&path, &seal(&store.key, &serde_json::to_vec(&old).unwrap())).unwrap();
        assert!(store.read().unwrap().never_credits, "a rollback's save dropped Never Use Usage Credits");
        // Turned off, it's off.
        let mut off = store.read().unwrap();
        off.never_credits = false;
        store.save(&off).unwrap();
        assert!(!store.read().unwrap().never_credits);
        // A record of the vault's from before (Antigravity's in it) and the
        // sidecar's newer outcome of it: the sidecar's.
        let mut stale = base.clone();
        stale.remote_claims.push(record("op-g", Some("g1")));
        write_private(&path, &seal(&store.key, &serde_json::to_vec(&stale).unwrap())).unwrap();
        let mut newer = later.clone();
        newer.remote_claims[0].error_kind = Some("claimed".into());
        sidecar(dir.path(), &[9; 32], &newer);
        let back = store.read().unwrap();
        let g: Vec<_> = back.remote_claims.iter().filter(|r| r.op_id == "op-g").collect();
        assert_eq!((g.len(), g[0].error_kind.as_deref()), (1, Some("claimed")));
    }

    /// A copy finishing its last requests writes a renewal in only over the
    /// very sign-in it renewed: never over one the copy at work renewed
    /// since, nor one it signed in anew (another account, the same, or one
    /// with no email), whatever the emails say (Neon's and Astra's second
    /// reviews, 2026-11-28, #4 and #11).
    #[test]
    fn a_renewal_is_written_in_only_over_the_sign_in_it_renewed() {
        let dir = scratch();
        let st = Store::with_key(dir.path().join("pool.vault"), [5; 32]);
        let c = |t: &str| Credential { access: t.into(), refresh: Some(format!("r-{t}")), expires_at: Some(100), account_id: None };
        let mut saved = Saved::default();
        let mut a = Account::new("a".into(), "Work".into(), Provider::Claude);
        a.login = 7;
        saved.accounts.push(a);
        saved.credentials.insert("a".into(), c("p"));
        st.save(&saved).unwrap();
        assert!(st.put_credential("a", &c("p"), &c("r1"), 7).unwrap());
        assert_eq!(st.read().unwrap().credentials["a"].access, "r1");
        // Renewed there since: the file's kept.
        assert!(!st.put_credential("a", &c("p"), &c("r2"), 7).unwrap(), "written over a renewal made since");
        assert_eq!(st.read().unwrap().credentials["a"].access, "r1");
        // Signed in anew there, no email on either side: the new one kept.
        let mut anew = st.read().unwrap();
        anew.accounts[0].login = 9;
        anew.credentials.insert("a".into(), c("n"));
        st.save(&anew).unwrap();
        assert!(!st.put_credential("a", &c("n"), &c("r3"), 7).unwrap(), "written over a sign-in made anew");
        assert_eq!(st.read().unwrap().credentials["a"].access, "n");
    }

    /// A sign-in made anew in the sidecar since (`Account::login`) is the
    /// sidecar's, whatever a copy from before wrote into the vault's
    /// sign-ins for it; one renewed alone is still the one lasting longer
    /// (Astra's second review, 2026-11-28, #12).
    #[test]
    fn a_sign_in_made_anew_is_never_taken_back_by_an_older_renewal() {
        for (login, kept) in [(0, "renewed-there"), (5, "made-anew")] {
            let mut base = Saved::default();
            base.credentials.insert("g1".into(), Credential { access: "renewed-there".into(), refresh: Some("r".into()), expires_at: Some(9_000), account_id: None });
            let mut later = agy("g1");
            later.accounts[0].login = login;
            later.credentials.insert("g1".into(), Credential { access: "made-anew".into(), refresh: Some("r2".into()), expires_at: Some(100), account_id: None });
            assert_eq!(joined(base, later).credentials["g1"].access, kept, "login {login}");
        }
    }

    /// A save bigger than the pool reads isn't made (its next opening would
    /// refuse it), and one already there is kept as it is, never set aside
    /// (Astra's second review, 2026-11-28, #13).
    #[test]
    fn a_vault_too_big_to_read_is_never_written_nor_set_aside() {
        let dir = scratch();
        let st = Store::with_key(dir.path().join("pool.vault"), [5; 32]);
        let mut saved = Saved::default();
        saved.accounts.push(Account::new("a".into(), "x".repeat((MOST + 1) as usize), Provider::Claude));
        let e = st.save(&saved).unwrap_err();
        assert!(e.contains("bigger"), "{e}");
        assert!(!dir.path().join("pool.vault").exists(), "written though too big");
        // One a writer from before made: kept, said, tried again.
        std::fs::write(dir.path().join(LATER), vec![0u8; (MOST + 1) as usize]).unwrap();
        let Err(e) = Store::opened(dir.path().join("pool.vault"), Zeroizing::new([5; 32])) else { panic!("opened a sidecar it can't read") };
        assert!(e.contains("bigger"), "{e}");
        assert!(set_aside_here(dir.path()).is_empty() && dir.path().join(LATER).exists(), "set aside");
    }

    /// Whether anything is kept is said only where it's known: a folder
    /// that can't be looked in is an error, never "nothing" (Astra's second
    /// review, 2026-11-28, #14).
    #[test]
    fn a_folder_that_cant_be_looked_in_is_never_taken_for_empty() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = scratch();
        let shut = dir.path().join("shut");
        std::fs::create_dir(&shut).unwrap();
        assert_eq!(kept_at(&shut.join("pool.vault")), Ok(false));
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
        // (Not where the tests run with every permission: root's.)
        if std::fs::read_dir(&shut).is_err() {
            assert!(kept_at(&shut.join("pool.vault")).is_err(), "a folder it couldn't look in taken for an empty one");
            assert!(exists_at(&shut.join("pool.vault")), "a key would be made for it");
        }
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// The host's key file is read without waiting (a pipe there can't
    /// hold the opener) and no further than a key (Astra's second review,
    /// 2026-11-28, #15).
    #[test]
    fn a_key_file_is_read_without_waiting_and_no_further_than_a_key() {
        let dir = scratch();
        let fifo = dir.path().join("pool.key");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-ended path, alive for the call.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let at = fifo.clone();
        std::thread::spawn(move || tx.send(key(Some(at), true).is_err()));
        assert!(rx.recv_timeout(HANG_GUARD).expect("the key's reader waited on a pipe"));
        std::fs::remove_file(&fifo).unwrap();
        std::fs::write(&fifo, vec![7u8; 1 << 20]).unwrap();
        assert_eq!(read_key(&fifo).unwrap().len(), 33, "read past a key");
        assert!(key(Some(fifo.clone()), true).unwrap_err().contains("damaged"));
        std::fs::write(&fifo, [7u8; 32]).unwrap();
        assert_eq!(*key(Some(fifo), true).unwrap(), [7u8; 32]);
    }

    /// A sidecar set aside took the person's "Never Use Usage Credits" with
    /// it: never used then, until they say otherwise (Astra's second
    /// review, 2026-11-28, #16).
    #[test]
    fn a_sidecar_set_aside_leaves_usage_credits_unused() {
        let dir = scratch();
        sidecar(dir.path(), &[1; 32], &agy("g1"));
        let (_, saved) = Store::opened(dir.path().join("pool.vault"), Zeroizing::new([9; 32])).unwrap();
        assert_eq!(set_aside_here(dir.path()).len(), 1);
        assert!(saved.never_credits, "usage credits used with the preference lost");
        // Opened again with no save between (a restart at once): still never.
        let (_, again) = Store::opened(dir.path().join("pool.vault"), Zeroizing::new([9; 32])).unwrap();
        assert!(again.never_credits, "the preference lost at the next opening");
    }

    /// What's set aside as unreadable is what was read: a sidecar that
    /// opens, put there since (a restore's), goes back and is opened, never
    /// set aside for the one read (Astra's second review, 2026-11-28, #40).
    #[test]
    fn a_good_sidecar_put_there_since_is_never_set_aside() {
        let dir = scratch();
        sidecar(dir.path(), &[9; 32], &agy("g1"));
        let st = Store::with_key(dir.path().join("pool.vault"), [9; 32]);
        assert!(st.set_aside_later().is_err(), "a good sidecar set aside");
        assert!(set_aside_here(dir.path()).is_empty() && dir.path().join(LATER).exists());
        assert_eq!(st.read().unwrap().accounts.len(), 1);
    }

    /// The sidecar's accounts brought from another computer are paused as
    /// the pool next opens them, by a marker of their own that only this
    /// pool takes away (a pool from before the sidecar takes the other,
    /// having paused the vault's alone; Astra's second review, 2026-11-28,
    /// #9); and a store put back since it was opened says so (#17).
    #[test]
    fn the_sidecars_accounts_from_elsewhere_come_paused() {
        let dir = scratch();
        sidecar(dir.path(), &[9; 32], &agy("g1"));
        std::fs::write(dir.path().join(LATER_ARRIVED), b"{}").unwrap();
        let (st, saved) = Store::opened(dir.path().join("pool.vault"), Zeroizing::new([9; 32])).unwrap();
        assert!(saved.accounts.iter().all(|a| !a.enabled), "the sidecar's accounts came in enabled");
        assert!(!dir.path().join(LATER_ARRIVED).exists());
        assert!(!st.read().unwrap().accounts[0].enabled, "paused in memory alone");
        assert!(!st.restored());
        std::fs::write(dir.path().join(RESTORED), b"{}").unwrap();
        assert!(st.restored());
        let _ = Store::opened(dir.path().join("pool.vault"), Zeroizing::new([9; 32])).unwrap();
        assert!(!st.restored(), "opened again, still said put back");
    }
}

#[cfg(test)]
mod ownership_tests;
