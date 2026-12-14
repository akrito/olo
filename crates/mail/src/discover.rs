//! Finding an address's mail servers, as Thunderbird does and the IETF's
//! mailmaint group is writing down (`draft-ietf-mailmaint-autoconfig`),
//! in this order:
//!
//! 1. The providers Olo knows (`data/mail/providers.json`): Gmail and
//!    Fastmail are set up on their own tabs, Outlook.com needs a
//!    Microsoft sign-in Olo doesn't have yet, the others' servers are
//!    there.
//! 2. The domain's own `config-v1.1.xml`, over HTTPS only (over plain
//!    HTTP a network could hand back any server). Only the domain is
//!    sent, never the address; a redirect is followed only to another
//!    HTTPS page on a public address, three at most; and the file counts
//!    only where its provider names the domain.
//! 3. The domain's MX hosts: a domain whose mail a provider Olo knows
//!    keeps (`mxext1.mailbox.org`) is that provider's.
//! 4. SRV records (RFC 6186, 8314): `_imaps._tcp`, then
//!    `_submissions._tcp` and `_submission._tcp`.
//! 5. Guessed hosts (`imap.`, `mail.`, `smtp.` and the domain itself),
//!    each only greeted: IMAP on 993, SMTP on 465, then on 587 with
//!    STARTTLS.
//!
//! Thunderbird's list of providers (the ISPDB) isn't asked: asking it
//! sends the domain to Mozilla, and a copy shipped with Olo would
//! be a second list beside `providers.json` to keep current. A provider
//! the steps miss is entered by hand.
//!
//! IMAP is only ever over TLS from the first byte: a source that offers
//! IMAP only with STARTTLS or in plain text counts as none, and the
//! search goes on. A server a step names on this computer or in a
//! private network (127.0.0.1, 10.0.0.0/8, fd00::/8 …) counts as none
//! too: a file or record that points the password there is passed over.
//! Servers found at another domain than the address's are said so to the
//! person ([`elsewhere`]) before anything is sent. Nothing is signed in to: the person sees what was
//! found first ([`crate::servers::try_servers`] signs in). Blocking, on
//! a worker: each step is said as it begins, and a stop is heard
//! between steps.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use crate::{Endpoint, Security, SentCopy, Servers, SmtpEndpoint, servers};

/// A step of finding, as it begins (for the person to read).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The domain asked for its own file.
    Asking(String),
    /// The domain's MX hosts looked up.
    MailServers(String),
    /// The usual names at the domain tried.
    Guessing(String),
}

/// Where servers were found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Olo's own list.
    Known,
    /// The domain's own file.
    Domain(String),
    /// The domain's MX hosts are a provider's (the domain, the provider).
    MailServers(String, String),
    /// Its SRV records.
    Dns(String),
    /// Guessed, and greeted.
    Guessed,
}

/// What was found for an address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// Its servers, and where they were found; its provider's name and
    /// the page where it makes app passwords, where known.
    Servers { servers: Box<Servers>, from: Source, provider: Option<String>, app_passwords: Option<String> },
    /// Its provider is set up on an Integrations tab of its own
    /// ("Google", "Fastmail").
    Tab { provider: String, tab: String },
    /// Its provider wants a sign-in Olo can't do yet ("Microsoft").
    SignIn { provider: String, with: String },
    /// Nothing: the person types the servers in.
    Nothing,
    /// Stopped before it was done.
    Stopped,
}

/// What finding needs of the world: web pages, DNS, and servers to
/// greet. [`Net::real`] is the network's; a test's is its own.
pub struct Net {
    /// A page's text over HTTPS (None: no page, or no answer).
    pub fetch: Asks<Option<String>>,
    pub mx: Asks<Vec<String>>,
    pub srv: Asks<Vec<(String, u16)>>,
    /// Whether a host's every address is a public one (none on this
    /// computer, in a private network or link-local).
    pub public: Asks<bool>,
    /// Whether a server greets as a mail server at host and port, the
    /// way given (IMAP: always TLS).
    pub greets: Box<dyn Fn(Probe) -> bool + Send + Sync>,
}

