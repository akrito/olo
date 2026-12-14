//! Mail sent: SMTP submission (RFC 6409), native as the reading is.
//! A server is spoken to over TLS from the first byte (port 465), or on
//! 587 after STARTTLS (RFC 3207), which is then required: a server that
//! doesn't offer it is left before any password is sent, and bytes it
//! sends before TLS begins end the connection. How to sign in is the
//! server's word (EHLO's `AUTH`): a token with `XOAUTH2` or
//! `OAUTHBEARER`, a password with `PLAIN`, or `LOGIN` where a server
//! offers only that. A server's `SIZE` is checked before a message
//! goes, and an address outside ASCII needs its `SMTPUTF8`. The message
//! goes as it's written (`compose::message`), its lines' leading dots
//! doubled (RFC 5321 4.5.2). A server on this computer (Proton Bridge)
//! is spoken to in plain text, whatever its security says, and so is a
//! test's stand-in (`OLO_MAIL_SMTP`, `HOST:PORT`, `standin::Smtp`).

use std::io::{self, BufRead, BufReader, Read as _, Write};

use base64::Engine as _;

use crate::{Account, Auth, Failed, PATIENCE, Provider, Security, SmtpEndpoint, Stream, Trouble, connect, servers};

/// The most a server's answer is read of.
const MOST_REPLY: usize = 64 << 10;

/// Where mail is handed over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Submission {
    /// A submission server: TLS from the first byte, or STARTTLS.
    Remote(SmtpEndpoint),
    /// A stand-in, plain on loopback.
    Plain(String),
}

impl Provider {
    /// Its submission server (an IMAP account's is its own).
    pub fn smtp_host(self) -> &'static str {
        match self {
            Provider::Gmail => "smtp.gmail.com",
            Provider::Fastmail => "smtp.fastmail.com",
            Provider::Imap => "",
        }
    }

    /// It puts what's sent in Sent Mail itself (Gmail does: a copy
    /// appended too would be there twice). An IMAP account's server may
    /// or may not: Mail looks first (`SentCopy::Detect`,
    /// `sync::append_in`).
    pub fn keeps_sent(self) -> bool {
        matches!(self, Provider::Gmail)
    }
}

impl Submission {
    /// The account's submission server, or the stand-in this process or
    /// a test names (`OLO_MAIL_SMTP`, only beside `OLO_MAIL_IMAP`: one
    /// alone is Err, nothing sent).
    pub fn of(account: &Account) -> Result<Submission, String> {
        Ok(match crate::standin_smtp()? {
            Some(at) => Submission::Plain(at),
            None => Submission::Remote(servers::servers_of(account).ok_or_else(|| format!("{} isn’t set up any more", account.address))?.smtp),
        })
    }

    fn host(&self) -> &str {
        match self {
            Submission::Remote(at) => &at.host,
            Submission::Plain(at) => at,
        }
    }
}

/// A connection to a submission server, and what it said it can do
/// (EHLO's lines, upper case).
struct Conn {
    stream: BufReader<Stream>,
    caps: Vec<String>,
}

impl Conn {
    fn open(at: &Submission) -> Result<Conn, Failed> {
        let raw = match at {
            Submission::Plain(addr) => {
                let (host, port) = addr.rsplit_once(':').ok_or("no port")?;
                if !crate::loopback(host) {
                    return Err(format!("{host} isn’t this computer: a stand-in is only spoken to on loopback").into());
                }
                Stream::Plain(connect(host, port.parse().map_err(|_| "no port")?)?)
            }
            // (Plain text, as the person chose for one on this computer,
            // Proton Bridge: nothing sent to it leaves the computer.)
            Submission::Remote(SmtpEndpoint { host, port, security: Security::Plain, .. }) => Stream::Plain(crate::plain_to(host, *port)?),
            Submission::Remote(SmtpEndpoint { host, port, security: Security::StartTls, .. }) => Stream::Plain(connect(host, *port)?),
            Submission::Remote(SmtpEndpoint { host, port, security: Security::Tls, pinned }) => crate::tls(host, *port, pinned.as_deref(), connect(host, *port)?)?,
        };
        if let Stream::Plain(s) = &raw {
            s.set_read_timeout(Some(PATIENCE)).map_err(|e| e.to_string())?;
            s.set_write_timeout(Some(PATIENCE)).map_err(|e| e.to_string())?;
        }
        Ok(Conn { stream: BufReader::new(raw), caps: Vec::new() })
    }

