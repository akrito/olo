//! The login keyring, as a client of the Secret Service
//! (org.freedesktop.secrets, served by gnome-keyring-daemon): find a
//! secret by its attributes, or store one in the default collection. PAM
//! unlocks the login keyring at login, so neither normally asks anything;
//! if it is locked the daemon prompts (through our prompter) and the call
//! waits for the answer. Blocking: call from a worker thread.

use std::collections::HashMap;

use zbus::blocking::{Connection, Proxy};
use zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use crate::{Result, bus};

const DEST: &str = "org.freedesktop.secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const ITEM: &str = "org.freedesktop.Secret.Item";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
const SESSION: &str = "org.freedesktop.Secret.Session";
const ROOT: &str = "/org/freedesktop/secrets";

/// What [`lookup_login`] says of a secret bigger than it was asked for
/// (`max`): left in the reply, never copied out of it.
pub const TOO_BIG: &str = "what the keyring keeps there is bigger than a secret of that kind";

/// (session, parameters, value, content type), as the Secret Service has it.
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

/// A secret Olo keeps in the login keyring: every owner finds it by these
/// attributes, and Backup takes each along (`KEPT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kept {
    /// Its label in the keyring.
    pub label: &'static str,
    pub attributes: &'static [(&'static str, &'static str)],
    /// What it is, as a backup's summary names it.
    pub what: &'static str,
    /// Whether it may go to another computer, or only back to this one.
    pub carry: Carry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carry {
    /// Anywhere: it means the same on any computer.
    Anywhere,
    /// Only back to the computer it came from: a sign-in of this
    /// computer's own, which two computers can't share (Telegram's
    /// session: each device signs in as itself).
    SameComputer,
}

/// The key to Passwords' vault (`passwords.vault`).
pub const PASSWORDS_KEY: Kept = Kept { label: "Olo Passwords", attributes: &[("application", "tabula-passwords"), ("purpose", "vault-key")], what: "Passwords", carry: Carry::Anywhere };
/// The key to the Token Pool's store (`pool.vault`).
pub const POOL_KEY: Kept = Kept { label: "Olo Token Pool", attributes: &[("application", "tabula-pool"), ("purpose", "pool-key")], what: "Token Pool", carry: Carry::Anywhere };
/// The GitHub token Integrations keeps (`github`).
pub const GITHUB: Kept = Kept { label: "GitHub (Olo)", attributes: &[("application", "olo"), ("service", "github.com")], what: "GitHub", carry: Carry::Anywhere };
/// The API ID and hash registered for Telegram.
pub const TELEGRAM_API: Kept = Kept { label: "Telegram API ID (Olo)", attributes: &[("application", "olo"), ("service", "telegram"), ("kind", "api")], what: "Telegram", carry: Carry::Anywhere };
/// Telegram's session: its authorization keys, this computer signed in.
pub const TELEGRAM_SESSION: Kept =
    Kept { label: "Telegram session (Olo)", attributes: &[("application", "olo"), ("service", "telegram"), ("kind", "session")], what: "Telegram sign-in", carry: Carry::SameComputer };

/// The key to Olo's own Secret Service's store (olo-secrets'
/// `secrets.store`), kept in GNOME Keyring's login keyring, which PAM
/// unlocks at login.
pub const SECRETS_KEY: Kept = Kept { label: "Olo Secrets", attributes: &[("application", "olo"), ("purpose", "secrets-key")], what: "Programs’ Secrets", carry: Carry::Anywhere };

/// The key to DiskBackup's backups (its copy for the service, which runs
/// with no one there; the key itself is kept in Passwords too).
pub const DISKBACKUP_KEY: Kept = Kept { label: "Olo DiskBackup", attributes: &[("application", "olo"), ("purpose", "diskbackup-key")], what: "DiskBackup", carry: Carry::Anywhere };

/// DiskBackup's sign-in to Google Drive: the person's own OAuth client
/// and its refresh token (JSON), for the service.
pub const DISKBACKUP_GOOGLE: Kept = Kept { label: "Olo DiskBackup Google Drive", attributes: &[("application", "olo"), ("purpose", "diskbackup-google")], what: "DiskBackup", carry: Carry::Anywhere };

/// Every secret Olo keeps in the keyring. One added anywhere goes here,
/// or a backup leaves it behind.
pub const KEPT: &[Kept] = &[PASSWORDS_KEY, POOL_KEY, GITHUB, TELEGRAM_API, TELEGRAM_SESSION, SECRETS_KEY, DISKBACKUP_KEY, DISKBACKUP_GOOGLE];

/// The keyring answering on the bus now, by its own name there (its
/// unique one): every call of one operation goes to it, the search, the
/// prompt, the item, the session and what's stored (Astra's review,
/// 2026-11-28, #20; Neon's, #14: a keyring that took
/// `org.freedesktop.secrets` over between two of them, olo-secrets after
/// GNOME's at login, was asked for, or given, what the first had). One not
/// on the bus yet, but startable, is started by a call to the name first.
/// With no bus between (a peer's connection: a test's), the service's name;
/// on a bus, its owner alone, or an error that says the keyring left
/// (`gone`: tried again from the start), never the well-known name, which
/// could be one keyring's for one call and another's for the next (Astra's
/// second review, 2026-11-28, #38: one was asked for a session, another
/// given the secret and that session's path).
fn pinned(conn: &Connection) -> zbus::Result<String> {
    if conn.unique_name().is_none() {
        return Ok(DEST.to_owned());
    }
    let owner = || -> zbus::Result<String> { conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetNameOwner", &(DEST,))?.body().deserialize() };
    if let Ok(o) = owner() {
        return Ok(o);
    }
    let _ = conn.call_method(Some(DEST), ROOT, Some("org.freedesktop.DBus.Peer"), "Ping", &());
    owner().map_err(|_| zbus::Error::Failure(LEFT.into()))
}

/// What's said of a keyring that left the bus as it was asked.
const LEFT: &str = "the keyring left the bus";

/// Whether `e` says the keyring asked left the bus (or was never on it).
fn gone(e: &zbus::Error) -> bool {
    match e {
        zbus::Error::MethodError(name, ..) => matches!(name.as_str(), "org.freedesktop.DBus.Error.ServiceUnknown" | "org.freedesktop.DBus.Error.NameHasNoOwner"),
        zbus::Error::Failure(why) => why == LEFT,
        _ => false,
    }
}

/// `op` done with the keyring on the bus now ([`pinned`]), and once more,
/// from its start, with the one there then where that left the bus as it
/// was asked (another taking the name over).
fn with_keyring<T>(conn: &Connection, mut op: impl FnMut(&str) -> Result<T>) -> Result<T> {
    let first = pinned(conn).and_then(|keyring| op(&keyring));
    match first {
        Err(e) if gone(&e) => op(&pinned(conn)?),
        done => done,
    }
}

fn service<'a>(conn: &'a Connection, keyring: &str) -> Result<Proxy<'a>> {
    Proxy::new(conn, keyring.to_owned(), ROOT, SERVICE)
}