/// A question of [`Net`]'s about a name.
pub type Asks<T> = Box<dyn Fn(&str) -> T + Send + Sync>;

/// A server to greet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    Imap(String, u16),
    Smtp(String, u16, Security),
}

impl Net {
    /// The network's.
    pub fn real() -> Net {
        Net { fetch: Box::new(fetch), mx: Box::new(crate::dns::mx), srv: Box::new(crate::dns::srv), public: Box::new(public), greets: Box::new(greets) }
    }
}

/// How long a guessed server has to greet.
const GREET: Duration = Duration::from_secs(6);

/// Whether every address of `host` is a public one: none on this
/// computer, in a private or shared network, link-local or unspecified.
/// A name that has no address isn't.
pub fn public(host: &str) -> bool {
    public_addrs(host, 443).is_some()
}

/// Whether `ip` is a public address.
pub fn public_ip(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || a == 0
                || (a == 100 && (64..128).contains(&b)))
        }
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => public_ip(IpAddr::V4(v4)),
            None => {
                let first = v6.segments()[0];
                !(v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80)
            }
        },
    }
}

/// The most redirects a domain's file is followed through.
const REDIRECTS: usize = 3;

/// ureq's own name lookup, with every address checked: a name with one
/// that isn't public ([`public_ip`]) is no host at all. The addresses
/// connected to are the ones checked, so a name can't answer one way
/// when checked and another when used; the TLS name stays the host's.
#[derive(Debug, Default)]
struct PublicResolver(ureq::unversioned::resolver::DefaultResolver);

impl ureq::unversioned::resolver::Resolver for PublicResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let addrs = self.0.resolve(uri, config, timeout)?;
        if addrs.iter().all(|a| public_ip(a.ip())) { Ok(addrs) } else { Err(ureq::Error::HostNotFound) }
    }
}

/// `host`'s addresses on `port`, where every one is public; None
/// otherwise (or where it has none). What's connected to is these.
fn public_addrs(host: &str, port: u16) -> Option<Vec<std::net::SocketAddr>> {
    use std::net::ToSocketAddrs;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<std::net::SocketAddr> = (host, port).to_socket_addrs().ok()?.collect();
    (!addrs.is_empty() && addrs.iter().all(|a| public_ip(a.ip()))).then_some(addrs)
}

/// A page over HTTPS, at most 1 MB of it: from a public address only,
/// through at most [`REDIRECTS`] redirects, each to HTTPS on a public
/// address too.
fn fetch(url: &str) -> Option<String> {
    olo_pqc::tls::install_default();
    let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .user_agent("Olo Mail")
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .https_only(true)
        // (Each redirect looked at here, before it's followed.)
        .max_redirects(0)
        .build();
    // (Connected only to the public addresses its own lookup checked.)
    let agent = ureq::Agent::with_parts(config, ureq::unversioned::transport::DefaultConnector::new(), PublicResolver::default());
    let mut url = url.to_owned();
    for _ in 0..=REDIRECTS {
        let authority = url.strip_prefix("https://")?.split(['/', '?', '#']).next()?;
        let at = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let name = match at.strip_prefix('[') {
            Some(v6) => v6.split(']').next()?,
            None => at.split(':').next()?,
        };
        if !host_name(name) {
            return None;
        }
        let resp = agent.get(&url).call().ok()?;
        match resp.status().as_u16() {
            200 => return resp.into_body().with_config().limit(1 << 20).read_to_string().ok(),
            301 | 302 | 303 | 307 | 308 => {
                let to = resp.headers().get("location")?.to_str().ok()?;
                if !to.starts_with("https://") {
                    return None;
                }
                url = to.to_owned();
            }
            _ => return None,
        }
    }
    None
}