    /// The server's answer: its code and its lines' words (at most
    /// [`MOST_REPLY`] bytes of them, each line at most 4 KB: past that
    /// it's no mail server's, and the answer is let go of).
    fn reply(&mut self) -> Result<(u16, String), String> {
        let mut said = String::new();
        // (So many lines at most: empty ones "250-" for ever grew nothing,
        // and were read for ever: Astra's review.)
        for _ in 0..MOST_REPLY_LINES {
            let mut line = String::new();
            let n = io::Read::by_ref(&mut self.stream).take(4096).read_line(&mut line).map_err(|e| format!("the mail server stopped answering ({e})"))?;
            if n == 0 {
                return Err("the mail server closed the connection".into());
            }
            if !line.ends_with('\n') || said.len() + line.len() > MOST_REPLY {
                return Err("the mail server said too much to read".into());
            }
            let line = line.trim_end();
            // (Three digits, the first 2 to 5, then a space, a hyphen or
            // nothing: anything else is no reply, and none of its words
            // are kept, as they may echo what was sent.)
            let code: u16 = line
                .get(..3)
                .filter(|c| c.bytes().all(|b| b.is_ascii_digit()) && (b'2'..=b'5').contains(&c.as_bytes()[0]) && matches!(line.as_bytes().get(3), None | Some(b' ' | b'-')))
                .and_then(|c| c.parse().ok())
                .ok_or_else(|| "the mail server said something unexpected".to_owned())?;
            if !said.is_empty() {
                said.push('\n');
            }
            said.push_str(line.get(4..).unwrap_or_default());
            // ("250-" goes on; "250 " is the last line.)
            if line.as_bytes().get(3) != Some(&b'-') {
                return Ok((code, said));
            }
        }
        Err("the mail server said too much to read".into())
    }

    fn send(&mut self, line: &str) -> Result<(), String> {
        let s = self.stream.get_mut();
        s.write_all(format!("{line}\r\n").as_bytes()).map_err(|e| format!("couldn’t write to the mail server ({e})"))?;
        s.flush().map_err(|e| e.to_string())
    }

    /// Send `line`, and want an answer of `ok` (its first digit's kind:
    /// 2 or 3).
    fn ask(&mut self, line: &str, ok: &[u16]) -> Result<(u16, String), String> {
        self.send(line)?;
        let (code, said) = self.reply()?;
        if ok.contains(&code) { Ok((code, said)) } else { Err(format!("{code} {said}")) }
    }

    /// EHLO, and what the server says it can do.
    fn hello(&mut self) -> Result<(), String> {
        let (_, said) = self.ask("EHLO olo.local", &[250])?;
        // (The first line is the server's name; each after, a thing it
        // can do: "AUTH PLAIN LOGIN", "SIZE 35882577", "STARTTLS".)
        self.caps = said.lines().skip(1).map(|l| l.trim().to_ascii_uppercase()).collect();
        Ok(())
    }

    /// The words after `what` on the line that begins with it (`AUTH`'s
    /// mechanisms, `SIZE`'s number), if the server said it.
    fn said(&self, what: &str) -> Option<Vec<String>> {
        self.caps.iter().find_map(|l| {
            let mut words = l.split([' ', '=']);
            (words.next()? == what).then(|| words.filter(|w| !w.is_empty()).map(str::to_owned).collect())
        })
    }

