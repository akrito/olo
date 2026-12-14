//! Integrations ▸ IMAP: Mail's accounts on any IMAP and SMTP server
//! (mailbox.org, Posteo, iCloud with an app password, a domain of one's
//! own), beside Google's and Fastmail's tabs. Named for its protocol, as
//! CalDAV's is. The tab lists the accounts and how each stands, problems
//! first, and keeps its height: an account is added or changed in a
//! dialog of its own (`imap_dialog.rs`). Each is tried when the tab is
//! first shown (not before: Integrations opened on another tab asks no
//! IMAP server anything) and on Check Again, on a worker: signed in to
//! both servers, nothing sent. The tab follows Mail's list of them (`olo_mail::servers`), so
//! one the dialog adds shows at once.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use olo_kit::{
    Cx, Element, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _, div, metrics as m, px, style, theme,
    widgets::{BBox, Button, Column, ColumnListView, ListModel, StringView, Tone, alert_card},
};
use olo_mail::{Failed, ImapAccount, Trouble, servers};
use olo_sync::Mutex;

use crate::{
    Msg, PanelView,
    form::Ui,
    integrations::{sentence, service},
};

/// How an account stands.
#[derive(Clone, Debug, PartialEq)]
enum Stands {
    Checking,
    /// Signed in to both servers: how many mailboxes it has.
    Connected(usize),
    /// Its password isn't in the keyring.
    NoPassword,
    Failed(Failed),
}

impl Stands {
    fn wrong(&self) -> bool {
        matches!(self, Stands::NoPassword | Stands::Failed(_))
    }
}

type Listed = Arc<Mutex<Option<Vec<(ImapAccount, Stands)>>>>;

pub struct State {
    /// The accounts and how each stands, problems first (None: not read
    /// yet).
    accounts: Listed,
    /// When they were last tried ("14:05").
    checked: Arc<Mutex<Option<String>>>,
    /// Which check is the one shown: a new one, or the tab going, moves
    /// it on, and a check whose number it no longer is stops and writes
    /// nothing more.
    round: Arc<AtomicU64>,
    list: ListModel,
    /// The account selected, by its id: the rows move as checks find
    /// problems, and Edit and Remove act on this account, not on a row.
    picked: Option<String>,
    /// Whether the tab has been shown, and its checks begun.
    started: bool,
    /// The account whose Remove is being confirmed: its id, and the save
    /// shown when it was asked ([`ImapAccount::revision`]), which alone is
    /// removed.
    removing: Option<(String, Option<String>)>,
    /// Why the last Remove failed, said under the list until the next.
    unremoved: Arc<Mutex<Option<String>>>,
    proxy: olo_kit::Proxy,
    /// Mail's list of IMAP accounts, followed.
    _watch: Option<olo_kit::watch::Watch>,
}

fn state_of(v: &mut PanelView) -> Option<&mut State> {
    crate::integrations::state_of(v).map(|i| &mut i.imap)
}

/// The problems first, the rest in the order they were added.
fn ordered(mut list: Vec<(ImapAccount, Stands)>) -> Vec<(ImapAccount, Stands)> {
    list.sort_by_key(|(_, s)| !s.wrong());
    list
}