/// Whether a server greets: TCP, TLS (or STARTTLS's go-ahead), and its
/// first words. A certificate the system doesn't vouch for still counts:
/// the server is there, and the person is asked about it on signing in.
fn greets(probe: Probe) -> bool {
    use std::io::{BufRead, BufReader, Read, Write};
    let (host, port) = match &probe {
        Probe::Imap(h, p) | Probe::Smtp(h, p, _) => (h.clone(), *p),
    };
    // (Only to the public addresses checked: never one on the person's
    // own network, whatever the name says next time it's asked.)
    let Some(addrs) = public_addrs(&host, port) else { return false };
    let Some(socket) = addrs.into_iter().find_map(|a| std::net::TcpStream::connect_timeout(&a, GREET).ok()) else { return false };
    let _ = socket.set_read_timeout(Some(GREET));
    let _ = socket.set_write_timeout(Some(GREET));
    let first = |stream: &mut dyn Read| -> Option<String> {
        let mut line = String::new();
        BufReader::new(stream.take(4096)).read_line(&mut line).ok()?;
        Some(line)
    };
    match probe {
        Probe::Smtp(_, _, Security::StartTls) => {
            let mut s = socket;
            let Some(hello) = first(&mut s) else { return false };
            if !hello.starts_with("220") {
                return false;
            }
            // (Asked whether it offers STARTTLS: EHLO's lines.)
            if s.write_all(b"EHLO olo.local\r\n").is_err() {
                return false;
            }
            let mut r = BufReader::new((&s).take(16 << 10));
            let mut offers = false;
            for _ in 0..100 {
                let mut l = String::new();
                if r.read_line(&mut l).unwrap_or(0) == 0 {
                    return false;
                }
                offers |= l.get(4..).is_some_and(|w| w.trim().eq_ignore_ascii_case("STARTTLS"));
                if l.as_bytes().get(3) != Some(&b'-') {
                    break;
                }
            }
            let _ = (&s).write_all(b"QUIT\r\n");
            offers
        }
        _ => {
            let raw = match crate::tls(&host, port, None, socket) {
                Ok(s) => s,
                Err(e) => return e.trouble == crate::Trouble::Certificate,
            };
            let mut raw = raw;
            let Some(hello) = first(&mut raw) else { return false };
            let ok = if matches!(probe, Probe::Imap(..)) { hello.starts_with("* OK") || hello.starts_with("* PREAUTH") } else { hello.starts_with("220") };
            let _ = raw.write_all(if matches!(probe, Probe::Imap(..)) { b"a LOGOUT\r\n" } else { b"QUIT\r\n" });
            ok
        }
    }
}

/// A provider Olo knows.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
struct Known {
    name: String,
    domains: Vec<String>,
    mx: Vec<String>,
    tab: Option<String>,
    oauth: Option<String>,
    imap: Option<String>,
    smtp: Option<String>,
    sent: Option<String>,
    app_passwords: Option<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct KnownList {
    providers: Vec<Known>,
}

fn known() -> &'static [Known] {
    static KNOWN: std::sync::OnceLock<Vec<Known>> = std::sync::OnceLock::new();
    KNOWN.get_or_init(|| serde_json::from_str::<KnownList>(include_str!("../../../data/mail/providers.json")).map(|l| l.providers).unwrap_or_default())
}

/// `address` split: its local part and its domain (lower case).
fn parts(address: &str) -> Option<(&str, String)> {
    let (local, domain) = address.trim().rsplit_once('@')?;
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    (!local.is_empty() && host_name(&domain)).then_some((local, domain))
}

