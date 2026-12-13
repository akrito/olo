//! Bringing a subscription's sign-in into the pool: the one the official
//! client keeps on this computer, or a separate one made by running the
//! client's own sign-in in a private directory (so the account can differ
//! from the computer's), read and then deleted.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::{
    clients::{agy_dir, claude_dir, codex_dir},
    model::{Credential, Provider},
    upstream::{jwt_claims, jwt_exp, timestamp},
};

/// Said where a client keeps no sign-in.
const NO_SIGN_IN: &str = "There’s no sign-in there: sign in first.";

/// A sign-in found, with what it says about its account.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub provider: Provider,
    pub credential: Credential,
    pub email: Option<String>,
    pub plan: Option<String>,
    /// Claude's organization.
    pub org: Option<String>,
}

impl Found {
    /// A name for the account: its email's local part, else the plan.
    pub fn name(&self) -> String {
        if let Some(e) = &self.email {
            return e.split('@').next().unwrap_or(e).to_owned();
        }
        match &self.plan {
            Some(p) => format!("{} {}", self.provider.client(), capitalized(p)),
            None => self.provider.client().to_owned(),
        }
    }
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The most a sign-in's file holds (a few kilobytes): anything bigger is
/// no sign-in, and isn't read whole.
const MAX_SIGN_IN: u64 = 1 << 20;

/// Where a sign-in's files are read: this computer's own client's, links
/// followed (a dotfiles folder may hold them as links); or a separate
/// sign-in's, beneath its private directory and through no link at all,
/// its folders' no more than its file's ([`open_beneath`]), where one is
/// planted.
#[derive(Clone, Copy)]
enum Within<'a> {
    Anywhere,
    Private(&'a Path),
}

/// `path`, beneath the private directory `base`, opened for reading
/// through no link: `base` itself, then each folder after it and the file,
/// each opened from the one before (`openat`) with links refused
/// (`O_NOFOLLOW`). Only the last name was before, so a folder of the
/// sign-in's planted as a link (its `.gemini` to the person's own) was
/// read through (Astra's review, 2026-11-28, #15). None: not there (yet).
/// Opened without waiting, as [`bytes`] opens.
fn open_beneath(base: &Path, path: &Path) -> std::io::Result<Option<std::fs::File>> {
    use std::{
        ffi::CString,
        os::{fd::FromRawFd as _, unix::ffi::OsStrExt as _},
        path::Component,
    };
    let names: Vec<CString> = match path.strip_prefix(base) {
        Ok(rest) => rest
            .components()
            .map(|c| match c {
                Component::Normal(n) => CString::new(n.as_bytes()).map_err(|_| std::io::ErrorKind::InvalidInput.into()),
                _ => Err(std::io::Error::from(std::io::ErrorKind::InvalidInput)),
            })
            .collect::<std::io::Result<_>>()?,
        Err(_) => return Err(std::io::ErrorKind::InvalidInput.into()),
    };
    let Some((file, folders)) = names.split_last() else { return Err(std::io::ErrorKind::InvalidInput.into()) };
    let opened = |fd: libc::c_int| if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(fd) };
    let folder = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let base = CString::new(base.as_os_str().as_bytes()).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let gone = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    // SAFETY: open and openat on NUL-terminated names, each descriptor
    // they give owned once (`OwnedFd`), closed as the next replaces it.
    unsafe {
        let mut at = match opened(libc::open(base.as_ptr(), folder)) {
            Ok(fd) => std::os::fd::OwnedFd::from_raw_fd(fd),
            Err(e) if gone(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        for name in folders {
            at = match opened(libc::openat(std::os::fd::AsRawFd::as_raw_fd(&at), name.as_ptr(), folder)) {
                Ok(fd) => std::os::fd::OwnedFd::from_raw_fd(fd),
                Err(e) if gone(&e) => return Ok(None),
                Err(e) => return Err(e),
            };
        }
        match opened(libc::openat(std::os::fd::AsRawFd::as_raw_fd(&at), file.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC)) {
            Ok(fd) => Ok(Some(std::fs::File::from_raw_fd(fd))),
            Err(e) if gone(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// The file at `path`, if there is one: a sign-in's, so a plain file of a
/// sign-in's size. Opened without waiting (a pipe or a device put there
/// can't hold the reader, and with it Cancel and the wait's end) and read
/// no further than that size. A link is followed only `Within::Anywhere`
/// (the person's own client's files, which a dotfiles folder may hold
/// as links; never in a sign-in's private directory, where one is
/// planted).
fn bytes(path: &Path, within: Within) -> Result<Option<Vec<u8>>, String> {
    use std::{io::Read as _, os::unix::fs::OpenOptionsExt as _};
    let couldnt = |e: std::io::Error| format!("Couldn’t read {}: {e}", path.display());
    let file = match within {
        Within::Anywhere => match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(couldnt(e)),
        },
        Within::Private(base) => match open_beneath(base, path) {
            Ok(Some(f)) => f,
            Ok(None) => return Ok(None),
            Err(e) => return Err(couldnt(e)),
        },
    };
    if !file.metadata().map_err(couldnt)?.is_file() {
        return Err(format!("{} isn’t a file.", path.display()));
    }
    let mut b = Vec::new();
    file.take(MAX_SIGN_IN + 1).read_to_end(&mut b).map_err(couldnt)?;
    if b.len() as u64 > MAX_SIGN_IN {
        return Err(format!("{} is too big to be a sign-in.", path.display()));
    }
    Ok(Some(b))
}

/// What a sign-in's file at `path` says, as JSON (`within`: [`bytes`]).
/// One that's empty is none yet (a client makes it, then writes it: Neon's
/// review, 2026-11-28, #11).
fn read(path: &Path, within: Within) -> Result<Value, Unread> {
    let bytes = bytes(path, within).map_err(Unread::File)?.filter(|b| !b.is_empty()).ok_or_else(|| Unread::NotYet(NO_SIGN_IN.to_owned()))?;
    serde_json::from_slice(&bytes).map_err(|_| Unread::NotYet(format!("{} isn’t a sign-in this version understands.", path.display())))
}

/// Why a sign-in wasn't read.
#[derive(Debug, Clone, PartialEq)]
pub enum Unread {
    /// None there (yet), or one being written (half of one isn't JSON):
    /// a separate sign-in's is looked at again.
    NotYet(String),
    /// There, whole, and never to be read: a sign-in of a kind the pool
    /// can't use. The wait for a separate one ends once it's written whole,
    /// saying so.
    Never(String),
    /// Its file can't be read as one, however long it's waited for: not a
    /// plain file, too big for a sign-in, unreadable, or reached through a
    /// link. The wait for a separate one ends at once, saying so, as it
    /// begins or whenever it's seen (Astra's second review, 2026-11-28,
    /// #35: only a sign-in was looked for then, and this waited twenty
    /// minutes).
    File(String),
}

impl Unread {
    pub fn text(self) -> String {
        match self {
            Unread::NotYet(e) | Unread::Never(e) | Unread::File(e) => e,
        }
    }

    /// Nothing there yet (no file, or no folder of it), as against one
    /// there and not whole: written whole as that, it's never a sign-in.
    pub fn absent(&self) -> bool {
        matches!(self, Unread::NotYet(e) if e == NO_SIGN_IN)
    }
}

/// What `path` beneath the private directory `dir` holds, if it's a plain
/// file of no more than `most` bytes, opened as a separate sign-in's are
/// ([`open_beneath`]: no link followed, no wait).
pub(crate) fn read_beneath(dir: &Path, path: &Path, most: usize) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let file = open_beneath(dir, path).ok()??;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut b = Vec::new();
    file.take(most as u64 + 1).read_to_end(&mut b).ok()?;
    (b.len() <= most).then_some(b)
}

/// Claude Code's sign-in in `dir` (its config directory), its account's
/// details kept in `home_meta` (`~/.claude.json`: where Claude Code keeps
/// them for its default config directory, and only for that one,
/// [`this_computer`]) or else beside it in `dir`. Never a directory's
/// parent's: for a separate sign-in that was the runtime directory's, or
/// /var/tmp's, any account's (Astra's review, 2026-11-28).
fn read_claude_with(dir: &Path, home_meta: Option<&Path>, within: Within) -> Result<Found, Unread> {
    let v = read(&dir.join(".credentials.json"), within)?;
    let o = &v["claudeAiOauth"];
    let access = o["accessToken"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| Unread::Never("Claude Code is signed in with an API key, not a subscription.".to_owned()))?;
    // Its account details, read as its sign-in is: a plain file, of a
    // sign-in's size, opened without waiting (this computer's own through
    // a link, as a dotfiles folder keeps them; a separate sign-in's, as a
    // private directory's, never). Where Claude Code keeps them first, as
    // Terminal reads them: the home's for the default config directory,
    // an old copy in that directory only where the home's has none
    // (Astra's review, 2026-11-28: the old copy's account was taken over
    // the one signed in now).
    let own = dir.join(".claude.json");
    let account = [home_meta, Some(own.as_path())]
        .into_iter()
        .flatten()
        .find_map(|p| bytes(p, within).ok().flatten().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).map(|v| v["oauthAccount"].clone()).filter(Value::is_object))
        .unwrap_or(Value::Null);
    Ok(Found {
        provider: Provider::Claude,
        credential: Credential { access: access.to_owned(), refresh: o["refreshToken"].as_str().map(str::to_owned), expires_at: timestamp(&o["expiresAt"]), account_id: None },
        email: account["emailAddress"].as_str().map(str::to_owned),
        plan: o["subscriptionType"].as_str().map(str::to_owned),
        org: account["organizationUuid"].as_str().map(str::to_owned),
    })
}

/// Claude Code's sign-in in its config directory `dir` on this computer.
pub fn read_claude(dir: &Path, home_meta: Option<&Path>) -> Result<Found, String> {
    read_claude_with(dir, home_meta, Within::Anywhere).map_err(Unread::text)
}

/// Codex's sign-in in `dir` (its home directory).
pub fn read_codex(dir: &Path) -> Result<Found, String> {
    read_codex_with(dir, Within::Anywhere).map_err(Unread::text)
}

fn read_codex_with(dir: &Path, within: Within) -> Result<Found, Unread> {
    let v = read(&dir.join("auth.json"), within)?;
    let t = &v["tokens"];
    let access = t["access_token"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| Unread::Never("Codex is signed in with an API key, not ChatGPT.".to_owned()))?;
    let claims = t["id_token"].as_str().and_then(jwt_claims).unwrap_or(Value::Null);
    let auth = &claims["https://api.openai.com/auth"];
    Ok(Found {
        provider: Provider::Codex,
        credential: Credential {
            access: access.to_owned(),
            refresh: t["refresh_token"].as_str().map(str::to_owned),
            expires_at: jwt_exp(access),
            account_id: t["account_id"].as_str().or(auth["chatgpt_account_id"].as_str()).map(str::to_owned),
        },
        email: claims["email"].as_str().map(str::to_owned),
        plan: auth["chatgpt_plan_type"].as_str().map(str::to_owned),
        org: None,
    })
}

/// Antigravity's sign-in in its directory, where agy keeps it when there
/// is no keyring to keep it in (no session bus: a Rex host, a container).
const AGY_FILE: &str = "antigravity-oauth-token";

/// Where agy keeps its sign-in on a desktop: in the login keyring, the
/// Secret Service item go-keyring finds by these attributes, holding the
/// same JSON as its file, as it is (go-keyring's encodings are its macOS
/// Keychain's). agy looks there first and in its file after (agy 1.5.18,
/// run against a keyring of a test's own: "ChainedAuth: authenticated via
/// keyring"). Only its file had been read, so a desktop's sign-in was
/// "There's no sign-in there" (Ben, 2026-11-28).
pub const AGY_KEYRING: &[(&str, &str)] = &[("service", "gemini"), ("username", "antigravity")];

/// Said where the keyring Antigravity keeps its sign-in in stays locked
/// (as Passwords says it).
const AGY_LOCKED: &str = "Your keyring is locked, and Antigravity keeps its sign-in in it. Unlock it with your login password, then try again.";

/// Said where agy keeps no sign-in on this computer, in the keyring or
/// its file.
const AGY_SIGNED_OUT: &str = "Antigravity isn’t signed in on this computer: run agy and sign in first.";

/// What the login keyring said when asked for Antigravity's sign-in.
// (A Rex host's pool never asks one: only the tests say the rest there.
// No Debug: what it keeps is a sign-in.)
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
enum Keyring {
    /// What it keeps.
    Kept(Vec<u8>),
    /// Nothing kept, or no keyring: no session bus, or none serving it.
    Absent,
    /// Locked, and it stayed so (its password wasn't given).
    Locked,
    /// What it keeps there is bigger than a sign-in: never taken in.
    TooBig,
    /// It couldn't be asked.
    Failed(String),
}

/// What the keyring asked said, and whether it was opened on the way (its
/// password given): the pool's own accounts, kept in it too, may be
/// opened now whatever was found ([`Imported::unlocked`]).
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
struct Asked {
    keyring: Keyring,
    unlocked: bool,
}

/// An Antigravity sign-in as agy keeps it, in its file and the keyring
/// alike (its `StoredToken`: `{"token": {access_token, refresh_token,
/// expiry, …}, "auth_method", "id_token_email"}`). `kept` names where it
/// was, for what's said when it can't be read.
pub fn parse_agy_token(bytes: &[u8], kept: &str) -> Result<Found, String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|_| format!("{kept} isn’t a sign-in this version understands."))?;
    let t = &v["token"];
    let text = |v: &Value| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let access = text(&t["access_token"]).ok_or("Antigravity has no OAuth access token there: sign in first.")?;
    // The account: as agy keeps it, else as an ID token kept beside says.
    let email = text(&v["id_token_email"]).or_else(|| [&v["id_token"], &t["id_token"]].into_iter().find_map(|j| text(&jwt_claims(j.as_str()?)?["email"])));
    Ok(Found {
        provider: Provider::Antigravity,
        credential: Credential { access, refresh: text(&t["refresh_token"]), expires_at: timestamp(&t["expiry"]), account_id: None },
        email,
        plan: None,
        org: None,
    })
}

/// Antigravity's sign-in in `dir` (`$HOME/.gemini/antigravity-cli`): its
/// file.
pub fn read_agy(dir: &Path) -> Result<Found, String> {
    read_agy_with(dir, Within::Anywhere).map_err(Unread::text)
}

fn read_agy_with(dir: &Path, within: Within) -> Result<Found, Unread> {
    let path = dir.join(AGY_FILE);
    let bytes = bytes(&path, within).map_err(Unread::File)?.filter(|b| !b.is_empty()).ok_or_else(|| Unread::NotYet(NO_SIGN_IN.to_owned()))?;
    // (One half written isn't JSON: looked at again. One whole without
    // an access token isn't one the pool can use.)
    serde_json::from_slice::<Value>(&bytes).map_err(|_| Unread::NotYet(format!("{} isn’t a sign-in this version understands.", path.display())))?;
    parse_agy_token(&bytes, &path.display().to_string()).map_err(Unread::Never)
}

/// Antigravity's sign-in on this computer, looked for as agy looks for it:
/// in the login keyring (what `keyring` said), else in its file in `dir`.
/// What the keyring gave no sign-in for (nothing kept, locked, not to be
/// asked, or what it keeps unreadable) leaves the file to give it; with
/// none there either, what kept the keyring's from being read is what's
/// said, before that the file has none.
fn agy_here(keyring: Keyring, dir: &Path) -> Result<Found, String> {
    let unread = match keyring {
        Keyring::Kept(bytes) => match parse_agy_token(&bytes, "What Antigravity keeps in the login keyring") {
            Ok(found) => return Ok(found),
            Err(e) => Some(e),
        },
        Keyring::Absent => None,
        Keyring::Locked => Some(AGY_LOCKED.to_owned()),
        Keyring::TooBig => Some("What Antigravity keeps in the login keyring is too big to be a sign-in.".to_owned()),
        Keyring::Failed(e) => Some(format!("Couldn’t ask the login keyring for Antigravity’s sign-in: {e}")),
    };
    let path = dir.join(AGY_FILE);
    match bytes(&path, Within::Anywhere) {
        Ok(Some(b)) => parse_agy_token(&b, &path.display().to_string()).map_err(|e| unread.unwrap_or(e)),
        Ok(None) => Err(unread.unwrap_or_else(|| AGY_SIGNED_OUT.to_owned())),
        Err(e) => Err(unread.unwrap_or(e)),
    }
}

/// The login keyring asked for Antigravity's sign-in. Never the session's
/// from a test: this crate's (`cfg(test)`), or a program's that says so
/// (`OLO_POOL_TEST_ISOLATE`, as `authority` takes it).
fn agy_keyring() -> Asked {
    if cfg!(test) || std::env::var_os("OLO_POOL_TEST_ISOLATE").is_some() {
        return Asked { keyring: Keyring::Absent, unlocked: false };
    }
    ask_keyring(AGY_KEYRING)
}

/// How the session's keyring is asked ([`Session`]; a test's own in tests).
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
trait Secrets {
    /// Whether there's one: a session bus with a Secret Service on it, or
    /// one it can start.
    fn present(&self) -> bool;
    /// Whether Olo's keyring is on but locked.
    fn locked(&self) -> bool;
    /// Olo's keyring asked to open (the login password, asked for once):
    /// whether it did.
    fn unlock(&self) -> Result<bool, String>;
    /// What its login keyring keeps under `attributes`, as go-keyring
    /// finds it (`secrets::lookup_login`), and whether that keyring was
    /// opened as it looked (its own prompt answered: `Login::unlocked`).
    fn lookup(&self, attributes: &[(&str, &str)]) -> (Result<Option<Vec<u8>>, Shut>, bool);
}

/// Why a keyring gave nothing back.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
enum Shut {
    /// It stayed locked (its own prompt, dismissed).
    Locked,
    /// What it keeps is bigger than a sign-in (`MAX_SIGN_IN`).
    TooBig,
    Failed(String),
}

/// What a keyring keeps under `attributes`, asked through `s`. Olo's
/// keyring, locked, is asked to open once, as Passwords asks (the person
/// asked for what's in it), before anything is asked of it: a question
/// put to it locked brought its own prompt, and after Not Now there this
/// asked again, the same prompt twice. Stayed locked, nothing more is
/// asked.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
fn ask_keyring_with(s: &impl Secrets, attributes: &[(&str, &str)]) -> Asked {
    // No session bus, or no keyring on it: as agy, the file alone.
    if !s.present() {
        return Asked { keyring: Keyring::Absent, unlocked: false };
    }
    let mut unlocked = false;
    if s.locked() {
        match s.unlock() {
            Ok(true) => unlocked = true,
            Ok(false) => return Asked { keyring: Keyring::Locked, unlocked },
            Err(e) => return Asked { keyring: Keyring::Failed(e), unlocked },
        }
    }
    // (Its own prompt answered as it was looked in: opened, whatever's
    // found there, Astra's review, 2026-11-28, #21.)
    let (looked, opened) = s.lookup(attributes);
    let keyring = match looked {
        Ok(Some(b)) => Keyring::Kept(b),
        Ok(None) => Keyring::Absent,
        Err(Shut::Locked) => Keyring::Locked,
        Err(Shut::TooBig) => Keyring::TooBig,
        Err(Shut::Failed(e)) => Keyring::Failed(e),
    };
    Asked { keyring, unlocked: unlocked || opened }
}

/// The session's keyring, on its bus.
#[cfg(feature = "desktop")]
struct Session;

#[cfg(feature = "desktop")]
impl Secrets for Session {
    fn present(&self) -> bool {
        olo_system::secrets::present()
    }

