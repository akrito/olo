//! Add an IMAP Account: the dialog the IMAP tab opens (`imap.rs`), for a
//! new account or, filled in, for one to change. Every field is there
//! from the start and none comes or goes, so the dialog is as tall in
//! every state (Michael, 2026-12-12: the form that grew with each step
//! made the window jump). Its one status block, three lines at the top of
//! Servers, says whatever there is to say: what Olo is asking, where the
//! settings came from, or the one thing to put right (the field it's
//! about framed in red).
//!
//! Continue finds the address's servers (`olo_mail::discover`, on a
//! worker, each step told and Stop heard); nothing is signed in to then.
//! Add Account signs in to both servers (`olo_mail::servers::try_servers`,
//! nothing sent), and only then is the password kept in the login keyring
//! and the account in Mail's list, which the tab follows. A certificate
//! the system doesn't vouch for is asked about in an alert over the
//! dialog, its fingerprint shown, Cancel its default button.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use olo_kit::{
    Child, ClickEvent, Cx, Element, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, SharedString, Styled as _, View, WindowHandle, WindowOptions, canvas, div, metrics as m,
    px, style, theme,
    widgets::{BBox, Button, MenuField, StringView, TextControl, TextField, TextFieldEvent, button_width, divider_for, text_field},
    words,
};
use olo_mail::{
    Endpoint, ImapAccount, Security, SentCopy, Servers, SmtpEndpoint, Trouble,
    cert::Untrusted,
    discover::{self, Found, Source, Step},
    servers::{self, Refused},
};
use olo_sync::Mutex;

/// How wide the dialog is: the two servers side by side.
pub const WIDTH: f32 = 640.0;

/// One dialog at a time.
static OPEN: Mutex<Option<WindowHandle<ImapDialog>>> = Mutex::new(None);

/// The dialog opened, for a new account (None) or to change the one of
/// that id; raised where it's open already.
pub fn open(editing: Option<String>) {
    let mut slot = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(w) = slot.as_ref().filter(|w| w.is_open()) {
        olo_kit::raise(Some(w));
        return;
    }
    let options = options(editing.is_some());
    *slot = Some(olo_kit::open_window(options, move |cx| ImapDialog::new(editing, cx)));
}

/// The dialog's window: as tall as what it shows, which is the same in
/// every state.
pub(crate) fn options(editing: bool) -> WindowOptions {
    let title = if editing { "Edit IMAP Account" } else { "Add an IMAP Account" };
    WindowOptions { fixed: true, ..WindowOptions::new(words::tr(title), WIDTH, 120.0).dialog() }
}

/// The states the layout lint draws the dialog in.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MadeUp {
    Start,
    Looking,
    Found,
    WrongPort,
    Elsewhere,
    Trying,
    Editing,
}

#[cfg(test)]
impl MadeUp {
    pub(crate) const ALL: [MadeUp; 7] = [MadeUp::Start, MadeUp::Looking, MadeUp::Found, MadeUp::WrongPort, MadeUp::Elsewhere, MadeUp::Trying, MadeUp::Editing];
}

/// One of the two servers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Which {
    Incoming,
    Outgoing,
}

/// One of a server's fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Host,
    Port,
    User,
}

/// Which field a problem is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Address,
    Password,
    Server(Which, Part),
}

/// A server's three fields: its name, its port, and the user name it
/// takes.
struct ServerFields {
    host: Child<TextField>,
    port: Child<TextField>,
    user: Child<TextField>,
}

impl ServerFields {
    fn of(&self, part: Part) -> &Child<TextField> {
        match part {
            Part::Host => &self.host,
            Part::Port => &self.port,
            Part::User => &self.user,
        }
    }

    fn all(&self) -> [&Child<TextField>; 3] {
        [&self.host, &self.port, &self.user]
    }
}

/// Where the dialog is.
#[derive(Clone, Debug, PartialEq)]
enum Stage {
    /// The account typed; Continue finds its servers.
    Start,
    /// Finding them.
    Looking,
    /// The servers there to check (found, typed or the account's own);
    /// Add Account (Save) signs in.
    Ready,
    /// Signing in to both: Stop goes back to Ready.
    Trying,
    /// Both took it: the password and the account being kept.
    Saving,
    /// The address is set up elsewhere: its Integrations tab.
    Elsewhere(String),
}

impl Stage {
    /// Waiting on a worker: every field and the default button off.
    fn busy(&self) -> bool {
        matches!(self, Stage::Looking | Stage::Trying | Stage::Saving)
    }
}

/// What the status block says: a line, and below it why or what next.
#[derive(Clone, Debug, Default, PartialEq)]
struct Status {
    main: String,
    sub: String,
    /// A problem: the first line in error red.
    wrong: bool,
}