/// Why a server couldn't be signed in to, in the person's language. The
/// dialog says it too, under the field it's about.
pub(crate) fn said(f: &Failed) -> String {
    let host = f.host.as_str();
    match f.trouble {
        Trouble::NotFound => olo_kit::tr!("{} couldn’t be found. Check the server’s name.", host),
        Trouble::Unreachable => olo_kit::tr!("{} didn’t answer. Check the port, or try again later.", host),
        Trouble::WantsStartTls => olo_kit::words::tr("Port 143 wants STARTTLS, which Olo doesn’t use for IMAP.").into(),
        Trouble::NoStartTls => olo_kit::tr!("{} doesn’t offer STARTTLS on this port. Use TLS on port 465 if it has it.", host),
        Trouble::Tls => olo_kit::tr!("Olo couldn’t make a secure connection to {}. Check the port and security.", host),
        Trouble::Certificate => olo_kit::tr!("{}’s certificate isn’t one your system trusts.", host),
        Trouble::SignIn if f.said.is_empty() => olo_kit::tr!("{} didn’t take the user name and password.", host),
        Trouble::SignIn => olo_kit::tr!("{} didn’t take the user name and password ({}).", host, f.said),
        Trouble::Unsendable => olo_kit::words::tr("The user name or password has a line break or another control character in it. Type it again.").into(),
        Trouble::PlainElsewhere => olo_kit::tr!("{} isn’t on this computer. Olo uses no security only for a server on this computer.", host),
        Trouble::Stopped => olo_kit::words::tr("Stopped.").into(),
        // (The engine's own words, in English: what went wrong is not
        // one of the kinds above, and the words name it.)
        Trouble::Other => sentence(&f.why),
    }
}

/// Read the accounts, and try each, on a worker, as check number `mine`
/// of `round`: one started since, or the tab closed, stops it.
fn check(accounts: Listed, checked: Arc<Mutex<Option<String>>>, round: Arc<AtomicU64>, proxy: olo_kit::Proxy) {
    let mine = round.fetch_add(1, Ordering::SeqCst) + 1;
    let current = move || round.load(Ordering::SeqCst) == mine;
    std::thread::spawn(move || {
        let listed = servers::imap_accounts();
        if !current() {
            return;
        }
        *accounts.lock().unwrap() = Some(listed.iter().map(|a| (a.clone(), Stands::Checking)).collect());
        proxy.send(Msg::Redraw);
        for a in listed {
            let now = match a.secret.as_deref().and_then(olo_mail::password) {
                None => Stands::NoPassword,
                Some(password) => match servers::try_servers(&a.servers, &password, &AtomicBool::new(false)) {
                    Ok(boxes) => Stands::Connected(boxes),
                    Err(e) => Stands::Failed(e.failed().clone()),
                },
            };
            // (Each server is let go of within its time to answer; what
            // a check found after a newer one began is not shown.)
            if !current() {
                return;
            }
            if let Some(list) = accounts.lock().unwrap().as_mut() {
                if let Some(entry) = list.iter_mut().find(|(b, _)| b.address == a.address) {
                    entry.1 = now;
                }
                *list = ordered(std::mem::take(list));
            }
            proxy.send(Msg::Redraw);
        }
        *checked.lock().unwrap() = Some(jiff::Zoned::now().strftime("%H:%M").to_string());
        proxy.send(Msg::Redraw);
    });
}

impl State {
    pub fn new() -> State {
        let mut st = State {
            accounts: Arc::default(),
            checked: Arc::default(),
            round: Arc::default(),
            list: ListModel::new(false),
            picked: None,
            started: false,
            unremoved: Arc::default(),
            removing: None,
            proxy: olo_kit::proxy(),
            _watch: None,
        };
        // (Tests, the layout lint, never read the keyring or the network.)
        if cfg!(test) {
            let made_up = |name: &str, address: &str, host: &str| ImapAccount {
                name: name.into(),
                address: address.into(),
                servers: olo_mail::Servers {
                    imap: olo_mail::Endpoint { host: format!("imap.{host}"), port: 993, security: olo_mail::Security::Tls, pinned: None },
                    smtp: olo_mail::SmtpEndpoint { host: format!("smtp.{host}"), port: 465, security: olo_mail::Security::Tls, pinned: None },
                    username: address.into(),
                    smtp_username: None,
                    sent_copy: olo_mail::SentCopy::Detect,
                },
                secret: None,
                revision: None,
            };
            *st.accounts.lock().unwrap() = Some(ordered(vec![
                (made_up("mailbox.org", "ada@lovelace.example", "mailbox.org"), Stands::Connected(14)),
                (
                    made_up("Posteo", "ada@posteo.example", "posteo.example"),
                    Stands::Failed(Failed {
                        trouble: Trouble::SignIn,
                        host: "imap.posteo.example".into(),
                        why: "imap.posteo.example didn’t take the user name and password (NO [AUTHENTICATIONFAILED] Authentication failed)".into(),
                        said: "NO [AUTHENTICATIONFAILED] Authentication failed".into(),
                        untrusted: None,
                    }),
                ),
            ]));
            *st.checked.lock().unwrap() = Some("14:05".into());
            st.started = true;
        }
        st
    }