    fn locked(&self) -> bool {
        olo_system::secrets::locked()
    }

    fn unlock(&self) -> Result<bool, String> {
        olo_system::secrets::unlock().map_err(|e| e.to_string())
    }

    fn lookup(&self, attributes: &[(&str, &str)]) -> (Result<Option<Vec<u8>>, Shut>, bool) {
        use olo_system::Error;
        let login = olo_system::secrets::lookup_login(attributes, MAX_SIGN_IN as usize);
        let found = login.found.map_err(|e| {
            let said = Said {
                too_big: matches!(&e, Error::Failure(m) if m == olo_system::secrets::TOO_BIG),
                failure: match &e {
                    Error::Failure(m) => Some(m.as_str()),
                    _ => None,
                },
                name: match &e {
                    Error::MethodError(name, ..) => Some(name.as_str()),
                    _ => None,
                },
                text: e.to_string(),
            };
            shut(said, olo_system::secrets::locked)
        });
        (found, login.unlocked)
    }
}

/// What the keyring said when asked for a secret and none came back.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
struct Said<'a> {
    /// That what it keeps is bigger than asked for (`secrets::TOO_BIG`).
    too_big: bool,
    /// Its failure's words (`Error::Failure`).
    failure: Option<&'a str>,
    /// The Secret Service's error's name (`Error::MethodError`).
    name: Option<&'a str>,
    /// All of it, as said.
    text: String,
}