/// Post-quantum Secret Service session algorithm negotiated automatically
/// with `olo-secrets` (FIPS 203 ML-KEM-1024 + HKDF-SHA-384 + XChaCha20-Poly1305).
const PQ_SESSION_ALG: &str = "mlkem1024-sha384-xchacha20poly1305";
const PQ_SESSION_DOMAIN: &[u8] = b"olo-secret-service-mlkem1024-v1";

/// A Secret Service session, closed when it goes: one left open stays the
/// service's until this process leaves the bus, which for a program that
/// runs all day (Token Pool) was each lookup's session kept to the end of
/// the desktop's session (Astra's review, 2026-11-28).
struct Opened<'a> {
    conn: &'a Connection,
    path: OwnedObjectPath,
    /// The keyring that opened it, by its own name on the bus (the
    /// sender of `OpenSession`'s answer): it's closed there, never at
    /// whichever keyring has the service's name by then (another taking
    /// the name over meanwhile had its own session of that path closed:
    /// Astra's review, 2026-11-28, #20). None with no bus between (a
    /// peer's connection): the service's name.
    owner: Option<String>,
    /// Post-quantum session key negotiated with `olo-secrets`, or `None` when
    /// seamlessly falling back to `"plain"` for external/pre-upgrade daemons.
    pq: Option<olo_pqc::kem::SessionKey>,
}

impl Opened<'_> {
    /// Where what's asked with the session goes: the keyring that opened it.
    fn keyring(&self) -> &str {
        self.owner.as_deref().unwrap_or(DEST)
    }
}

impl Drop for Opened<'_> {
    fn drop(&mut self) {
        if let Ok(p) = Proxy::new(self.conn, self.keyring(), self.path.as_str(), SESSION) {
            let _ = p.call::<_, _, ()>("Close", &());
        }
    }
}

/// Open a Secret Service session: negotiates post-quantum ML-KEM-1024 +
/// XChaCha20-Poly1305 automatically with `olo-secrets`, seamlessly falling
/// back to `"plain"` if talking to an older or external daemon (e.g.
/// `gnome-keyring-daemon`). Closed when it goes ([`Opened`]), by the keyring
/// that opened it.
fn open_session<'a>(conn: &'a Connection, svc: &Proxy) -> Result<Opened<'a>> {
    if let Ok(init) = olo_pqc::kem::Initiator::generate() {
        let ek = init.encapsulation_key().to_vec();
        match svc.call_method("OpenSession", &(PQ_SESSION_ALG, Value::from(ek))) {
            Ok(reply) => {
                let owner = reply.header().sender().map(|s| s.to_string());
                let (output, path): (OwnedValue, OwnedObjectPath) = reply.body().deserialize()?;
                let ct = Vec::<u8>::try_from(output).map_err(|_| zbus::Error::Failure("malformed ML-KEM-1024 session reply".into()))?;
                let key = init.finish(&ct, PQ_SESSION_DOMAIN).map_err(|e| zbus::Error::Failure(e.into()))?;
                return Ok(Opened { conn, path, owner, pq: Some(key) });
            }
            Err(zbus::Error::MethodError(name, ..))
                if matches!(name.as_str(), "org.freedesktop.DBus.Error.NotSupported" | "org.freedesktop.Secret.Error.NotSupported" | "org.freedesktop.DBus.Error.InvalidArgs") => {}
            Err(e) => return Err(e),
        }
    }
    let reply = svc.call_method("OpenSession", &("plain", Value::from("")))?;
    let owner = reply.header().sender().map(|s| s.to_string());
    let (_, path): (OwnedValue, OwnedObjectPath) = reply.body().deserialize()?;
    Ok(Opened { conn, path, owner, pq: None })
}

/// What `item` keeps, through `session`: one bigger than `max` bytes is
/// [`TOO_BIG`], its reply's size looked at before anything is copied out
/// of it (a sign-in is a few kilobytes; what's kept there could be any
/// size).
fn secret_of(conn: &Connection, item: &OwnedObjectPath, session: &Opened, max: usize) -> Result<Vec<u8>> {
    let item = Proxy::new(conn, session.keyring(), item, ITEM)?;
    let reply = item.call_method("GetSecret", &(&session.path,))?;
    let body = reply.body();
    // (The value's bytes, plus AEAD tag/nonce, session path and content type
    // round them: a page is room for those.)
    if body.len() > max.saturating_add(4096) {
        return Err(zbus::Error::Failure(TOO_BIG.into()));
    }
    let (_, params, value, _): Secret = body.deserialize()?;
    let plain = match &session.pq {
        Some(key) => {
            if value.len() > max.saturating_add(16) {
                return Err(zbus::Error::Failure(TOO_BIG.into()));
            }
            key.open(&params, &value).ok_or_else(|| zbus::Error::Failure("the keyring's post-quantum secret failed authentication".into()))?.to_vec()
        }
        None => value,
    };
    if plain.len() > max {
        return Err(zbus::Error::Failure(TOO_BIG.into()));
    }
    Ok(plain)
}