impl Status {
    fn said(main: impl Into<String>, sub: impl Into<String>) -> Status {
        Status { main: main.into(), sub: sub.into(), wrong: false }
    }

    /// Before anything's done.
    fn start() -> Status {
        Status::said(words::tr("Type the address and password, then click Continue."), words::tr("Olo looks up the servers. Nothing is sent to them until you add the account."))
    }

    /// Finding the servers, at `step`.
    fn looking(step: &str) -> Status {
        Status::said(step, words::tr("Nothing is sent to them yet."))
    }

    /// Servers found: where, and what to do next.
    fn found(from: &Source, provider: Option<&str>, app_passwords: bool) -> Status {
        let sub = match provider {
            Some(p) if app_passwords => olo_kit::tr!("{} needs an app password for Olo. Make an App Password opens the page where you create one.", p),
            _ => words::tr("Check them, then add the account. Nothing has been sent to them yet.").into(),
        };
        Status::said(source(from), sub)
    }

    /// Signing in to both, starting with `host`.
    fn trying(host: &str) -> Status {
        Status::said(olo_kit::tr!("Signing in to {}…", host), words::tr("Olo signs in to both servers and signs out again. No mail is sent."))
    }

    /// An account kept, opened to change.
    fn editing() -> Status {
        Status::said(words::tr("Change what you need, then save."), words::tr("Olo signs in to both servers again before it keeps the change."))
    }

    /// An address set up on another tab.
    fn elsewhere(provider: &str, tab: &str) -> Status {
        Status::said(olo_kit::tr!("{} accounts are set up on the {} tab.", provider, tab), words::tr("That tab connects the account to Mail and Calendar with its own sign-in."))
    }
}

/// A step of finding the servers, in words.
fn step_said(step: &Step) -> String {
    match step {
        Step::Asking(d) => olo_kit::tr!("Asking {} for its mail settings…", d),
        Step::MailServers(d) => olo_kit::tr!("Looking up {}’s mail servers…", d),
        Step::Guessing(d) => olo_kit::tr!("Trying the usual server names at {}…", d),
    }
}

pub enum DialogMsg {
    Step(Step),
    Found(Found),
    /// Both servers tried, for the try of that number (None: no
    /// password, typed or kept). One stopped since is let go of.
    Tried(u64, Option<Result<usize, Refused>>),
    /// The account and its password kept, or why not.
    Kept(Result<(), String>),
    /// The certificate asked about: trusted, or not.
    Trust(Untrusted, bool),
}

pub struct ImapDialog {
    name: Child<TextField>,
    address: Child<TextField>,
    password: Child<TextField>,
    incoming: ServerFields,
    outgoing: ServerFields,
    security: Security,
    stage: Stage,
    status: Status,
    /// What the status block said before a problem took it.
    before: Status,
    wrong: Option<Field>,
    /// The account changed (its id), where it's one kept.
    editing: Option<String>,
    /// Who keeps a copy of what's sent, and the certificates trusted for
    /// each server, as found or kept.
    sent_copy: SentCopy,
    pinned: (Option<String>, Option<String>),
    /// Where its provider makes app passwords.
    app_passwords: Option<String>,
    stop: Arc<AtomicBool>,
    /// Which try at signing in is the one waited for: Stop moves it on,
    /// so the answer of one stopped is let go of when it comes.
    attempt: u64,
}

/// The fields' labels, for where their text begins.
const LABELS: [&str; 4] = ["Name:", "Address:", "Password:", "User name:"];

