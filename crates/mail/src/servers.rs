//! Accounts on any IMAP server (Preferences ▸ Integrations ▸ IMAP):
//! each with the servers it reads and sends through, kept in a list of
//! its own beside `mail.json` (`mail-imap.json`, nothing secret in it).
//! Each saved version of an account has its password in the login
//! keyring under a name of its own ([`ImapAccount::secret`]), so a
//! password and the servers it goes to are always read from one version:
//! a reader holding the last version never gets the next one's password.
//! Gmail's and Fastmail's servers are known, and come from [`Provider`]'s
//! constants.
//!
//! IMAP is spoken over TLS from the first byte only (port 993): Olo has
//! no IMAP STARTTLS. Sending takes TLS on 465, or STARTTLS on 587 where a
//! provider offers nothing else (Microsoft 365, Outlook.com, iCloud); a
//! server that doesn't offer STARTTLS there is left before any password
//! is sent (`smtp`). Plain text is spoken only where the person chose it
//! for a server ([`Security::Plain`], "None, on this computer only"), and
//! only to loopback: a server on this computer (Proton Bridge), so
//! nothing sent to it leaves the computer. It's never found by
//! discovery and never assumed from a server's name.

use std::{
    io,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};

use serde::{Deserialize, Serialize};

use crate::{Account, Provider};

/// The IMAP port, implicit TLS (RFC 8314).
pub const IMAPS: u16 = 993;
/// The submission ports: implicit TLS, then STARTTLS.
pub const SUBMISSIONS: u16 = 465;
pub const SUBMISSION: u16 = 587;

/// An IMAP server: TLS from the first byte, or plain text where the
/// person chose it for one on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    /// [`Security::Tls`], or [`Security::Plain`] on loopback; IMAP has
    /// no STARTTLS in Olo.
    #[serde(default)]
    pub security: Security,
    /// The SHA-256 of a certificate the person trusted for this server,
    /// one the system's certificates didn't vouch for (lower-case hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<String>,
}

/// How an SMTP connection is made safe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    /// TLS from the first byte (port 465).
    #[default]
    Tls,
    /// Plain until the server agrees to STARTTLS, which is required
    /// (port 587).
    StartTls,
    /// Plain text, chosen by the person for a server on this computer
    /// (Proton Bridge): refused for any other host.
    Plain,
}

impl Security {
    /// The port that goes with it.
    pub fn port(self) -> u16 {
        match self {
            Security::Tls => SUBMISSIONS,
            Security::StartTls | Security::Plain => SUBMISSION,
        }
    }
}

/// A submission server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmtpEndpoint {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub security: Security,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<String>,
}

/// What becomes of a copy of what's sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SentCopy {
    /// Mail puts a copy in Sent (Fastmail's servers don't).
    Append,
    /// The server files what it sends itself (Gmail, Office 365, Yahoo):
    /// a copy appended would be there twice.
    ServerKeeps,
    /// Not known: Mail looks in Sent for the message a little after it
    /// was sent, and appends a copy only where the server didn't file one.
    #[default]
    Detect,
}

/// The servers an account reads and sends through, and its user names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Servers {
    pub imap: Endpoint,
    pub smtp: SmtpEndpoint,
    /// The name IMAP signs in with: often the address, not always.
    pub username: String,
    /// SMTP's, where it isn't IMAP's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smtp_username: Option<String>,
    #[serde(default)]
    pub sent_copy: SentCopy,
}

impl Servers {
    /// The name SMTP signs in with.
    pub fn smtp_user(&self) -> &str {
        self.smtp_username.as_deref().filter(|u| !u.is_empty()).unwrap_or(&self.username)
    }
}

/// An account on an IMAP server of its own, as the list keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImapAccount {
    /// What the person calls it ("mailbox.org", "Work").
    pub name: String,
    pub address: String,
    pub servers: Servers,
    /// The keyring's name for this version's password (None: none kept).
    /// A new one for each password typed ([`save_imap_account`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// Which save this is: new at each one ([`save_imap_account`]), so an
    /// edit begun from an older one, or from an account removed and made
    /// again since, is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

impl ImapAccount {
    /// The account as the rest of Mail knows it.
    pub fn account(&self) -> Account {
        Account { provider: Provider::Imap, address: self.address.clone() }
    }
}

/// Where the IMAP accounts are listed: beside `mail.json` (a test's own
/// list, `OLO_MAIL_ACCOUNTS`, has its own beside it).
pub fn path() -> PathBuf {
    let accounts = crate::accounts_path();
    accounts.with_file_name("mail-imap.json")
}