/// Wait for a prompt `keyring` asked for (unlocking a keyring); true
/// unless it was dismissed. Waited for as long as a password takes
/// ([`PROMPT_WAIT`]) and no longer.
fn run_prompt(conn: &Connection, keyring: &str, prompt: &ObjectPath) -> Result<bool> {
    run_prompt_within(conn, keyring, prompt, PROMPT_WAIT)
}

/// The longest a keyring's prompt is waited for: as [`unlock`] waits.
/// A service that stays on the bus and never says `Completed` held its
/// asker for good (Astra's review, 2026-11-28, #7).
const PROMPT_WAIT: std::time::Duration = UNLOCK_WAIT;

/// What's said of a prompt that wasn't answered in time.
pub const NO_ANSWER: &str = "the keyring’s prompt wasn’t answered";

/// How a prompt ended ([`run_prompt_within`]).
enum Prompted {
    /// Answered: whether it was dismissed.
    Completed(bool),
    /// Its keyring left the bus: no answer is coming.
    Left,
    /// Not answered in time.
    TimedOut,
    /// Asking it failed.
    Failed(zbus::Error),
}

/// [`run_prompt`], its answer waited for `wait` at most from before it's
/// asked (a `Prompt` slow to answer counts too), and never after its
/// keyring has left the bus (Neon's review, 2026-11-28, #14: a keyring
/// gone held its asker the whole time). Unanswered in time, or failing
/// once asked, the prompt is put away (`Dismiss`, not waited on: Astra's
/// review, #19, a failing `Prompt` left it up) and it's [`NO_ANSWER`].
fn run_prompt_within(conn: &Connection, keyring: &str, prompt: &ObjectPath, wait: std::time::Duration) -> Result<bool> {
    use futures_lite::StreamExt as _;
    if prompt.as_str() == "/" {
        return Ok(true);
    }
    let deadline = std::time::Instant::now() + wait;
    let p = Proxy::new(conn, keyring.to_owned(), prompt, PROMPT)?;
    let answer = async_io::block_on(async {
        let mut done = match p.inner().receive_signal("Completed").await {
            Ok(d) => d,
            Err(e) => return Prompted::Failed(e),
        };
        // (Watched on a bus, for a keyring known by its own name: a peer
        // has none to watch.)
        let mut left = None;
        if keyring.starts_with(':')
            && let Ok(bus) = zbus::fdo::DBusProxy::new(conn.inner()).await
        {
            left = bus.receive_name_owner_changed_with_args(&[(0, keyring), (2, "")]).await.ok();
        }
        let answered = async {
            if let Err(e) = p.inner().call::<_, _, ()>("Prompt", &("",)).await {
                return Prompted::Failed(e);
            }
            match done.next().await {
                Some(msg) => match msg.body().deserialize::<(bool, OwnedValue)>() {
                    Ok((dismissed, _)) => Prompted::Completed(dismissed),
                    Err(e) => Prompted::Failed(e),
                },
                None => Prompted::Left,
            }
        };
        let gone = async {
            if let Some(l) = left.as_mut()
                && l.next().await.is_some()
            {
                return Prompted::Left;
            }
            futures_lite::future::pending().await
        };
        let given_up = async {
            async_io::Timer::at(deadline).await;
            Prompted::TimedOut
        };
        futures_lite::future::or(futures_lite::future::or(answered, gone), given_up).await
    });
    match answer {
        Prompted::Completed(dismissed) => Ok(!dismissed),
        Prompted::Left => Err(zbus::Error::Failure(LEFT.into())),
        Prompted::TimedOut => {
            let _ = p.call_noreply("Dismiss", &());
            Err(zbus::Error::Failure(NO_ANSWER.into()))
        }
        Prompted::Failed(e) => {
            let _ = p.call_noreply("Dismiss", &());
            Err(e)
        }
    }
}

/// Whether a keyring serves the bus, or can be started on it.
fn available(conn: &Connection) -> bool {
    let ask = |method: &str, body: &dyn Fn() -> zbus::Result<bool>| {
        body().unwrap_or_else(|e| {
            tracing::debug!("secrets: {method}: {e}");
            false
        })
    };
    let owned = || -> zbus::Result<bool> { conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "NameHasOwner", &(DEST,))?.body().deserialize() };
    let activatable = || -> zbus::Result<bool> {
        let names: Vec<String> = conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "ListActivatableNames", &())?.body().deserialize()?;
        Ok(names.iter().any(|n| n == DEST))
    };
    ask("NameHasOwner", &owned) || ask("ListActivatableNames", &activatable)
}

/// Whether there is a login keyring to keep secrets in (one serving the
/// session bus, or that can be started on it).
pub fn present() -> bool {
    bus::session().is_ok_and(available)
}

/// Whether Olo's keyring (olo-secrets) is on but locked: the login
/// password wasn't given, or it couldn't be opened. What asks it for a
/// secret then gets an error (or waits for the password, if a program's
/// request brings the prompt); [`unlock`] asks. What it said of itself
/// (`olo-secrets.json`) is taken only while it's on this bus: one that
/// stopped locked left that behind, and another keyring may serve the
/// bus now (Neon's review, 2026-11-28). (Asked of the bus only when the
/// file says locked: nothing more is asked of it when the keyring is
/// open, as it nearly always is.)
pub fn locked() -> bool {
    let says = status(&olo_xdg::runtime_dir().join("olo-secrets.json")).is_some_and(|v| v["locked"] == true);
    says && bus::session().is_ok_and(|conn| {
        conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "NameHasOwner", &("org.olo.Secrets1",))
            .and_then(|reply| reply.body().deserialize::<bool>())
            .unwrap_or(false)
    })
}

/// The most of `olo-secrets.json` read: it's a line or two.
const STATUS_MOST: u64 = 64 << 10;