    /// The tab shown for the first time: the accounts tried, and Mail's
    /// list of them followed from now on.
    fn start(&mut self) {
        self.started = true;
        self.check();
        let (accounts, checked, round, proxy) = (self.accounts.clone(), self.checked.clone(), self.round.clone(), self.proxy.clone());
        self._watch = olo_kit::watch::watch([servers::path()], move |_| check(accounts.clone(), checked.clone(), round.clone(), proxy.clone()));
    }

    fn check(&self) {
        check(self.accounts.clone(), self.checked.clone(), self.round.clone(), self.proxy.clone());
    }

    /// An account off the list, its password out of the keyring (Mail lets
    /// go of what it kept of its mail). Its row goes when the list saved
    /// says so (the list is followed); where it couldn't be saved, the row
    /// stays and why is said under the list.
    /// The save of account `id` shown now.
    fn revision_of(&self, id: &str) -> Option<String> {
        self.accounts.lock().unwrap().as_ref().and_then(|l| l.iter().find(|(a, _)| a.account().is(id)).and_then(|(a, _)| a.revision.clone()))
    }

    fn remove(&mut self, id: String, revision: Option<String>) {
        self.list.state_mut().selected.clear();
        self.picked = None;
        self.removing = None;
        *self.unremoved.lock().unwrap() = None;
        // (The save shown when Remove was asked: one changed since, even
        // while the question was open, isn't removed unseen.)
        let (unremoved, proxy) = (self.unremoved.clone(), self.proxy.clone());
        std::thread::spawn(move || {
            let said = match servers::remove_imap_account(servers::Edited { id: &id, revision: revision.as_deref() }) {
                Ok(()) => return,
                Err(servers::Saving::Stale) => olo_kit::words::tr("The account was changed elsewhere, so Olo didn’t remove it.").into(),
                Err(servers::Saving::Unsure(e)) => olo_kit::tr!("The account is removed, but Olo couldn’t make sure of it on disk. {}", crate::integrations::sentence(&e)),
                Err(servers::Saving::Leftover(e)) => olo_kit::tr!("The account is removed, but Olo couldn’t take its password out of the keyring. {}", crate::integrations::sentence(&e)),
                Err(e) => olo_kit::tr!("Olo couldn’t remove the account. {}", crate::integrations::sentence(&e.to_string())),
            };
            tracing::warn!("mail accounts: couldn’t remove {id}: {said}");
            *unremoved.lock().unwrap() = Some(said);
            proxy.send(Msg::Redraw);
        });
    }
}

impl Drop for State {
    /// The tab gone: a check under way stops at its next account.
    fn drop(&mut self) {
        self.round.fetch_add(1, Ordering::SeqCst);
    }
}