/// Whether `name` is a host name as DNS has them: dot-separated labels
/// of letters, digits and inner hyphens, 63 bytes each, 253 in all, at
/// least two of them. Nothing else goes in a URL or a DNS question.
fn host_name(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').count() >= 2
        && name.split('.').all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

/// "host:port[:starttls]".
fn endpoint_of(text: &str) -> Option<(String, u16, Security)> {
    let mut words = text.split(':');
    let host = words.next()?.to_owned();
    let port = words.next()?.parse().ok()?;
    let security = if words.next().is_some_and(|w| w.eq_ignore_ascii_case("starttls")) { Security::StartTls } else { Security::Tls };
    Some((host, port, security))
}

/// What Olo's list says of a provider.
fn from_known(k: &Known, address: &str, from: Source) -> Option<Found> {
    if let Some(tab) = &k.tab {
        return Some(Found::Tab { provider: k.name.clone(), tab: tab.clone() });
    }
    if let Some(with) = &k.oauth {
        return Some(Found::SignIn { provider: k.name.clone(), with: with.clone() });
    }
    let (ih, ip, _) = endpoint_of(k.imap.as_deref()?)?;
    let (sh, sp, security) = endpoint_of(k.smtp.as_deref()?)?;
    let sent_copy = match k.sent.as_deref() {
        Some("append") => SentCopy::Append,
        Some("server") => SentCopy::ServerKeeps,
        _ => SentCopy::Detect,
    };
    Some(Found::Servers {
        servers: Box::new(Servers {
            imap: Endpoint { host: ih, port: ip, security: Security::Tls, pinned: None },
            smtp: SmtpEndpoint { host: sh, port: sp, security, pinned: None },
            username: address.to_owned(),
            smtp_username: None,
            sent_copy,
        }),
        from,
        provider: Some(k.name.clone()),
        app_passwords: k.app_passwords.clone(),
    })
}

/// A `clientConfig` file read (RFC draft, Thunderbird's format 1.1): its
/// first IMAP server over TLS, and its first SMTP server (TLS before
/// STARTTLS), user names filled in. None: no IMAP over TLS in it.
pub fn from_config(xml: &str, address: &str) -> Option<(Servers, Option<String>)> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let (local, domain) = parts(address)?;
    // (The address's parts go in user names only; a host name is the
    // file's own, or the address's domain.)
    let fill = |s: &str| s.replace("%EMAILADDRESS%", address).replace("%EMAILLOCALPART%", local).replace("%EMAILDOMAIN%", &domain);
    let host = |s: &str| Some(s.replace("%EMAILDOMAIN%", &domain)).filter(|h| host_name(h));
    let text = |n: roxmltree::Node, tag: &str| n.children().find(|c| c.has_tag_name(tag)).and_then(|c| c.text()).map(|t| t.trim().to_owned());
    let provider = doc.descendants().find(|n| n.has_tag_name("emailProvider"))?;
    // (The file counts for the domain it names: one served for another
    // isn't this address's.)
    if !provider.children().filter(|c| c.has_tag_name("domain")).filter_map(|c| c.text()).any(|d| d.trim().trim_end_matches('.').eq_ignore_ascii_case(&domain)) {
        return None;
    }
    let name = text(provider, "displayName");
    let password_ok = |n: roxmltree::Node| {
        let auths: Vec<String> = n.children().filter(|c| c.has_tag_name("authentication")).filter_map(|c| c.text()).map(|t| t.trim().to_ascii_lowercase()).collect();
        auths.is_empty() || auths.iter().any(|a| a == "password-cleartext" || a == "plain" || a == "password-encrypted")
    };
    // (Servers of the provider block that names the domain, and of no
    // other in the file.)
    let imap = provider
        .children()
        .filter(|n| n.has_tag_name("incomingServer") && n.attribute("type") == Some("imap"))
        .find(|n| text(*n, "socketType").is_some_and(|t| t.eq_ignore_ascii_case("SSL")) && password_ok(*n))?;
    let smtps: Vec<roxmltree::Node> = provider.children().filter(|n| n.has_tag_name("outgoingServer") && n.attribute("type") == Some("smtp") && password_ok(*n)).collect();
    let smtp = smtps
        .iter()
        .find(|n| text(**n, "socketType").is_some_and(|t| t.eq_ignore_ascii_case("SSL")))
        .or_else(|| smtps.iter().find(|n| text(**n, "socketType").is_some_and(|t| t.eq_ignore_ascii_case("STARTTLS"))))?;
    let security = if text(*smtp, "socketType").is_some_and(|t| t.eq_ignore_ascii_case("SSL")) { Security::Tls } else { Security::StartTls };
    let username = fill(&text(imap, "username").unwrap_or_else(|| address.to_owned()));
    let smtp_user = fill(&text(*smtp, "username").unwrap_or_else(|| username.clone()));
    let servers = Servers {
        imap: Endpoint { host: host(&text(imap, "hostname")?)?, port: text(imap, "port")?.parse().ok()?, security: Security::Tls, pinned: None },
        smtp: SmtpEndpoint { host: host(&text(*smtp, "hostname")?)?, port: text(*smtp, "port")?.parse().ok()?, security, pinned: None },
        smtp_username: (smtp_user != username).then_some(smtp_user),
        username,
        sent_copy: SentCopy::Detect,
    };
    Some((servers, name))
}