    /// TLS over what was plain, after STARTTLS.
    fn upgrade(self, host: &str, port: u16, pinned: Option<&str>) -> Result<Conn, Failed> {
        if !self.stream.buffer().is_empty() {
            return Err(Failed::from("the mail server spoke before TLS began"));
        }
        match self.stream.into_inner() {
            Stream::Plain(s) => Ok(Conn { stream: BufReader::new(crate::tls(host, port, pinned, s)?), caps: Vec::new() }),
            tls @ Stream::Tls(_) => Ok(Conn { stream: BufReader::new(tls), caps: Vec::new() }),
        }
    }
}

/// The message's lines as DATA sends them: CRLF each, a leading dot
/// doubled, then the lone dot that ends it.
pub fn stuffed(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    let mut start = true;
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if start && b == b'.' {
            out.push(b'.');
        }
        if b == b'\n' && (i == 0 || data[i - 1] != b'\r') {
            out.push(b'\r');
        }
        out.push(b);
        start = b == b'\n';
        i += 1;
    }
    if !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
    out
}

/// The most lines one reply is read to.
const MOST_REPLY_LINES: usize = 1000;

/// What an Err of [`send`] begins with where the message was given to
/// the server whole but its answer never came (the connection went):
/// it may have been sent, so it isn't sent again unasked (twice to
/// each: Astra's review).
pub const MAYBE_SENT: &str = "it may have been sent";

/// How a submission went wrong.
enum Failure {
    /// The server couldn't be reached: nothing was said to it.
    Unreachable(String),
    /// It said no, or went before it was given the message: not sent.
    Refused(String),
    /// The message was given whole; whether it was taken wasn't heard.
    Unknown(String),
}

impl Failure {
    fn said(self) -> String {
        match self {
            Failure::Unreachable(e) | Failure::Refused(e) => e,
            Failure::Unknown(e) => format!("{MAYBE_SENT}: the server was given it, but the connection went before it said it took it ({e}); look in Sent before sending it again"),
        }
    }
}

/// Who signs in to send, and how they're named when the server refuses.
struct Signer {
    user: String,
    /// As the provider's servers take it ([`Auth::for_provider`]).
    auth: Auth,
    who: String,
}

impl Signer {
    fn of(account: &Account, auth: &Auth) -> Signer {
        Signer::through(account, auth, servers::servers_of(account).as_ref())
    }

    /// Who signs in to `servers`, the account's as read once.
    fn through(account: &Account, auth: &Auth, servers: Option<&servers::Servers>) -> Signer {
        let auth = auth.clone().for_provider(account.provider);
        match account.provider {
            Provider::Imap => {
                Signer { user: servers.map_or_else(|| account.address.clone(), |s| s.smtp_user().to_owned()), auth, who: servers.map_or_else(|| account.address.clone(), |s| s.smtp.host.clone()) }
            }
            p => Signer { user: account.address.clone(), auth, who: p.name().to_owned() },
        }
    }
}

/// Send `data` (a whole message) from `from` to each of `to`, signed in
/// to the account's submission server. Blocking: a worker's. Err: why,
/// beginning [`MAYBE_SENT`] where that's so.
pub fn send(account: &Account, auth: &Auth, from: &str, to: &[String], data: &[u8]) -> Result<(), String> {
    // (The server, user name and password of one saved version of the
    // account, read once: never this version's password to the last
    // one's server.)
    let (at, signer) = match crate::standin_smtp()? {
        Some(at) => (Submission::Plain(at), Signer::of(account, auth)),
        None => {
            let servers = servers::servers_for(account, auth)?;
            (Submission::Remote(servers.smtp.clone()), Signer::through(account, auth, Some(&servers)))
        }
    };
    match submit(&at, &signer, from, to, data) {
        // (Port 465 unreachable where 587 may not be: a network that lets
        // only the usual one through, for Gmail's and Fastmail's servers,
        // whose 587 is known. Only when nothing was said to 465: a refusal
        // there whose words held "couldn't be reached" sent it again
        // through 587: Astra's review. 587's own answer is told unless it
        // couldn't be reached either.)
        Err(Failure::Unreachable(e)) if account.provider != Provider::Imap && matches!(&at, Submission::Remote(r) if r.security == Security::Tls) => {
            let starttls = Submission::Remote(SmtpEndpoint { host: account.provider.smtp_host().to_owned(), port: servers::SUBMISSION, security: Security::StartTls, pinned: None });
            match submit(&starttls, &signer, from, to, data) {
                Err(Failure::Unreachable(_)) => Err(e),
                r => r.map_err(Failure::said),
            }
        }
        r => r.map_err(Failure::said),
    }
}