impl ImapDialog {
    fn new(editing: Option<String>, cx: &mut Cx<Self>) -> ImapDialog {
        // (Literals, so the hints are said in the person's language.)
        let field = |cx: &mut Cx<Self>, name: &'static str, hint: &'static str, password: bool| {
            // (The servers' columns are narrow: a long host or user name
            // ends in an ellipsis while its field is idle.)
            let narrow = name.ends_with("server") || name.ends_with("user name");
            let f = text_field(cx, |f| {
                let f = f.name(name).hint(hint).password(password);
                if narrow { f.may_shorten() } else { f }
            });
            cx.subscribe(&f, |v: &mut ImapDialog, e: &TextFieldEvent, cx| match e {
                TextFieldEvent::Entered => v.go(cx),
                TextFieldEvent::Changed => {
                    // (What was wrong is put right as it's typed over:
                    // what the block said before it comes back.)
                    if v.status.wrong && !v.stage.busy() {
                        v.status = std::mem::take(&mut v.before);
                        v.wrong = None;
                    }
                    // (Another address may be set up here after all.)
                    if matches!(v.stage, Stage::Elsewhere(_)) {
                        v.stage = Stage::Start;
                        v.status = Status::start();
                        v.enable(cx);
                    }
                    cx.invalidate();
                }
                _ => {}
            });
            f
        };
        let name = field(cx, "Name", "mailbox.org", false);
        let address = field(cx, "Address", "you@example.org", false);
        let password = field(cx, "Password", "the account’s password or an app password", true);
        let incoming = ServerFields { host: field(cx, "Incoming server", "", false), port: field(cx, "Incoming port", "", false), user: field(cx, "Incoming user name", "", false) };
        let outgoing = ServerFields { host: field(cx, "Outgoing server", "", false), port: field(cx, "Outgoing port", "", false), user: field(cx, "Outgoing user name", "", false) };
        let mut d = ImapDialog {
            name,
            address,
            password,
            incoming,
            outgoing,
            security: Security::Tls,
            stage: Stage::Start,
            status: Status::start(),
            before: Status::default(),
            wrong: None,
            editing: None,
            sent_copy: SentCopy::Detect,
            pinned: (None, None),
            app_passwords: None,
            stop: Arc::new(AtomicBool::new(false)),
            attempt: 0,
        };
        let kept = editing.as_ref().and_then(|id| servers::imap_accounts().into_iter().find(|a| a.account().is(id)));
        match kept {
            Some(a) => {
                d.editing = editing;
                d.name.update(cx, |f, cx| f.set_text(a.name.clone(), cx));
                d.address.update(cx, |f, cx| f.set_text(a.address.clone(), cx));
                d.password.update(cx, |f, cx| f.set_hint(words::tr("unchanged: the one in the keyring"), cx));
                d.fill(&a.servers, cx);
                d.stage = Stage::Ready;
                d.status = Status::editing();
                d.name.focus(cx);
            }
            None => d.address.focus(cx),
        }
        d.enable(cx);
        d
    }

    /// The dialog in one of [`MadeUp`]'s states, with no network and
    /// no keyring.
    #[cfg(test)]
    pub(crate) fn made_up(state: MadeUp, cx: &mut Cx<Self>) -> Self {
        let mut d = ImapDialog::new(None, cx);
        let address = "ada.lovelace@analytical-engine.example";
        d.address.update(cx, |f, cx| f.set_text(address, cx));
        let found = Servers {
            imap: Endpoint { host: "imap.analytical-engine.example".into(), port: servers::IMAPS, pinned: None },
            smtp: SmtpEndpoint { host: "smtp.analytical-engine.example".into(), port: servers::SUBMISSION, security: Security::StartTls, pinned: None },
            username: address.into(),
            smtp_username: None,
            sent_copy: SentCopy::Detect,
        };
        match state {
            MadeUp::Start => {}
            MadeUp::Looking => {
                d.stage = Stage::Looking;
                d.status = Status::looking(&step_said(&Step::Asking("autoconfig.analytical-engine.example".into())));
            }
            MadeUp::Found | MadeUp::WrongPort | MadeUp::Trying | MadeUp::Editing => {
                d.fill(&found, cx);
                d.name.update(cx, |f, cx| f.set_text("Analytical Engine", cx));
                d.stage = Stage::Ready;
                d.app_passwords = Some("https://example.org/app-passwords".into());
                d.status = Status::found(&Source::MailServers("analytical-engine.example".into(), "mailbox.org".into()), Some("mailbox.org"), true);
                match state {
                    // (As Add Account finds it: `typed` says the problem.)
                    MadeUp::WrongPort => {
                        d.incoming.port.update(cx, |f, cx| f.set_text("143", cx));
                        let _ = d.typed(cx);
                    }
                    MadeUp::Trying => {
                        d.stage = Stage::Trying;
                        d.status = Status::trying(&found.imap.host);
                    }
                    MadeUp::Editing => {
                        d.editing = Some("imap:ada.lovelace@analytical-engine.example".into());
                        d.status = Status::editing();
                    }
                    _ => {}
                }
            }
            MadeUp::Elsewhere => {
                d.address.update(cx, |f, cx| f.set_text("ada@fastmail.example", cx));
                d.stage = Stage::Elsewhere("Fastmail".into());
                d.status = Status::elsewhere("Fastmail", "Fastmail");
            }
        }
        d.enable(cx);
        d
    }

    fn text(&self, f: &Child<TextField>, cx: &Cx<Self>) -> String {
        f.read(cx).text().trim().to_owned()
    }