/// The IMAP accounts, in the order they were added: none where the list
/// isn't there yet; Err where it can't be read or isn't a list, so
/// nothing is saved over it.
pub fn read_imap_accounts() -> io::Result<Vec<ImapAccount>> {
    match std::fs::read(path()) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", path().display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The IMAP accounts to show and to read mail of: none where the list
/// can't be read (said in the log). What changes the list reads it with
/// [`read_imap_accounts`], so a list it can't read is never saved over.
pub fn imap_accounts() -> Vec<ImapAccount> {
    read_imap_accounts().unwrap_or_else(|e| {
        tracing::warn!("mail: the IMAP accounts can’t be read ({e})");
        Vec::new()
    })
}

/// Why the list wasn't saved, or isn't known to be on disk.
#[derive(Debug)]
pub enum Unwritten {
    /// Nothing changed: the list is as it was.
    Not(io::Error),
    /// The new list is in place, and read from now on, but its folder
    /// couldn't be synced: after a crash the old one may come back.
    Unsure(io::Error),
}

impl std::fmt::Display for Unwritten {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unwritten::Not(e) => write!(f, "{e}"),
            Unwritten::Unsure(e) => write!(f, "it was saved, but couldn’t be made sure on disk ({e})"),
        }
    }
}

impl From<Unwritten> for io::Error {
    fn from(u: Unwritten) -> io::Error {
        match u {
            Unwritten::Not(e) | Unwritten::Unsure(e) => e,
        }
    }
}

/// The IMAP accounts are these: written whole to a new file of its own
/// beside the list (made by this call alone, never one already there),
/// flushed to disk, then put in its place in one step, and that step
/// synced. A failure before the rename leaves the list as it was
/// ([`Unwritten::Not`]); one after it, the new list in place
/// ([`Unwritten::Unsure`]).
pub fn save_imap_accounts(accounts: &[ImapAccount]) -> Result<(), Unwritten> {
    let path = path();
    let dir = path.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    let before = || -> io::Result<tempfile::NamedTempFile> {
        std::fs::create_dir_all(&dir)?;
        let bytes = serde_json::to_vec_pretty(accounts).map_err(io::Error::other)?;
        let mut tmp = tempfile::Builder::new().prefix(".mail-imap.").suffix(".json").tempfile_in(&dir)?;
        io::Write::write_all(&mut tmp, &bytes)?;
        tmp.as_file().sync_all()?;
        Ok(tmp)
    };
    let tmp = before().map_err(Unwritten::Not)?;
    tmp.persist(&path).map_err(|e| Unwritten::Not(e.error))?;
    // (The rename itself on disk too, before anything that relies on the
    // new list, a password let go of, is done.)
    std::fs::File::open(&dir).and_then(|d| d.sync_all()).map_err(Unwritten::Unsure)
}

/// Why an account wasn't saved or removed.
#[derive(Debug)]
pub enum Saving {
    /// Another account of the list has that address.
    Taken(String),
    /// The account was saved again, or removed, since the edit began:
    /// nothing written.
    Stale,
    /// No password typed, and the servers, user names or trust differ
    /// from those the saved password was kept for: nothing written.
    Again,
    /// The list or the keyring couldn't be read or written, nothing
    /// changed: what was done, and what couldn't be undone, said.
    Failed(String),
    /// The account is off the list, but its password couldn't be taken
    /// out of the keyring.
    Leftover(String),
    /// The change is made (the new list in place and read), but couldn't
    /// be made sure on disk: every password either list names is kept.
    Unsure(String),
}

impl std::fmt::Display for Saving {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Saving::Taken(address) => write!(f, "{address} is set up already"),
            Saving::Stale => f.write_str("the account was changed or removed elsewhere"),
            Saving::Again => f.write_str("the servers changed, and no password was typed"),
            Saving::Failed(why) | Saving::Leftover(why) | Saving::Unsure(why) => f.write_str(why),
        }
    }
}

/// The saved account an edit began from: its id, and the save it read
/// ([`ImapAccount::revision`]).
#[derive(Debug, Clone, Copy)]
pub struct Edited<'a> {
    pub id: &'a str,
    pub revision: Option<&'a str>,
}

