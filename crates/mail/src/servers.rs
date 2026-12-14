//! Accounts on any IMAP server (Preferences ▸ Integrations ▸ IMAP):
//! each with the servers it reads and sends through, kept in a list of
//! its own beside `mail.json` (`mail-imap.json`, nothing secret in it),
//! its password in the login keyring under the account's id. Gmail's and
//! Fastmail's servers are known, and come from [`Provider`]'s constants.
//!
//! IMAP is spoken over TLS from the first byte only (port 993): Olo has
//! no IMAP STARTTLS. Sending takes TLS on 465, or STARTTLS on 587 where a
//! provider offers nothing else (Microsoft 365, Outlook.com, iCloud); a
//! server that doesn't offer STARTTLS there is left before any password
//! is sent (`smtp`). Plain connections are made only to loopback: a
//! server on this computer (Proton Bridge) is spoken to in plain text
//! whatever its endpoint's port and security say, since nothing sent to
//! it leaves the computer.

use std::{io, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Account, Provider};

/// The IMAP port, implicit TLS (RFC 8314).
pub const IMAPS: u16 = 993;
/// The submission ports: implicit TLS, then STARTTLS.
pub const SUBMISSIONS: u16 = 465;
pub const SUBMISSION: u16 = 587;

/// An IMAP server: always TLS from the first byte.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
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
}

impl Security {
    /// The port that goes with it.
    pub fn port(self) -> u16 {
        match self {
            Security::Tls => SUBMISSIONS,
            Security::StartTls => SUBMISSION,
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

/// The IMAP accounts, in the order they were added.
pub fn imap_accounts() -> Vec<ImapAccount> {
    std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// The IMAP accounts are these.
pub fn save_imap_accounts(accounts: &[ImapAccount]) -> io::Result<()> {
    let path = path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, serde_json::to_vec_pretty(accounts).unwrap_or_default())?;
    std::fs::rename(tmp, path)
}

/// `account` added, or put in place of the one of its id.
pub fn keep_imap_account(account: ImapAccount) -> io::Result<()> {
    let mut all = imap_accounts();
    let id = account.account().id();
    match all.iter_mut().find(|a| a.account().is(&id)) {
        Some(was) => *was = account,
        None => all.push(account),
    }
    save_imap_accounts(&all)
}

/// The account of `id` off the list, and its password out of the keyring.
/// Blocking.
pub fn remove_imap_account(id: &str) -> io::Result<()> {
    let mut all = imap_accounts();
    all.retain(|a| !a.account().is(id));
    save_imap_accounts(&all)?;
    crate::forget_password(id);
    Ok(())
}

/// The servers `account` reads and sends through: Gmail's and Fastmail's
/// known ones, an IMAP account's from its list (None: it isn't listed).
pub fn servers_of(account: &Account) -> Option<Servers> {
    match account.provider {
        Provider::Imap => imap_accounts().into_iter().find(|a| a.account() == *account || a.account().is(&account.id())).map(|a| a.servers),
        p => Some(Servers {
            imap: Endpoint { host: p.host().to_owned(), port: IMAPS, pinned: None },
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
    /// doesn't vouch for.
    pub fn untrusted(&self) -> Option<crate::cert::Untrusted> {
        crate::cert::untrusted(self.why())
    }
}

/// Whether `address` signs in to both of `servers` with `password`:
/// IMAP signed in to and its mailboxes listed (how many there are), then
/// SMTP signed in to, nothing sent. Blocking.
pub fn try_servers(servers: &Servers, password: &str) -> Result<usize, Refused> {
    // (A failure that doesn't name its server is the one tried.)
    let at = |host: &str| {
        let host = host.to_owned();
        move |f: crate::Failed| if f.host.is_empty() { crate::Failed { host: host.clone(), ..f } } else { f }
    };
    let (imap, smtp) = (at(&servers.imap.host), at(&servers.smtp.host));
    let auth = crate::Auth::Password(password.to_owned());
    let mut s = crate::Session::signed_in(&crate::Server::Remote(servers.imap.clone()), &servers.username, auth.clone(), &servers.imap.host).map_err(|e| Refused::Imap(imap(e)))?;
    let boxes = s.list_all().map_err(|e| Refused::Imap(imap(e.into())))?.len();
    s.close();
    crate::smtp::check_at(&crate::smtp::Submission::Remote(servers.smtp.clone()), servers.smtp_user(), &auth, &servers.smtp.host).map_err(|e| Refused::Smtp(smtp(e)))?;
    Ok(boxes)
}