/// An envelope's address as SMTP takes it: one with a line break, a NUL,
/// a space or angle brackets in it is refused (it would end the command
/// it's in, and say another), nothing written.
fn envelope(address: &str) -> Result<&str, String> {
    let bad = address.is_empty() || address.contains(['\r', '\n', '\0', '<', '>', ' ', '\t']) || !address.contains('@');
    if bad { Err(format!("“{}” isn’t an address mail can be sent to", address.escape_debug())) } else { Ok(address) }
}

/// [`send`] through `at`.
pub fn send_at(at: &Submission, account: &Account, auth: &Auth, from: &str, to: &[String], data: &[u8]) -> Result<(), String> {
    submit(at, &Signer::of(account, auth), from, to, data).map_err(Failure::said)
}

/// Whether `user` signs in to `at` with `auth`, nothing sent (setting an
/// account up). `who`: the server's name in what's said. Blocking.
pub fn check_at(at: &Submission, user: &str, auth: &Auth, who: &str) -> Result<(), Failed> {
    let signer = Signer { user: user.to_owned(), auth: auth.clone(), who: who.to_owned() };
    let c = Conn::open(at)?;
    let mut c = greeted(at, c)?;
    signed_in(&signer, &mut c)?;
    let _ = c.ask("QUIT", &[221]);
    Ok(())
}

fn submit(at: &Submission, signer: &Signer, from: &str, to: &[String], data: &[u8]) -> Result<(), Failure> {
    let refused = Failure::Refused;
    if to.is_empty() {
        return Err(refused("there’s no one to send it to".into()));
    }
    let from = envelope(from).map_err(refused)?;
    let to = to.iter().map(|r| envelope(r)).collect::<Result<Vec<_>, _>>().map_err(refused)?;
    let c = Conn::open(at).map_err(|e| Failure::Unreachable(e.into()))?;
    let mut c = greeted(at, c).map_err(|e| refused(e.into()))?;
    signed_in(signer, &mut c).map_err(|e| refused(e.into()))?;
    told(at, from, &to, data.len(), &mut c).map_err(refused)?;
    let body = stuffed(data);
    let s = c.stream.get_mut();
    s.write_all(&body).map_err(|e| Failure::Unknown(format!("couldn’t write all of it to the mail server ({e})")))?;
    s.flush().map_err(|e| Failure::Unknown(e.to_string()))?;
    let (code, said) = c.reply().map_err(Failure::Unknown)?;
    if code != 250 {
        return Err(refused(format!("the message wasn’t taken ({code} {said})")));
    }
    let _ = c.ask("QUIT", &[221]);
    Ok(())
}

/// The server's greeting, and ours (over TLS from here, where it's
/// STARTTLS: one that doesn't offer it is left, nothing more said).
fn greeted(at: &Submission, mut c: Conn) -> Result<Conn, Failed> {
    let (code, said) = c.reply()?;
    if code != 220 {
        return Err(format!("the mail server didn’t greet ({code} {said})").into());
    }
    c.hello()?;
    if let Submission::Remote(SmtpEndpoint { host, port, security: Security::StartTls, pinned }) = at {
        if !c.caps.iter().any(|l| l == "STARTTLS") {
            return Err(Failed::new(Trouble::NoStartTls, host, format!("{host} doesn’t offer STARTTLS on port {port}, so nothing was sent to it: use TLS on port 465 if it has it")));
        }
        c.ask("STARTTLS", &[220])?;
        c = c.upgrade(host, *port, pinned.as_deref())?;
        c.hello()?;
    }
    Ok(c)
}