/// What Olo's keyring said of itself at `path`, if that's a plain file of
/// a status's size: opened without waiting, and read no further than that
/// (a pipe left there held every import of a sign-in behind it, and a
/// file of any size was read whole; Astra's review, 2026-11-28). None for
/// anything else: unknown, as no file.
fn status(path: &std::path::Path) -> Option<serde_json::Value> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY).open(path).ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut b = Vec::new();
    f.take(STATUS_MOST + 1).read_to_end(&mut b).ok()?;
    if b.len() as u64 > STATUS_MOST {
        return None;
    }
    serde_json::from_slice(&b).ok()
}

/// How long [`unlock`] waits for its answer: as long as a password takes
/// to type, and no longer than that (a keyring that never answers held
/// every import of a sign-in behind it, Astra's review, 2026-11-28).
const UNLOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

/// Ask Olo's keyring to open, as the person asked (a button they pressed):
/// the login password is asked for through Olo's prompter. Whether it's
/// open. Blocks as long as they take, up to five minutes: call it from a
/// worker thread. (On a connection of its own: the shared one gives up on
/// a call after ten seconds, and a password typed slower than that was
/// "Couldn't ask the login keyring" with the prompt still showing.)
pub fn unlock() -> Result<bool> {
    let conn = zbus::blocking::connection::Builder::session()?.method_timeout(UNLOCK_WAIT).build()?;
    let p = Proxy::new(&conn, "org.olo.Secrets1", "/org/olo/Secrets1", "org.olo.Secrets1")?;
    p.call("Unlock", &(true,))
}

/// The secret stored with exactly these attributes, if there is one (none
/// with no keyring).
pub fn lookup(attributes: &[(&str, &str)]) -> Result<Option<Vec<u8>>> {
    let conn = bus::session()?;
    if !available(conn) {
        return Ok(None);
    }
    with_keyring(conn, |keyring| lookup_in(conn, keyring, attributes))
}