/// Why the keyring gave nothing back, from what it said, and, where that
/// says nothing of it, whether Olo's is locked now (`locked`).
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
fn shut(said: Said, locked: impl FnOnce() -> bool) -> Shut {
    match (said.failure, said.name) {
        _ if said.too_big => Shut::TooBig,
        // (A keyring's own unlock prompt, dismissed: `lookup_login`; or a
        // collection locked again before its secret was read: the Secret
        // Service's `IsLocked`, Neon's review, 2026-11-28.)
        (Some(m), _) if m.contains("locked") => Shut::Locked,
        (_, Some("org.freedesktop.Secret.Error.IsLocked")) => Shut::Locked,
        _ if locked() => Shut::Locked,
        _ => Shut::Failed(said.text),
    }
}

/// What the login keyring keeps under `attributes`. Blocks on the bus and
/// on the person: a worker thread's.
#[cfg(feature = "desktop")]
fn ask_keyring(attributes: &[(&str, &str)]) -> Asked {
    ask_keyring_with(&Session, attributes)
}

/// (A Rex host's pool has no keyring: agy keeps its file there.)
#[cfg(not(feature = "desktop"))]
fn ask_keyring(_attributes: &[(&str, &str)]) -> Asked {
    Asked { keyring: Keyring::Absent, unlocked: false }
}

/// A sign-in on this computer looked for ([`this_computer`]).
pub struct Imported {
    pub found: Result<Found, String>,
    /// The keyring was opened as it was looked for (its password given):
    /// the pool's own accounts can be opened now, whatever was found
    /// (Astra's review, 2026-11-28: with no Antigravity sign-in in it,
    /// they waited for the vault's next try, up to 30 s).
    pub unlocked: bool,
}

/// The sign-in the official client keeps on this computer. Blocking (the
/// keyring, for Antigravity's): call from a worker thread.
pub fn this_computer(p: Provider) -> Imported {
    let _work = match crate::ownership::admit(p) {
        Ok(work) => work,
        Err(e) => return Imported { found: Err(e), unlocked: false },
    };
    match p {
        // (Its account's details are in the home directory only for the
        // default config directory, as Claude Code keeps them.)
        Provider::Claude => {
            let home_meta = std::env::var_os("CLAUDE_CONFIG_DIR").is_none().then(|| crate::clients::home().join(".claude.json"));
            Imported { found: read_claude(&claude_dir(), home_meta.as_deref()), unlocked: false }
        }
        Provider::Codex => Imported { found: read_codex(&codex_dir()), unlocked: false },
        Provider::Antigravity => {
            let asked = agy_keyring();
            Imported { found: agy_here(asked.keyring, &agy_dir()), unlocked: asked.unlocked }
        }
    }
}

/// Where a separate sign-in's directory goes: in the runtime directory
/// (`runtime`, its tmpfs: a sign-in that never reaches the disk) where
/// there's one that's absolute, text and free of colons, else under
/// /var/tmp (never /tmp, which is memory). (Its `bin` goes first on a
/// PATH, where a colon would cut it in two, and agy find another
/// `xdg-open`.)
fn separate_base(runtime: Option<&std::ffi::OsStr>) -> PathBuf {
    runtime.and_then(|r| r.to_str()).map(PathBuf::from).filter(|p| p.is_absolute() && !p.to_string_lossy().contains(':')).unwrap_or_else(|| PathBuf::from("/var/tmp"))
}

/// What a separate sign-in's private directory's name begins with: only
/// such a one is ever removed (`discard`) or run (`signin::run`).
pub(crate) const SEPARATE_PREFIX: &str = "olo-pool-signin-";

/// A new private directory for a separate sign-in (`separate_base`).
pub fn separate_dir() -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let base = separate_base(std::env::var_os("XDG_RUNTIME_DIR").as_deref());
    let dir = base.join(format!("{SEPARATE_PREFIX}{}", crate::store::new_id()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("Couldn’t make {}: {e}", dir.display()))?;
    Ok(dir)
}

/// The socket a client that's to find no session bus is told is its bus:
/// one in its own directory, never made ([`no_bus_address`]).
const NO_BUS: &str = "no-dbus";

/// The session bus address for a client kept in `dir` that's to find no
/// bus, nor a keyring on one (a separate Antigravity sign-in; a capture's
/// sandbox, `capture`): a socket there that's never made. Not an empty
/// address: agy's D-Bus (godbus) takes that for none given and finds the
/// session's own at `/run/user/UID/bus`, and on it the keyring and the
/// computer's sign-in, so "Sign In to Antigravity Separately…" opened the
/// one agy already had (Ben, 2026-11-28; agy 1.5.18, run with each: the
/// empty address reached a bus there and signed in from its keyring, this
/// one "Failed to load stored token from keyring, falling back to file").
pub fn no_bus_address(dir: &Path) -> String {
    format!("unix:path={}", bus_value(&dir.join(NO_BUS)))
}

/// `path` as a value in a D-Bus address: every byte the specification
/// doesn't leave as it is, %-escaped.
fn bus_value(path: &Path) -> String {
    use std::{fmt::Write as _, os::unix::ffi::OsStrExt as _};
    let mut out = String::new();
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_/\\.*".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02x}");
        }
    }
    out
}

/// Where a separate sign-in's own programs are, in its directory: its
/// launcher, and Antigravity's opener, first on agy's PATH, so the
/// `xdg-open` agy opens its sign-in page with is Token Pool ([`opening`]).
pub(crate) const OPENER_DIR: &str = "bin";

/// The variable a separate Antigravity sign-in's opener finds the
/// person's own environment in: a JSON object of each of `PERSON` and its
/// value, null where they have none.
pub const OPENER_ENV: &str = "OLO_POOL_OPENER_ENV";

/// What a separate Antigravity sign-in has of its own that its opener
/// gives back to the page it opens, so the page is the person's: their
/// browser, as Default Apps has it (found under their XDG directories),
/// with its own profile, on their session bus. Opened with agy's, it was
/// a new browser in the sign-in's home (Olo's Chrome keeps its profile in
/// `$XDG_CONFIG_HOME/google-chrome`: an empty one, removed with the
/// directory under the browser showing it). Nothing secret: no key or
/// proxy's password goes into `OPENER_ENV` (the person's own proxy the
/// browser has from agy, as its own environment).
pub(crate) const PERSON: &[&str] = &["PATH", "HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "DBUS_SESSION_BUS_ADDRESS", "BROWSER"];

/// The file `p`'s client writes its sign-in to, in a separate sign-in's
/// directory `dir`: the folder it's in, and its name.
pub(crate) fn sign_in_file(p: Provider, dir: &Path) -> (PathBuf, &'static str) {
    match p {
        Provider::Claude => (dir.to_path_buf(), ".credentials.json"),
        Provider::Codex => (dir.to_path_buf(), "auth.json"),
        Provider::Antigravity => (dir.join(".gemini/antigravity-cli"), AGY_FILE),
    }
}

/// The command that signs `p`'s client in, keeping it in `dir`, run in
/// Terminal, where the person can follow it: Token Pool's own program as
/// the sign-in's launcher (`bin/olo-pool-sign-in DIR`, `signin::run`),
/// which reads what to run from `dir` (`prepare_sign_in`) and sets the
/// client's environment itself (`signin::environment`), nothing of it in
/// Terminal's argv (it was `/usr/bin/env`'s, the person's own
/// environment for the opener with it: Astra's review, 2026-11-28).
pub fn sign_in_command(dir: &Path) -> Vec<String> {
    vec![dir.join(OPENER_DIR).join(crate::signin::LAUNCHER).display().to_string(), dir.display().to_string()]
}

/// What `p`'s sign-in in `dir` needs there before it runs: `bin`, with its
/// launcher (`bin/olo-pool-sign-in`) and, Antigravity's, its opener
/// (`bin/xdg-open`), links to Token Pool's own program, which started by
/// those names does `signin::run`'s and [`opening`]'s; the folder its
/// client keeps the sign-in in, made, so it's watched from the start
/// (`signin::wait`); and what the launcher runs (`signin::Spec`, the pool's
/// own proxy, `proxy_port`, and certificates named in it). It all goes with
/// the directory (`discard`: the links, never what they name). agy is found
/// where the person has it before its home is changed (on the PATH, or in
/// `~/.local/bin`, which the service's PATH may lack): missing, the sign-in
/// isn't begun (Terminal would end at once). Nor is one whose person's
/// `PERSON` can't be given back (one that isn't text), as the launcher
/// would find it.
pub fn prepare_sign_in(p: Provider, dir: &Path, proxy_port: u16) -> Result<(), String> {
    let _work = crate::ownership::admit(p)?;
    let exe = std::env::current_exe().map_err(|e| format!("Couldn’t find Token Pool’s program: {e}"))?;
    prepare_sign_in_with(p, dir, proxy_port, &exe, || crate::capture::on_path("agy"), &|k| std::env::var_os(k))
}

/// [`prepare_sign_in`], with Token Pool's program at `exe`, agy found by
/// `agy` (asked for Antigravity's alone), and the person's environment as
/// `own` says it.
fn prepare_sign_in_with(p: Provider, dir: &Path, proxy_port: u16, exe: &Path, agy: impl FnOnce() -> Option<PathBuf>, own: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    // (The pool serves Claude Code and Codex: there is no Antigravity
    // sign-in to begin.)
    if !p.is_served() {
        return Err(format!("The Token Pool doesn’t serve {}.", p.client()));
    }
    let agy = match p {
        Provider::Antigravity => Some(agy().ok_or("Antigravity’s agy isn’t installed here (on your PATH or in ~/.local/bin).")?),
        Provider::Claude | Provider::Codex => None,
    };
    let spec = crate::signin::spec(p, agy.as_deref(), proxy_port, own)?;
    // (What the launcher will set, found settable now, as it will be.)
    crate::signin::environment(&spec, dir, own)?;
    make_links(dir, exe, p == Provider::Antigravity)?;
    let (folder, _) = sign_in_file(p, dir);
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder).map_err(|e| format!("Couldn’t make {}: {e}", folder.display()))?;
    let spec = serde_json::to_vec(&spec).map_err(|e| e.to_string())?;
    crate::store::write_private(&dir.join(crate::signin::SPEC), &spec).map_err(|e| format!("Couldn’t keep what the sign-in runs: {e}"))
}