impl Servers {
    /// Whether a password kept for `self` may go to `other`: the same
    /// hosts, ports, security, certificates trusted and user names.
    pub fn same_sign_in(&self, other: &Servers) -> bool {
        let (a, b) = (self, other);
        a.imap.host.eq_ignore_ascii_case(&b.imap.host)
            && (a.imap.port, a.imap.security, &a.imap.pinned) == (b.imap.port, b.imap.security, &b.imap.pinned)
            && a.smtp.host.eq_ignore_ascii_case(&b.smtp.host)
            && (a.smtp.port, a.smtp.security, &a.smtp.pinned) == (b.smtp.port, b.smtp.security, &b.smtp.pinned)
            && a.username == b.username
            && a.smtp_user() == b.smtp_user()
    }
}

/// One change of the list at a time: this process's threads, and any
/// other process (Preferences' windows), by a lock on a file beside it.
fn changing<T>(change: impl FnOnce() -> Result<T, Saving>) -> Result<T, Saving> {
    static HERE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _here = HERE.lock().unwrap_or_else(|e| e.into_inner());
    let lock_path = path().with_extension("json.lock");
    if let Some(dir) = lock_path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Saving::Failed(e.to_string()))?;
    }
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path).map_err(|e| Saving::Failed(e.to_string()))?;
    file.lock().map_err(|e| Saving::Failed(e.to_string()))?;
    let out = change();
    let _ = file.unlock();
    out
}