/// Signed in, the way the server offers (EHLO's `AUTH`). Err: why,
/// nothing sent.
fn signed_in(signer: &Signer, c: &mut Conn) -> Result<(), Failed> {
    // (Answered with anything but the go-ahead wanted: said by the codes
    // of its reply alone, never its words, which may echo what was sent.
    // Every reply reaches here as "CODE words" (`ask`); anything else is
    // this side's own error, the connection lost.)
    let refused = |e: String| -> Failed {
        if e.get(..3).is_some_and(|c| c.bytes().all(|b| b.is_ascii_digit())) {
            Failed::new(Trouble::SignIn, &signer.who, format!("{} didn’t take the account’s sign-in for sending{}", signer.who, Failed::code_said(&crate::auth_code(&e)))).coded(&e)
        } else {
            Failed::from(e)
        }
    };
    crate::sendable(&signer.user, &signer.auth, &signer.who)?;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    // (Only a way the server names in EHLO's AUTH: one that names none
    // is asked nothing, and no password is sent.)
    let offers = c.said("AUTH").unwrap_or_default();
    let offered = |m: &str| offers.iter().any(|o| o == m);
    let none = || {
        Failed::new(
            Trouble::Other,
            &signer.who,
            format!("{} offers no way to sign in for sending that Olo has (it offers {})", signer.who, if offers.is_empty() { "none".to_owned() } else { offers.join(", ") }),
        )
    };
    let user = &signer.user;
    match &signer.auth {
        Auth::Token(token) => {
            let (verb, said) = if offered("XOAUTH2") {
                ("XOAUTH2", b64(&format!("user={user}\x01auth=Bearer {token}\x01\x01")))
            } else if offered("OAUTHBEARER") {
                ("OAUTHBEARER", b64(&format!("n,a={user},\x01auth=Bearer {token}\x01\x01")))
            } else {
                return Err(none());
            };
            c.send(&format!("AUTH {verb} {said}"))?;
            let (code, why) = c.reply()?;
            match code {
                235 => {}
                // (Refused: why, in a line of its own, answered with an
                // empty one before the server says no.)
                334 => {
                    c.send("")?;
                    let (code, said) = c.reply()?;
                    return Err(refused(format!("{code} {said} {why}")));
                }
                _ => return Err(refused(format!("{code} {why}"))),
            }
        }
        Auth::Password(pass) | Auth::Saved(_, pass) => {
            if offered("PLAIN") {
                c.ask(&format!("AUTH PLAIN {}", b64(&format!("\0{user}\0{pass}"))), &[235]).map_err(refused)?;
            } else if offered("LOGIN") {
                // (The name and the password each asked for in turn.)
                c.ask("AUTH LOGIN", &[334]).map_err(refused)?;
                c.ask(&b64(user), &[334]).map_err(refused)?;
                c.ask(&b64(pass), &[235]).map_err(refused)?;
            } else {
                return Err(none());
            }
        }
    }
    Ok(())
}