    /// The server fields filled in from `servers`.
    fn fill(&mut self, servers: &Servers, cx: &mut Cx<Self>) {
        let set = |f: &Child<TextField>, text: String, cx: &mut Cx<Self>| f.update(cx, |f, cx| f.set_text(text, cx));
        set(&self.incoming.host, servers.imap.host.clone(), cx);
        set(&self.incoming.port, servers.imap.port.to_string(), cx);
        set(&self.incoming.user, servers.username.clone(), cx);
        set(&self.outgoing.host, servers.smtp.host.clone(), cx);
        set(&self.outgoing.port, servers.smtp.port.to_string(), cx);
        set(&self.outgoing.user, servers.smtp_user().to_owned(), cx);
        self.security = servers.smtp.security;
        self.sent_copy = servers.sent_copy;
        self.pinned = (servers.imap.pinned.clone(), servers.smtp.pinned.clone());
    }

    /// Each field on or off, as the stage has them.
    fn enable(&self, cx: &mut Cx<Self>) {
        let account = !self.stage.busy();
        let servers = self.stage == Stage::Ready;
        for f in [&self.name, &self.address, &self.password] {
            f.update(cx, |f, cx| f.set_enabled(account, cx));
        }
        for f in self.incoming.all().into_iter().chain(self.outgoing.all()) {
            f.update(cx, |f, cx| f.set_enabled(servers, cx));
        }
    }

    /// Return, or the default button: whatever it says now.
    fn go(&mut self, cx: &mut Cx<Self>) {
        match self.stage.clone() {
            Stage::Start => self.look(cx),
            Stage::Ready => self.try_servers(cx),
            Stage::Elsewhere(tab) => {
                olo_kit::app_menu::open_settings(&format!("integrations/{tab}"));
                cx.close_window();
            }
            Stage::Looking | Stage::Trying | Stage::Saving => {}
        }
        cx.invalidate();
    }

    fn problem(&mut self, field: Option<Field>, main: impl Into<String>, sub: impl Into<String>) {
        if !self.status.wrong {
            self.before = std::mem::take(&mut self.status);
        }
        self.status = Status { main: main.into(), sub: sub.into(), wrong: true };
        self.wrong = field;
    }

    /// Continue: the address's servers looked for, on a worker.
    fn look(&mut self, cx: &mut Cx<Self>) {
        let address = self.text(&self.address, cx);
        if !address.contains('@') || !address.rsplit_once('@').is_some_and(|(l, d)| !l.is_empty() && d.contains('.')) {
            self.problem(Some(Field::Address), words::tr("Type the whole address."), words::tr("It looks like name@example.org."));
            return;
        }
        if self.password.read(cx).text().is_empty() {
            self.problem(Some(Field::Password), words::tr("Type the account’s password."), words::tr("Some providers need an app password for Olo instead. Their help pages explain how."));
            return;
        }
        self.stage = Stage::Looking;
        self.status = Status::looking(&olo_kit::tr!("Looking for {}’s mail servers…", address));
        self.stop = Arc::new(AtomicBool::new(false));
        self.enable(cx);
        let (stop, send) = (self.stop.clone(), cx.messenger());
        std::thread::spawn(move || {
            let net = discover::Net::real();
            let found = discover::discover(&address, &net, &stop, &mut |step| {
                send.send(DialogMsg::Step(step));
            });
            send.send(DialogMsg::Found(found));
        });
    }

    /// What's typed, as servers: None, and the problem said, where a field
    /// can't be.
    fn typed(&mut self, cx: &Cx<Self>) -> Option<Servers> {
        let (in_host, out_host) = (self.text(&self.incoming.host, cx), self.text(&self.outgoing.host, cx));
        let port = |f: &Child<TextField>| f.read(cx).text().trim().parse::<u16>().ok().filter(|p| *p > 0);
        let (in_port, out_port) = (port(&self.incoming.port), port(&self.outgoing.port));
        let (in_user, out_user) = (self.text(&self.incoming.user, cx), self.text(&self.outgoing.user, cx));
        let at = Field::Server;
        if in_host.is_empty() {
            self.problem(Some(at(Which::Incoming, Part::Host)), words::tr("Type the incoming server."), words::tr("Your provider’s help pages name it. It often starts with “imap.”"));
            return None;
        }
        let Some(in_port) = in_port else {
            self.problem(Some(at(Which::Incoming, Part::Port)), words::tr("Type the incoming server’s port."), words::tr("IMAP over TLS is on port 993."));
            return None;
        };
        // (Proton Bridge on this computer takes 143 and is spoken to in
        // plain text: only a server elsewhere would want STARTTLS there.)
        if in_port == 143 && !olo_mail::loopback(&in_host) {
            self.problem(
                Some(at(Which::Incoming, Part::Port)),
                words::tr("Port 143 wants STARTTLS, which Olo doesn’t use for IMAP."),
                words::tr("Use port 993, where servers take IMAP over TLS from the start."),
            );
            return None;
        }
        if out_host.is_empty() {
            self.problem(Some(at(Which::Outgoing, Part::Host)), words::tr("Type the outgoing server."), words::tr("Your provider’s help pages name it. It often starts with “smtp.”"));
            return None;
        }
        let Some(out_port) = out_port else {
            self.problem(Some(at(Which::Outgoing, Part::Port)), words::tr("Type the outgoing server’s port."), words::tr("465 with TLS, or 587 with STARTTLS."));
            return None;
        };
        if in_user.is_empty() {
            self.problem(Some(at(Which::Incoming, Part::User)), words::tr("Type the user name the incoming server takes."), words::tr("Most take the whole address."));
            return None;
        }
        let username = in_user;
        let out_user = if out_user.is_empty() { username.clone() } else { out_user };
        Some(Servers {
            imap: Endpoint { host: in_host, port: in_port, pinned: self.pinned.0.clone() },
            smtp: SmtpEndpoint { host: out_host, port: out_port, security: self.security, pinned: self.pinned.1.clone() },
            smtp_username: (out_user != username).then_some(out_user),
            username,
            sent_copy: self.sent_copy,
        })
    }