/// 64 random bits, as hex: a new password name's or a save's.
fn token() -> Result<String, Saving> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| Saving::Failed(e.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// A new name in the keyring for a version of `id`'s password: the id
/// and 64 random bits, never one used before.
fn new_secret(id: &str) -> Result<String, Saving> {
    Ok(format!("{id}#{}", token()?))
}

/// `account` saved: added (`was` None), or in place of the saved
/// account the edit began from (`was`), only while that is still the
/// save it read ([`Saving::Stale`] otherwise: saved again, or removed and
/// made again, since). With `password`, a password typed: kept under a
/// new name first, then the list written and synced in one step with the
/// account naming it, and only then the last version's password let go
/// of; the list not written, the new password is let go of again and the
/// old one stays. Without, the account keeps the saved password only
/// where its servers, user names and trust are the saved ones
/// ([`Saving::Again`] otherwise). Refused, nothing written, where another
/// account of the list has the address. Blocking.
pub fn save_imap_account(was: Option<Edited>, mut account: ImapAccount, password: Option<&str>) -> Result<(), Saving> {
    changing(|| {
        let mut all = read_imap_accounts().map_err(|e| Saving::Failed(e.to_string()))?;
        let id = account.account().id();
        if all.iter().any(|a| a.account().is(&id)) && was.is_none_or(|w| !w.id.eq_ignore_ascii_case(&id)) {
            return Err(Saving::Taken(account.address.clone()));
        }
        let at = was.map(|w| all.iter().position(|a| a.account().is(w.id)));
        let old = match (was, at) {
            (None, _) => None,
            (Some(w), Some(Some(i))) if all[i].revision.as_deref() == w.revision => Some(all[i].clone()),
            _ => return Err(Saving::Stale),
        };
        if password.is_none() && old.as_ref().is_some_and(|o| o.secret.is_some() && !o.servers.same_sign_in(&account.servers)) {
            return Err(Saving::Again);
        }
        // (Drawn before anything is put in the keyring: a draw that fails
        // leaves nothing behind.)
        let revision = token()?;
        let staged = match password {
            Some(p) => {
                let key = new_secret(&id)?;
                crate::keep_password(&key, p).map_err(Saving::Failed)?;
                Some(key)
            }
            None => None,
        };
        account.secret = staged.clone().or_else(|| old.as_ref().and_then(|o| o.secret.clone()));
        account.revision = Some(revision);
        match at.flatten() {
            Some(i) => all[i] = account,
            None => all.push(account),
        }
        if let Err(e) = save_imap_accounts(&all) {
            // (In place, read from now on, but maybe not on disk: the new
            // password is named by it, the old one by the list a crash
            // may bring back. Both kept.)
            if let Unwritten::Unsure(e) = e {
                return Err(Saving::Unsure(format!("the account was saved, but couldn’t be made sure on disk ({e})")));
            }
            let mut why = format!("the list of accounts couldn’t be saved ({e})");
            if let Some(key) = &staged
                && let Err(f) = crate::forget_secret(key)
            {
                why.push_str(&format!("; the new password couldn’t be taken out of the keyring again ({f})"));
            }
            return Err(Saving::Failed(why));
        }
        // (The list names the new password now, on disk: the last one let
        // go of. Where that fails, the account is saved all the same, and
        // the old password stays unused under its own name: said in the
        // log.)
        if staged.is_some()
            && let Some(key) = old.and_then(|o| o.secret)
            && let Err(e) = crate::forget_secret(&key)
        {
            tracing::warn!("mail: the account’s last password couldn’t be taken out of the keyring ({e})");
        }
        Ok(())
    })
}

/// `account` added, or put in place of the one of its id as saved now,
/// with no password of its own (a test's, whose sign-in is its
/// stand-in's).
pub fn keep_imap_account(account: ImapAccount) -> io::Result<()> {
    let id = account.account().id();
    let now = read_imap_accounts()?.into_iter().find(|a| a.account().is(&id));
    let was = now.as_ref().map(|a| Edited { id: &id, revision: a.revision.as_deref() });
    save_imap_account(was, account, None).map_err(|e| io::Error::other(e.to_string()))
}

/// The account `was` off the list, only while it is the save the person
/// saw ([`Saving::Stale`] otherwise), then its password out of the
/// keyring. [`Saving::Failed`], and the account still listed, where the
/// list couldn't be written; [`Saving::Leftover`] where the list was
/// written but the password couldn't be taken out. Blocking.
pub fn remove_imap_account(was: Edited) -> Result<(), Saving> {
    changing(|| {
        let mut all = read_imap_accounts().map_err(|e| Saving::Failed(e.to_string()))?;
        let Some(i) = all.iter().position(|a| a.account().is(was.id) && a.revision.as_deref() == was.revision) else { return Err(Saving::Stale) };
        let gone = all.remove(i);
        match save_imap_accounts(&all) {
            Ok(()) => {}
            // (Off the list, but the list naming it may come back after a
            // crash: its password kept.)
            Err(Unwritten::Unsure(e)) => return Err(Saving::Unsure(format!("the account was removed, but couldn’t be made sure on disk ({e})"))),
            Err(Unwritten::Not(e)) => return Err(Saving::Failed(format!("the list of accounts couldn’t be saved ({e})"))),
        }
        if let Some(key) = gone.secret {
            crate::forget_secret(&key).map_err(|e| Saving::Leftover(format!("its password couldn’t be taken out of the keyring ({e})")))?;
        }
        Ok(())
    })
}

/// The listed account `account` is, as saved now.
pub fn imap_account_of(account: &Account) -> Option<ImapAccount> {
    imap_accounts().into_iter().find(|a| a.account() == *account || a.account().is(&account.id()))
}

/// The servers `account` is reached through with `auth`: those of the
/// saved version whose password `auth` is (Err where the account has
/// been saved again since, so a version's password never goes to
/// another version's servers), else [`servers_of`]'s.
pub fn servers_for(account: &Account, auth: &crate::Auth) -> Result<Servers, String> {
    version_for(account, auth).map(|(servers, _)| servers)
}

/// [`servers_for`]'s servers, with the [`reach`] of the saved version
/// they are.
pub fn version_for(account: &Account, auth: &crate::Auth) -> Result<(Servers, Option<String>), String> {
    let gone = || format!("{} isn’t set up any more", account.address);
    if account.provider != Provider::Imap {
        return servers_of(account).map(|s| (s, None)).ok_or_else(gone);
    }
    let kept = imap_account_of(account).ok_or_else(gone)?;
    if let crate::Auth::Saved(key, _) = auth
        && kept.secret.as_deref() != Some(key.as_str())
    {
        return Err(format!("{}’s settings changed while Mail was connecting: it tries again", account.address));
    }
    let reach = reach_of(&kept);
    Ok((kept.servers, Some(reach)))
}

/// What an IMAP account's mail kept on this computer belongs to: the
/// saved version of the account (its revision), with its incoming
/// server, port, security and user name. Kept mail of another reach (the
/// account saved again, moved to another server, or removed and made
/// again) is let go of rather than read as this one's. None for Gmail
/// and Fastmail, whose servers don't change; None for an IMAP account
/// too where its record can't be read, which every check of it refuses.
pub fn reach(account: &Account) -> Option<String> {
    match account.provider {
        Provider::Imap => imap_account_of(account).map(|kept| reach_of(&kept)),
        _ => None,
    }
}

/// What a saved IMAP account reaches ([`reach`]).
fn reach_of(kept: &ImapAccount) -> String {
    let s = &kept.servers;
    format!("{}:{}:{:?}:{}:{}", s.imap.host.to_ascii_lowercase(), s.imap.port, s.imap.security, s.username, kept.revision.as_deref().unwrap_or(""))
}

/// The opaque part of a saved IMAP reach that may go in a notification.
/// Older records without a save token cannot support Show.
pub fn revision_of(reach: &str) -> Option<&str> {
    let (_, token) = reach.rsplit_once(':')?;
    (token.len() == 16 && token.bytes().all(|b| b.is_ascii_hexdigit())).then_some(token)
}

/// Whether mail from this account can still be announced. Reads the
/// saved accounts on disk for IMAP, including after a delayed snooze.
pub fn still_reaches(id: &str, reach: Option<&str>) -> bool {
    if !id.starts_with("imap:") {
        return reach.is_none();
    }
    let Some(reach) = reach else { return false };
    imap_accounts().iter().find(|a| a.account().is(id)).is_some_and(|a| reach_of(a) == reach)
}

/// The servers `account` reads and sends through: Gmail's and Fastmail's
/// known ones, an IMAP account's from its list (None: it isn't listed).
pub fn servers_of(account: &Account) -> Option<Servers> {
    match account.provider {
        Provider::Imap => imap_account_of(account).map(|a| a.servers),
        p => Some(Servers {
            imap: Endpoint { host: p.host().to_owned(), port: IMAPS, security: Security::Tls, pinned: None },
            smtp: SmtpEndpoint { host: p.smtp_host().to_owned(), port: SUBMISSIONS, security: Security::Tls, pinned: None },
            username: account.address.clone(),
            smtp_username: None,
            sent_copy: if p == Provider::Gmail { SentCopy::ServerKeeps } else { SentCopy::Append },
        }),
    }
}

/// What a person calls `account`: an IMAP account's name, else its
/// provider's.
pub fn name_of(account: &Account) -> String {
    match account.provider {
        Provider::Imap => imap_accounts().into_iter().find(|a| a.account() == *account).map(|a| a.name).unwrap_or_else(|| account.provider.name().to_owned()),
        p => p.name().to_owned(),
    }
}

/// Which of an account's two servers refused it, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    Imap(crate::Failed),
    Smtp(crate::Failed),
}