/// `dir`'s `bin`, with its launcher (`bin/olo-pool-sign-in`) and, where
/// `opener`, `bin/xdg-open`: links to `exe` (to the program at its path,
/// where an upgrade replaced the one running: the new one).
fn make_links(dir: &Path, exe: &Path, opener: bool) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    let exe = exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map_or_else(|| exe.to_owned(), PathBuf::from);
    let bin = dir.join(OPENER_DIR);
    std::fs::DirBuilder::new().mode(0o700).create(&bin).map_err(|e| format!("Couldn’t make {}: {e}", bin.display()))?;
    let names: &[&str] = if opener { &[crate::signin::LAUNCHER, "xdg-open"] } else { &[crate::signin::LAUNCHER] };
    for name in names {
        let link = bin.join(name);
        std::os::unix::fs::symlink(&exe, &link).map_err(|e| format!("Couldn’t make {}: {e}", link.display()))?;
    }
    Ok(())
}

/// A separate sign-in for `p` begun: its directory, made with what it
/// needs there, and the command that signs the client in (for Terminal).
/// It makes files: a worker thread's. Nothing is left of one that can't
/// begin.
pub fn begin_separate(p: Provider) -> Result<(PathBuf, Vec<String>), String> {
    let _work = crate::ownership::admit(p)?;
    let dir = separate_dir()?;
    match prepare_sign_in(p, &dir, crate::intercept::port()) {
        Ok(()) => Ok((dir.clone(), sign_in_command(&dir))),
        Err(e) => {
            discard(&dir);
            Err(e)
        }
    }
}

/// What Token Pool started as a separate Antigravity sign-in's `xdg-open`
/// does: puts the person's own `PERSON` back (a value, or None: unset),
/// takes `OPENER_ENV` away, and opens `urls`.
#[derive(Debug, PartialEq)]
pub struct Opening {
    pub env: Vec<(String, Option<String>)>,
    pub urls: Vec<String>,
}

/// What Token Pool started as `xdg-open ARG…` (by agy, for its sign-in
/// page) is to do. Only for a sign-in of its own (`carrier`, what
/// `OPENER_ENV` holds, there and whole: of it, only `PERSON` is taken),
/// and only web pages: anything else (a file, another scheme, an option)
/// is refused, and nothing opened.
pub fn opening(carrier: Option<&str>, args: &[String]) -> Result<Opening, String> {
    let carrier = carrier.ok_or("only the page a sign-in in Token Pool asks for is opened")?;
    let unread = || format!("{OPENER_ENV} isn’t what Token Pool gave");
    let given: Map<String, Value> = serde_json::from_str(carrier).map_err(|_| unread())?;
    let mut env = Vec::new();
    for k in PERSON {
        let v = match given.get(*k) {
            // (No NUL: the environment can't hold one.)
            Some(Value::String(v)) if !v.contains('\0') => Some(v.clone()),
            Some(Value::Null) => None,
            _ => return Err(unread()),
        };
        env.push(((*k).to_owned(), v));
    }
    env.push((OPENER_ENV.to_owned(), None));
    if args.is_empty() {
        return Err("no page to open".into());
    }
    if let Some(other) = args.iter().find(|a| !is_web_page(a)) {
        return Err(format!("only a web page (http or https) is opened, not {}", shown(other)));
    }
    Ok(Opening { env, urls: args.to_vec() })
}

/// Whether `s` is a web page's address: `http://` or `https://` (in any
/// case) and a host, as the URL parser reads it; no space, control
/// character or backslash in it, and an authority written out where the
/// host goes (no slash there, which the parser skips over to find one).
fn is_web_page(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once("://") else { return false };
    let web = scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http");
    web && authority(s).is_some() && !s.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') && reqwest::Url::parse(s).is_ok_and(|u| u.host_str().is_some_and(|h| !h.is_empty()))
}

/// The authority written out in `s` right after its `http://` or
/// `https://`, its user and password left out: none where there's none
/// there (`https:///x`, or a backslash where it goes: the URL parser makes
/// one of what follows, a path's first part, Astra's review, 2026-11-28),
/// where the scheme isn't all that's before the `://` (`https:x/?u=https://y`:
/// the parser's host is `x`, a path's), or where it has a space or a
/// control character in it (`https://\t/x`: the parser drops it, and
/// makes a host of `x`; Astra's and Neon's reviews, 2026-11-28).
fn authority(s: &str) -> Option<&str> {
    let (scheme, rest) = s.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return None;
    }
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let auth = &rest[..end];
    if auth.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let host = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
    (!host.is_empty() && !rest.starts_with(['/', '\\'])).then_some(host)
}

/// What's said of `s` where it's refused or couldn't be opened: its scheme
/// and the host written out in it, never its password, path, query or
/// fragment (an OAuth request's `state` and `login_hint` stay out of
/// what's logged), nor anything the URL parser would make a host of.
pub fn shown(s: &str) -> String {
    match reqwest::Url::parse(s) {
        Ok(u) => match (u.scheme(), u.host_str(), authority(s)) {
            (scheme @ ("http" | "https"), Some(host), Some(_)) => format!("{scheme}://{host}{}", u.port().map(|p| format!(":{p}")).unwrap_or_default()),
            (scheme, ..) => format!("a {scheme}: address"),
        },
        Err(_) => "something else".into(),
    }
}

/// The separate sign-in in `dir`, if it's there yet (and whole: one being
/// written fails to parse, `Unread::NotYet`, and is read again at the next
/// look). Its files are read as a private directory's: no link followed,
/// in its folders as in its file ([`open_beneath`]).
pub fn read_separate(p: Provider, dir: &Path) -> Result<Found, Unread> {
    match p {
        Provider::Claude => read_claude_with(dir, None, Within::Private(dir)),
        Provider::Codex => read_codex_with(dir, Within::Private(dir)),
        Provider::Antigravity => read_agy_with(&dir.join(".gemini/antigravity-cli"), Within::Private(dir)),
    }
}

/// Whether `dir` is a separate sign-in's directory as Token Pool makes
/// them ([`separate_dir`]): right under their folder, named so, a folder
/// (not a link) of this user's that no one else may enter. Blocks (the
/// disk): never on the window's thread.
pub fn is_separate_dir(dir: &Path) -> bool {
    is_separate_beneath(dir, &separate_root())
}

/// The folder separate sign-ins' directories are made in
/// ([`separate_dir`]).
pub fn separate_root() -> PathBuf {
    separate_base(std::env::var_os("XDG_RUNTIME_DIR").as_deref())
}

/// [`is_separate_dir`], their folder `base`.
pub fn is_separate_beneath(dir: &Path, base: &Path) -> bool {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let named = dir.parent() == Some(base) && dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with(SEPARATE_PREFIX));
    // SAFETY: geteuid has no preconditions.
    named && std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.permissions().mode() & 0o077 == 0)
}

/// Remove a separate sign-in's directory, once read (or given up): one
/// Token Pool made ([`is_separate_dir`]) and no other, whatever it's
/// named (Astra's review, 2026-11-28, #15: a path handed over from the copy
/// before, named so, anywhere, was removed). Blocks.
pub fn discard(dir: &Path) {
    discard_beneath(dir, &separate_root());
}