    /// What gives the password to sign in with, on a worker: the one
    /// typed, or, changing an account and none typed, the one kept
    /// (the keyring is asked off the UI thread). None where there's
    /// neither to ask.
    fn password_of(&self, cx: &Cx<Self>) -> Option<impl FnOnce() -> Option<String> + Send + 'static> {
        let typed = self.password.read(cx).text().to_owned();
        let kept = self.editing.clone();
        if typed.is_empty() && kept.is_none() {
            return None;
        }
        Some(move || if typed.is_empty() { kept.as_deref().and_then(olo_mail::password) } else { Some(typed) })
    }

    /// Add Account (Save): both servers signed in to, on a worker.
    fn try_servers(&mut self, cx: &mut Cx<Self>) {
        let Some(servers) = self.typed(cx) else { return };
        let Some(password) = self.password_of(cx) else {
            self.problem(Some(Field::Password), words::tr("Type the account’s password."), words::tr("Olo signs in with it to check the servers."));
            return;
        };
        self.stage = Stage::Trying;
        // (What it said before, for a refusal to keep.)
        if !self.status.wrong {
            self.before = self.status.clone();
        }
        self.status = Status::trying(&servers.imap.host);
        self.wrong = None;
        self.enable(cx);
        self.attempt += 1;
        let attempt = self.attempt;
        cx.work(move || password().map(|p| servers::try_servers(&servers, &p)), move |r| DialogMsg::Tried(attempt, r));
    }

    /// Stop while signing in: back to the servers as they were, the
    /// answer let go of when it comes (each server is left by itself
    /// within its time to answer, nothing sent to it).
    fn stop_trying(&mut self, cx: &mut Cx<Self>) {
        if self.stage != Stage::Trying {
            return;
        }
        self.attempt += 1;
        self.stage = Stage::Ready;
        self.status = std::mem::take(&mut self.before);
        self.enable(cx);
        cx.invalidate();
    }

    /// Both servers took it: the password kept, the account listed.
    fn keep(&mut self, cx: &mut Cx<Self>) {
        let Some(servers) = self.typed(cx) else { return };
        let address = self.text(&self.address, cx);
        let name = Some(self.text(&self.name, cx)).filter(|n| !n.is_empty()).unwrap_or_else(|| address.rsplit_once('@').map_or(address.clone(), |(_, d)| d.to_owned()));
        let account = ImapAccount { name, address, servers };
        let Some(password) = self.password_of(cx) else { return };
        let was = self.editing.clone();
        self.stage = Stage::Saving;
        self.enable(cx);
        cx.work(
            move || {
                let password = password().ok_or_else(|| words::tr("Its password isn’t in the keyring. Edit the account and type it again.").to_owned())?;
                olo_mail::keep_account_password(&account.account(), &password)?;
                // (Its address changed: the account of the old one let go of,
                // and its password with it.)
                if let Some(w) = &was
                    && !account.account().is(w)
                {
                    servers::remove_imap_account(w).map_err(|e| e.to_string())?;
                }
                servers::keep_imap_account(account).map_err(|e| e.to_string())
            },
            DialogMsg::Kept,
        );
    }

    /// The certificate of a server the system doesn't vouch for, asked
    /// about over the dialog: Cancel the default, so Return never trusts
    /// one.
    fn ask_trust(&mut self, u: Untrusted, cx: &mut Cx<Self>) {
        // (As 2027-03-14 in every language: strftime's month names are
        // English.)
        let until = jiff::Timestamp::from_second(u.not_after).map(|t| t.strftime("%Y-%m-%d").to_string()).unwrap_or_default();
        let mut message = match &u.was {
            Some(was) => format!(
                "{}\n\n{}",
                olo_kit::tr!(
                    "The certificate of {} has changed since you trusted it. Trust the new one only if you know why it changed, for example because you renewed it yourself. Otherwise someone may be intercepting the connection.",
                    u.host
                ),
                olo_kit::tr!("Previous fingerprint: {}", Untrusted::shown(was))
            ),
            None => olo_kit::tr!(
                "{} shows a certificate that your system doesn’t trust. Trust it only if you know the certificate belongs to this server, for example because you run the server yourself.",
                u.host
            ),
        };
        message.push_str(&format!("\n\n{}: {}\n{}: {}", words::tr("Issued to"), u.subject, words::tr("Issued by"), u.issuer));
        if !until.is_empty() {
            message.push_str(&format!("\n{}: {until}", words::tr("Valid until")));
        }
        message.push_str(&format!("\nSHA-256: {}", Untrusted::shown(&u.sha256)));
        let send = cx.messenger();
        let _ = olo_kit::widgets::open_alert(cx, "Trust This Certificate?", "warning", &message, &["Trust This Certificate", "Cancel"], move |chosen, _| {
            send.send(DialogMsg::Trust(u.clone(), *chosen == Some(0)));
        });
    }
}