fn act(ui: &Ui, f: impl Fn(&mut State, &mut Cx<PanelView>) + 'static) -> impl Fn(&olo_kit::ClickEvent, &mut olo_kit::WindowCx) + 'static {
    ui.on_click_view(move |v, cx| {
        if let Some(st) = state_of(v) {
            f(st, cx);
        }
        cx.notify();
    })
}

/// How many rows the list shows: room for a few, the same however many
/// there are, so the tab keeps its height.
const ROWS: usize = 3;

/// What a row shows: its first line (the account and its address, or
/// the account and that it can't sign in), the line under it (its
/// incoming server, or why), how it stands, and whether that's a problem.
struct Row {
    name: String,
    under: String,
    how: String,
    wrong: bool,
}

pub fn ui(ui: &mut Ui, st: &mut State) {
    if !st.started {
        st.start();
    }
    let listed = st.accounts.lock().unwrap().clone();
    let checked = st.checked.lock().unwrap().clone();
    let none = Vec::new();
    let list = listed.as_ref().unwrap_or(&none);
    let checking = list.iter().any(|(_, s)| *s == Stands::Checking);
    let status = crate::integrations::how_many(listed.as_ref().map(|l| (checking, l.iter().filter(|(_, s)| matches!(s, Stands::Connected(_))).count(), l.len())));
    let mut items: Vec<Element> =
        vec![service("mail", "Mail reads and sends mail for your accounts on other IMAP servers, such as mailbox.org, Posteo, iCloud or a domain of your own.", status).into_element()];
    // (The selection kept on the account picked, wherever its row is now.)
    let at = st.picked.as_ref().and_then(|id| list.iter().position(|(a, _)| a.account().is(id)));
    if st.list.state().single() != at {
        match at {
            Some(i) => st.list.select_row(i),
            None => st.list.state_mut().selected.clear(),
        }
    }
    let selected = st.picked.clone().filter(|_| at.is_some());
    // (Each problem said once, on its own row: "Name · Can't sign in" in
    // red, why in grey under it, and Edit Account… on the row where its
    // status would be. A healthy row has no button.)
    let rows: Vec<Row> = list
        .iter()
        .map(|(a, s)| {
            let failing = || olo_kit::words::tr("Can’t sign in").to_owned();
            match s {
                Stands::Checking => Row { name: format!("{} · {}", a.name, a.address), under: a.servers.imap.host.clone(), how: olo_kit::words::tr("Checking…").to_owned(), wrong: false },
                Stands::Connected(n) => Row {
                    name: format!("{} · {}", a.name, a.address),
                    under: a.servers.imap.host.clone(),
                    how: olo_kit::words::count(*n as u64, "Connected, {n} mailbox", "Connected, {n} mailboxes"),
                    wrong: false,
                },
                Stands::NoPassword => Row {
                    name: format!("{} · {}", a.name, failing()),
                    under: olo_kit::words::tr("Its password isn’t in the keyring. Edit the account and type it again.").to_owned(),
                    how: failing(),
                    wrong: true,
                },
                Stands::Failed(f) => Row { name: format!("{} · {}", a.name, failing()), under: said(f), how: failing(), wrong: true },
            }
        })
        .collect();
    let count = rows.len();
    let wrong_rows: Vec<(usize, String)> = list.iter().enumerate().filter(|(_, (_, s))| s.wrong()).map(|(i, (a, _))| (i, a.account().id())).collect();
    let mut table = ColumnListView::new(ui.cx, "imap-accounts", &st.list, vec![Column::new("Account", 400.0), Column::new("Status", 180.0).fits_title()], count, move |_: &PanelView, cell, g| {
        let p = theme::palette();
        let row = &rows[cell.row];
        let left = cell.bounds.left() + px(m::CELL_INSET);
        let width = cell.bounds.size.width - px(2.0 * m::CELL_INSET);
        let (first, second) = style::two_line_centres(cell.bounds);
        let font = style::ui_font(olo_kit::FontWeight::NORMAL);
        let quiet = if cell.selected { cell.text_color } else { style::secondary_text(&p) };
        let ink = if row.wrong && !cell.selected { style::c(p.failure) } else { cell.text_color };
        if cell.column == 0 {
            style::label_fit(g, left, first, style::Align::Left, row.name.clone(), style::PLAIN_SIZE, font.clone(), ink, width);
            style::label_fit(g, left, second, style::Align::Left, row.under.clone(), style::SMALL_SIZE, font, quiet, width);
            cell.say(format!("{} ({})", row.name, row.under));
        } else if row.wrong {
            // (Its Edit Account… is over this cell.)
            cell.say(row.how.clone());
        } else {
            style::label_fit(g, left, first, style::Align::Left, row.how.clone(), style::PLAIN_SIZE, font, cell.text_color, width);
            cell.say(row.how.clone());
        }
    });
    for (i, id) in wrong_rows {
        let edit = Button::new("Edit Account…").id(format!("imap-edit-{i}")).small().on_click(move |_: &olo_kit::ClickEvent, _| crate::imap_dialog::open(Some(id.clone())));
        table = table.over_cell(i, 1, div().size_full().flex().items_center().px(px(m::CELL_INSET)).child(edit));
    }
    let table = table
        .row_height(style::TWO_LINE_ROW)
        .empty_text("No IMAP accounts yet")
        .on_open(ui.on_view(|v, i: &usize, cx| {
            if let Some(st) = state_of(v)
                && let Some((a, _)) = st.accounts.lock().unwrap().as_ref().and_then(|l| l.get(*i).cloned())
            {
                crate::imap_dialog::open(Some(a.account().id()));
            }
            cx.notify();
        }))
        .on_select(ui.cx.listener(|v: &mut PanelView, _: &(), cx| {
            if let Some(st) = state_of(v) {
                let picked = st.list.state().single().and_then(|i| st.accounts.lock().unwrap().as_ref().and_then(|l| l.get(i).map(|(a, _)| a.account().id())));
                st.picked = picked;
            }
            cx.notify();
        }));
    items.push(div().h(px(olo_kit::widgets::list_height(ROWS, style::TWO_LINE_ROW, true))).child(table).into_element());
    // Remove Account, asked in place as an alert is: Cancel the default,
    // Return's and Escape's, so a stray key never removes an account.
    if let Some((id, revision)) = st.removing.clone() {
        let name = list.iter().find(|(a, _)| a.account().is(&id)).map(|(a, _)| a.name.clone()).unwrap_or_default();
        let gone = (id.clone(), revision);
        let escape = ui.on_view(|v, e: &olo_kit::KeyDownEvent, cx| {
            if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
                if let Some(st) = state_of(v) {
                    st.removing = None;
                }
                cx.stop_propagation();
                cx.notify();
            }
        });
        let actions = olo_kit::widgets::button_row()
            .on_window_key_down(escape)
            .child(Button::new("Remove Account").id("imap-remove-yes").on_click(act(ui, move |st, _| st.remove(gone.0.clone(), gone.1.clone()))))
            .child(Button::new("Cancel").id("imap-remove-cancel").default(true).on_click(act(ui, |st, _| st.removing = None)))
            .into_element();
        items.push(alert_card(Tone::Warning, olo_kit::tr!("Remove “{}”?", name), olo_kit::words::tr("Mail stops reading this account. Its mail stays on the server."), actions));
    }
    let edit = selected.clone();
    let remove = selected.clone();
    let footer = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(m::SPACING))
        .pt(px(m::TIGHT))
        .child(Button::new("Add an IMAP Account…").id("imap-add").on_click(|_: &olo_kit::ClickEvent, _| crate::imap_dialog::open(None)))
        .child(Button::new("Edit Account…").id("imap-edit").enabled(selected.is_some()).on_click(move |_: &olo_kit::ClickEvent, _| crate::imap_dialog::open(edit.clone())))
        .child(
            Button::new("Remove Account")
                .id("imap-remove")
                .enabled(selected.is_some() && st.removing.is_none())
                .on_click(act(ui, move |st, _| st.removing = remove.clone().map(|id| (id.clone(), st.revision_of(&id))))),
        )
        .child(div().flex_1())
        .child(StringView::new(checked.map(|t| olo_kit::tr!("Checked {}", t)).unwrap_or_default()).dim(true))
        .child(Button::new("Check Again").id("imap-check").enabled(!checking && !list.is_empty()).on_click(act(ui, |st, _| st.check())));
    if let Some(why) = st.unremoved.lock().unwrap().clone() {
        items.push(StringView::new(why).wrap(true).color(style::c(theme::palette().failure)).into_element());
    }
    items.push(footer.into_element());
    ui.add(BBox::new("IMAP").children(items));
}