/// The registrable domain of a host ("mxext1.mailbox.org": "mailbox.org").
fn registrable(host: &str) -> Option<String> {
    psl::domain_str(host.trim_end_matches('.')).map(str::to_ascii_lowercase)
}

/// A server of `servers` at another domain than `address`'s (as the
/// domain's own file or its DNS may name one): the person is told before
/// the password is sent there. None where both are at the address's
/// domain.
pub fn elsewhere(servers: &Servers, address: &str) -> Option<String> {
    let (_, domain) = parts(address)?;
    let home = registrable(&domain).unwrap_or(domain);
    [&servers.imap.host, &servers.smtp.host].into_iter().find(|h| registrable(h).is_none_or(|d| d != home)).cloned()
}

/// Whether `servers` may be offered: both at public addresses.
fn reachable(servers: &Servers, net: &Net) -> bool {
    (net.public)(&servers.imap.host) && (net.public)(&servers.smtp.host)
}

/// The servers of `address`, found (see the module's words), each step
/// told to `step` as it begins, in words a person reads. `stop` heard
/// between steps.
pub fn discover(address: &str, net: &Net, stop: &AtomicBool, step: &mut dyn FnMut(Step)) -> Found {
    let Some((_, domain)) = parts(address) else { return Found::Nothing };
    let stopped = || stop.load(Ordering::SeqCst);
    let by_domain = |d: &str| known().iter().find(|k| k.domains.iter().any(|x| x == d));
    // 1. Olo's own list.
    if let Some(found) = by_domain(&domain).and_then(|k| from_known(k, address, Source::Known)) {
        return found;
    }
    // 2. The domain's own file.
    step(Step::Asking(domain.clone()));
    for url in [format!("https://autoconfig.{domain}/mail/config-v1.1.xml"), format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml")] {
        if stopped() {
            return Found::Stopped;
        }
        if let Some((servers, provider)) = (net.fetch)(&url).and_then(|x| from_config(&x, address)).filter(|(s, _)| reachable(s, net)) {
            return Found::Servers { servers: Box::new(servers), from: Source::Domain(domain.clone()), provider, app_passwords: None };
        }
    }
    // 3. Whose its mail is (MX): a provider Olo knows.
    if stopped() {
        return Found::Stopped;
    }
    step(Step::MailServers(domain.clone()));
    let mx = (net.mx)(&domain);
    let keeper = mx.iter().filter_map(|h| registrable(h)).find(|d| *d != domain);
    if let Some(keeper) = &keeper {
        let k = known().iter().find(|k| k.mx.iter().any(|x| x == keeper) || k.domains.iter().any(|x| x == keeper));
        if let Some(found) = k.and_then(|k| from_known(k, address, Source::MailServers(domain.clone(), k.name.clone()))) {
            return found;
        }
    }
    // 4. SRV, still under the line of step 3 (a DNS lookup too).
    if stopped() {
        return Found::Stopped;
    }
    let imaps = (net.srv)(&format!("_imaps._tcp.{domain}"));
    let submit: Vec<(String, u16, Security)> = (net.srv)(&format!("_submissions._tcp.{domain}"))
        .into_iter()
        .map(|(h, p)| (h, p, Security::Tls))
        .chain((net.srv)(&format!("_submission._tcp.{domain}")).into_iter().map(|(h, p)| (h, p, Security::StartTls)))
        .collect();
    if let (Some((ih, ip)), Some((sh, sp, security))) = (imaps.first(), submit.first()) {
        let servers = Servers {
            imap: Endpoint { host: ih.clone(), port: *ip, security: Security::Tls, pinned: None },
            smtp: SmtpEndpoint { host: sh.clone(), port: *sp, security: *security, pinned: None },
            username: address.to_owned(),
            smtp_username: None,
            sent_copy: SentCopy::Detect,
        };
        if reachable(&servers, net) {
            return Found::Servers { servers: Box::new(servers), from: Source::Dns(domain.clone()), provider: None, app_passwords: None };
        }
    }
    // 5. Guessed, each greeted, all at once.
    if stopped() {
        return Found::Stopped;
    }
    step(Step::Guessing(domain.clone()));
    let imap_hosts = [format!("imap.{domain}"), format!("mail.{domain}"), domain.clone()];
    let smtp_tries: Vec<(String, u16, Security)> = [format!("smtp.{domain}"), format!("mail.{domain}"), domain.clone()]
        .into_iter()
        .flat_map(|h| [(h.clone(), servers::SUBMISSIONS, Security::Tls), (h, servers::SUBMISSION, Security::StartTls)])
        .collect();
    let tries: Vec<Probe> = imap_hosts
        .iter()
        .filter(|h| (net.public)(h))
        .map(|h| Probe::Imap(h.clone(), servers::IMAPS))
        .chain(smtp_tries.iter().filter(|(h, ..)| (net.public)(h)).map(|(h, p, s)| Probe::Smtp(h.clone(), *p, *s)))
        .collect();
    let answered: Vec<bool> = std::thread::scope(|scope| {
        let handles: Vec<_> = tries.iter().map(|t| scope.spawn(|| (net.greets)(t.clone()))).collect();
        handles.into_iter().map(|h| h.join().unwrap_or(false)).collect()
    });
    if stopped() {
        return Found::Stopped;
    }
    let first = |want_imap: bool| tries.iter().zip(&answered).filter(|(_, ok)| **ok).map(|(t, _)| t).find(|t| matches!(t, Probe::Imap(..)) == want_imap).cloned();
    if let (Some(Probe::Imap(ih, ip)), Some(Probe::Smtp(sh, sp, security))) = (first(true), first(false)) {
        return Found::Servers {
            servers: Box::new(Servers {
                imap: Endpoint { host: ih, port: ip, security: Security::Tls, pinned: None },
                smtp: SmtpEndpoint { host: sh, port: sp, security, pinned: None },
                username: address.to_owned(),
                smtp_username: None,
                sent_copy: SentCopy::Detect,
            }),
            from: Source::Guessed,
            provider: None,
            app_passwords: None,
        };
    }
    Found::Nothing
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A world of its own: the pages, MX and SRV records and servers
    /// given, each question asked kept.
    fn net(pages: &[(&str, &str)], mx: &[(&str, &str)], srv: &[(&str, &str, u16)], up: &[Probe]) -> (Net, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let pages: Vec<(String, String)> = pages.iter().map(|(u, x)| (u.to_string(), x.to_string())).collect();
        let mx: Vec<(String, String)> = mx.iter().map(|(d, h)| (d.to_string(), h.to_string())).collect();
        let srv: Vec<(String, String, u16)> = srv.iter().map(|(n, h, p)| (n.to_string(), h.to_string(), *p)).collect();
        let up = up.to_vec();
        let a = asked.clone();
        let net = Net {
            fetch: Box::new(move |url| {
                a.lock().unwrap().push(url.to_owned());
                pages.iter().find(|(u, _)| u == url).map(|(_, x)| x.clone())
            }),
            mx: Box::new(move |d| mx.iter().filter(|(x, _)| x == d).map(|(_, h)| h.clone()).collect()),
            srv: Box::new(move |n| srv.iter().filter(|(x, ..)| x == n).map(|(_, h, p)| (h.clone(), *p)).collect()),
            // (This world's private network: 10.x and "intranet." names.)
            public: Box::new(|h| !h.starts_with("10.") && !h.starts_with("intranet.")),
            greets: Box::new(move |p| up.contains(&p)),
        };
        (net, asked)
    }

    fn find(address: &str, net: &Net) -> Found {
        discover(address, net, &AtomicBool::new(false), &mut |_| {})
    }

    const CONFIG: &str = r#"<?xml version="1.0"?>
<clientConfig version="1.1"><emailProvider id="example.org"><domain>example.org</domain><displayName>Example Mail</displayName>
<incomingServer type="imap"><hostname>imap.example.org</hostname><port>143</port><socketType>STARTTLS</socketType><username>%EMAILADDRESS%</username><authentication>password-cleartext</authentication></incomingServer>
<incomingServer type="imap"><hostname>imap.example.org</hostname><port>993</port><socketType>SSL</socketType><username>%EMAILLOCALPART%</username><authentication>password-cleartext</authentication></incomingServer>
<outgoingServer type="smtp"><hostname>smtp.example.org</hostname><port>587</port><socketType>STARTTLS</socketType><username>%EMAILLOCALPART%</username><authentication>password-cleartext</authentication></outgoingServer>
</emailProvider></clientConfig>"#;

    /// A known provider's address: its servers from Olo's list, nothing
    /// asked of the network; Gmail's and Outlook's sent elsewhere.
    #[test]
    fn known_providers() {
        let (n, asked) = net(&[], &[], &[], &[]);
        let Found::Servers { servers, provider, .. } = find("me@mailbox.org", &n) else { panic!() };
        assert_eq!((servers.imap.host.as_str(), servers.imap.port, servers.smtp.port, servers.sent_copy), ("imap.mailbox.org", 993, 465, SentCopy::Append));
        assert_eq!(provider.as_deref(), Some("mailbox.org"));
        assert_eq!(find("ada@gmail.com", &n), Found::Tab { provider: "Gmail".into(), tab: "Google".into() });
        assert!(matches!(find("ada@outlook.com", &n), Found::SignIn { .. }));
        assert!(asked.lock().unwrap().is_empty(), "a known provider's address went out: {:?}", asked.lock().unwrap());
    }

    /// A domain of one's own at mailbox.org: its MX hosts are
    /// mailbox.org's, so mailbox.org's servers, signed in to with the
    /// whole address.
    #[test]
    fn own_domain_by_its_mx() {
        let (n, _) = net(&[], &[("lovelace.example", "mxext1.mailbox.org"), ("lovelace.example", "mxext2.mailbox.org")], &[], &[]);
        let Found::Servers { servers, from, .. } = find("ada@lovelace.example", &n) else { panic!() };
        assert_eq!((servers.imap.host.as_str(), servers.smtp.host.as_str(), servers.username.as_str()), ("imap.mailbox.org", "smtp.mailbox.org", "ada@lovelace.example"));
        assert_eq!(from, Source::MailServers("lovelace.example".into(), "mailbox.org".into()));
        // (A Workspace domain: Gmail's own tab.)
        let (n, _) = net(&[], &[("work.example", "aspmx.l.google.com")], &[], &[]);
        assert!(matches!(find("ada@work.example", &n), Found::Tab { .. }));
    }

    /// The domain's own file, asked for with the domain alone (the
    /// address never sent): IMAP on 143 with STARTTLS passed over for the
    /// one on 993, user names filled in, the provider's name kept. A file
    /// written for another domain, or naming a server in a private
    /// network, counts as none.
    #[test]
    fn the_domains_own_file() {
        let url = "https://autoconfig.example.org/mail/config-v1.1.xml";
        let (n, asked) = net(&[(url, CONFIG)], &[], &[], &[]);
        let Found::Servers { servers, provider, .. } = find("ada@example.org", &n) else { panic!() };
        assert_eq!((servers.imap.port, servers.username.as_str(), servers.smtp.security, servers.smtp_user()), (993, "ada", Security::StartTls, "ada"));
        assert_eq!(provider.as_deref(), Some("Example Mail"));
        assert!(asked.lock().unwrap().iter().all(|u| !u.contains("ada")), "the address went out: {:?}", asked.lock().unwrap());
        assert!(from_config(CONFIG, "ada@example.com").is_none(), "a file for another domain");
        let (n, _) = net(&[(url, &CONFIG.replace("imap.example.org", "intranet.example.org"))], &[], &[], &[]);
        assert_eq!(find("ada@example.org", &n), Found::Nothing, "a server in a private network");
        // (A file with IMAP only over STARTTLS is none: the search goes on.)
        let only_starttls = CONFIG.replace(
            r#"<incomingServer type="imap"><hostname>imap.example.org</hostname><port>993</port><socketType>SSL</socketType>"#,
            r#"<incomingServer type="imap"><hostname>imap.example.org</hostname><port>143</port><socketType>plain</socketType>"#,
        );
        assert!(from_config(&only_starttls, "ada@example.org").is_none());
        // (Servers only from the block that names the domain: another
        // provider's in the same file aren't this address's.)
        let two = CONFIG
            .replace("<emailProvider id=\"example.org\"><domain>example.org</domain>", "<emailProvider id=\"other\"><domain>other.example</domain>")
            .replace("</emailProvider></clientConfig>", "</emailProvider><emailProvider id=\"example.org\"><domain>example.org</domain></emailProvider></clientConfig>");
        assert!(from_config(&two, "ada@example.org").is_none(), "another provider's servers taken");
        // (The address's parts go in user names, never in a host name.)
        let named = CONFIG.replace("<hostname>imap.example.org</hostname><port>993</port>", "<hostname>%EMAILLOCALPART%.example.org</hostname><port>993</port>");
        assert!(from_config(&named, "ada@example.org").is_none());
        assert!(from_config(CONFIG, "ada@exa mple.org").is_none() && from_config(CONFIG, "ada@example.org/x?").is_none());
    }

    /// SRV records, and then guessing: the servers that greet, IMAP only
    /// on 993, SMTP's 465 before 587.
    #[test]
    fn srv_then_guessing() {
        let (n, _) = net(&[], &[], &[("_imaps._tcp.example.net", "mail.example.net", 993), ("_submission._tcp.example.net", "mail.example.net", 587)], &[]);
        let Found::Servers { servers, .. } = find("bo@example.net", &n) else { panic!() };
        assert_eq!((servers.smtp.port, servers.smtp.security), (587, Security::StartTls));
        assert_eq!(elsewhere(&servers, "bo@example.net"), None);
        // (Records naming another provider's servers: found, and said so.)
        let (n, _) = net(&[], &[], &[("_imaps._tcp.example.net", "imap.hoster.example", 993), ("_submission._tcp.example.net", "smtp.hoster.example", 587)], &[]);
        let Found::Servers { servers, .. } = find("bo@example.net", &n) else { panic!() };
        assert_eq!(elsewhere(&servers, "bo@example.net").as_deref(), Some("imap.hoster.example"));
        // (Records naming a server in a private network: passed over.)
        let (n, _) = net(&[], &[], &[("_imaps._tcp.example.net", "10.0.0.5", 993), ("_submission._tcp.example.net", "10.0.0.5", 587)], &[]);
        assert_eq!(find("bo@example.net", &n), Found::Nothing);
        let up = [Probe::Imap("mail.example.com".into(), 993), Probe::Smtp("mail.example.com".into(), 587, Security::StartTls), Probe::Smtp("mail.example.com".into(), 465, Security::Tls)];
        let (n, _) = net(&[], &[], &[], &up);
        let Found::Servers { servers, .. } = find("cy@example.com", &n) else { panic!() };
        assert_eq!((servers.imap.host.as_str(), servers.smtp.port, servers.smtp.security), ("mail.example.com", 465, Security::Tls));
        let (n, _) = net(&[], &[], &[], &[]);
        assert_eq!(find("dee@example.com", &n), Found::Nothing);
    }
}