/// Who a message is from and to, and DATA's go-ahead: a message bigger
/// than the server takes (`SIZE`), or an address outside ASCII where it
/// lacks `SMTPUTF8`, refused first. Err: nothing was sent.
fn told(at: &Submission, from: &str, to: &[&str], size: usize, c: &mut Conn) -> Result<(), String> {
    let limit = c.said("SIZE").and_then(|w| w.first().and_then(|n| n.parse::<usize>().ok())).filter(|n| *n > 0);
    if let Some(most) = limit
        && size > most
    {
        let shown = |n: usize| if n < 1_000_000 { format!("{} KB", n.div_ceil(1000)) } else { format!("{:.1} MB", n as f64 / 1_000_000.0) };
        return Err(format!("the message is {}, and {} takes at most {}", shown(size), at.host(), shown(most)));
    }
    let wide = !from.is_ascii() || to.iter().any(|t| !t.is_ascii());
    let utf8 = c.caps.iter().any(|l| l == "SMTPUTF8");
    if wide && !utf8 {
        return Err(format!("{} can’t send to or from an address with letters outside ASCII (it has no SMTPUTF8)", at.host()));
    }
    let mut params = String::new();
    if c.said("SIZE").is_some() {
        params.push_str(&format!(" SIZE={size}"));
    }
    if wide {
        params.push_str(" SMTPUTF8");
    }
    c.ask(&format!("MAIL FROM:<{from}>{params}"), &[250])?;
    for r in to {
        c.ask(&format!("RCPT TO:<{r}>"), &[250, 251]).map_err(|e| format!("{r} was refused ({e})"))?;
    }
    c.ask("DATA", &[354])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::standin;

    /// A sign-in for sending refused in any way a server can (a code
    /// whose enhanced class isn't its own, an unexpected go-ahead, a
    /// reply that's no reply): said by valid codes alone, never the
    /// server's words, which may echo the password.
    #[test]
    fn a_refusal_keeps_no_server_words() {
        for (answer, code) in [("535 5.7.8 SENTINEL-7Q", "535 5.7.8"), ("535 4.7.8 SENTINEL-7Q", "535"), ("334 SENTINEL-7Q", "334"), ("5x5 SENTINEL-7Q", ""), ("SENTINEL-7Q", "")] {
            let at = standin::scripted("220 ready\r\n", move |line| if line.starts_with("EHLO") { "250-hello\r\n250 AUTH PLAIN\r\n".to_owned() } else { format!("{answer}\r\n") });
            let f = check_at(&Submission::Plain(at), "me", &Auth::Password("SENTINEL-7Q".into()), "Example").unwrap_err();
            assert!(!format!("{f:?}").contains("SENTINEL"), "the server's words kept: {f:?}");
            if !code.is_empty() {
                assert_eq!((f.trouble, f.said.as_str()), (Trouble::SignIn, code), "{answer}");
            }
        }
    }

    #[test]
    fn dots_and_lines() {
        assert_eq!(stuffed(b".hidden\nplain\r\n..two\n"), b"..hidden\r\nplain\r\n...two\r\n.\r\n");
        assert_eq!(stuffed(b"no end"), b"no end\r\n.\r\n");
    }

    /// Sent through the stand-in: signed in (an app password, a Google
    /// token), each recipient told, the message as it was written, its
    /// dots undone; a wrong password and a stale token said plainly.
    #[test]
    fn sends_through_the_standin() {
        let smtp = standin::Smtp::start();
        let at = Submission::Plain(smtp.address());
        let me = Account { provider: Provider::Fastmail, address: "ada@example.org".into() };
        let msg = b"From: ada@example.org\r\nTo: bob@example.com\r\nSubject: Hi\r\n\r\n.a dot first\r\nBye\r\n";
        send_at(&at, &me, &Auth::Password("app pass".into()), "ada@example.org", &["bob@example.com".into(), "cy@example.net".into()], msg).unwrap();
        let sent = smtp.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].user.as_str(), sent[0].from.as_str()), ("ada@example.org", "ada@example.org"));
        assert_eq!(sent[0].to, ["bob@example.com", "cy@example.net"]);
        assert_eq!(sent[0].data, String::from_utf8_lossy(msg));
        let gmail = Account { provider: Provider::Gmail, address: "ada@example.com".into() };
        send_at(&at, &gmail, &Auth::Token(standin::TOKEN.into()), "ada@example.com", &["bob@example.com".into()], msg).unwrap();
        assert_eq!(smtp.sent()[1].user, "ada@example.com");
        let e = send_at(&at, &me, &Auth::Password("wrong".into()), "ada@example.org", &["bob@example.com".into()], msg).unwrap_err();
        // (Only the codes of the refusal kept: its words may echo what
        // was sent.)
        assert!(e.starts_with("Fastmail didn’t take the account’s sign-in for sending (535 5.7.8)"), "{e}");
        assert!(!e.contains("accepted") && !e.contains("credentials") && !e.contains("failed"), "{e}");
        let e = send_at(&at, &gmail, &Auth::Token("stale".into()), "ada@example.com", &["bob@example.com".into()], msg).unwrap_err();
        assert!(e.starts_with("Gmail didn’t take"), "{e}");
        assert_eq!(smtp.sent().len(), 2, "nothing sent without signing in");
        // An envelope address with a line break (a command of its own
        // after it) or brackets: refused before anything's written.
        let before = smtp.sent().len();
        for bad in ["bob@example.com>\r\nRCPT TO:<eve@example.net", "bob@example.com\nDATA", "<bob@example.com>", "bob example.com"] {
            let e = send_at(&at, &me, &Auth::Password("app pass".into()), "ada@example.org", &[bad.into()], msg).unwrap_err();
            assert!(e.contains("isn’t an address"), "{e}");
        }
        assert!(send_at(&at, &me, &Auth::Password("app pass".into()), "ada@example.org\r\nRSET", &["bob@example.com".into()], msg).is_err());
        assert_eq!(smtp.sent().len(), before);
        // Plain words only to this computer: a stand-in somewhere else
        // is never spoken to.
        let e = send_at(&Submission::Plain("192.0.2.1:25".into()), &me, &Auth::Password("app pass".into()), "ada@example.org", &["bob@example.com".into()], msg).unwrap_err();
        assert!(e.contains("isn’t this computer"), "{e}");
        assert!(crate::loopback("127.0.0.1") && crate::loopback("[::1]") && crate::loopback("localhost") && !crate::loopback("smtp.example.com"));
    }

    /// Servers that differ: one offering only AUTH LOGIN is signed in to
    /// with it; a message bigger than SIZE says is refused before it goes,
    /// in words with both sizes; a non-ASCII address without SMTPUTF8 is
    /// refused.
    #[test]
    fn servers_that_differ() {
        let smtp = standin::Smtp::start();
        smtp.auth("LOGIN");
        smtp.size(1000);
        let at = Submission::Plain(smtp.address());
        let me = Account { provider: Provider::Fastmail, address: "ada@example.org".into() };
        let pass = Auth::Password("app pass".into());
        let msg = b"Subject: Hi\r\n\r\nshort\r\n";
        send_at(&at, &me, &pass, "ada@example.org", &["bob@example.com".into()], msg).unwrap();
        assert_eq!(smtp.sent()[0].user, "ada@example.org");
        assert!(smtp.said().iter().any(|c| c == "AUTH LOGIN"), "{:?}", smtp.said());
        let big = vec![b'x'; 5000];
        let e = send_at(&at, &me, &pass, "ada@example.org", &["bob@example.com".into()], &big).unwrap_err();
        assert!(e.contains("is 5 KB") && e.contains("takes at most 1 KB"), "{e}");
        let e = send_at(&at, &me, &pass, "ada@example.org", &["jörg@example.de".into()], msg).unwrap_err();
        assert!(e.contains("SMTPUTF8"), "{e}");
        assert_eq!(smtp.sent().len(), 1);
    }

    /// STARTTLS on 587 is required: a server that doesn't offer it is left
    /// before any password is sent, and one that says more right after its
    /// go-ahead (bytes that weren't said over TLS) is left too.
    #[test]
    fn starttls_is_required_and_strict() {
        let smtp = standin::Smtp::start();
        let port: u16 = smtp.address().rsplit_once(':').unwrap().1.parse().unwrap();
        let at = Submission::Remote(SmtpEndpoint { host: "127.0.0.1".into(), port, security: Security::StartTls, pinned: None });
        let e = check_at(&at, "ada@example.org", &Auth::Password("x".into()), "example").unwrap_err();
        assert_eq!(e.trouble, Trouble::NoStartTls, "{e}");
        smtp.starttls(true);
        let e = check_at(&at, "ada@example.org", &Auth::Password("x".into()), "example").unwrap_err();
        assert!(e.why.contains("spoke before TLS began"), "{e}");
        assert!(!smtp.said().iter().any(|c| c.starts_with("AUTH")), "a password sent before TLS: {:?}", smtp.said());
    }
}