/// [`lookup`], of `keyring` alone.
fn lookup_in(conn: &Connection, keyring: &str, attributes: &[(&str, &str)]) -> Result<Option<Vec<u8>>> {
    let svc = service(conn, keyring)?;
    let attrs: HashMap<&str, &str> = attributes.iter().copied().collect();
    let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = svc.call("SearchItems", &(attrs,))?;
    let item = match (unlocked.into_iter().next(), locked.into_iter().next()) {
        (Some(item), _) => item,
        (None, Some(item)) => {
            let (_, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = svc.call("Unlock", &(vec![&item],))?;
            if !run_prompt(conn, keyring, &prompt)? {
                return Err(zbus::Error::Failure("the keyring stayed locked".into()));
            }
            item
        }
        (None, None) => return Ok(None),
    };
    let session = open_session(conn, &svc)?;
    // (Whatever its size, as `store` takes it: only a sign-in read for
    // another program is held to its size, `lookup_login`. A megabyte
    // here, and what was stored couldn't be read back; Astra's review,
    // 2026-11-28.)
    Ok(Some(secret_of(conn, &item, &session, usize::MAX)?))
}

/// The secret stored with these attributes in the login keyring as
/// go-keyring finds its own (gh's, agy's): in `…/collection/login`, else
/// the default collection; that collection unlocked first (a keyring's
/// prompt, if it's locked), then its first match. One kept in another
/// collection isn't theirs, so it isn't looked at: the service-wide
/// [`lookup`] took an older one kept unlocked elsewhere over the one in a
/// locked login keyring. None with no keyring. One bigger than `max`
/// bytes is [`TOO_BIG`], never copied out of the reply. Whatever it
/// finds, it says whether its collection was opened as it looked
/// ([`Login::unlocked`]).
pub fn lookup_login(attributes: &[(&str, &str)], max: usize) -> Login {
    let mut unlocked = false;
    let found = lookup_login_noting(attributes, max, &mut unlocked);
    Login { found, unlocked }
}

/// What [`lookup_login`] found, and whether the keyring was opened as it
/// looked: its own prompt answered (the password given), so what else is
/// kept there (the Token Pool's key) can be read now, whether or not this
/// was there (Astra's review, 2026-11-28, #21: with nothing found, that
/// went unsaid, and the pool's accounts waited for their next try).
pub struct Login {
    pub found: Result<Option<Vec<u8>>>,
    pub unlocked: bool,
}

/// [`lookup_login`]: `unlocked` set once a prompt has opened the keyring.
fn lookup_login_noting(attributes: &[(&str, &str)], max: usize, unlocked: &mut bool) -> Result<Option<Vec<u8>>> {
    let conn = bus::session()?;
    if !available(conn) {
        return Ok(None);
    }
    with_keyring(conn, |keyring| lookup_login_in(conn, keyring, attributes, max, unlocked))
}

/// [`lookup_login_noting`], of `keyring` alone.
fn lookup_login_in(conn: &Connection, keyring: &str, attributes: &[(&str, &str)], max: usize, unlocked: &mut bool) -> Result<Option<Vec<u8>>> {
    let svc = service(conn, keyring)?;
    // (The default collection only where there's no login keyring, as
    // the keyring's own list says: one that couldn't be listed is no
    // answer, and another keyring's older item is never taken for it.)
    let collection = match existing_login(&svc)? {
        Some(login) => login,
        None => {
            let alias: OwnedObjectPath = svc.call("ReadAlias", &("default",))?;
            if alias.as_str() == "/" {
                return Ok(None);
            }
            alias
        }
    };
    let (opened, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = svc.call("Unlock", &(vec![&collection],))?;
    // (Neither opened nor a prompt to open it: it stays locked.)
    if (prompt.as_str() == "/" && opened.is_empty()) || !run_prompt(conn, keyring, &prompt)? {
        return Err(zbus::Error::Failure("the keyring stayed locked".into()));
    }
    // (A prompt answered: it was locked, and is open now.)
    *unlocked |= prompt.as_str() != "/";
    let col = Proxy::new(conn, keyring.to_owned(), collection.as_str(), COLLECTION)?;
    let attrs: HashMap<&str, &str> = attributes.iter().copied().collect();
    let found: Vec<OwnedObjectPath> = col.call("SearchItems", &(attrs,))?;
    let Some(item) = found.into_iter().next() else { return Ok(None) };
    let session = open_session(conn, &svc)?;
    Ok(Some(secret_of(conn, &item, &session, max)?))
}

/// Store `secret` under `label` with these attributes in the default
/// collection (the login keyring), replacing one with the same attributes.
pub fn store(label: &str, attributes: &[(&str, &str)], secret: &[u8]) -> Result<()> {
    let conn = bus::session()?;
    if !available(conn) {
        return Err(zbus::Error::Failure("there is no keyring".into()));
    }
    with_keyring(conn, |keyring| store_in(conn, keyring, label, attributes, secret))
}

/// [`store`], in `keyring` alone: its session, its collection, never the
/// plaintext given to one that took the name over since (Astra's review,
/// 2026-11-28, #20).
fn store_in(conn: &Connection, keyring: &str, label: &str, attributes: &[(&str, &str)], secret: &[u8]) -> Result<()> {
    let svc = service(conn, keyring)?;
    let session = open_session(conn, &svc)?;
    let alias: OwnedObjectPath = svc.call("ReadAlias", &("default",))?;
    // No default: the login keyring made the default (a new computer's
    // login made one without saying so), else, with none at all, made,
    // as GNOME makes it, the keyring asking for its password (with
    // Olo's prompter). (Made beside an existing `login`, 2026-11-04, a
    // second "Login" took programs' secrets that go-keyring, gh's, never
    // looks in.)
    let collection = if alias.as_str() != "/" {
        alias.as_str().to_string()
    } else if let Some(login) = existing_login(&svc)? {
        let _ = svc.call::<_, _, ()>("SetAlias", &("default", &login));
        login.as_str().to_string()
    } else {
        create_login(conn, keyring, &svc)?
    };
    let col = Proxy::new(conn, keyring.to_owned(), collection.as_str(), COLLECTION)?;
    let attrs: HashMap<&str, &str> = attributes.iter().copied().collect();
    let mut props: HashMap<&str, Value> = HashMap::new();
    props.insert("org.freedesktop.Secret.Item.Label", Value::from(label));
    props.insert("org.freedesktop.Secret.Item.Attributes", Value::from(attrs));
    let (params, value) = match &session.pq {
        Some(key) => key.seal(secret).map_err(|e| zbus::Error::Failure(e.into()))?,
        None => (Vec::new(), secret.to_vec()),
    };
    let secret: Secret = (session.path.clone(), params, value, "application/octet-stream".into());
    let (_, prompt): (OwnedObjectPath, OwnedObjectPath) = col.call("CreateItem", &(props, secret, true))?;
    if !run_prompt(conn, keyring, &prompt)? {
        return Err(zbus::Error::Failure("the keyring stayed locked".into()));
    }
    Ok(())
}

/// The login keyring (`…/collection/login`), if there is one; an error if
/// the keyring's collections couldn't be listed (not "there's none").
fn existing_login(svc: &Proxy<'_>) -> Result<Option<OwnedObjectPath>> {
    let collections: Vec<OwnedObjectPath> = svc.get_property("Collections")?;
    Ok(collections.into_iter().find(|p| p.as_str().rsplit('/').next() == Some("login")))
}

/// The login keyring made (`CreateCollection`, as the default): its
/// path, once its password is given.
fn create_login(conn: &Connection, keyring: &str, svc: &Proxy<'_>) -> Result<String> {
    let mut props: HashMap<&str, Value> = HashMap::new();
    props.insert("org.freedesktop.Secret.Collection.Label", Value::from("Login"));
    let (made, prompt): (OwnedObjectPath, OwnedObjectPath) = svc.call("CreateCollection", &(props, "default"))?;
    if made.as_str() != "/" {
        return Ok(made.as_str().to_string());
    }
    if !run_prompt(conn, keyring, &prompt)? {
        return Err(zbus::Error::Failure("no login keyring was made".into()));
    }
    // (The prompt's result names it; the alias says it too.)
    let alias: OwnedObjectPath = svc.call("ReadAlias", &("default",))?;
    if alias.as_str() == "/" {
        return Err(zbus::Error::Failure("no login keyring was made".into()));
    }
    Ok(alias.as_str().to_string())
}

/// The one item that opened the original Passwords store. A service
/// that cannot answer must never count as confirmation of deletion.
pub fn legacy_passwords_key() -> Result<Option<zeroize::Zeroizing<Vec<u8>>>> {
    let conn = bus::session()?;
    with_keyring(conn, |owner| Ok(passwords_item(conn, owner)?.map(|(_, key)| key)))
}

/// Retire only the key which actually opened the old store. Another
/// store may have been restored since the previous attempt.
pub fn retire_passwords_key(expected: &[u8; 32]) -> Result<()> {
    use sha2::Digest;
    let conn = bus::session()?;
    // Do not retry a failed deletion against a replacement service.
    // It could answer that the item was absent all along.
    let owner = pinned(conn)?;
    if let Some((path, key)) = passwords_item(conn, &owner)? {
        if sha2::Sha256::digest(&key[..]).as_slice() != expected {
            return Err(zbus::Error::Failure("the Passwords key changed".into()));
        }
        let item = Proxy::new(conn, owner.clone(), path, ITEM)?;
        let prompt: OwnedObjectPath = item.call("Delete", &())?;
        if !run_prompt(conn, &owner, &prompt)? || passwords_item(conn, &owner)?.is_some() {
            return Err(zbus::Error::Failure("the Passwords key is still present".into()));
        }
    }
    if pinned(conn)? != owner {
        return Err(zbus::Error::Failure(LEFT.into()));
    }
    Ok(())
}

type LegacyItem = (OwnedObjectPath, zeroize::Zeroizing<Vec<u8>>);

fn passwords_item(conn: &Connection, owner: &str) -> Result<Option<LegacyItem>> {
    let svc = service(conn, owner)?;
    let attrs: HashMap<&str, &str> = PASSWORDS_KEY.attributes.iter().copied().collect();
    let (mut found, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = svc.call("SearchItems", &(&attrs,))?;
    if found.len() + locked.len() > 1 {
        return Err(zbus::Error::Failure("more than one Passwords key".into()));
    }
    if !locked.is_empty() {
        let (_, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = svc.call("Unlock", &(&locked,))?;
        if !run_prompt(conn, owner, &prompt)? {
            return Err(zbus::Error::Failure("the keyring stayed locked".into()));
        }
        found = locked;
    }
    let Some(path) = found.pop() else { return Ok(None) };
    // Olo and GNOME add this schema to an item stored without one.
    // SearchItems matches subsets, so refuse any other extra fields.
    let item = Proxy::new(conn, owner.to_owned(), &path, ITEM)?;
    let mut stored: HashMap<String, String> = item.get_property("Attributes")?;
    if stored.get("xdg:schema").is_some_and(|s| s == "org.freedesktop.Secret.Generic") {
        stored.remove("xdg:schema");
    }
    if stored.len() != attrs.len() || attrs.iter().any(|(k, v)| stored.get(*k).map(String::as_str) != Some(*v)) {
        return Err(zbus::Error::Failure("the Passwords item changed".into()));
    }
    let session = open_session(conn, &svc)?;
    let key = zeroize::Zeroizing::new(secret_of(conn, &path, &session, 32)?);
    drop(item);
    Ok(Some((path, key)))
}

/// Delete every secret stored with these attributes; how many went.
pub fn delete(attributes: &[(&str, &str)]) -> Result<usize> {
    let conn = bus::session()?;
    if !available(conn) {
        return Ok(0);
    }
    with_keyring(conn, |keyring| {
        let svc = service(conn, keyring)?;
        let attrs: HashMap<&str, &str> = attributes.iter().copied().collect();
        let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = svc.call("SearchItems", &(attrs,))?;
        let mut n = 0;
        for path in unlocked.iter().chain(&locked) {
            let item = Proxy::new(conn, keyring.to_owned(), path, ITEM)?;
            let prompt: OwnedObjectPath = item.call("Delete", &())?;
            if run_prompt(conn, keyring, &prompt)? {
                n += 1;
            }
        }
        Ok(n)
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use zbus::blocking::Proxy;
    use zvariant::{OwnedObjectPath, Value};

    const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(75);

    /// What the keyring said of itself is read only from a plain file of
    /// a status's size, at once: a pipe left there (no writer, ever) or
    /// something else is unknown, never a wait (Astra's review,
    /// 2026-11-28).
    #[test]
    fn a_status_is_read_without_waiting() {
        let scratch = crate::test_dir::new("secrets-status-");
        let dir = scratch.path();
        let at = dir.join("olo-secrets.json");
        std::fs::write(&at, r#"{"locked":true}"#).unwrap();
        assert_eq!(super::status(&at).unwrap()["locked"], true);
        // (Whole JSON, too big: past the most read, never taken in.)
        let mut big = br#"{"locked":true}"#.to_vec();
        big.resize(super::STATUS_MOST as usize + 1, b' ');
        std::fs::write(&at, big).unwrap();
        assert!(super::status(&at).is_none(), "a status of any size read");
        std::fs::remove_file(&at).unwrap();
        let c = std::ffi::CString::new(at.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        // No writer will ever open this pipe. A blocking open would hang the test.
        let (done, result) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || done.send(super::status(&at)).unwrap());
        assert!(result.recv_timeout(HANG_GUARD).expect("waited on the pipe").is_none(), "a pipe read as a status");
        reader.join().unwrap();
        assert!(super::status(dir).is_none() && super::status(&dir.join("none")).is_none());
    }

    /// How a stand-in keyring prompt goes: answered as it's shown, never
    /// answered (its service still there), or failing to be shown.
    #[derive(Clone, Copy, PartialEq)]
    enum Goes {
        Answers,
        Never,
        Fails,
    }

    /// A stand-in keyring prompt, saying (on channels: waited on, never
    /// looked at every so often) that it was shown, and that it was put
    /// away.
    struct Prompt {
        goes: Goes,
        shown: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
        dismissed: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
    }

    /// A stand-in going as `goes`, and its channels: (shown, put away).
    fn prompt(goes: Goes) -> (Prompt, std::sync::mpsc::Receiver<()>, std::sync::mpsc::Receiver<()>) {
        let (shown, was_shown) = std::sync::mpsc::channel();
        let (dismissed, was_dismissed) = std::sync::mpsc::channel();
        (Prompt { goes, shown: std::sync::Mutex::new(shown), dismissed: std::sync::Mutex::new(dismissed) }, was_shown, was_dismissed)
    }

    #[zbus::interface(name = "org.freedesktop.Secret.Prompt")]
    impl Prompt {
        async fn prompt(&self, _window: &str, #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>) -> zbus::fdo::Result<()> {
            let _ = self.shown.lock().unwrap().send(());
            match self.goes {
                Goes::Answers => {
                    let _ = Self::completed(&emitter, false, Value::from("").try_into().unwrap()).await;
                    Ok(())
                }
                Goes::Never => Ok(()),
                Goes::Fails => Err(zbus::fdo::Error::Failed("no window to show it in".into())),
            }
        }

        fn dismiss(&self) {
            let _ = self.dismissed.lock().unwrap().send(());
        }

        #[zbus(signal)]
        async fn completed(emitter: &zbus::object_server::SignalEmitter<'_>, dismissed: bool, result: zvariant::OwnedValue) -> zbus::Result<()>;
    }

    /// A connection to a stand-in service serving `prompt` at
    /// `/prompt/1`, peer to peer over a socket pair (no bus of anyone's).
    fn served(prompt: Prompt) -> (zbus::blocking::Connection, zbus::blocking::Connection) {
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            zbus::blocking::connection::Builder::async_io_unix_stream(a).server(zbus::Guid::generate()).unwrap().p2p().serve_at("/prompt/1", prompt).unwrap().build().unwrap()
        });
        let client = zbus::blocking::connection::Builder::async_io_unix_stream(b).p2p().build().unwrap();
        (client, server.join().unwrap())
    }

    /// A prompt whose service never says `Completed` is waited for no
    /// longer than its limit, and put away (Astra's review, 2026-11-28,
    /// #7: the wait had no end); one that fails to be shown is put away
    /// too (#19 of the second: it returned at once, the prompt left up);
    /// one whose service leaves ends the wait then, not at its limit
    /// (Neon's, #14); one that answers is taken at its word.
    #[test]
    fn a_prompt_that_never_answers_isnt_waited_on_for_good() {
        let path = zvariant::ObjectPath::try_from("/prompt/1").unwrap();
        let (stand_in, _, dismissed) = prompt(Goes::Never);
        let (client, _server) = served(stand_in);
        match super::run_prompt_within(&client, super::DEST, &path, std::time::Duration::from_millis(300)) {
            Err(zbus::Error::Failure(m)) => assert_eq!(m, super::NO_ANSWER),
            other => panic!("a prompt that never answered was {other:?}"),
        }
        dismissed.recv_timeout(HANG_GUARD).expect("the prompt wasn't put away");
        // Failing to be shown: an error, and put away.
        let (stand_in, _, dismissed) = prompt(Goes::Fails);
        let (client, _server) = served(stand_in);
        assert!(super::run_prompt_within(&client, super::DEST, &path, std::time::Duration::from_secs(30)).is_err());
        dismissed.recv_timeout(HANG_GUARD).expect("a prompt that failed to show wasn't put away");
        // Its service gone as it's waited for: at once.
        let (stand_in, shown, _) = prompt(Goes::Never);
        let (client, server) = served(stand_in);
        let leaving = std::thread::spawn(move || {
            shown.recv_timeout(HANG_GUARD).expect("not shown");
            drop(server);
        });
        // Disconnecting can end the Prompt call or its signal stream.
        // Either must win over the timeout for a service that stays up.
        let error = super::run_prompt_within(&client, super::DEST, &path, std::time::Duration::from_secs(60)).unwrap_err();
        assert!(!matches!(&error, zbus::Error::Failure(m) if m == super::NO_ANSWER), "{error}");
        leaving.join().unwrap();
        let (stand_in, ..) = prompt(Goes::Answers);
        let (client, _server) = served(stand_in);
        assert!(super::run_prompt_within(&client, super::DEST, &path, std::time::Duration::from_secs(30)).unwrap());
    }

    /// Of the keyring's errors, those that say it left the bus are what an
    /// operation is begun again for, with the keyring there then.
    #[test]
    fn a_keyring_gone_is_told_apart() {
        let unknown = zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from("org.freedesktop.DBus.Error.ServiceUnknown").unwrap(),
            None,
            zbus::message::Message::method_call("/", "x").unwrap().build(&()).unwrap(),
        );
        assert!(super::gone(&unknown) && super::gone(&zbus::Error::Failure(super::LEFT.into())));
        assert!(!super::gone(&zbus::Error::Failure("the keyring stayed locked".into())));
    }

    /// Peer to peer, the keyring is the service's name; on a bus it's its
    /// owner alone, never the well-known name in its place (Astra's second
    /// review, 2026-11-28, #38).
    #[test]
    fn a_keyring_is_its_owner_never_its_name_on_a_bus() {
        let (stand_in, ..) = prompt(Goes::Answers);
        let (client, _server) = served(stand_in);
        assert_eq!(super::pinned(&client).unwrap(), super::DEST);
    }

    /// What a test kept under `0`, deleted when the test ends, as it
    /// ends: a failed assertion included.
    struct Gone<'a>(&'a [(&'a str, &'a str)]);

    impl Drop for Gone<'_> {
        fn drop(&mut self) {
            let _ = super::delete(self.0);
        }
    }

    /// The login keyring's, as go-keyring looks: one kept in another
    /// collection (an older one in the session collection) is never what
    /// `lookup_login` gives, though the service-wide `lookup` finds it;
    /// and one bigger than asked for is `TOO_BIG`. Needs a private
    /// session bus with a keyring of its own, as `round_trip` (olo-bus
    /// and olo-secrets will do), never yours. Its items are its run's
    /// own (two runs on one bus, or one after a failure, never see or
    /// delete another's) and go as it ends.
    #[test]
    #[ignore]
    fn login_first() {
        private_bus("/var/tmp/olo-");
        let run = format!("login-first-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
        let attrs = [("application", "olo-test"), ("purpose", run.as_str())];
        let _gone = Gone(&attrs);
        let conn = super::bus::session().unwrap();
        let keyring = super::pinned(conn).unwrap();
        let svc = super::service(conn, &keyring).unwrap();
        // (`store` writes to the default collection: here, the login
        // keyring, or nothing is written.)
        let login = super::existing_login(&svc).unwrap().expect("the test's keyring has no login collection");
        let default: OwnedObjectPath = svc.call("ReadAlias", &("default",)).unwrap();
        assert_eq!(default, login, "the default collection isn't the login keyring");
        let session = super::open_session(conn, &svc).unwrap();
        let elsewhere = Proxy::new(conn, keyring.clone(), "/org/freedesktop/secrets/collection/session", super::COLLECTION).unwrap();
        let mut props: HashMap<&str, Value> = HashMap::new();
        props.insert("org.freedesktop.Secret.Item.Label", Value::from("Olo test (older)"));
        props.insert("org.freedesktop.Secret.Item.Attributes", Value::from(attrs.iter().copied().collect::<HashMap<&str, &str>>()));
        let secret: super::Secret = (session.path.clone(), Vec::new(), b"older".to_vec(), "text/plain".into());
        let (_, prompt): (OwnedObjectPath, OwnedObjectPath) = elsewhere.call("CreateItem", &(props, secret, true)).unwrap();
        assert!(super::run_prompt(conn, &keyring, &prompt).unwrap());
        drop(session);
        assert_eq!(super::lookup(&attrs).unwrap().as_deref(), Some(&b"older"[..]));
        assert_eq!(super::lookup_login(&attrs, 64).found.unwrap(), None, "the session collection's isn't the login keyring's");
        super::store("Olo test", &attrs, b"current").unwrap();
        assert_eq!(super::lookup_login(&attrs, 64).found.unwrap().as_deref(), Some(&b"current"[..]));
        match super::lookup_login(&attrs, 3).found {
            Err(zbus::Error::Failure(m)) => assert_eq!(m, super::TOO_BIG),
            other => panic!("a secret bigger than asked for was {other:?}"),
        }
        assert_eq!(super::delete(&attrs).unwrap(), 2);
        assert_eq!(super::lookup_login(&attrs, 64).found.unwrap(), None);
    }

    /// The session bus this process was given, held to be one private
    /// test bus: exactly one socket's address (`unix:path=`, its guid
    /// aside), no other to fall back on (`;`), no abstract socket or TCP,
    /// its path absolute, under `prefix` (the fixture's scratch folder) and
    /// a socket there now. Only that the address had `prefix` somewhere in
    /// it was asked (Astra's review, 2026-11-28, #26): `unix:path=/run/user/
    /// 1000/bus;unix:path=/var/tmp/olo-x` is the person's bus.
    fn private_bus(prefix: &str) {
        let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
        if let Err(e) = private_bus_at(&bus, prefix) {
            panic!("{e}");
        }
    }

    /// [`private_bus`], of the address `bus`: the whole of it (its guid,
    /// where it has one, a server's: 32 hex digits and nothing after it;
    /// Neon's review, 2026-11-28, #8: what came after `,guid=` went
    /// unread, a `;` and the person's bus with it), its socket in a folder
    /// of this user's reached through no link (Astra's, #37: a link in it
    /// led to a socket elsewhere).
    fn private_bus_at(bus: &str, prefix: &str) -> Result<(), String> {
        use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
        let not = || format!("not one private test bus under {prefix}: {bus}");
        let rest = bus.strip_prefix("unix:path=").ok_or_else(not)?;
        let path = match rest.split_once(",guid=") {
            Some((path, guid)) if guid.len() == 32 && guid.bytes().all(|b| b.is_ascii_hexdigit()) => path,
            Some(_) => return Err(not()),
            None => rest,
        };
        let one = !path.is_empty() && !path.contains([';', ',', '%', '=']) && path.starts_with('/') && !path.split('/').any(|part| part == ".." || part == ".");
        if !one || !path.starts_with(prefix) {
            return Err(not());
        }
        let at = std::path::Path::new(path);
        let folder = at.parent().ok_or_else(not)?;
        // (Its folder as it is, no link on the way: what's named is what's reached.)
        if std::fs::canonicalize(folder).ok().as_deref() != Some(folder) {
            return Err(format!("the test bus's folder {} is reached through a link", folder.display()));
        }
        // SAFETY: geteuid has no preconditions.
        let mine = std::fs::metadata(folder).is_ok_and(|m| m.uid() == unsafe { libc::geteuid() });
        if !mine || !std::fs::symlink_metadata(at).is_ok_and(|m| m.file_type().is_socket()) {
            return Err(format!("no socket of this user's at the test bus's {path}"));
        }
        Ok(())
    }

    #[test]
    fn a_test_bus_is_one_private_socket() {
        let dir = crate::test_dir::with_limit("bus-check-", 107 - "/bus".len());
        let socket = dir.path().join("bus");
        let _listening = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        let prefix = format!("{}/", dir.path().display());
        let held = |address: String| private_bus_at(&address, &prefix).is_ok();
        let s = socket.display();
        assert!(held(format!("unix:path={s}")));
        assert!(held(format!("unix:path={s},guid=0123456789abcdef0123456789abcdef")));
        // (A folder named as the fixture's, a link to another's socket.)
        let linked = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path(), &linked).unwrap();
        for not in [
            format!("unix:path=/run/user/1000/bus;unix:path={s}"),
            format!("unix:path={s};unix:path=/run/user/1000/bus"),
            format!("unix:path={s},guid=0123456789abcdef0123456789abcdef;unix:path=/run/user/1000/bus"),
            format!("unix:path={s},guid=xyz"),
            format!("unix:path={}/bus", linked.display()),
            format!("unix:abstract={s}"),
            format!("tcp:host=127.0.0.1,port=1;unix:path={s}"),
            format!("unix:path=/run/user/1000/bus,x={s}"),
            format!("unix:path={}/../../../run/user/1000/bus", dir.path().display()),
            format!("unix:path={}", file.display()),
            String::new(),
        ] {
            assert!(!held(not.clone()), "{not}");
        }
    }

    /// Stores, finds and replaces a secret. Needs a private session bus
    /// with its own gnome-keyring (tools/dev/private-keyring sets one up);
    /// it refuses to run on any other bus, so it never touches yours.
    #[test]
    #[ignore]
    fn round_trip() {
        private_bus("/var/tmp/olo-dev/");
        let attrs = [("application", "olo-test"), ("purpose", "round-trip")];
        super::store("Olo test", &attrs, b"first").unwrap();
        assert_eq!(super::lookup(&attrs).unwrap().as_deref(), Some(&b"first"[..]));
        super::store("Olo test", &attrs, b"second").unwrap();
        assert_eq!(super::lookup(&attrs).unwrap().as_deref(), Some(&b"second"[..]));
        assert_eq!(super::lookup(&[("application", "olo-test"), ("purpose", "none")]).unwrap(), None);
    }
}