/// Where servers were found, in words.
fn source(from: &Source) -> String {
    match from {
        Source::Known => words::tr("Found in Olo’s list of providers.").into(),
        Source::Domain(d) => olo_kit::tr!("Found in {}’s own mail settings.", d),
        Source::MailServers(d, at) => olo_kit::tr!("{} keeps its mail at {}. These are that provider’s servers.", d, at),
        Source::Dns(d) => olo_kit::tr!("Found in {}’s DNS.", d),
        Source::Guessed => words::tr("Found by trying the usual server names.").into(),
    }
}

impl View for ImapDialog {
    type Message = DialogMsg;

    fn window_closing(&mut self, _: &mut Cx<Self>) {
        // (A search under way stops with the window, however it's closed.)
        self.stop.store(true, Ordering::SeqCst);
    }

    fn message(&mut self, message: DialogMsg, cx: &mut Cx<Self>) {
        match message {
            DialogMsg::Step(step) if self.stage == Stage::Looking => self.status.main = step_said(&step),
            DialogMsg::Step(_) => {}
            DialogMsg::Found(_) if self.stage != Stage::Looking => {}
            DialogMsg::Found(found) => {
                self.stage = Stage::Ready;
                match found {
                    Found::Servers { servers, from, provider, app_passwords } => {
                        self.fill(&servers, cx);
                        if self.text(&self.name, cx).is_empty()
                            && let Some(p) = &provider
                        {
                            let p = p.clone();
                            self.name.update(cx, |f, cx| f.set_text(p, cx));
                        }
                        self.status = Status::found(&from, provider.as_deref(), app_passwords.is_some());
                        self.app_passwords = app_passwords;
                    }
                    Found::Tab { provider, tab } => {
                        self.status = Status::elsewhere(&provider, &tab);
                        self.stage = Stage::Elsewhere(tab);
                    }
                    Found::SignIn { provider, with } => {
                        self.stage = Stage::Start;
                        self.problem(
                            Some(Field::Address),
                            olo_kit::tr!("{} needs a {} sign-in, which Olo doesn’t have yet.", provider, with),
                            words::tr("Until it does, Mail can’t read this account."),
                        );
                    }
                    Found::Nothing => {
                        let address = self.text(&self.address, cx);
                        self.fill(
                            &Servers {
                                imap: Endpoint { host: String::new(), port: servers::IMAPS, pinned: None },
                                smtp: SmtpEndpoint { host: String::new(), port: servers::SUBMISSIONS, security: Security::Tls, pinned: None },
                                username: address,
                                smtp_username: None,
                                sent_copy: SentCopy::Detect,
                            },
                            cx,
                        );
                        self.status = Status::said(words::tr("Olo couldn’t find this address’s servers."), words::tr("Type them below. Your provider’s help pages list them."));
                        self.incoming.host.focus(cx);
                    }
                    Found::Stopped => {
                        self.stage = Stage::Start;
                        self.status = Status::start();
                    }
                }
                self.enable(cx);
            }
            DialogMsg::Tried(attempt, _) if attempt != self.attempt || self.stage != Stage::Trying => {}
            DialogMsg::Tried(_, Some(Ok(_))) => self.keep(cx),
            DialogMsg::Tried(_, None) => {
                self.stage = Stage::Ready;
                self.enable(cx);
                self.status = std::mem::take(&mut self.before);
                self.problem(Some(Field::Password), words::tr("Type the account’s password."), words::tr("Its password isn’t in the keyring. Edit the account and type it again."));
            }
            DialogMsg::Kept(Ok(())) => {
                self.password.update(cx, |f, cx| f.clear_secret(cx));
                cx.close_window();
            }
            DialogMsg::Kept(Err(e)) => {
                self.stage = Stage::Ready;
                self.enable(cx);
                self.status = std::mem::take(&mut self.before);
                self.problem(None, words::tr("Olo couldn’t save the account."), crate::integrations::sentence(&e));
            }
            DialogMsg::Tried(_, Some(Err(refused))) => {
                self.stage = Stage::Ready;
                self.enable(cx);
                self.status = std::mem::take(&mut self.before);
                if let Some(u) = refused.untrusted() {
                    self.problem(None, olo_kit::tr!("{}’s certificate isn’t one your system trusts.", u.host), words::tr("Nothing was sent to it."));
                    self.ask_trust(u, cx);
                } else {
                    let (which, main) = match refused {
                        Refused::Imap(_) => (Which::Incoming, words::tr("Olo couldn’t sign in to the incoming server.")),
                        Refused::Smtp(_) => (Which::Outgoing, words::tr("Olo couldn’t sign in to the outgoing server.")),
                    };
                    let field = match refused.failed().trouble {
                        Trouble::NotFound | Trouble::Unreachable => Some(Field::Server(which, Part::Host)),
                        Trouble::WantsStartTls | Trouble::NoStartTls | Trouble::Tls => Some(Field::Server(which, Part::Port)),
                        Trouble::SignIn => Some(Field::Password),
                        Trouble::Certificate | Trouble::Other => None,
                    };
                    self.problem(field, main, crate::imap::said(refused.failed()));
                }
            }
            DialogMsg::Trust(u, yes) => {
                if yes {
                    // (Pinned for the server that showed it: either or both.)
                    if self.text(&self.incoming.host, cx).eq_ignore_ascii_case(&u.host) {
                        self.pinned.0 = Some(u.sha256.clone());
                    }
                    if self.text(&self.outgoing.host, cx).eq_ignore_ascii_case(&u.host) {
                        self.pinned.1 = Some(u.sha256.clone());
                    }
                    self.try_servers(cx);
                }
            }
        }
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        let divider = divider_for(&LABELS);
        let wrong = self.wrong;
        let control = |cx: &Cx<Self>, f: &Child<TextField>, label: &'static str, which: Field| TextControl::new(cx, f).label(label).divider(divider).error(wrong == Some(which));
        let busy = self.stage.busy();

        let account = BBox::new("Account")
            .child(TextControl::new(cx, &self.name).label("Name:").divider(divider))
            .child(control(cx, &self.address, "Address:", Field::Address))
            .child(control(cx, &self.password, "Password:", Field::Password))
            .child(div().pl(px(divider)).child(
                StringView::new("Many providers need an app password for Olo instead of your account password. Olo keeps the password in your login keyring.").dim(true).wrap(true).small(true),
            ));

        // The status block: a line, and two for why, the same height whatever
        // they say.
        let line = style::line_row(style::PLAIN_SIZE);
        let ink = if self.status.wrong { style::c(p.failure) } else { style::c(p.panel_text) };
        let spin = style::SPINNER_SIZE;
        let mark: Element = if busy {
            canvas(move |g, b| style::spinner(g, b.center(), spin / 2.0, style::c(theme::palette().panel_text))).w(px(spin)).h(px(spin)).flex_shrink_0().into_element()
        } else {
            div().into_element()
        };
        let stop = self.stop.clone();
        let action: Element = if self.stage == Stage::Looking {
            Button::new("Stop").id("imap-stop").on_click(move |_: &ClickEvent, _| stop.store(true, Ordering::SeqCst)).into_element()
        } else if self.stage == Stage::Trying {
            Button::new("Stop").id("imap-stop").on_click(cx.listener(|v: &mut ImapDialog, _: &ClickEvent, cx| v.stop_trying(cx))).into_element()
        } else if let (Some(url), Stage::Ready) = (self.app_passwords.clone(), &self.stage) {
            Button::new("Make an App Password…")
                .id("imap-app-password")
                .on_click(move |_: &ClickEvent, _| {
                    let _ = olo_xdg::open::open(&olo_xdg::open::Target::Url(url.clone()));
                })
                .into_element()
        } else {
            div().into_element()
        };
        // (The words flush with the fields' labels; the spinner on the
        // right, by Stop, so they don't move when it comes and goes.)
        let status = div()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(m::SPACING))
            .h(px(3.0 * line + m::TIGHT))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(StringView::new(SharedString::from(self.status.main.clone())).color(ink).cut(true))
                    .child(StringView::new(SharedString::from(self.status.sub.clone())).dim(true).wrap(true)),
            )
            .child(div().flex().flex_row().items_center().gap(px(m::SPACING)).child(mark).child(action));

        let column = |cx: &Cx<Self>, title: &'static str, fields: &ServerFields, which: Which, security: Element| {
            let control = |part: Part, label: &'static str| TextControl::new(cx, fields.of(part)).label(label).divider(divider).error(wrong == Some(Field::Server(which, part)));
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(m::STACK))
                .child(StringView::new(title.to_owned()).bold(true))
                .child(control(Part::Host, "Server:"))
                .child(control(Part::Port, "Port:"))
                .child(security)
                .child(control(Part::User, "User name:"))
        };
        // (Security said, not chosen: always TLS for IMAP, and none for a
        // server on this computer, Proton Bridge, which is spoken to in
        // plain text, IMAP and SMTP alike.)
        let said = |what: &'static str| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .h(px(m::CONTROL_HEIGHT))
                .child(div().w(px(divider)).flex_shrink_0().child(StringView::new("Security:").dim(self.stage != Stage::Ready)))
                .child(StringView::new(what).dim(self.stage != Stage::Ready))
                .into_element()
        };
        let here = |f: &Child<TextField>| olo_mail::loopback(&self.text(f, cx));
        let tls_always = said(if here(&self.incoming.host) { "None, on this computer" } else { "TLS, always" });
        let out_here = here(&self.outgoing.host);
        let options: Vec<SharedString> = vec!["TLS".into(), "STARTTLS".into()];
        let chosen = usize::from(self.security == Security::StartTls);
        let pick = cx.listener(|v: &mut ImapDialog, i: &usize, cx| {
            let now = if *i == 1 { Security::StartTls } else { Security::Tls };
            // (The port goes with it while it holds the other's.)
            let port = v.outgoing.port.read(cx).text().trim().parse::<u16>().ok();
            if port.is_none() || port == Some(v.security.port()) {
                let p = now.port().to_string();
                v.outgoing.port.update(cx, |f, cx| f.set_text(p, cx));
            }
            v.security = now;
            cx.invalidate();
        });
        let security = if out_here {
            said("None, on this computer")
        } else {
            MenuField::new("imap-security", options, chosen).label("Security:").divider(divider).enabled(self.stage == Stage::Ready).on_change(pick).into_element()
        };
        let servers = BBox::new("Servers").child(status).child(
            div().flex().flex_row().gap(px(m::SPACING * 2.0)).child(column(cx, "Incoming (IMAP)", &self.incoming, Which::Incoming, tls_always)).child(column(
                cx,
                "Outgoing (SMTP)",
                &self.outgoing,
                Which::Outgoing,
                security,
            )),
        );

        let default = match &self.stage {
            Stage::Start | Stage::Looking => words::tr("Continue").to_owned(),
            Stage::Elsewhere(tab) => olo_kit::tr!("Open the {} Tab", tab),
            _ if self.editing.is_some() => words::tr("Save").to_owned(),
            _ => words::tr("Add Account").to_owned(),
        };
        let bw = ["Cancel", "Continue", "Add Account"].iter().map(|b| button_width(b, false)).fold(0.0, f32::max);
        let footer = div()
            .flex()
            .flex_row()
            .justify_end()
            .gap(px(m::SPACING))
            .pt(px(m::TIGHT))
            .child(Button::new("Cancel").id("imap-cancel").min_width(bw).on_click(cx.listener(|v: &mut ImapDialog, _: &ClickEvent, cx| {
                v.stop.store(true, Ordering::SeqCst);
                cx.close_window();
            })))
            .child(Button::new(default).id("imap-go").default(true).enabled(!busy).min_width(bw).on_click(cx.listener(|v: &mut ImapDialog, _: &ClickEvent, cx| v.go(cx))));

        div()
            .p(px(m::WINDOW_INSET))
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .on_key_down(cx.listener(|v: &mut ImapDialog, e: &KeyDownEvent, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    v.stop.store(true, Ordering::SeqCst);
                    cx.close_window();
                }
            }))
            .child(account)
            .child(servers)
            .child(footer)
            .into_element()
    }
}