impl Refused {
    /// What kind of trouble it was, and its words.
    pub fn failed(&self) -> &crate::Failed {
        match self {
            Refused::Imap(f) | Refused::Smtp(f) => f,
        }
    }

    /// Its words, in English.
    pub fn why(&self) -> &str {
        &self.failed().why
    }

    /// The certificate it was refused for, where it was one the system
    /// doesn't vouch for: the one this attempt met, at the server and
    /// port it met it.
    pub fn untrusted(&self) -> Option<&crate::cert::Untrusted> {
        self.failed().untrusted.as_deref()
    }
}

/// Whether `address` signs in to both of `servers` with `password`:
/// IMAP signed in to and its mailboxes listed (how many there are), then
/// SMTP signed in to, nothing sent. `stop` set, no step after the one
/// under way is begun (Err: [`Trouble::Stopped`]). Blocking.
pub fn try_servers(servers: &Servers, password: &str, stop: &AtomicBool) -> Result<usize, Refused> {
    let stopped = |host: &str| crate::Failed::new(crate::Trouble::Stopped, host, "stopped");
    // (A failure that doesn't name its server is the one tried.)
    let at = |host: &str| {
        let host = host.to_owned();
        move |f: crate::Failed| if f.host.is_empty() { crate::Failed { host: host.clone(), ..f } } else { f }
    };
    let (imap, smtp) = (at(&servers.imap.host), at(&servers.smtp.host));
    let auth = crate::Auth::Password(password.to_owned());
    if stop.load(Ordering::SeqCst) {
        return Err(Refused::Imap(stopped(&servers.imap.host)));
    }
    let mut s = crate::Session::signed_in(&crate::Server::Remote(servers.imap.clone()), &servers.username, auth.clone(), &servers.imap.host).map_err(|e| Refused::Imap(imap(e)))?;
    if stop.load(Ordering::SeqCst) {
        s.close();
        return Err(Refused::Imap(stopped(&servers.imap.host)));
    }
    let boxes = s.list_all().map_err(|e| Refused::Imap(imap(e.into())))?.len();
    s.close();
    if stop.load(Ordering::SeqCst) {
        return Err(Refused::Smtp(stopped(&servers.smtp.host)));
    }
    crate::smtp::check_at(&crate::smtp::Submission::Remote(servers.smtp.clone()), servers.smtp_user(), &auth, &servers.smtp.host).map_err(|e| Refused::Smtp(smtp(e)))?;
    Ok(boxes)
}