/// [`discard`], their folder `base`.
pub fn discard_beneath(dir: &Path, base: &Path) {
    if is_separate_beneath(dir, base) {
        // (What its launcher runs taken away first: one starting as it goes
        // finds nothing to begin, never a directory whose `.cancelled` went
        // before what it was given; Neon's third review, 2026-11-29, #8.)
        let _ = std::fs::remove_file(dir.join(crate::signin::SPEC));
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

    fn scratch(name: &str) -> tempfile::TempDir {
        crate::test_dir::new(&format!("olo-pool-import-{name}-"))
    }

    /// agy's `StoredToken` for `email`, as it writes it.
    fn agy_token(access: &str, email: &str) -> String {
        format!(r#"{{"token":{{"access_token":"{access}","token_type":"Bearer","refresh_token":"1//0{access}","expiry":"2026-12-01T00:00:00Z"}},"auth_method":"consumer","id_token_email":"{email}"}}"#)
    }

    /// `dir` with agy's file in it, holding `token`.
    fn agy_file(dir: &Path, token: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(AGY_FILE), token).unwrap();
    }

    #[test]
    fn reads_both() {
        let dir = scratch("both");
        let c = dir.path().join("c");
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(c.join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"a","refreshToken":"r","expiresAt":1900000000000,"subscriptionType":"max"}}"#).unwrap();
        std::fs::write(c.join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"sam@example.com"}}"#).unwrap();
        let f = read_claude(&c, None).unwrap();
        assert_eq!((f.credential.expires_at, f.email.as_deref(), f.name().as_str()), (Some(1_900_000_000), Some("sam@example.com"), "sam"));
        let x = dir.path().join("x");
        std::fs::create_dir_all(&x).unwrap();
        let claims = URL_SAFE_NO_PAD.encode(r#"{"email":"lee@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"pro","chatgpt_account_id":"acc"}}"#);
        let access = format!("h.{}.s", URL_SAFE_NO_PAD.encode(r#"{"exp":1800000000}"#));
        std::fs::write(x.join("auth.json"), format!(r#"{{"tokens":{{"access_token":"{access}","refresh_token":"r","id_token":"h.{claims}.s"}}}}"#)).unwrap();
        let f = read_codex(&x).unwrap();
        assert_eq!((f.credential.expires_at, f.credential.account_id.as_deref(), f.plan.as_deref()), (Some(1_800_000_000), Some("acc"), Some("pro")));
        assert!(read_codex(&c).is_err());
        assert_eq!(read_codex(&dir.path().join("none")).unwrap_err(), NO_SIGN_IN);

        // Antigravity's file, and the separate sign-in's reader.
        let agy_home = dir.path().join("agy-home");
        agy_file(&agy_home.join(".gemini/antigravity-cli"), &agy_token("ya29.tok", "dev@example.com"));
        let fa = read_separate(Provider::Antigravity, &agy_home).unwrap();
        assert_eq!(
            (fa.provider, fa.credential.access.as_str(), fa.credential.refresh.as_deref(), fa.email.as_deref(), fa.name().as_str()),
            (Provider::Antigravity, "ya29.tok", Some("1//0ya29.tok"), Some("dev@example.com"), "dev")
        );
        assert_eq!(fa.credential.expires_at, Some(1_796_083_200));
    }

    #[test]
    fn agy_token_read_as_agy_keeps_it() {
        // Words trimmed, nothing empty kept; the account from an ID token
        // where agy kept no email.
        let id = format!("h.{}.s", URL_SAFE_NO_PAD.encode(r#"{"email":"jwt@example.com"}"#));
        let f = parse_agy_token(format!(r#"{{"token":{{"access_token":" ya29.a ","refresh_token":"","id_token":"{id}"}},"id_token_email":" "}}"#).as_bytes(), "it").unwrap();
        assert_eq!((f.credential.access.as_str(), f.credential.refresh, f.email.as_deref(), f.credential.expires_at), ("ya29.a", None, Some("jwt@example.com"), None));
        let f = parse_agy_token(format!(r#"{{"token":{{"access_token":"ya29.b"}},"id_token":"{id}"}}"#).as_bytes(), "it").unwrap();
        assert_eq!(f.email.as_deref(), Some("jwt@example.com"));
        // No email at all: named for the client.
        let f = parse_agy_token(br#"{"token":{"access_token":"ya29.c"}}"#, "it").unwrap();
        assert_eq!((f.email.as_deref(), f.name().as_str()), (None, "Antigravity"));
        // What isn't agy's JSON, and a sign-in with no OAuth token in it.
        assert_eq!(parse_agy_token(b"go-keyring-base64:e30=", "The keyring's").unwrap_err(), "The keyring's isn’t a sign-in this version understands.");
        assert_eq!(parse_agy_token(b"", "It").unwrap_err(), "It isn’t a sign-in this version understands.");
        assert_eq!(parse_agy_token(br#"{"token":{"access_token":"  "},"auth_method":"gcp"}"#, "it").unwrap_err(), "Antigravity has no OAuth access token there: sign in first.");
        assert_eq!(parse_agy_token(b"[]", "it").unwrap_err(), "Antigravity has no OAuth access token there: sign in first.");
    }

    #[test]
    fn agy_keyring_first_then_its_file() {
        let s = scratch("agy-here");
        let (with_file, without) = (s.path().join("with"), s.path().join("without"));
        agy_file(&with_file, &agy_token("ya29.file", "file@example.com"));
        std::fs::create_dir_all(&without).unwrap();
        let kept = || Keyring::Kept(agy_token("ya29.keyring", "keyring@example.com").into_bytes());
        let email = |r: Result<Found, String>| r.map(|f| f.email.unwrap_or_default());

        // The keyring's first, as agy's own: the file's is older then.
        assert_eq!(email(agy_here(kept(), &with_file)).as_deref(), Ok("keyring@example.com"));
        assert_eq!(email(agy_here(kept(), &without)).as_deref(), Ok("keyring@example.com"));
        // A file that can't be read doesn't matter while the keyring's can.
        let broken = s.path().join("broken");
        agy_file(&broken, "{\"token\":");
        assert_eq!(email(agy_here(kept(), &broken)).as_deref(), Ok("keyring@example.com"));

        // No keyring, or nothing in it: the file (a computer with no
        // session bus), else not signed in.
        assert_eq!(email(agy_here(Keyring::Absent, &with_file)).as_deref(), Ok("file@example.com"));
        assert_eq!(agy_here(Keyring::Absent, &without).unwrap_err(), AGY_SIGNED_OUT);
        assert!(agy_here(Keyring::Absent, &broken).unwrap_err().ends_with("antigravity-oauth-token isn’t a sign-in this version understands."));

        // Locked: the file if there is one, else that it's locked (never
        // "isn't signed in").
        assert_eq!(email(agy_here(Keyring::Locked, &with_file)).as_deref(), Ok("file@example.com"));
        assert_eq!(agy_here(Keyring::Locked, &without).unwrap_err(), AGY_LOCKED);
        assert_eq!(agy_here(Keyring::Locked, &broken).unwrap_err(), AGY_LOCKED);

        // Not to be asked: the file, else why.
        assert_eq!(email(agy_here(Keyring::Failed("timed out".into()), &with_file)).as_deref(), Ok("file@example.com"));
        assert_eq!(agy_here(Keyring::Failed("timed out".into()), &without).unwrap_err(), "Couldn’t ask the login keyring for Antigravity’s sign-in: timed out");

        // What it keeps unreadable (damaged, empty, no OAuth token): the
        // file, else what's wrong with it.
        for unreadable in [&b"{\"token\":{\"access"[..], b"", br#"{"token":{},"auth_method":"gcp"}"#] {
            assert_eq!(email(agy_here(Keyring::Kept(unreadable.to_vec()), &with_file)).as_deref(), Ok("file@example.com"));
        }
        assert_eq!(agy_here(Keyring::Kept(b"\x00garbled".to_vec()), &without).unwrap_err(), "What Antigravity keeps in the login keyring isn’t a sign-in this version understands.");
        assert_eq!(agy_here(Keyring::Kept(br#"{"token":{}}"#.to_vec()), &without).unwrap_err(), "Antigravity has no OAuth access token there: sign in first.");

        // Bigger than a sign-in (never taken in): the file, else that.
        assert_eq!(email(agy_here(Keyring::TooBig, &with_file)).as_deref(), Ok("file@example.com"));
        assert_eq!(agy_here(Keyring::TooBig, &without).unwrap_err(), "What Antigravity keeps in the login keyring is too big to be a sign-in.");
    }

    #[test]
    fn a_test_never_asks_the_sessions_keyring() {
        let asked = agy_keyring();
        assert!(matches!(asked.keyring, Keyring::Absent) && !asked.unlocked);
    }

    /// agy's item, as go-keyring stores it (agy 1.5.18: what it read its
    /// sign-in back from).
    #[test]
    fn agy_keyring_is_go_keyrings_item() {
        assert_eq!(AGY_KEYRING, [("service", "gemini"), ("username", "antigravity")]);
    }

    /// A keyring of a test's own: what it says, and what it was asked.
    #[derive(Default)]
    struct Fake {
        absent: bool,
        locked: bool,
        /// Its unlock prompt's answer (None: it couldn't be asked).
        opens: Option<bool>,
        /// What it keeps (None: its own prompt was dismissed).
        keeps: Option<Option<Vec<u8>>>,
        /// What it keeps is bigger than a sign-in.
        too_big: bool,
        /// Its own prompt, as it was looked in, opened it.
        opened_looking: bool,
        asked: std::cell::RefCell<Vec<&'static str>>,
    }

    impl Secrets for Fake {
        fn present(&self) -> bool {
            !self.absent
        }

        fn locked(&self) -> bool {
            self.locked
        }

        fn unlock(&self) -> Result<bool, String> {
            self.asked.borrow_mut().push("unlock");
            self.opens.ok_or_else(|| "no answer".to_owned())
        }

        fn lookup(&self, _: &[(&str, &str)]) -> (Result<Option<Vec<u8>>, Shut>, bool) {
            self.asked.borrow_mut().push("lookup");
            if self.too_big {
                return (Err(Shut::TooBig), self.opened_looking);
            }
            (self.keeps.clone().ok_or(Shut::Locked), self.opened_looking)
        }
    }

    #[test]
    fn a_locked_keyring_is_asked_to_open_once() {
        let token = agy_token("ya29.k", "k@example.com").into_bytes();
        // Olo's, locked: asked to open once, before anything else; Not
        // Now, and nothing more is asked (no second prompt).
        let f = Fake { locked: true, opens: Some(false), keeps: Some(Some(token.clone())), ..Fake::default() };
        let asked = ask_keyring_with(&f, AGY_KEYRING);
        assert!(matches!(asked.keyring, Keyring::Locked) && !asked.unlocked);
        assert_eq!(*f.asked.borrow(), ["unlock"]);
        // Opened: then asked for it, once; and said to be opened, so the
        // pool's own accounts are opened too.
        let f = Fake { locked: true, opens: Some(true), keeps: Some(Some(token.clone())), ..Fake::default() };
        let asked = ask_keyring_with(&f, AGY_KEYRING);
        assert!(matches!(asked.keyring, Keyring::Kept(b) if b == token) && asked.unlocked);
        assert_eq!(*f.asked.borrow(), ["unlock", "lookup"]);
        // Opened with no sign-in in it: still said to be opened (the
        // vault's wake isn't left to its next try).
        let f = Fake { locked: true, opens: Some(true), keeps: Some(None), ..Fake::default() };
        let asked = ask_keyring_with(&f, AGY_KEYRING);
        assert!(matches!(asked.keyring, Keyring::Absent) && asked.unlocked);
        // Couldn't be asked to open: why, and nothing else asked.
        let f = Fake { locked: true, ..Fake::default() };
        assert!(matches!(ask_keyring_with(&f, AGY_KEYRING).keyring, Keyring::Failed(e) if e == "no answer"));
        assert_eq!(*f.asked.borrow(), ["unlock"]);
        // Another keyring, its own prompt dismissed: locked.
        let f = Fake::default();
        assert!(matches!(ask_keyring_with(&f, AGY_KEYRING).keyring, Keyring::Locked));
        assert_eq!(*f.asked.borrow(), ["lookup"]);
        // Another keyring, opened by its own prompt as it was looked in,
        // no sign-in there: said to be opened all the same (Astra's
        // review, 2026-11-28, #21: the pool's accounts waited for their
        // next try).
        let f = Fake { keeps: Some(None), opened_looking: true, ..Fake::default() };
        let asked = ask_keyring_with(&f, AGY_KEYRING);
        assert!(matches!(asked.keyring, Keyring::Absent) && asked.unlocked);
        // Bigger than a sign-in: never taken in.
        let f = Fake { too_big: true, ..Fake::default() };
        assert!(matches!(ask_keyring_with(&f, AGY_KEYRING).keyring, Keyring::TooBig));
        // Nothing kept; no keyring at all (nothing asked).
        let f = Fake { keeps: Some(None), ..Fake::default() };
        assert!(matches!(ask_keyring_with(&f, AGY_KEYRING).keyring, Keyring::Absent));
        let f = Fake { absent: true, locked: true, ..Fake::default() };
        assert!(matches!(ask_keyring_with(&f, AGY_KEYRING).keyring, Keyring::Absent));
        assert!(f.asked.borrow().is_empty());
    }

    /// What the keyring said, read: too big; locked, as its own prompt
    /// dismissed says it or as the Secret Service's `IsLocked` does
    /// (Neon's review, 2026-11-28: that one was "couldn't ask"); else
    /// locked only if Olo's is.
    #[test]
    fn what_the_keyring_said_is_read() {
        let said = |too_big, failure, name| Said { too_big, failure, name, text: "what it said".to_owned() };
        let never = || panic!("asked whether Olo's keyring is locked");
        assert!(matches!(shut(said(true, Some("too big"), None), never), Shut::TooBig));
        assert!(matches!(shut(said(false, Some("the keyring stayed locked"), None), never), Shut::Locked));
        assert!(matches!(shut(said(false, None, Some("org.freedesktop.Secret.Error.IsLocked")), never), Shut::Locked));
        assert!(matches!(shut(said(false, None, Some("org.freedesktop.DBus.Error.NoReply")), || false), Shut::Failed(t) if t == "what it said"));
        assert!(matches!(shut(said(false, None, Some("org.freedesktop.DBus.Error.NoReply")), || true), Shut::Locked));
    }

    #[test]
    fn bus_values_escaped() {
        assert_eq!(bus_value(Path::new("/run/user/1000/olo-pool-signin-ab12/no-dbus")), "/run/user/1000/olo-pool-signin-ab12/no-dbus");
        assert_eq!(bus_value(Path::new("/tmp/a b,c;d=e%f/no-dbus")), "/tmp/a%20b%2cc%3bd%3de%25f/no-dbus");
        assert_eq!(no_bus_address(Path::new("/run/user/1000/olo-pool-signin-ab12")), "unix:path=/run/user/1000/olo-pool-signin-ab12/no-dbus");
    }

    #[test]
    fn a_separate_sign_in_goes_where_a_path_can_hold_it() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};
        assert_eq!(separate_base(Some(OsStr::new("/run/user/1000"))), Path::new("/run/user/1000"));
        // None, not absolute, a colon (its `bin` on a PATH), not text:
        // under /var/tmp, never /tmp.
        for elsewhere in [None, Some(OsStr::new("")), Some(OsStr::new("run/user/1000")), Some(OsStr::new("/run/user/10:00")), Some(OsStr::from_bytes(b"/run/\xff"))] {
            assert_eq!(separate_base(elsewhere), Path::new("/var/tmp"), "{elsewhere:?}");
        }
    }

    #[test]
    fn a_sign_ins_file_is_read_no_further_than_one_holds() {
        let s = scratch("bytes");
        // A pipe put there: refused at once, never waited on.
        let fifo = s.path().join("fifo");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(bytes(&fifo, Within::Anywhere).unwrap_err().ends_with("isn’t a file."));
        assert!(bytes(s.path(), Within::Anywhere).unwrap_err().ends_with("isn’t a file."));
        let big = s.path().join("big");
        std::fs::write(&big, vec![b' '; MAX_SIGN_IN as usize + 1]).unwrap();
        assert!(bytes(&big, Within::Anywhere).unwrap_err().ends_with("is too big to be a sign-in."));
        std::fs::write(&big, vec![b' '; MAX_SIGN_IN as usize]).unwrap();
        assert_eq!(bytes(&big, Within::Anywhere).unwrap().map(|b| b.len()), Some(MAX_SIGN_IN as usize));
        assert_eq!(bytes(&s.path().join("none"), Within::Anywhere).unwrap(), None);
        // A link: followed for the person's own client's files, never in a
        // sign-in's private directory.
        let link = s.path().join("link");
        std::os::unix::fs::symlink(&big, &link).unwrap();
        assert!(bytes(&link, Within::Anywhere).unwrap().is_some());
        assert!(bytes(&link, Within::Private(s.path())).unwrap_err().starts_with("Couldn’t read"));
    }

    /// A separate Claude Code sign-in's account is its own: never the one
    /// its directory's parent keeps details of (the runtime directory's,
    /// or /var/tmp's, `.claude.json`: anyone's), and its details are read
    /// as its sign-in is (a pipe put there holds nothing up). The default
    /// config directory's are in the home directory (`home_meta`).
    #[test]
    fn a_separate_claude_sign_in_is_its_own() {
        let s = scratch("claude-own");
        std::fs::write(s.path().join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"someone@example.com","organizationUuid":"theirs"}}"#).unwrap();
        let dir = s.path().join("olo-pool-signin-cl1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"a","refreshToken":"r","subscriptionType":"pro"}}"#).unwrap();
        let f = read_separate(Provider::Claude, &dir).unwrap();
        assert_eq!((f.email, f.org), (None, None), "a parent's account taken");
        // Its own details, once written, are.
        let fifo = dir.join(".claude.json");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(read_separate(Provider::Claude, &dir).unwrap().email, None, "a pipe read as details");
        std::fs::remove_file(&fifo).unwrap();
        std::fs::write(&fifo, r#"{"oauthAccount":{"emailAddress":"new@example.com"}}"#).unwrap();
        assert_eq!(read_separate(Provider::Claude, &dir).unwrap().email.as_deref(), Some("new@example.com"));
        // This computer's, in the default config directory: its home's.
        let home = s.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(home.join(".claude/.credentials.json"), r#"{"claudeAiOauth":{"accessToken":"a"}}"#).unwrap();
        std::fs::write(home.join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"me@example.com"}}"#).unwrap();
        assert_eq!(read_claude(&home.join(".claude"), Some(&home.join(".claude.json"))).unwrap().email.as_deref(), Some("me@example.com"));
        assert_eq!(read_claude(&home.join(".claude"), None).unwrap().email, None);
        // An old copy in the default config directory: the home's first,
        // as Terminal reads it; the old one only where the home's has no
        // account (Astra's review, 2026-11-28).
        std::fs::write(home.join(".claude/.claude.json"), r#"{"oauthAccount":{"emailAddress":"old@example.com"}}"#).unwrap();
        assert_eq!(read_claude(&home.join(".claude"), Some(&home.join(".claude.json"))).unwrap().email.as_deref(), Some("me@example.com"));
        std::fs::write(home.join(".claude.json"), r#"{"projects":{}}"#).unwrap();
        assert_eq!(read_claude(&home.join(".claude"), Some(&home.join(".claude.json"))).unwrap().email.as_deref(), Some("old@example.com"));
        // This computer's through a link (a dotfiles folder's), followed;
        // a separate sign-in's, never.
        let kept = s.path().join("dotfiles.json");
        std::fs::write(&kept, r#"{"oauthAccount":{"emailAddress":"linked@example.com"}}"#).unwrap();
        let config = s.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"a"}}"#).unwrap();
        std::os::unix::fs::symlink(&kept, config.join(".claude.json")).unwrap();
        assert_eq!(read_claude(&config, None).unwrap().email.as_deref(), Some("linked@example.com"));
        std::fs::remove_file(dir.join(".claude.json")).unwrap();
        std::os::unix::fs::symlink(&kept, dir.join(".claude.json")).unwrap();
        assert_eq!(read_separate(Provider::Claude, &dir).unwrap().email, None, "a link followed in a private directory");
    }

    /// What a separate sign-in's directory has, read as the wait reads
    /// it: none yet, or one being written, looked at again; one never to
    /// be read (too big, not a file, no access token) ends the wait at
    /// once with why (Astra's review, 2026-11-28: a file too big was
    /// looked at for twenty minutes, and the wait said it timed out).
    #[test]
    fn a_sign_in_never_to_be_read_ends_the_wait() {
        let s = scratch("unread");
        let dir = s.path().join("olo-pool-signin-u1");
        let agy = dir.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&agy).unwrap();
        assert_eq!(read_separate(Provider::Antigravity, &dir).unwrap_err(), Unread::NotYet(NO_SIGN_IN.to_owned()));
        std::fs::write(agy.join(AGY_FILE), "{\"token\":").unwrap();
        assert!(matches!(read_separate(Provider::Antigravity, &dir), Err(Unread::NotYet(_))));
        std::fs::write(agy.join(AGY_FILE), vec![b' '; MAX_SIGN_IN as usize + 1]).unwrap();
        assert!(matches!(read_separate(Provider::Antigravity, &dir), Err(Unread::File(e)) if e.ends_with("is too big to be a sign-in.")));
        std::fs::write(agy.join(AGY_FILE), r#"{"token":{}}"#).unwrap();
        assert!(matches!(read_separate(Provider::Antigravity, &dir), Err(Unread::Never(_))));
        std::fs::remove_file(agy.join(AGY_FILE)).unwrap();
        std::fs::create_dir(agy.join(AGY_FILE)).unwrap();
        assert!(matches!(read_separate(Provider::Antigravity, &dir), Err(Unread::File(e)) if e.ends_with("isn’t a file.")));
        // Claude Code's and Codex's, with API keys: never.
        std::fs::write(dir.join(".credentials.json"), r#"{"claudeAiOauth":{}}"#).unwrap();
        assert!(matches!(read_separate(Provider::Claude, &dir), Err(Unread::Never(_))));
        std::fs::write(dir.join("auth.json"), r#"{"tokens":{}}"#).unwrap();
        assert!(matches!(read_separate(Provider::Codex, &dir), Err(Unread::Never(_))));
    }

    /// A separate sign-in's folders are its own: one planted as a link (its
    /// `.gemini` or `antigravity-cli` to the person's own, holding their
    /// sign-in) is never read through; only the last name was refused as a
    /// link before (Astra's review, 2026-11-28, #15). A folder not made
    /// yet is waited for.
    #[test]
    fn a_separate_sign_ins_folders_are_never_links() {
        let s = scratch("beneath");
        let theirs = s.path().join("theirs/.gemini/antigravity-cli");
        std::fs::create_dir_all(&theirs).unwrap();
        std::fs::write(theirs.join(AGY_FILE), agy_token("ya29.theirs", "theirs@example.com")).unwrap();
        let dir = s.path().join("olo-pool-signin-b1");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read_separate(Provider::Antigravity, &dir).unwrap_err(), Unread::NotYet(NO_SIGN_IN.to_owned()), "a folder not made yet");
        std::os::unix::fs::symlink(s.path().join("theirs/.gemini"), dir.join(".gemini")).unwrap();
        assert!(matches!(read_separate(Provider::Antigravity, &dir), Err(Unread::File(_))), "read through a linked .gemini");
        std::fs::remove_file(dir.join(".gemini")).unwrap();
        std::fs::create_dir(dir.join(".gemini")).unwrap();
        std::os::unix::fs::symlink(&theirs, dir.join(".gemini/antigravity-cli")).unwrap();
        assert!(matches!(read_separate(Provider::Antigravity, &dir), Err(Unread::File(_))), "read through a linked antigravity-cli");
        // Its own folders and file: read.
        std::fs::remove_file(dir.join(".gemini/antigravity-cli")).unwrap();
        std::fs::create_dir(dir.join(".gemini/antigravity-cli")).unwrap();
        std::fs::write(dir.join(".gemini/antigravity-cli").join(AGY_FILE), agy_token("ya29.own", "own@example.com")).unwrap();
        assert_eq!(read_separate(Provider::Antigravity, &dir).unwrap().email.as_deref(), Some("own@example.com"));
        // The private directory itself a link: never.
        let link = s.path().join("olo-pool-signin-b2");
        std::os::unix::fs::symlink(s.path().join("theirs"), &link).unwrap();
        assert!(matches!(read_separate(Provider::Antigravity, &link), Err(Unread::File(_))));
    }

    /// A person's `PERSON`, as the session gives them (no XDG directory
    /// of their own set, as is usual).
    fn sam() -> Vec<(&'static str, Option<String>)> {
        PERSON
            .iter()
            .map(|&k| {
                let v = match k {
                    "PATH" => Some("/home/sam/.local/bin:/usr/bin"),
                    "HOME" => Some("/home/sam"),
                    "DBUS_SESSION_BUS_ADDRESS" => Some("unix:path=/run/user/1000/bus"),
                    _ => None,
                };
                (k, v.map(str::to_owned))
            })
            .collect()
    }

    /// Where agy is, as `capture::on_path` finds it for Sam.
    const SAMS_AGY: &str = "/home/sam/.local/bin/agy";

    #[test]
    fn agy_signs_in_apart() {
        let dir = Path::new("/run/user/1000/olo-pool-signin-ab12");
        let sams = sam();
        let spec = crate::signin::spec(Provider::Antigravity, Some(Path::new(SAMS_AGY)), 17892, &|k| sams.iter().find(|(n, _)| *n == k).and_then(|(_, v)| v.clone()).map(Into::into)).unwrap();
        // agy where the person has it (found before its home changed).
        assert_eq!((spec.program.as_str(), spec.args.len()), (SAMS_AGY, 0));
        assert!(spec.pools.contains(&"http://127.0.0.1:17892".to_owned()), "{:?}", spec.pools);
        // Terminal is given the launcher and the directory, nothing of the
        // environment (no proxy's password, nothing of the person's).
        assert_eq!(sign_in_command(dir), ["/run/user/1000/olo-pool-signin-ab12/bin/olo-pool-sign-in", "/run/user/1000/olo-pool-signin-ab12"]);
        // The pool's own proxy and certificate taken away; the person's own
        // (a company's) kept, for agy and the browser it opens.
        let mut own = sam();
        own.extend([
            ("HTTPS_PROXY", Some("http://127.0.0.1:17892".to_owned())),
            ("https_proxy", Some("http://127.0.0.1:17892/".to_owned())),
            ("AGY_CA_CERT", Some("/home/sam/.config/olo/pool-agy-ca.pem".to_owned())),
            ("HTTP_PROXY", Some("http://sam:secret@proxy.corp.example:3128".to_owned())),
            ("SSL_CERT_FILE", Some("/etc/pki/corp/ca.pem".to_owned())),
            ("GNOME_KEYRING_CONTROL", Some("/run/user/1000/keyring".to_owned())),
        ]);
        let lookup = |own: &[(&'static str, Option<String>)]| {
            let own = own.to_vec();
            move |k: &str| own.iter().find(|(n, _)| *n == k).and_then(|(_, v)| v.clone()).map(std::ffi::OsString::from)
        };
        let changes = crate::signin::environment(&spec, dir, &lookup(&own)).unwrap();
        let unset: Vec<&str> = changes.iter().filter(|(_, v)| v.is_none()).map(|(k, _)| k.as_str()).collect();
        assert_eq!(unset, ["GNOME_KEYRING_CONTROL", "GEMINI_API_KEY", "GOOGLE_API_KEY", "AGY_ADC_AUTH", "GOOGLE_APPLICATION_CREDENTIALS", "HTTPS_PROXY", "https_proxy", "AGY_CA_CERT"]);
        let set: Vec<String> = changes.iter().filter_map(|(k, v)| v.as_ref().map(|v| format!("{k}={v}"))).collect();
        assert_eq!(
            set,
            [
                "HOME=/run/user/1000/olo-pool-signin-ab12",
                "XDG_CONFIG_HOME=/run/user/1000/olo-pool-signin-ab12/.config",
                "XDG_DATA_HOME=/run/user/1000/olo-pool-signin-ab12/.local/share",
                "XDG_CACHE_HOME=/run/user/1000/olo-pool-signin-ab12/.cache",
                "XDG_STATE_HOME=/run/user/1000/olo-pool-signin-ab12/.local/state",
                "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/olo-pool-signin-ab12/no-dbus",
                // Its opener first, then the person's own; and as its
                // BROWSER (Terminal's would be olo-open, in agy's home).
                "PATH=/run/user/1000/olo-pool-signin-ab12/bin:/home/sam/.local/bin:/usr/bin",
                "BROWSER=/run/user/1000/olo-pool-signin-ab12/bin/xdg-open",
                r#"OLO_POOL_OPENER_ENV={"PATH":"/home/sam/.local/bin:/usr/bin","HOME":"/home/sam","XDG_CONFIG_HOME":null,"XDG_DATA_HOME":null,"XDG_CACHE_HOME":null,"XDG_STATE_HOME":null,"DBUS_SESSION_BUS_ADDRESS":"unix:path=/run/user/1000/bus","BROWSER":null}"#,
            ]
        );
        // The display's left as they are, and the person's proxy nowhere
        // in what's set (it's theirs, as it was).
        assert!(!set.iter().any(|a| a.contains("WAYLAND_DISPLAY") || a.contains("XDG_RUNTIME_DIR") || a.contains("secret")), "{set:?}");
        // With no PATH of the person's, the usual one after the opener.
        let none: Vec<_> = sam().into_iter().map(|(k, v)| (k, v.filter(|_| k != "PATH"))).collect();
        let bare = crate::signin::spec(Provider::Antigravity, Some(Path::new(SAMS_AGY)), 17892, &lookup(&none)).unwrap();
        let changes = crate::signin::environment(&bare, dir, &lookup(&none)).unwrap();
        assert!(changes.contains(&("PATH".to_owned(), Some("/run/user/1000/olo-pool-signin-ab12/bin:/usr/local/bin:/usr/bin:/bin".to_owned()))));
        // No agy, or a directory a PATH can't hold: not begun.
        assert_eq!(crate::signin::spec(Provider::Antigravity, None, 17892, &|_| None).unwrap_err(), "Antigravity’s agy isn’t installed here.");
        assert!(crate::signin::environment(&spec, Path::new("/run/a:b/olo-pool-signin-x"), &lookup(&sam())).unwrap_err().ends_with("can’t go on a PATH."));
    }

    #[test]
    fn claude_and_codex_sign_in_as_they_did() {
        // Told where to keep it, nothing else: their pages open as the
        // person's (their home, their bus), with no opener of Token Pool's.
        let dir = Path::new("/run/user/1000/olo-pool-signin-cd34");
        let none = |_: &str| None;
        let claude = crate::signin::spec(Provider::Claude, None, 17892, &|_| panic!("asked for the person")).unwrap();
        assert_eq!((claude.program.as_str(), claude.args.as_slice()), ("claude", &["auth".to_owned(), "login".to_owned()][..]));
        assert_eq!(crate::signin::environment(&claude, dir, &none).unwrap(), [("CLAUDE_CONFIG_DIR".to_owned(), Some("/run/user/1000/olo-pool-signin-cd34".to_owned()))]);
        let codex = crate::signin::spec(Provider::Codex, None, 17892, &|_| panic!("asked for the person")).unwrap();
        assert_eq!((codex.program.as_str(), codex.args.join(" ")), ("codex", "-c cli_auth_credentials_store=\"file\" login".to_owned()));
        assert_eq!(crate::signin::environment(&codex, dir, &none).unwrap(), [("CODEX_HOME".to_owned(), Some("/run/user/1000/olo-pool-signin-cd34".to_owned()))]);
        // Prepared: the launcher and what it runs, no opener.
        let s = scratch("prepare");
        let exe = s.path().join("olo-pool");
        std::fs::write(&exe, "").unwrap();
        // Neither asks for what only agy's opener gives back: a `BROWSER`
        // that isn't text stops Antigravity's alone (Astra's review,
        // 2026-11-28: Claude Code's and Codex's had stopped on it too).
        let refused = |k: &str| (k == "BROWSER").then(|| std::os::unix::ffi::OsStringExt::from_vec(b"\xff".to_vec()));
        let never = || -> Option<PathBuf> { panic!("agy looked for") };
        for (p, name) in [(Provider::Claude, "cl"), (Provider::Codex, "cx")] {
            let d = s.path().join(format!("olo-pool-signin-{name}"));
            std::fs::create_dir(&d).unwrap();
            prepare_sign_in_with(p, &d, 17892, &exe, never, &refused).unwrap();
            assert_eq!(std::fs::read_link(d.join("bin/olo-pool-sign-in")).unwrap(), exe);
            assert!(!d.join("bin/xdg-open").exists(), "an opener made for {p:?}");
            assert!(d.join("launch.json").exists());
        }
        // (Antigravity's sign-in isn't begun at all: the pool doesn't serve
        // it.)
        let d = s.path().join("olo-pool-signin-ag");
        std::fs::create_dir(&d).unwrap();
        assert_eq!(prepare_sign_in_with(Provider::Antigravity, &d, 17892, &exe, || Some(PathBuf::from(SAMS_AGY)), &none).unwrap_err(), "The Token Pool doesn’t serve Antigravity.");
    }

    #[test]
    fn the_opener_is_a_link_that_goes_with_the_sign_in() {
        let s = scratch("opener");
        let exe = s.path().join("olo-pool");
        std::fs::write(&exe, "").unwrap();
        let dir = s.path().join("olo-pool-signin-ef56");
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(&dir).unwrap();
        make_links(&dir, &exe, true).unwrap();
        assert_eq!(std::fs::read_link(dir.join("bin/xdg-open")).unwrap(), exe);
        assert_eq!(std::fs::read_link(dir.join("bin/olo-pool-sign-in")).unwrap(), exe);
        // The program that was replaced while it ran: the one there now.
        let again = s.path().join("olo-pool-signin-ab78");
        std::fs::create_dir(&again).unwrap();
        make_links(&again, Path::new(&format!("{} (deleted)", exe.display())), true).unwrap();
        assert_eq!(std::fs::read_link(again.join("bin/xdg-open")).unwrap(), exe);
        // Removed with the directory, the program it names left alone.
        assert!(make_links(&dir, &exe, true).is_err(), "made twice");
        // (Only one of Token Pool's own, where it makes them: never one
        // named so elsewhere, Astra's review, #15.)
        discard(&dir);
        assert!(dir.exists(), "a folder named as a sign-in's, elsewhere, removed");
        let elsewhere = s.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        discard_beneath(&dir, &elsewhere);
        assert!(dir.exists(), "removed beneath a folder it isn't in");
        discard_beneath(&dir, s.path());
        assert!(!dir.exists() && exe.exists());
        // Token Pool's own program, from its process.
        let mine = s.path().join("olo-pool-signin-mine");
        std::fs::create_dir(&mine).unwrap();
        make_links(&mine, &std::env::current_exe().unwrap(), true).unwrap();
        assert_eq!(std::fs::read_link(mine.join("bin/xdg-open")).unwrap(), std::env::current_exe().unwrap());
    }

    #[test]
    fn the_opener_gives_the_person_back_and_opens_only_web_pages() {
        let dir = Path::new("/run/user/1000/olo-pool-signin-ab12");
        let sams = sam();
        let lookup = |k: &str| sams.iter().find(|(n, _)| *n == k).and_then(|(_, v)| v.clone()).map(Into::into);
        let spec = crate::signin::spec(Provider::Antigravity, Some(Path::new(SAMS_AGY)), 17892, &lookup).unwrap();
        let changes = crate::signin::environment(&spec, dir, &lookup).unwrap();
        let carrier = changes.iter().find(|(k, _)| k == OPENER_ENV).and_then(|(_, v)| v.as_deref()).unwrap();
        let url = "https://accounts.google.com/o/oauth2/auth?access_type=offline&client_id=x&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback";
        let o = opening(Some(carrier), &[url.to_owned()]).unwrap();
        let want: Vec<(String, Option<String>)> = sam().into_iter().map(|(k, v)| (k.to_owned(), v)).chain([(OPENER_ENV.to_owned(), None)]).collect();
        assert_eq!(o, Opening { env: want, urls: vec![url.to_owned()] });
        for page in ["http://localhost:8080/oauth-callback?code=x", "HTTPS://accounts.google.com/"] {
            assert!(opening(Some(carrier), &[page.to_owned()]).is_ok(), "{page}");
        }
        // Nothing but a web page.
        for other in [
            "file:///etc/passwd",
            "file://localhost/etc/passwd",
            "javascript:alert(1)",
            "mailto:sam@example.com",
            "ftp://example.com/",
            "https:///etc/passwd",
            "https://",
            // (No host, as the URL parser reads them.)
            "https://?q=x",
            "http://#x",
            "https://:443/",
            "--new-window",
            "/etc/passwd",
            "https://a b",
            "https://x\ny",
            "",
        ] {
            let e = opening(Some(carrier), &[url.to_owned(), other.to_owned()]).unwrap_err();
            assert!(e.starts_with("only a web page (http or https) is opened"), "{other}: {e}");
        }
        assert_eq!(opening(Some(carrier), &[]).unwrap_err(), "no page to open");
        // What's said of one: its scheme and host, never more (a path, a
        // password, an OAuth request's state).
        assert_eq!(opening(Some(carrier), &["file:///home/sam/notes".to_owned()]).unwrap_err(), "only a web page (http or https) is opened, not a file: address");
        assert_eq!(shown("https://sam:pw@accounts.google.com:8443/o/oauth2/auth?state=s3cret&login_hint=sam%40example.com#f"), "https://accounts.google.com:8443");
        assert_eq!(shown(url), "https://accounts.google.com");
        assert_eq!(shown("--new-window"), "something else");
        // A host only where one is written out: never what the parser
        // makes of a path (three slashes), nor of a backslash where the
        // authority goes; neither is opened (Astra's review, 2026-11-28).
        // Nor where the scheme isn't all that's before the `://` (one in
        // the query: the parser's host is the path's first part), nor
        // with a space or a control character where the host goes (the
        // parser drops it, and makes a host of what follows; Astra's and
        // Neon's reviews, 2026-11-28).
        for odd in [
            "https:///s3cret.example/o?state=s3cret",
            "https://\\s3cret.example/o?state=s3cret",
            "https:\\\\s3cret.example/o",
            "https://accounts.google.com\\@s3cret.example/",
            "https:s3cret.example/o?next=https://x",
            "https:/s3cret.example/o?next=https://x",
            "HTTPS:s3cret.example/o#https://x",
            "https://\t/s3cret.example/o",
            "https://\n/s3cret.example/o",
            "https://\r/s3cret.example/o",
            "https://\u{b}/s3cret.example/o",
            "https:// /s3cret.example/o",
        ] {
            assert!(!shown(odd).contains("s3cret"), "{odd:?}: {}", shown(odd));
            assert!(opening(Some(carrier), &[odd.to_owned()]).is_err(), "{odd:?} opened");
        }
        assert_eq!(shown("https:///s3cret.example/o?state=s3cret"), "a https: address");
        // Only for a sign-in of Token Pool's, and only what it gives taken.
        assert_eq!(opening(None, &[url.to_owned()]).unwrap_err(), "only the page a sign-in in Token Pool asks for is opened");
        let all = |path: &str| {
            format!(r#"{{"PATH":{path},"HOME":null,"XDG_CONFIG_HOME":null,"XDG_DATA_HOME":null,"XDG_CACHE_HOME":null,"XDG_STATE_HOME":null,"DBUS_SESSION_BUS_ADDRESS":null,"BROWSER":null}}"#)
        };
        assert!(opening(Some(&all(r#""/usr/bin""#)), &[url.to_owned()]).is_ok());
        // (A NUL, which the environment can't hold: refused, not a panic.)
        for wrong in ["", "{", "[]", r#"{"PATH":"/usr/bin"}"#, &all("1"), &all(r#""/usr/bin\u0000x""#)] {
            assert_eq!(opening(Some(wrong), &[url.to_owned()]).unwrap_err(), "OLO_POOL_OPENER_ENV isn’t what Token Pool gave", "{wrong}");
        }
        let more = carrier.replacen('{', r#"{"LD_PRELOAD":"/tmp/x.so","#, 1);
        let o = opening(Some(&more), &[url.to_owned()]).unwrap();
        assert!(o.env.iter().all(|(k, _)| PERSON.contains(&k.as_str()) || k == OPENER_ENV), "{:?}", o.env);
    }

    /// Antigravity's sign-in read from a real keyring through the
    /// session's way of asking ([`Session`]: Olo's own Secret Service on a
    /// bus of the test's own): kept there, it's what's read, before the
    /// file; gone, the file's. Kept under attributes of this run's own,
    /// never agy's (`AGY_KEYRING`, pinned by
    /// `agy_keyring_is_go_keyrings_item`), and taken away however the test
    /// ends: no one's sign-in can be replaced or deleted by it. The bus is
    /// named twice, so it's never the session's by mistake. Run with
    /// olo-bus and olo-secrets (`OLO_SECRETS_SERVE=1`, a key file) on a
    /// bus under /var/tmp/olo-…, with a runtime directory of the test's own
    /// there too (never the session's, whose `olo-secrets.json` says
    /// whether its keyring is locked: Neon's review, 2026-11-28):
    ///
    ///   XDG_RUNTIME_DIR=/var/tmp/olo-…/run OLO_POOL_TEST_KEYRING=unix:path=/var/tmp/olo-…/bus \
    ///     DBUS_SESSION_BUS_ADDRESS=unix:path=/var/tmp/olo-…/bus cargo test -p olo-token-pool --lib import -- --ignored
    #[cfg(feature = "desktop")]
    #[test]
    #[ignore]
    fn agy_from_a_keyring_of_its_own() {
        let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
        assert!(bus.starts_with("unix:path=/var/tmp/olo-") && std::env::var("OLO_POOL_TEST_KEYRING").as_deref() == Ok(bus.as_str()), "not a test's own bus: {bus}");
        let run = format!("{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
        let attrs = [("service", "olo-pool-test-agy"), ("username", run.as_str())];
        /// Taken away however the test ends.
        struct Gone<'a>(&'a [(&'a str, &'a str)]);
        impl Drop for Gone<'_> {
            fn drop(&mut self) {
                let _ = olo_system::secrets::delete(self.0);
            }
        }
        let _gone = Gone(&attrs);
        let s = scratch("agy-keyring");
        agy_file(s.path(), &agy_token("ya29.file", "file@example.com"));
        olo_system::secrets::store("Olo test", &attrs, agy_token("ya29.keyring", "keyring@example.com").as_bytes()).unwrap();
        let found = agy_here(ask_keyring(&attrs).keyring, s.path()).unwrap();
        assert_eq!((found.credential.access.as_str(), found.email.as_deref()), ("ya29.keyring", Some("keyring@example.com")));
        assert_eq!(olo_system::secrets::delete(&attrs).unwrap(), 1);
        assert!(matches!(ask_keyring(&attrs).keyring, Keyring::Absent));
        assert_eq!(agy_here(ask_keyring(&attrs).keyring, s.path()).unwrap().email.as_deref(), Some("file@example.com"));
    }
}
