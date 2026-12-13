//! Passwords' windows, on olo-kit. The main window's own view
//! ([`MainView`]) shows the account setup, the lock and the connection's
//! panels, or the three panes: the sources, the items under their
//! filters, and the selected item or its editor, which is a view of its
//! own ([`Detail`]: it alone is drawn again as a one-time code counts
//! down, or as the pointer moves over its fields). The Review Sync and
//! Sync Problems windows are here too.
//!
//! Each locks the app (`crate::app`) while it says what it shows, and
//! again to act; what's drawn later (a list's cells) is drawn from what
//! the view kept. What the app wants of a view's own things (`Ui`) the
//! view takes as it says what it shows.

use std::{
    collections::HashSet,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime, Utc};
use olo_kit::{
    Bounds, Child, ClickEvent, Corner, Cx, Element, FocusHandle, Font, FontStyle, FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, Menu, MenuBar, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, OutgoingDrag, ParentElement as _, Pixels, Point, ScrollHandle, SharedString, Styled as _, TextRun, View, WindowCx, agent, canvas, div,
    due::Due,
    fill, icons, menu, metrics as m, point, px, relative,
    search::{self, Facet, FilterBar, Needle, Query, SearchEvent, SearchField, search_field},
    size,
    style::{self, c},
    theme, when,
    widgets::{
        ArrowButton, Button, CheckBox, Column, ColumnListView, ListModel, MenuField, ScrollView, Sidebar, StringView, TextControl, TextField, TextFieldEvent, button_row,
        sidebar::{self, Row},
        text_field,
    },
    words,
};
use onepassword::{ItemCategory, ItemField, ItemFieldType, ItemOverview, ItemState};

use crate::{
    Accounts, Conn, Passwords, Source, app,
    edit::{self, EditForm, Slot},
    lock::Finger,
    recovery::{Cleanup, Panel},
    store::{Open, SyncState},
};

/// What File ▸ New Item offers, most used first.
pub const NEW_CATEGORIES: [ItemCategory; 14] = [
    ItemCategory::Login,
    ItemCategory::Password,
    ItemCategory::SecureNote,
    ItemCategory::CreditCard,
    ItemCategory::Identity,
    ItemCategory::BankAccount,
    ItemCategory::ApiCredentials,
    ItemCategory::SshKey,
    ItemCategory::Database,
    ItemCategory::Email,
    ItemCategory::Server,
    ItemCategory::Router,
    ItemCategory::SoftwareLicense,
    ItemCategory::Membership,
];

pub fn icon(c: ItemCategory) -> &'static str {
    match c {
        ItemCategory::Login => "authentication",
        ItemCategory::Password | ItemCategory::ApiCredentials | ItemCategory::SshKey | ItemCategory::CryptoWallet => "key",
        ItemCategory::CreditCard => "credit-card",
        ItemCategory::SecureNote => "secure-note",
        ItemCategory::Identity
        | ItemCategory::DriverLicense
        | ItemCategory::Passport
        | ItemCategory::OutdoorLicense
        | ItemCategory::Membership
        | ItemCategory::Rewards
        | ItemCategory::SocialSecurityNumber
        | ItemCategory::MedicalRecord => "id-card",
        ItemCategory::Person => "people",
        ItemCategory::BankAccount => "bank",
        ItemCategory::Database => "database",
        ItemCategory::Email => "mail",
        ItemCategory::Server => "system",
        ItemCategory::Router => "network-prefs",
        ItemCategory::SoftwareLicense => "installer",
        ItemCategory::Document => "document",
        ItemCategory::Unsupported => "document",
    }
}

// Room for “Social Security Numbers” and a three-digit count inside the well.
const SOURCES_WIDTH: f32 = 232.0;
const LIST_WIDTH: f32 = 290.0;
/// The item keeps this beside the items; with less, the sources give way
/// to a menu over the items, and with less still the items and the item
/// show one at a time (CLAUDE.md, "Every tiling layout": it asked for 680
/// points across, the sources and the items alone more than a third of a
/// screen).
const DETAIL_LEAST: f32 = 280.0;
/// The least the search field keeps in the toolbar.
const SEARCH_LEAST: f32 = 140.0;
/// The sources show as a list beside the items in a window at least this
/// tall; in a shorter one, in the menu over the items.
const SOURCES_ROOM: f32 = 420.0;
/// A panel (the welcome, the lock) in a window less tall than this has no
/// picture: its words and buttons have the room (a third of a screen high
/// cut them off).
const PANEL_ROOM: f32 = 440.0;

/// How the three panes share the window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Panes {
    /// The sources, the items, the item.
    All,
    /// The items, a menu of the sources over them, and the item.
    ListAndItem,
    /// The items (the menu over them) or the item, one at a time.
    One,
}

/// How the panes share a window `width` × `height` points (in one less
/// tall than `SOURCES_ROOM`, a third of a screen's height, the sources go
/// into the menu: their list showed three rows there).
fn panes_for(width: f32, height: f32) -> Panes {
    let inner = width - 2.0 * m::SPACING;
    if inner >= SOURCES_WIDTH + LIST_WIDTH + DETAIL_LEAST + 2.0 * m::SPACING && height >= SOURCES_ROOM {
        Panes::All
    } else if inner >= LIST_WIDTH + DETAIL_LEAST + m::SPACING {
        Panes::ListAndItem
    } else {
        Panes::One
    }
}

/// How wide the item's pane's content is in a window `width` wide (`e`:
/// its well's edge), as `panes_for` shares it.
fn detail_width(width: f32, height: f32, e: f32) -> f32 {
    let beside = match panes_for(width, height) {
        Panes::All => SOURCES_WIDTH + LIST_WIDTH + 2.0 * m::SPACING,
        Panes::ListAndItem => LIST_WIDTH + m::SPACING,
        Panes::One => 0.0,
    };
    width - beside - 2.0 * m::SPACING - 2.0 * e
}
const ITEM_ROW: f32 = 42.0;
const STATUS_HEIGHT: f32 = 22.0;
const FIELD_ROW: f32 = 48.0;
/// An item's title.
const TITLE_SIZE: f32 = 18.0;
/// Where the middle of an item's title is, down from the top of its
/// header's room.
const TITLE_MIDDLE: f32 = 16.0;
/// The Copy and Show buttons on a field the pointer is over: small, on its
/// label's line, so its value keeps its room and never moves.
const FIELD_BUTTON: f32 = 48.0;
/// A wrapped value's second line, under its first.
const FIELD_LINE: f32 = 16.0;
/// A file attached to an item: one line, its Save… inside the pointer's
/// band; its mini icon.
const FILE_ROW: f32 = 32.0;
const FILE_ICON: f32 = 16.0;
/// A field's note (why an SSH key can't be offered), on a line of its own
/// under its value: down from the value's last line.
const FIELD_NOTE: f32 = 14.0;
/// How far the pointer's band reaches past a field's text, its buttons'
/// tops and ends: the same all round (Opus's look, 2026-11-24).
const BAND_PAD: f32 = 6.0;
/// Where a field's label and its value are, down its row: the label's
/// line as tall as its small buttons, `BAND_PAD` under the band's top,
/// and the value a few points under them.
const FIELD_LABEL_Y: f32 = 17.0;
const FIELD_VALUE_Y: f32 = 35.0;

fn dim(p: &olo_theme::Palette) -> Hsla {
    style::disabled_text(p)
}

/// A sunken well's two lines, in logical pixels: whole device pixels.
fn edge(cx: &WindowCx) -> f32 {
    let s = cx.scale_factor();
    style::line_pixels(s) * 2.0 / s
}

/// A sunken well of `background` with `content` inside its lines (`e`
/// wide: [`edge`]).
fn well(e: f32, background: olo_theme::Rgba, content: impl IntoElement) -> Element {
    let ground = canvas(move |g, b| {
        let p = theme::palette();
        let b = style::snap(g, b);
        style::fill_rect(g, b, c(background));
        style::sunken(g, b, &p, false);
    })
    .paint_key(style::key(background))
    .absolute()
    .inset_0();
    div().relative().size_full().child(ground).child(div().absolute().left(px(e)).top(px(e)).right(px(e)).bottom(px(e)).overflow_hidden().child(content))
}

/// A line across the window a device pixel tall (under the toolbar,
/// over the status line).
fn rule(cx: &WindowCx) -> Element {
    let s = cx.scale_factor();
    canvas(|g, b| {
        let p = theme::palette();
        let b = style::snap(g, b);
        style::fill_rect(g, b, style::shade(&p, p.panel_background, 1.3));
    })
    .paint_key(0)
    .w_full()
    .h(px(style::line_pixels(s) / s))
    .flex_shrink_0()
}

/// A centred column: icon, heading, message, then `extra`.
/// `short`: a window less tall than `PANEL_ROOM`, where the picture gives
/// way, the column is wider (its words in fewer lines) and starts near the
/// top, and the whole scrolls (`scroll`) where it's still too tall.
fn panel(icon_name: &'static str, heading: &str, message: String, extra: impl IntoElement, short: bool, scroll: &ScrollHandle) -> Element {
    let heading: SharedString = heading.to_owned().into();
    let key = style::key((icon_name, &heading, short));
    let face_h = if short { 22.0 } else { 64.0 + 2.0 * m::SPACING + 22.0 };
    let face = canvas(move |g, b| {
        let p = theme::palette();
        if !short {
            icons::paint(g, style::snap_centred(g, point(b.center().x, b.top() + px(32.0)), 64.0, 64.0), icon_name);
        }
        let t = style::label_fit(g, b.center().x, b.top() + px(face_h - 11.0), style::Align::Center, heading.clone(), 16.0, style::ui_font(FontWeight::BOLD), c(p.panel_text), b.size.width);
        agent::record(g, agent::Node { role: "Heading", name: Some(heading.clone()), bounds: t, enabled: true, ..Default::default() });
    })
    .paint_key(key)
    .w_full()
    .h(px(face_h));
    let column = div()
        .w(px(if short { 560.0 } else { 380.0 }))
        .max_w_full()
        .flex()
        .flex_col()
        .gap(px(m::SPACING))
        .child(face)
        .child(div().w_full().text_center().child(StringView::new(message).wrap(true)))
        .children((!short).then(|| div().h(px(m::SPACING))))
        .child(extra);
    if short {
        let content = div().w_full().flex().flex_col().items_center().px(px(m::WINDOW_INSET)).py(px(m::WINDOW_INSET)).child(column);
        return ScrollView::new(scroll).border(false).auto_hide(true).child(content).into_any_element();
    }
    div().size_full().flex().flex_col().items_center().px(px(m::WINDOW_INSET)).child(div().w_full().h(relative(0.22)).min_h(px(m::WINDOW_INSET)).flex_shrink_0()).child(column).into_any_element()
}

/// Small text in the disabled text's colour, wrapped (a note under a
/// choice).
fn note(text: impl Into<SharedString>) -> Element {
    div().w_full().text_size(px(style::SMALL_SIZE)).child(StringView::new(text).wrap(true).dim(true))
}

/// The app's accounts, then any synced now that it doesn't list.
pub fn listed_accounts(app: &Passwords) -> Vec<onepassword::accounts::Account> {
    let mut listed: Vec<onepassword::accounts::Account> = match &app.accounts {
        Accounts::Found(list) => list.clone(),
        _ => Vec::new(),
    };
    for l in &app.settings.accounts {
        if !listed.iter().any(|a| same(a, &l.id)) {
            listed.push(onepassword::accounts::Account { uuid: l.id.clone(), name: l.label.clone(), email: String::new(), address: String::new() });
        }
    }
    listed
}

/// Whether `id` (a UUID, or a name typed by hand) is the account `a`.
pub fn same(a: &onepassword::accounts::Account, id: &str) -> bool {
    a.uuid == id || a.name == id
}

/// The id to sync `a` by: the one already in use for it (an account once
/// named by hand keeps its name, which its synced vaults are kept under),
/// else its UUID.
pub fn linked_id(app: &Passwords, a: &onepassword::accounts::Account) -> String {
    app.settings.accounts.iter().find(|l| same(a, &l.id)).map_or_else(|| a.uuid.clone(), |l| l.id.clone())
}

/// "just now", "5 minutes ago", "at 14:05".
fn sync_ago(at: chrono::DateTime<chrono::Utc>) -> String {
    let secs = (chrono::Utc::now() - at).num_seconds().max(0);
    match secs {
        0..60 => olo_kit::words::tr("just now").into(),
        60..120 => olo_kit::words::tr("a minute ago").into(),
        120..3600 => olo_kit::words::count((secs / 60) as u64, "1 minute ago", "{n} minutes ago"),
        _ => olo_kit::tr!("at {}", when::time(at.timestamp(), when::twenty_four_hour())),
    }
}

/// What a click on the sync status shows.
enum More {
    Text(String),
    Problems(Vec<crate::sync::Problem>),
}

fn plural(c: ItemCategory) -> SharedString {
    SharedString::new(match c {
        ItemCategory::Login => words::tr("Logins"),
        ItemCategory::SecureNote => words::tr("Secure Notes"),
        ItemCategory::CreditCard => words::tr("Credit Cards"),
        ItemCategory::CryptoWallet => words::tr("Crypto Wallets"),
        ItemCategory::Identity => words::tr("Identities"),
        ItemCategory::Password => words::tr_keyed("Password Items", "Passwords"),
        ItemCategory::Document => words::tr("Documents"),
        ItemCategory::ApiCredentials => words::tr("API Credentials"),
        ItemCategory::BankAccount => words::tr("Bank Accounts"),
        ItemCategory::Database => words::tr("Databases"),
        ItemCategory::DriverLicense => words::tr("Driver Licenses"),
        ItemCategory::Email => words::tr("Email Accounts"),
        ItemCategory::MedicalRecord => words::tr("Medical Records"),
        ItemCategory::Membership => words::tr("Memberships"),
        ItemCategory::OutdoorLicense => words::tr("Outdoor Licenses"),
        ItemCategory::Passport => words::tr("Passports"),
        ItemCategory::Rewards => words::tr("Reward Programs"),
        ItemCategory::Router => words::tr("Wireless Routers"),
        ItemCategory::Server => words::tr("Servers"),
        ItemCategory::SshKey => words::tr("SSH Keys"),
        ItemCategory::SocialSecurityNumber => words::tr("Social Security Numbers"),
        ItemCategory::SoftwareLicense => words::tr("Software Licenses"),
        ItemCategory::Person => words::tr("People"),
        ItemCategory::Unsupported => words::tr("Other"),
    })
}

struct CategoryRow {
    category: ItemCategory,
    name: SharedString,
    count: usize,
}

/// The sidebar and the source menu use the same order, even when two
/// categories have the same name in the chosen language.
fn category_rows(items: &[ItemOverview], language: &str) -> Vec<CategoryRow> {
    let mut rows: Vec<CategoryRow> = Vec::new();
    for item in items.iter().filter(|i| i.state == ItemState::Active) {
        let category = item.category;
        match rows.iter_mut().find(|row| row.category == category) {
            Some(row) => row.count += 1,
            None => rows.push(CategoryRow { category, name: plural(category), count: 1 }),
        }
    }
    if rows.len() > 1 {
        let compare = olo_kit_base::files::name_comparison(language);
        rows.sort_by(|a, b| compare(&a.name, &b.name));
    }
    rows
}

/// What the main window is told by the app.
pub enum MainMsg {
    /// Something it shows changed.
    Refresh,
}

/// The main window: the setup, the lock, the connection's panels, or the
/// three panes under the toolbar, over the status line.
pub struct MainView {
    /// The setup's account, named by hand.
    account: Child<TextField>,
    /// The lock panel's password.
    lock: Child<TextField>,
    search: Child<SearchField>,
    list: ListModel,
    detail: Child<Detail>,
    /// The filters and categories follow the items and the language.
    facets: Rc<Vec<Facet>>,
    categories: Vec<CategoryRow>,
    facets_rev: Option<(u64, &'static str)>,
    /// What the list's cells are drawn from: the items listed, what's
    /// under each title, and what the search marks.
    rows: Arc<Vec<ItemOverview>>,
    /// Each row's second line, and whether it's set in the monospaced
    /// face (an SSH key's fingerprint, as its detail shows it).
    subtitles: Rc<Vec<(String, bool)>>,
    query: Rc<Query>,
    searched: String,
    /// What those were worked out for: the items (the app's `rev`), the
    /// source and the search. (Not again for a selection that moved.)
    listed_for: Option<(u64, Source, String)>,
    /// When "Synced 5 minutes ago" next reads differently.
    wake: Due,
    /// The window shows one pane at a time (`Panes::One`), and the item
    /// is the one in front, a way back to the items over it.
    one: bool,
    item_alone: bool,
    /// A panel's, in a short window (`panel`).
    panel_scroll: ScrollHandle,
}

/// Whether a panel in this window goes without its picture.
fn short(cx: &WindowCx) -> bool {
    f32::from(cx.viewport_size().height) < PANEL_ROOM
}

impl MainView {
    pub fn new(cx: &mut Cx<MainView>) -> MainView {
        let account = text_field(cx, |f| f.name("Account").hint("as in 1Password's sidebar, or its UUID"));
        let lock = text_field(cx, |f| f.name("Password").password(true));
        let search = search_field(cx, "Search");
        cx.subscribe(&lock, |v: &mut MainView, e: &TextFieldEvent, cx| match e {
            TextFieldEvent::Changed => {
                let text = v.lock.read(cx).text().to_owned();
                app().lock.password = zeroize::Zeroizing::new(text);
                cx.invalidate();
            }
            TextFieldEvent::Entered => app().submit_password(),
            TextFieldEvent::Typed(_) => {}
        });
        cx.subscribe(&account, |v: &mut MainView, e: &TextFieldEvent, cx| match e {
            TextFieldEvent::Entered => {
                let typed = v.account.read(cx).text().to_owned();
                app().sync_chosen(&typed);
            }
            _ => cx.invalidate(),
        });
        cx.subscribe(&search, |v: &mut MainView, e: &SearchEvent, cx| {
            if let SearchEvent::Changed = e {
                let text = v.search.read(cx).text(cx).to_owned();
                app().set_search(text, false);
            }
        });
        // (As it was before an upgrade, or before the window was closed.)
        let text = app().search.clone();
        if !text.is_empty() {
            search.update(cx, |f, cx| f.set_text(text, cx));
        }
        let detail = cx.new_view(Detail::new);
        let active = cx.is_window_active();
        {
            let mut a = app();
            let focused = active && !a.screen_locked;
            a.lock.focus(focused);
        }
        MainView {
            account,
            lock,
            search,
            list: ListModel::new(true),
            detail,
            facets: Rc::new(Vec::new()),
            categories: Vec::new(),
            facets_rev: None,
            rows: Arc::new(Vec::new()),
            subtitles: Rc::new(Vec::new()),
            query: Rc::new(Query::parse("", &[])),
            searched: String::new(),
            listed_for: None,
            wake: Due::default(),
            one: false,
            item_alone: false,
            panel_scroll: ScrollHandle::new(),
        }
    }

    /// What the app wants of the window's own things, done.
    fn take_asks(&mut self, a: &mut Passwords, cx: &mut Cx<Self>) {
        if std::mem::take(&mut a.ui.clear_lock) {
            self.lock.update(cx, |f, cx| f.clear_secret(cx));
            if a.lock.locked {
                self.rows = Arc::default();
                self.subtitles = Rc::default();
                self.listed_for = None;
                if !a.screen_locked && cx.is_window_active() && !a.lock.checking {
                    a.lock.focus(true);
                }
            }
        }
        if std::mem::take(&mut a.ui.clear_account) {
            self.account.update(cx, |f, cx| f.set_text("", cx));
        }
        if std::mem::take(&mut a.ui.push_search) {
            let text = a.search.clone();
            self.search.update(cx, |f, cx| f.set_text(text, cx));
        }
        if std::mem::take(&mut a.ui.focus_search) {
            self.search.update(cx, |f, cx| f.focus(cx));
        }
        let language = words::current().code;
        let made = (a.rev, language);
        if self.facets_rev != Some(made) {
            self.facets_rev = Some(made);
            self.categories = category_rows(&a.items, language);
            self.facets = Rc::new((*a.facets_rc()).clone());
            let facets = self.facets.clone();
            self.search.update(cx, |f, cx| f.set_facets(facets, cx));
        }
    }

    /// A key, before whatever has the keyboard takes it: Up and Down in
    /// the search field move the list's selection.
    fn key(&mut self, e: &KeyDownEvent, cx: &mut Cx<Self>) {
        let mut a = app();
        // Anything the person does puts off the auto-lock.
        a.used();
        let up = match e.keystroke.key.as_str() {
            "up" => true,
            "down" => false,
            _ => return,
        };
        if e.keystroke.modifiers.modified() || a.editor.is_some() || a.lock.locked || a.conn == Conn::Setup {
            return;
        }
        let field = self.search.read(cx);
        if !field.is_focused(cx) || field.suggesting(cx) {
            return;
        }
        a.step_selection(up);
        drop(a);
        cx.stop_propagation();
    }

    fn setup(&mut self, a: &mut Passwords, cx: &mut Cx<Self>) -> Element {
        if matches!(a.accounts, Accounts::Unknown) {
            a.find_accounts();
        }
        let cancel_to = a.set_up();
        let listed = listed_accounts(a);
        // (Each said whole: "name" and "choose" sit apart in each language.)
        let message = if listed.is_empty() {
            olo_kit::words::tr(
                "Passwords keeps your items on this computer, encrypted, and can keep them in step with your 1Password accounts both ways. To sync, turn on Settings ▸ Developer ▸ Integrate with other apps in 1Password, then name the accounts.",
            )
        } else {
            olo_kit::words::tr(
                "Passwords keeps your items on this computer, encrypted, and can keep them in step with your 1Password accounts both ways. To sync, turn on Settings ▸ Developer ▸ Integrate with other apps in 1Password, then choose the accounts.",
            )
        };
        let mut extra = div().w_full().flex().flex_col().gap(px(m::SPACING));
        for (i, acc) in listed.iter().enumerate() {
            let on = a.chosen.iter().any(|c| same(acc, c));
            let account = acc.clone();
            extra = extra.child(CheckBox::new(acc.name.clone(), on).id(format!("account-{i}")).on_toggle(move |on: &bool, _| {
                let mut a = app();
                if *on {
                    let id = linked_id(&a, &account);
                    a.chosen.push(id);
                } else {
                    a.chosen.retain(|c| !same(&account, c));
                }
                a.changed();
            }));
            let detail = [acc.email.as_str(), acc.address.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ");
            if !detail.is_empty() {
                extra = extra.child(note(detail).pl(px(21.0)).mt(px(-m::SPACING * 0.75)));
            }
        }
        if !listed.is_empty() {
            extra = extra.child(CheckBox::new("Another account", a.other_account).id("account-other").on_toggle(|on: &bool, _| {
                let mut a = app();
                a.other_account = *on;
                a.changed();
            }));
        }
        let typed = !self.account.read(cx).text().trim().is_empty();
        if listed.is_empty() || a.other_account {
            extra = extra.child(TextControl::new(cx, &self.account).label("Account:").divider(70.0));
            if !self.account.is_focused(cx) && !typed && a.chosen.is_empty() {
                self.account.focus(cx);
            }
        }
        let any = !a.chosen.is_empty() || ((listed.is_empty() || a.other_account) && typed);
        let mut row = button_row();
        if cancel_to {
            row = row.child(Button::new("Cancel").on_click(|_: &ClickEvent, _| {
                let mut a = app();
                a.conn = if a.vaults.is_empty() { Conn::Connecting } else { Conn::Ready };
                if a.vaults.is_empty() {
                    a.connect();
                }
                a.changed();
            }));
        } else {
            row = row.child(Button::new("Keep Only on This Computer").on_click(|_: &ClickEvent, _| app().keep_local()));
        }
        row = row.child(Button::new("Sync").default(true).enabled(any).on_click(cx.listener(|v: &mut MainView, _: &ClickEvent, cx| {
            let typed = v.account.read(cx).text().to_owned();
            app().sync_chosen(&typed);
        })));
        extra = extra.child(row);
        if !any && cancel_to {
            extra = extra.child(note("With no account chosen, Passwords keeps its items only on this computer."));
        }
        panel("passwords", olo_kit::tr!("Sync with 1Password?"), message.to_owned(), extra, short(cx), &self.panel_scroll)
    }

    fn locked(&mut self, a: &mut Passwords, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        if a.loading {
            return panel(
                "passwords",
                olo_kit::words::tr("Opening your passwords…"),
                String::new(),
                button_row().child(Button::new("Cancel").on_click(|_: &ClickEvent, _| app().cancel_open())),
                short(cx),
                &self.panel_scroll,
            );
        }
        if matches!(a.recovery, Panel::Damaged | Panel::Newer) {
            let file = crate::vault::path();
            let (heading, message) = if a.recovery == Panel::Newer {
                ("Update Olo to open this vault", olo_kit::tr!("A newer version of Olo saved “{}”. Quit Passwords and update Olo, then open Passwords again.", file.display()))
            } else {
                (
                    "Can’t open your passwords",
                    olo_kit::tr!(
                        "Passwords can’t read “{}”. Quit Passwords and restore “passwords.vault” from a backup. To start a new vault, move the file aside and open Passwords again.",
                        file.display()
                    ),
                )
            };
            let quit = Button::new("Quit").on_click(|_: &ClickEvent, _| {
                app().close_requested();
            });
            return panel("warning", olo_kit::words::tr(heading), message, button_row().child(quit), short(cx), &self.panel_scroll);
        }
        if !matches!(a.recovery, Panel::Login | Panel::Previous) {
            let offered = a.recovery;
            let generation = a.store.generation;
            let (title, message, action) = match offered {
                Panel::Busy => ("Passwords is already open", "Close all other copies of Passwords, then try again.", "Try Again"),
                Panel::Confirm => ("Unfinished save", "Have you closed all other copies of Passwords? Passwords can now recover the unfinished save.", "Yes, Continue"),
                Panel::Keep => ("Two saves found", "Open the last saved vault? Passwords will keep the other save in a separate file.", "Keep Saved Vault"),
                Panel::First => ("Unfinished first save", "Passwords can’t read the first save. Start a new vault and keep the file, or cancel to restore a backup.", "Start New Vault"),
                _ => unreachable!(),
            };
            let buttons = button_row().child(Button::new("Cancel").on_click(|_: &ClickEvent, _| app().cancel_open())).child(Button::new(action).on_click(move |_: &ClickEvent, _| {
                let mut a = app();
                if a.store.generation == generation && a.recovery == offered {
                    a.resume_open(match offered {
                        Panel::Busy => Open::Retry,
                        Panel::Confirm => Open::Confirm,
                        _ => Open::Keep,
                    });
                }
            }));
            return panel("warning", olo_kit::words::tr(title), olo_kit::words::tr(message).into(), buttons, short(cx), &self.panel_scroll);
        }
        let previous = a.recovery == Panel::Previous;
        let mut message = match (&a.lock.finger, &a.lock.key_note) {
            (Finger::Listening(s), Some(_)) if s == "Touch ID or enter your password" => olo_kit::words::tr("Touch ID, touch your security key, or enter your password").into(),
            (Finger::Listening(s), _) => s.clone(),
            (_, Some(k)) => k.clone(),
            _ => olo_kit::tr!("Enter the password for “{}” to unlock it.", a.lock.user()),
        };
        if a.reload_failed {
            let why = olo_kit::words::tr("Passwords couldn’t reopen the vault after the update.");
            message = format!("{why} {message}");
        }
        // Who is waiting: the app by name, or apps, if more than one.
        if let Some(first) = a.waiting.first() {
            let who = if a.waiting.iter().all(|w| w.from == first.from) {
                let name = olo_xdg::apps::our_app(first.from.trim_start_matches("olo-")).map_or(olo_kit::words::tr("An app"), |(name, _)| name);
                use olo_keychain::Request;
                if first.from == "olo-weather" && a.waiting.iter().all(|w| matches!(w.request, Request::Secrets { .. } | Request::Reference { .. } | Request::KeepSecret { .. })) {
                    olo_kit::words::tr("Weather is waiting for its API key.").to_owned()
                } else if a.waiting.iter().all(|w| matches!(w.request, Request::PasskeySign { .. } | Request::PasskeyCreate { .. })) {
                    olo_kit::tr!("{} is waiting for a passkey.", name)
                } else if a.waiting.iter().all(|w| matches!(w.request, Request::Fill { .. } | Request::Save { .. })) {
                    olo_kit::tr!("{} is waiting for a login.", name)
                } else {
                    olo_kit::tr!("{} is waiting for Passwords.", name)
                }
            } else {
                olo_kit::words::tr("Apps are waiting for Passwords.").to_owned()
            };
            message = format!("{who} {message}");
        }
        if previous {
            message = olo_kit::words::tr("Enter your previous login password to open the vault and use your current password from now on.").into();
        }
        let icon_name = if matches!(a.lock.finger, Finger::Listening(_)) { "fingerprint" } else { "passwords" };
        if !self.lock.is_focused(cx) && cx.is_window_active() {
            self.lock.focus(cx);
        }
        let mut extra = div().w_full().flex().flex_col().gap(px(m::SPACING)).child(TextControl::new(cx, &self.lock).label("Password:").divider(78.0));
        if let Some(e) = &a.lock.error {
            extra = extra.child(StringView::new(e.clone()).wrap(true).color(c(p.failure)));
        }
        let label = if a.lock.checking { "Checking…" } else { "Unlock" };
        let ready = !a.lock.checking && !a.lock.password.is_empty();
        let mut buttons = button_row();
        if previous {
            buttons = buttons.child(Button::new("Cancel").on_click(|_: &ClickEvent, _| app().cancel_open()));
        }
        extra = extra.child(buttons.child(Button::new(label).default(true).enabled(ready).on_click(|_: &ClickEvent, _| app().submit_password())));
        let title = if previous { "Your login password changed" } else { "Passwords is locked" };
        panel(icon_name, olo_kit::words::tr(title), message, extra, short(cx), &self.panel_scroll)
    }

    /// The toolbar, the three panes and the status line.
    fn browser(&mut self, a: &mut Passwords, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        if std::mem::take(&mut a.unlocked) {
            // The list takes the keyboard from the password field.
            self.list.focus(cx);
        }
        // Toolbar: New Item, Generator, and the search field on the right.
        let toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::TIGHT))
            .h(px(m::TOOLBAR_HEIGHT))
            .px(px(m::SPACING))
            .flex_shrink_0()
            // (Nothing is made on an agent screen: what's there is shared.)
            .children((!crate::on_screen()).then(|| {
                Button::new("New Item").on_click(|_: &ClickEvent, cx| {
                    let b = cx.listener_bounds();
                    menu::popup(cx, crate::category_menu(Menu::new("New Item"), "new:"), b, Corner::BottomLeft, |cmd, _| app().command(cmd));
                })
            }))
            .child(Button::new("Generator").on_click(|_: &ClickEvent, _| app().open_generator(None)))
            .child(div().flex_1())
            .child(div().w(px(280.0)).min_w(px(SEARCH_LEAST)).flex_shrink().child(&self.search));

        // The status line: what's going on, and the sync's state on the
        // right (a click shows a problem in full, or the changes waiting).
        let left: SharedString = match a.status.text() {
            Some(s) => s.clone(),
            None if a.loading => "Opening…".into(),
            None => {
                let n = a.visible().len() as u64;
                let mut said = if a.search.trim().is_empty() { words::count(n, "1 item", "{n} items") } else { words::count(n, "1 item found", "{n} items found") };
                if a.selected_ids.len() >= 2 {
                    let selected = words::count(a.selected_ids.len() as u64, "1 selected", "{n} selected");
                    said = olo_kit::tr!("{} · {}", said, selected);
                }
                // (What a screen's Passwords shows is the person's to change.)
                if crate::on_screen() { olo_kit::tr!("{} shared with this screen", said) } else { said }.into()
            }
        };
        let review_click = matches!(a.sync, Some(SyncState::Review { .. } | SyncState::Declined { .. })) && !matches!(a.conn, Conn::Failed(_));
        let right = match (&a.conn, &a.sync) {
            (Conn::Failed(m), _) => Some((m.split('.').next().unwrap_or(m).to_string(), true, None)),
            (_, Some(SyncState::Running)) => Some((olo_kit::words::tr("Syncing with 1Password…").to_string(), false, None)),
            (_, Some(SyncState::Review { changes, .. })) => Some((olo_kit::words::count(*changes as u64, "1 sync change to review", "{n} sync changes to review"), false, None)),
            (_, Some(SyncState::Declined { pending })) => {
                let to_send = if *pending > 0 { format!(" · {}", olo_kit::tr!("{} to send", pending)) } else { String::new() };
                Some((olo_kit::tr!("Not synced: changes not applied{}", to_send), false, None))
            }
            (_, Some(SyncState::Done { at, problems, pending, .. })) => {
                let failed = problems.iter().filter(|p| !p.note).count();
                let mut text = format!("Synced {}", sync_ago(*at));
                if *pending > 0 {
                    text += &format!(" · {}", olo_kit::tr!("{} to send", pending));
                }
                if failed > 0 {
                    text += &if failed == 1 { " · 1 problem".to_string() } else { format!(" · {failed} problems") };
                } else if !problems.is_empty() {
                    text += " · some items left out";
                }
                let more = (!problems.is_empty()).then(|| More::Problems(problems.clone()));
                Some((text, failed > 0, more))
            }
            (_, Some(SyncState::Failed { message, pending })) => {
                // The first clause; a click shows the rest.
                let first = message.split(['.', ',']).next().unwrap_or(message);
                let to_send = if *pending > 0 { format!(" · {}", olo_kit::tr!("{} to send", pending)) } else { String::new() };
                Some((olo_kit::tr!("Not synced: {}{}", first, to_send), true, Some(More::Text(message.clone()))))
            }
            _ => None,
        };
        // ("Synced a minute ago" is said again as the minutes pass, while
        // it counts them: `sync_ago`.)
        let said_again = match (&a.conn, &a.sync) {
            (Conn::Failed(_), _) => None,
            (_, Some(SyncState::Done { at, .. })) => {
                let secs = (chrono::Utc::now() - *at).num_seconds().max(0) as u64;
                (secs < 3600).then(|| Instant::now() + Duration::from_secs(60 - secs % 60))
            }
            _ => None,
        };
        self.wake.at(said_again, cx, |_, cx| cx.invalidate());
        let status_left = canvas({
            let left = left.clone();
            move |g, b| {
                let p = theme::palette();
                let r = style::label_fit(g, b.left(), b.center().y, style::Align::Left, left.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), c(p.panel_text), b.size.width);
                agent::record(g, agent::Node::label(left.clone(), r));
            }
        })
        .paint_key(style::key(&left))
        .flex_1()
        .min_w_0()
        .h_full();
        // A bar of its own along the bottom (painted, as Tracker's count bar
        // is: its text sits on the bar, not on the window's edge).
        let bar = canvas(|g, b| style::fill_rect(g, b, c(theme::palette().panel_background))).paint_key(0).absolute().inset_0();
        let mut status = div().relative().flex().flex_row().items_center().gap(px(m::SPACING)).h(px(STATUS_HEIGHT)).px(px(m::SPACING)).flex_shrink_0().child(bar).child(status_left);
        if let Some((text, bad, more)) = right {
            let clickable = more.is_some() || review_click;
            let text: SharedString = text.into();
            let width = f32::from(style::text_width(text.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL))).ceil() + 1.0;
            let label = text.clone();
            let el = canvas(move |g, b| {
                let p = theme::palette();
                let color = if bad { c(p.failure) } else { dim(&p) };
                let r = style::label(g, b.right(), b.center().y, style::Align::Right, label.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), color);
                agent::record(g, agent::Node { clickable, ..agent::Node::label(label.clone(), r) });
            })
            .paint_key(style::key((&text, bad, clickable)))
            .size_full();
            let mut holder = div().id("passwords-sync-status").w(px(width)).h_full().flex_shrink_0().child(el);
            if clickable {
                let more = Rc::new(more);
                holder = holder.cursor_pointer().on_click(move |_: &ClickEvent, _| {
                    let mut a = app();
                    match &*more {
                        Some(More::Text(t)) => a.show_problem(t.clone()),
                        Some(More::Problems(list)) => a.show_problems(list.clone()),
                        None if a.review.is_some() => a.open_review(),
                        None => a.sync_and_review(),
                    }
                });
            }
            status = status.child(holder);
        }
        let _ = p;

        // The three panes: the sources and the items here, the item a
        // view of its own. Where the window hasn't room for the three, the
        // sources give way to a menu of them over the items; where it
        // hasn't room for the items and the item either, they show one at
        // a time, the items first, an item chosen in front of them with a
        // way back (as Phone's conversations do).
        let shape = panes_for(f32::from(cx.viewport_size().width), f32::from(cx.viewport_size().height));
        self.one = shape == Panes::One;
        if !self.one || a.selected.is_none() {
            self.item_alone = false;
        }
        let column = if shape == Panes::One { f32::from(cx.viewport_size().width) - 2.0 * m::SPACING } else { LIST_WIDTH };
        let lead = (shape != Panes::All).then(|| self.source_menu(a));
        let items = self.items(a, column, shape == Panes::All, lead, cx);
        let row = div().flex_1().min_h_0().flex().flex_row().gap(px(m::SPACING)).p(px(m::SPACING));
        let mut notices = Self::notices(a);
        let panes = match shape {
            Panes::All => {
                let sources = self.sources(a, cx);
                row.child(div().w(px(SOURCES_WIDTH)).h_full().flex_shrink_0().child(sources))
                    .child(div().w(px(LIST_WIDTH)).h_full().flex_shrink_0().child(items))
                    .child(div().flex_1().min_w_0().h_full().child(&self.detail))
            }
            Panes::ListAndItem => {
                // In a horizontal third the source menu and filters need
                // two rows. Leave the list the full height of its pane.
                let mut detail = div().flex_1().min_w_0().h_full().flex().flex_col().gap(px(m::SPACING)).child(div().flex_1().min_h_0().child(&self.detail));
                if a.sync_lost && f32::from(cx.viewport_size().height) < 300.0 {
                    detail = detail.children(notices.take());
                }
                row.child(div().w(px(LIST_WIDTH)).h_full().flex_shrink_0().child(items)).child(detail)
            }
            Panes::One if self.item_alone => {
                let back = ArrowButton::back("Back to the Items").on_click(cx.listener(|v: &mut MainView, _: &ClickEvent, cx| {
                    v.item_alone = false;
                    cx.invalidate();
                }));
                // (Beside it, where it goes back to: the source the items
                // are from, as Weather's places and Phone's conversations
                // name theirs.)
                let source: SharedString = match &a.source {
                    Source::All => "All Items".into(),
                    Source::Vault(id) => a.vaults.iter().find(|v| &v.id == id).map(|v| v.title.clone()).unwrap_or_default().into(),
                    Source::Category(cat) => plural(*cat),
                    Source::Archive => SharedString::new(crate::item_archive()),
                };
                let back =
                    div().flex().flex_row().items_center().gap(px(m::TIGHT)).h(px(m::CONTROL_HEIGHT)).child(back).child(div().flex_1().min_w_0().child(StringView::new(source).bold(true).cut(true)));
                row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .gap(px(m::SPACING))
                        .child(div().w_full().flex().flex_shrink_0().child(back.w_full()))
                        .child(div().flex_1().min_h_0().child(&self.detail)),
                )
            }
            Panes::One => row.child(div().flex_1().min_w_0().h_full().child(items)),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(rule(cx))
            .child(panes)
            .children(notices.map(|lines| div().w_full().px(px(m::SPACING)).pb(px(m::SPACING)).child(lines)))
            .child(rule(cx))
            .child(status)
            .into_any_element()
    }

    fn notices(a: &Passwords) -> Option<Element> {
        if !a.sync_lost && a.cleanup == Cleanup::Done {
            return None;
        }
        let mut lines = div().w_full().flex().flex_col().gap(px(m::SPACING));
        if a.sync_lost {
            lines = lines.child(StringView::new("Passwords couldn’t record the last sync. Review the changes at the next sync.").wrap(true));
        }
        if a.cleanup != Cleanup::Done {
            let retry = Button::new("Try Again").enabled(a.cleanup == Cleanup::Pending).on_click(|_: &ClickEvent, _| app().retry_cleanup());
            let line = StringView::new("The old key is still in your login keyring. Passwords will try to remove it next time.").wrap(true);
            lines = lines.child(div().w_full().flex().flex_row().items_center().gap(px(m::SPACING)).child(div().flex_1().min_w_0().child(line)).child(retry));
        }
        Some(lines.into_any_element())
    }

    /// The sources as a menu over the items, where they've given way:
    /// All Items, each vault, each category there is and the Archive, as
    /// `sources` lists them ("Source" for agents).
    fn source_menu(&mut self, a: &mut Passwords) -> Element {
        let mut names: Vec<SharedString> = vec![SharedString::from("All Items")];
        let mut of: Vec<Source> = vec![Source::All];
        for v in &a.vaults {
            names.push(v.title.clone().into());
            of.push(Source::Vault(v.id.clone()));
        }
        for row in &self.categories {
            names.push(row.name.clone());
            of.push(Source::Category(row.category));
        }
        if a.items.iter().any(|i| i.state == ItemState::Archived) {
            names.push(SharedString::new(crate::item_archive()));
            of.push(Source::Archive);
        }
        let at = of.iter().position(|s| *s == a.source).unwrap_or(0);
        div()
            .flex()
            .flex_shrink_0()
            .child(MenuField::new("passwords-source", names, at).name("Source").on_change(move |i: &usize, _| {
                if let Some(s) = of.get(*i) {
                    app().set_source(s.clone());
                }
            }))
            .into_any_element()
    }

    /// The sources: All Items, the vaults (under their accounts' names
    /// with several), the categories there are, and the Archive.
    fn sources(&mut self, a: &mut Passwords, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        let active = |i: &&ItemOverview| i.state == ItemState::Active;
        let mut rows: Vec<Row> = Vec::new();
        let mut of: Vec<Option<Source>> = Vec::new();
        let mut push = |row: Row, source: Option<Source>| {
            rows.push(row);
            of.push(source);
        };
        push(Row::new("passwords", "All Items").value(a.items.iter().filter(active).count().to_string()), Some(Source::All));
        // With several accounts, each account's vaults under its name (as
        // Tracker lists volumes), then any kept only here.
        let mut groups: Vec<(String, Vec<&onepassword::VaultOverview>)> = Vec::new();
        if a.settings.accounts.len() > 1 {
            for l in &a.settings.accounts {
                groups.push((l.label.clone(), a.vaults.iter().filter(|v| a.vault_accounts.get(&v.id) == Some(&l.id)).collect()));
            }
            let here: Vec<_> = a.vaults.iter().filter(|v| !a.vault_accounts.contains_key(&v.id)).collect();
            if !here.is_empty() {
                groups.push((olo_kit::words::tr("On This Computer").into(), here));
            }
        } else if !a.vaults.is_empty() {
            groups.push((words::tr("Vaults").into(), a.vaults.iter().collect()));
        }
        for (heading, vaults) in groups.into_iter().filter(|(_, v)| !v.is_empty()) {
            push(Row::heading(heading), None);
            for v in vaults {
                let n = a.items.iter().filter(active).filter(|i| i.vault_id == v.id).count();
                push(Row::new("vault", v.title.clone()).value(n.to_string()), Some(Source::Vault(v.id.clone())));
            }
        }
        if !self.categories.is_empty() {
            push(Row::heading("Categories"), None);
            for row in &self.categories {
                push(Row::new(icon(row.category), row.name.clone()).value(row.count.to_string()), Some(Source::Category(row.category)));
            }
        }
        let archived = a.items.iter().filter(|i| i.state == ItemState::Archived).count();
        if archived > 0 {
            push(Row::heading(""), None);
            push(Row::new("archive", SharedString::new(crate::item_archive())).value(archived.to_string()), Some(Source::Archive));
        }
        let chosen = of.iter().position(|s| s.as_ref() == Some(&a.source)).unwrap_or(0);
        let menu_of = of.clone();
        let list = Sidebar::new("passwords-sources", rows, chosen)
            .bare()
            .on_choose(move |i: &usize, _| {
                if let Some(Some(source)) = of.get(*i) {
                    app().set_source(source.clone());
                }
            })
            // A vault's right-click: Vault Info…, Delete Vault…, New Vault….
            .on_menu(move |(i, at): &(usize, olo_kit::Point<olo_kit::Pixels>), cx| {
                let Some(Some(Source::Vault(id))) = menu_of.get(*i) else { return };
                let shown = app().vault_menu(id);
                if let Some(m) = shown {
                    menu::context_menu(cx, m, *at, |cmd, _| app().command(cmd));
                }
            })
            .build(cx);
        well(edge(cx), p.list_background, list)
    }

    /// The filters over the list and the list: each item's icon, title
    /// and what tells it apart (the search's finds marked).
    /// The filters and the items, `width` points across; `beside`: the
    /// sources beside them; else `lead`, the sources' menu, first in the
    /// filters' row (they go under it where they don't fit beside it).
    fn items(&mut self, a: &mut Passwords, width: f32, beside: bool, lead: Option<Element>, cx: &mut Cx<Self>) -> Element {
        let visible = a.visible();
        // The filters over the list (tags, what items have); the rest are
        // typed (`type:`, `vault:`, `site:`, `user:`), suggested as they are.
        let line = edge(cx);
        // Their text over the list's icons, level with the sources' first
        // row beside them (inside its well's lines); under the sources'
        // menu, where it starts and a spacing under it.
        let (indent, top) = if beside { (line + m::SPACING - m::TEXT_INSET, line + m::TIGHT + (sidebar::ROW - m::CONTROL_HEIGHT) / 2.0) } else { (0.0, 0.0) };
        // (What the menus choose goes into the search field, which the app
        // follows: `FilterBar::drives`.)
        let filters = FilterBar::new("passwords", a.search.clone(), self.facets.clone()).no_clear().max_width(width - indent).drives(&self.search);

        // The list, its selection the app's (single or multi-select).
        let selected = visible.iter().position(|i| Some(&i.id) == a.selected.as_ref());
        let selected_set: std::collections::BTreeSet<usize> =
            if a.selected_ids.is_empty() { selected.into_iter().collect() } else { visible.iter().enumerate().filter(|(_, i)| a.selected_ids.contains(&i.id)).map(|(idx, _)| idx).collect() };
        let reveal = std::mem::take(&mut a.reveal_selection);
        {
            let mut s = self.list.state_mut();
            if s.selected != selected_set {
                s.selected = selected_set;
            }
            if s.cursor != selected && s.selected.len() <= 1 {
                s.cursor = selected;
                s.anchor = selected;
            }
        }
        if reveal && let Some(r) = selected {
            self.list.reveal(cx, r);
        }
        if self.listed_for.as_ref().is_none_or(|(rev, source, search)| *rev != a.rev || *source != a.source || *search != a.search) {
            self.listed_for = Some((a.rev, a.source.clone(), a.search.clone()));
            self.query = Rc::new(Query::parse(&a.search, &search::keys(&self.facets)));
            self.searched = a.search.clone();
            // Under each title, where the search found it when that's
            // inside it (a section, a field), else its username or site.
            let found = a.found();
            self.subtitles = Rc::new(
                visible
                    .iter()
                    .zip(found.iter())
                    .map(|(i, f)| match f {
                        Some(found) => (found.clone(), false),
                        None => (a.subtitle(i), a.fingerprint_of(i).is_some()),
                    })
                    .collect(),
            );
            self.rows = visible.clone();
        }
        let empty = if a.loading {
            "Loading…"
        } else if !a.search.is_empty() {
            "Nothing matches."
        } else {
            "No items."
        };
        let list = ColumnListView::new(cx, "passwords-items", &self.list, vec![Column::new("", 100.0)], visible.len(), |v: &MainView, cell, g| {
            let Some(item) = v.rows.get(cell.row) else { return };
            let b = cell.bounds;
            icons::paint(g, style::snap_centred(g, point(b.left() + px(m::SPACING + 16.0), b.center().y), 32.0, 32.0), icon(item.category));
            let x = b.left() + px(m::SPACING * 2.0 + 32.0);
            let width = (b.right() - x - px(m::SPACING)).max(px(0.0));
            let p = theme::palette();
            let mark = search::mark_color(&p);
            let (sub, mono) = v.subtitles.get(cell.row).cloned().unwrap_or_default();
            let ui = style::ui_font(FontWeight::NORMAL);
            let sub_font = if mono { style::mono_font(FontWeight::NORMAL) } else { ui.clone() };
            for (text, size, color, dy, font) in
                [(item.title.clone(), style::PLAIN_SIZE, cell.text_color, -8.0, ui), (sub, style::SMALL_SIZE, if cell.selected { cell.text_color } else { dim(&p) }, 8.0, sub_font)]
            {
                // What the search found, marked (not on the selection's own
                // colour, which it would fight).
                let runs = if cell.selected || v.query.is_empty() { plain_run(&text, font.clone(), color) } else { search::highlight(&text, &v.query, &font, color, mark) };
                style::label_runs_fit(g, x, b.center().y + px(dy), style::Align::Left, text.clone().into(), size, &runs, width);
                cell.say(text);
            }
        })
        .row_key(|v: &MainView, row| match v.rows.get(row) {
            Some(i) => style::key((&i.id, &i.title, i.category.as_str(), v.subtitles.get(row), &v.searched)),
            None => 0,
        })
        .no_header()
        .row_height(ITEM_ROW)
        .empty_text(empty)
        .on_select(cx.listener(|v: &mut MainView, _: &(), cx| {
            let (rows, cursor) = {
                let s = v.list.state();
                (s.selected.iter().copied().collect::<Vec<usize>>(), s.cursor)
            };
            let ids: Vec<String> = rows.iter().filter_map(|&r| v.rows.get(r).map(|i| i.id.clone())).collect();
            let primary = cursor.and_then(|r| v.rows.get(r).map(|i| i.id.clone())).or_else(|| ids.first().cloned());
            if !ids.is_empty() {
                let single = ids.len() == 1;
                app().select_many(ids, primary);
                // (One at a time: a single item chosen comes in front.)
                if v.one && single {
                    v.item_alone = true;
                    cx.invalidate();
                }
            }
        }))
        .on_open(|_: &usize, _| app().open_website())
        .on_context(cx.listener(|v: &mut MainView, &(row, at): &(usize, Point<Pixels>), cx| {
            let ids: Vec<String> = {
                let s = v.list.state();
                if s.selected.contains(&row) && s.selected.len() >= 2 {
                    s.selected.iter().filter_map(|&r| v.rows.get(r).map(|i| i.id.clone())).collect()
                } else {
                    v.rows.get(row).map(|i| vec![i.id.clone()]).unwrap_or_default()
                }
            };
            if ids.is_empty() {
                return;
            }
            let primary = v.rows.get(row).map(|i| i.id.clone());
            let shown = {
                let mut a = app();
                a.select_many(ids.clone(), primary);
                a.item_menu(&ids)
            };
            if let Some(m) = shown {
                menu::context_menu(cx, m, at, |cmd, _| app().command(cmd));
            }
        }));
        // Rows of their own height, scrolled: level with the sources and the
        // item's fields beside them only by chance.
        let grid = canvas(olo_kit::review::own_grid).paint_key(0).absolute().inset_0();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(match lead {
                Some(lead) => div().flex().flex_wrap().gap(px(m::SPACING)).flex_shrink_0().child(lead).child(filters).into_any_element(),
                None => div().pt(px(top)).pl(px(indent)).h(px(top + m::CONTROL_HEIGHT)).flex_shrink_0().child(filters).into_any_element(),
            })
            .child(div().relative().flex_1().min_h_0().mt(px(m::SPACING)).child(list).child(grid))
            .into_any_element()
    }
}

impl View for MainView {
    type Message = MainMsg;

    fn message(&mut self, _: MainMsg, cx: &mut Cx<Self>) {
        let locked = app().lock.locked;
        self.detail.update(cx, |detail, cx| {
            if locked {
                detail.form = None;
                detail.reveals.clear();
            }
            cx.invalidate();
        });
        cx.invalidate();
    }

    fn command(&mut self, command: &str, _: &mut Cx<Self>) -> bool {
        app().command(command);
        true
    }

    fn close_requested(&mut self, _: &mut Cx<Self>) -> bool {
        app().close_requested()
    }

    fn window_activated(&mut self, active: bool, cx: &mut Cx<Self>) {
        // (Touch ID is listened for only while the window is in front.)
        {
            let mut a = app();
            let focused = active && !a.screen_locked;
            a.lock.focus(focused);
        }
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let mut a = app();
        self.take_asks(&mut a, cx);
        // (Said from what's held here now; asked again of the app when
        // they're used, where it isn't in the middle of something.)
        let bar = MenuBar::asked(cx, a.menus(), |_| crate::app_if_free().map(|a| a.menus()), olo_kit::menu::on_command, false);
        let body = if a.conn == Conn::Setup {
            self.setup(&mut a, cx)
        } else if a.lock.locked {
            self.locked(&mut a, cx)
        } else {
            match a.conn.clone() {
                Conn::Connecting if a.items.is_empty() => panel("passwords", "Opening your passwords…", String::new(), div(), short(cx), &self.panel_scroll),
                Conn::Failed(message) if a.items.is_empty() => panel(
                    "warning",
                    "Can’t open your passwords",
                    message,
                    button_row().child(Button::new("Try Again").default(true).on_click(|_: &ClickEvent, _| app().connect())),
                    short(cx),
                    &self.panel_scroll,
                ),
                Conn::Ready if a.items.is_empty() && a.sync == Some(SyncState::Running) => {
                    let account = a.account_label();
                    let message = olo_kit::tr!("Copying the items in {} from 1Password. If 1Password asks whether to allow Passwords, choose Allow (and unlock it if it is locked).", account);
                    panel("passwords", "Bringing in your items…", message, div(), short(cx), &self.panel_scroll)
                }
                _ => self.browser(&mut a, cx),
            }
        };
        drop(a);
        div()
            .size_full()
            .flex()
            .flex_col()
            // Anything the person does puts off the auto-lock.
            .on_window_mouse_down(cx.listener(|_: &mut MainView, _: &MouseDownEvent, cx| {
                let mut a = app();
                a.used();
                // (Locked, the password's field keeps the keyboard: a
                // press beside it would leave nothing to type in.)
                if a.lock.locked {
                    cx.invalidate();
                }
            }))
            .capture_key_down(cx.listener(|v: &mut MainView, e: &KeyDownEvent, cx| v.key(e, cx)))
            // The mouse's back and forward buttons: Go ▸ Back and Forward.
            .on_mouse_down(MouseButton::Navigate(olo_kit::NavigationDirection::Back), |_: &MouseDownEvent, _| app().go(-1))
            .on_mouse_down(MouseButton::Navigate(olo_kit::NavigationDirection::Forward), |_: &MouseDownEvent, _| app().go(1))
            .child(bar)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}

/// `text`, all of it in `font` and `color`.
fn plain_run(text: &str, font: Font, color: Hsla) -> Vec<TextRun> {
    vec![TextRun { len: text.len(), font, color, background_color: None, underline: None, strikethrough: None, size: None }]
}

/// `text` in `font` and `color`, what `mark` looks for marked.
fn marked(text: &str, mark: Option<&Query>, font: Font, color: Hsla, p: &olo_theme::Palette) -> Vec<TextRun> {
    match mark {
        Some(q) => search::highlight(text, q, &font, color, search::mark_color(p)),
        None => plain_run(text, font, color),
    }
}

/// The sections and fields a search asks for by name (`section:`,
/// `field:`, and those it leaves out with `-section:`, `-field:`).
struct Asked<'a> {
    sections: Vec<&'a Needle>,
    fields: Vec<&'a Needle>,
    not_sections: Vec<&'a Needle>,
    not_fields: Vec<&'a Needle>,
}

impl<'a> Asked<'a> {
    fn of(q: &'a Query) -> Asked<'a> {
        Asked { sections: q.values("section"), fields: q.values("field"), not_sections: q.left_out("section"), not_fields: q.left_out("field") }
    }

    /// Whether it leaves anything of an item out.
    fn narrows(&self) -> bool {
        !(self.sections.is_empty() && self.fields.is_empty() && self.not_sections.is_empty() && self.not_fields.is_empty())
    }

    /// Whether a field labelled `label`, in section `section` (titled; or
    /// none: ""), shows.
    fn shows(&self, section: &str, label: &str) -> bool {
        let any = |list: &[&Needle], name: &str| list.iter().any(|n| crate::names(n, name));
        (self.sections.is_empty() || any(&self.sections, section)) && (self.fields.is_empty() || any(&self.fields, label)) && !any(&self.not_sections, section) && !any(&self.not_fields, label)
    }
}

fn date(t: DateTime<Utc>) -> String {
    when::full(t.timestamp(), when::twenty_four_hour())
}

/// A line of dim italics across the item pane, under its header.
fn italic_note(text: &'static str) -> Element {
    canvas(move |g, b| {
        let p = theme::palette();
        let mut font = style::ui_font(FontWeight::NORMAL);
        font.style = FontStyle::Italic;
        let room = b.size.width - px(2.0 * m::WINDOW_INSET);
        let r = style::label_fit(g, b.left() + px(m::WINDOW_INSET), b.center().y, style::Align::Left, text, style::PLAIN_SIZE, font, dim(&p), room);
        agent::record(g, agent::Node::label(text, r));
    })
    .paint_key(style::key(text))
    .w_full()
    .h(px(28.0))
    .flex_shrink_0()
}

/// An item's header: its icon, title, kind and vault, and its primary
/// action. Edit or Unarchive shares the title's line if both fit, then
/// the kind's line if there's room there. Otherwise it gets its own row.
fn header(title: &str, category: ItemCategory, vault: &str, action: Option<Button>, pane: f32) -> Element {
    let title: SharedString = title.to_owned().into();
    let label = words::tr(category.label());
    let sub: SharedString = if vault.is_empty() { label.to_string() } else { format!("{label}  ·  {vault}") }.into();
    let inset = m::WINDOW_INSET;
    let x = inset * 2.0 + 48.0;
    let button_room = action.as_ref().map_or(0.0, |b| b.natural_width() + m::SPACING);
    let room = pane - x - inset - button_room;
    let beside_title = action.is_some() && f32::from(style::text_width(title.clone(), TITLE_SIZE, style::ui_font(FontWeight::BOLD))).ceil() <= room;
    let beside_kind = action.is_some() && !beside_title && f32::from(style::text_width(sub.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL))).ceil() <= room;
    // Leave room for descenders above a button on the second line.
    let spread = if beside_kind { m::TIGHT / 2.0 } else { 0.0 };
    let kind_y = inset + 38.0 + spread;
    let edit_w = if beside_kind { button_room } else { 0.0 };
    let (face_title, face_sub) = (title.clone(), sub.clone());
    let face = canvas(move |g, b| {
        let p = theme::palette();
        icons::paint(g, Bounds { origin: b.origin + point(px(inset), px(inset)), size: size(px(48.0), px(48.0)) }, icon(category));
        if !beside_title {
            let room = (b.right() - b.left() - px(x + inset)).max(px(0.0));
            let font = style::ui_font(FontWeight::BOLD);
            let baseline = style::baseline_at(g, b.top() + px(inset + TITLE_MIDDLE - spread), TITLE_SIZE);
            let t = style::label_on_baseline_fit(g, b.left() + px(x), baseline, style::Align::Left, face_title.clone(), TITLE_SIZE, font, c(p.document_text), room);
            agent::record(g, agent::Node { role: "Heading", name: Some(face_title.clone()), bounds: t, enabled: true, ..Default::default() });
        }
        let sub_room = (b.right() - b.left() - px(x + inset + edit_w)).max(px(0.0));
        let s = style::label_fit(g, b.left() + px(x), b.top() + px(kind_y), style::Align::Left, face_sub.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), dim(&p), sub_room);
        agent::record(g, agent::Node::label(face_sub.clone(), s));
        style::hline_above(g, b.left() + px(inset), b.right() - px(inset), b.bottom(), style::shade(&p, p.document_background, 1.15));
    })
    .paint_key(style::key((&title, &sub, category.as_str(), beside_title, edit_w.to_bits())))
    .absolute()
    .inset_0();
    let mut out = div().relative().w_full().h(px(48.0 + 2.0 * inset)).flex_shrink_0().child(face);
    if let Some(button) = action {
        if beside_kind {
            let top = kind_y - m::CONTROL_HEIGHT / 2.0;
            return out.child(div().absolute().right(px(inset)).top(px(top)).child(button));
        }
        if !beside_title {
            let top = inset + 48.0 + m::SPACING;
            return out.h(px(top + m::CONTROL_HEIGHT + inset)).child(div().absolute().right(px(inset)).top(px(top)).child(button));
        }
        // The button lower than the title's middle, so its label shares
        // the title's baseline; the title drawn in the button's row, its
        // middle where the button's is.
        let lift = (TITLE_SIZE - style::PLAIN_SIZE) * style::CAP_HEIGHT / 2.0;
        let top = inset + TITLE_MIDDLE + lift - m::CONTROL_HEIGHT / 2.0;
        let key = style::key(&title);
        let named = canvas(move |g, b| {
            let p = theme::palette();
            let font = style::ui_font(FontWeight::BOLD);
            let baseline = style::baseline_at(g, b.center().y, style::PLAIN_SIZE);
            let t = style::label_on_baseline_fit(g, b.left(), baseline, style::Align::Left, title.clone(), TITLE_SIZE, font, c(p.document_text), (b.size.width - px(m::SPACING)).max(px(0.0)));
            agent::record(g, agent::Node { role: "Heading", name: Some(title.clone()), bounds: t, enabled: true, ..Default::default() });
        })
        .paint_key(key)
        .flex_1()
        .min_w_0()
        .h(px(m::CONTROL_HEIGHT));
        out = out.child(div().absolute().left(px(x)).right(px(inset)).top(px(top)).flex().flex_row().items_center().child(named).child(button));
    }
    out
}

/// A section's title over its fields, what `mark` looks for marked.
fn section_heading(title: String, mark: Option<Rc<Query>>, searched: &str) -> Element {
    let title: SharedString = title.into();
    let key = style::key((&title, mark.is_some().then_some(searched)));
    canvas(move |g, b| {
        let p = theme::palette();
        let runs = marked(&title, mark.as_deref(), style::ui_font(FontWeight::BOLD), c(p.document_text), &p);
        let r = style::label_runs(g, b.left() + px(m::WINDOW_INSET), b.bottom() - px(9.0), style::Align::Left, title.clone(), style::PLAIN_SIZE, &runs);
        agent::record(g, agent::Node { role: "Heading", name: Some(title.clone()), bounds: r, enabled: true, ..Default::default() });
    })
    .paint_key(key)
    .w_full()
    .h(px(30.0))
    .flex_shrink_0()
}

/// Why Passwords' SSH agent can't offer the key `value` (none: it can),
/// worked out once a key: an RSA key read at every hover took its time.
fn why_not_offered(value: &str) -> Option<String> {
    use std::{cell::RefCell, collections::HashMap, hash::Hasher as _};
    thread_local! {
        static SEEN: RefCell<HashMap<u64, Option<String>>> = RefCell::new(HashMap::new());
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    h.write(value.as_bytes());
    let id = h.finish();
    SEEN.with(|seen| seen.borrow_mut().entry(id).or_insert_with(|| crate::agent::private_key(value).err()).clone())
}

/// What follows from the SSH key `value` (its public key, fingerprint and
/// kind), worked out once a key, as [`why_not_offered`] is.
pub(crate) fn derived_of(value: &str) -> Option<crate::agent::Derived> {
    use std::{cell::RefCell, collections::HashMap, hash::Hasher as _};
    thread_local! {
        static SEEN: RefCell<HashMap<u64, Option<crate::agent::Derived>>> = RefCell::new(HashMap::new());
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    h.write(value.as_bytes());
    let id = h.finish();
    SEEN.with(|seen| seen.borrow_mut().entry(id).or_insert_with(|| crate::agent::derived(value)).clone())
}

/// Where an SSH key's public key would be, for a key that can't be read (a
/// key under a passphrase in an older form, which keeps its public part
/// sealed too; not a key at all): said, so that the rows a readable key
/// has aren't simply missing (Opus's look, 2026-11-24: "the empty one looks
/// like a bug").
fn unread_public_key(why: String) -> Element {
    let text: SharedString = olo_kit::tr!("can’t be read: {}", why).into();
    let key = style::key(&text);
    let face = canvas(move |g, b| {
        let p = theme::palette();
        let x = b.left() + px(m::WINDOW_INSET);
        let room = (b.right() - x - px(m::WINDOW_INSET)).max(px(0.0));
        let label: SharedString = "public key".into();
        let l = style::label_fit(g, x, b.top() + px(FIELD_LABEL_Y), style::Align::Left, label.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), dim(&p), room);
        let v = style::label_fit(g, x, b.top() + px(FIELD_VALUE_Y), style::Align::Left, text.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), dim(&p), room);
        agent::record(g, agent::Node { role: "Label", name: Some(label), value: Some(text.clone()), bounds: l.union(&v), enabled: true, ..Default::default() });
    })
    .paint_key(key)
    .absolute()
    .inset_0();
    div().relative().w_full().h(px(FIELD_ROW)).flex_shrink_0().child(face).into_any_element()
}

/// Value `value` in lines of at most `per` characters, two at most: when
/// it's longer still, the second ends with the value's own end, after
/// "…" (an RSA key's public key: its start and its end).
fn wrapped(value: &str, per: usize) -> Vec<String> {
    let chars: Vec<char> = value.chars().collect();
    let per = per.max(8);
    if chars.len() <= per {
        return vec![value.to_owned()];
    }
    let rest = &chars[per..];
    let second: String = if rest.len() <= per { rest.iter().collect() } else { std::iter::once('…').chain(chars[chars.len() - (per - 1)..].iter().copied()).collect() };
    vec![chars[..per].iter().collect(), second]
}

/// How a field's value reads.
fn shown(f: &ItemField, revealed: bool) -> (String, bool) {
    let masked = || "•".repeat(10);
    match f.field_type {
        ItemFieldType::Concealed | ItemFieldType::SshKey if !revealed => (masked(), true),
        ItemFieldType::Totp => {
            let code = crate::otp_code(&f.value).or_else(|| f.otp().and_then(|o| o.code.clone()));
            match code {
                Some(c) if c.len() == 6 => (format!("{} {}", &c[..3], &c[3..]), true),
                Some(c) => (c, true),
                None => (olo_kit::words::tr("Invalid one-time password secret").into(), false),
            }
        }
        ItemFieldType::CreditCardNumber if !revealed => {
            let digits: String = f.value.chars().filter(|c| c.is_ascii_digit()).collect();
            let last = &digits[digits.len().saturating_sub(4)..];
            (format!("•••• {last}"), true)
        }
        ItemFieldType::CreditCardNumber => {
            let digits: Vec<char> = f.value.chars().filter(|c| c.is_ascii_digit()).collect();
            (digits.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" "), true)
        }
        // 08/2029, as 1Password shows it (and one kept by an older
        // Passwords as 202908).
        ItemFieldType::MonthYear => (onepassword::fields::month_year(&f.value).unwrap_or_else(|| f.value.clone()), false),
        ItemFieldType::Date => match chrono::NaiveDate::parse_from_str(&f.value, "%Y-%m-%d") {
            Ok(d) => (when::calendar(d).written(false, true), false),
            Err(_) => (f.value.clone(), false),
        },
        ItemFieldType::Address => (onepassword::fields::address_text(&onepassword::fields::address(f)), false),
        // (An SSH key's public key and fingerprint too, compared by eye
        // character by character: l, I and 1, O and 0.)
        _ => (
            f.value.clone(),
            matches!(f.field_type, ItemFieldType::Concealed | ItemFieldType::SshKey)
                || (f.field_type == ItemFieldType::Text && (f.id == crate::agent::PUBLIC_KEY || f.id == crate::agent::FINGERPRINT)),
        ),
    }
}

/// What the item pane is told.
pub enum DetailMsg {
    /// A field dragged out of it was dropped (or the drag given up).
    Dragged,
}

/// The selected item (or the editor): its header, fields, websites,
/// notes, tags and dates.
pub struct Detail {
    /// The editor's text fields, made for the app's editor as its fields
    /// were when the app's count of them (`Ui::form`) was `form_rev`.
    form: Option<EditForm>,
    form_rev: u64,
    /// Which of the form's secrets show, as the fields have it.
    reveals: Vec<bool>,
    /// The field the pointer is over: its Copy (and Show) show.
    hover: Option<String>,
    /// The field pressed, and where: released there it's a click, moved
    /// it's dragged out.
    press: Option<(String, Point<Pixels>)>,
    scroll: ScrollHandle,
    editor_scroll: ScrollHandle,
    /// The next second, while a one-time code counts down.
    wake: Due,
    /// How wide the item's pane's content is (`detail_width`), as its
    /// rows are made: where a long value wraps.
    width: f32,
}

impl Detail {
    pub fn new(_: &mut Cx<Detail>) -> Detail {
        Detail { form: None, form_rev: 0, reveals: Vec::new(), hover: None, press: None, scroll: ScrollHandle::new(), editor_scroll: ScrollHandle::new(), wake: Due::default(), width: 0.0 }
    }

    /// The passphrase typed for a key file being imported, tried.
    pub fn open_key(&mut self, cx: &mut Cx<Self>) {
        let Some(form) = &self.form else { return };
        let passphrase = form.passphrase.read(cx).text().to_string();
        app().open_key_with(passphrase);
    }

    /// Something was typed in the editor's field `slot`: into the editor.
    pub fn typed(&mut self, slot: Slot, cx: &mut Cx<Self>) {
        let Some(text) = self.form.as_ref().and_then(|f| f.field(slot)).map(|f| f.read(cx).text().to_owned()) else { return };
        let mut a = app();
        // (Not what was typed in a form that has gone since.)
        if self.form_rev != a.ui.form {
            return;
        }
        if let Some(ed) = a.editor.as_mut() {
            slot.put(ed, text);
        }
    }

    /// What the app wants of the pane's own things, done: the editor's
    /// form made for its fields as they are now, its secrets shown or
    /// hidden, a value put in, and where it's scrolled.
    fn take_asks(&mut self, a: &mut Passwords, cx: &mut Cx<Self>) {
        if self.form_rev != a.ui.form {
            self.form_rev = a.ui.form;
            self.form = a.editor.as_ref().map(|e| EditForm::new(e, cx));
            self.reveals = a.editor.as_ref().map(|e| e.fields.iter().map(|f| f.reveal).collect()).unwrap_or_default();
            self.hover = None;
            self.press = None;
        }
        if let Some((i, text, shown)) = a.ui.form_value.take()
            && let Some(form) = &self.form
        {
            form.set_value(i, &text, shown, cx);
            if let Some(r) = self.reveals.get_mut(i) {
                *r = shown;
            }
        }
        if let Some(form) = &self.form {
            if std::mem::take(&mut a.ui.clear_passphrase) {
                form.passphrase.update(cx, |f, cx| f.set_text(String::new(), cx));
            }
            if std::mem::take(&mut a.ui.focus_passphrase) {
                form.passphrase.focus(cx);
            }
        }
        if let (Some(e), Some(form)) = (&a.editor, &self.form) {
            for (i, f) in e.fields.iter().enumerate() {
                if self.reveals.get(i).is_some_and(|r| *r != f.reveal) {
                    form.reveal(i, f.reveal, cx);
                    self.reveals[i] = f.reveal;
                }
            }
        }
        if std::mem::take(&mut a.ui.editor_top) {
            self.editor_scroll.set_offset(cx, point(px(0.0), px(0.0)));
        }
        if std::mem::take(&mut a.ui.editor_bottom) {
            self.editor_scroll.scroll_to_bottom(cx);
        }
        if std::mem::take(&mut a.ui.detail_top) {
            self.scroll.set_offset(cx, point(px(0.0), px(0.0)));
        }
    }

    /// Drags a field's value out, onto another app's field: the value (a
    /// one-time password's current code), drawn as the field's name,
    /// never the secret.
    fn drag(&mut self, item: &str, field: &str, cx: &mut Cx<Self>) {
        let Some((value, label)) = app().dragged_field(item, field) else { return };
        let icon = olo_kit::dnd::picture(cx, "passwords", 32.0, Some(&label), point(px(16.0), px(16.0)));
        let bytes: Arc<[u8]> = Arc::from(value.into_bytes());
        let drag = OutgoingDrag {
            types: vec![("text/plain;charset=utf-8".into(), bytes.clone()), ("text/plain".into(), bytes.clone()), ("UTF8_STRING".into(), bytes)],
            copy: true,
            move_: false,
            ask: false,
            icon,
        };
        olo_kit::dnd::start(cx, drag, |_| DetailMsg::Dragged);
    }

    /// A file attached to the item: its name and size, and, while the
    /// pointer is over it, Save… (a click on it saves it too): written
    /// where the person chooses, from what's kept here. Its name's room
    /// keeps Save…'s, so nothing moves as the pointer comes.
    /// (`kept`: it's here; one not yet says it comes with the next sync,
    /// and isn't offered to be saved.)
    fn file_row(&self, cx: &mut Cx<Self>, file: &onepassword::ItemFile, kept: bool) -> Element {
        let key = format!("file:{}", file.attributes.id);
        let hovered = kept && self.hover.as_deref() == Some(key.as_str());
        let name: SharedString = file.attributes.name.clone().into();
        let size = olo_kit_base::files::format_size(u64::from(file.attributes.size));
        let size: SharedString = if kept { size.into() } else { olo_kit::tr!("{} · comes with the next sync", size).into() };
        let face_key = style::key((&name, &size, hovered, kept));
        let (face_name, face_size) = (name.clone(), size.clone());
        let face = canvas(move |g, b| {
            let p = theme::palette();
            if hovered {
                let side = m::WINDOW_INSET - BAND_PAD;
                let lit = style::snap(g, Bounds::from_corners(b.origin + point(px(side), px(1.0)), b.bottom_right() - point(px(side), px(1.0))));
                let ground = if p.mode == olo_theme::ThemeMode::Dark { c(olo_theme::mix(p.document_background, p.document_text, 0.07)) } else { style::shade(&p, p.document_background, 1.04) };
                g.paint_quad(fill(lit, ground));
            }
            // (A document's mini icon, as Tracker lists a file: it reads as
            // a file, one to act on, not a line of text. Opus's look.)
            let left_edge = b.left() + px(m::WINDOW_INSET);
            icons::paint(g, style::snap_centred(g, point(left_edge + px(FILE_ICON / 2.0), b.center().y), FILE_ICON, FILE_ICON), "document");
            let x = left_edge + px(FILE_ICON + m::TIGHT);
            let room = (b.right() - x - px(m::WINDOW_INSET + FIELD_BUTTON + m::SPACING)).max(px(0.0));
            // (Its name and size on one baseline; one not here yet all in
            // the dim ink, so it reads as not to be saved.)
            let base = style::baseline_at(g, b.center().y, style::PLAIN_SIZE);
            let ink = if kept { c(p.document_text) } else { dim(&p) };
            let n = style::label_on_baseline_fit(g, x, base, style::Align::Left, face_name.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), ink, room);
            let left = (room - (n.right() - x) - px(m::TIGHT)).max(px(0.0));
            let s = style::label_on_baseline_fit(g, n.right() + px(m::TIGHT), base, style::Align::Left, face_size.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), dim(&p), left);
            agent::record(g, agent::Node { role: "Label", name: Some(face_name.clone()), value: Some(face_size.clone()), bounds: n.union(&s), enabled: true, clickable: true, ..Default::default() });
        })
        .paint_key(face_key)
        .absolute()
        .inset_0();
        let (hover_key, id, file_name) = (key.clone(), file.attributes.id.clone(), file.attributes.name.clone());
        let (click_id, click_name) = (id.clone(), file_name.clone());
        let mut row = div()
            .id(SharedString::from(format!("row-{key}")))
            .relative()
            .w_full()
            .h(px(FILE_ROW))
            .flex_shrink_0()
            .child(face)
            .on_hover(cx.listener(move |d: &mut Detail, over: &bool, cx| {
                let here = d.hover.as_deref() == Some(hover_key.as_str());
                if *over && !here {
                    d.hover = Some(hover_key.clone());
                    cx.invalidate();
                } else if !*over && here {
                    d.hover = None;
                    cx.invalidate();
                }
            }))
            .on_click(move |_: &ClickEvent, _| {
                if kept {
                    app().save_file(click_id.clone(), click_name.clone());
                }
            });
        if hovered {
            row = row.child(
                div()
                    .absolute()
                    .right(px(m::WINDOW_INSET))
                    .top(px((FILE_ROW - olo_kit::widgets::SMALL_BUTTON_HEIGHT) / 2.0))
                    .child(Button::new("Save…").id(format!("save-{key}")).small().min_width(FIELD_BUTTON).on_click(move |_: &ClickEvent, _| app().save_file(id.clone(), file_name.clone()))),
            );
        }
        row.into_any_element()
    }

    /// One field: its label, its value (a link's to open, a secret's
    /// hidden until shown), and, while the pointer is over it, Copy (and
    /// Show). A click copies it (a link's value opens it); dragged, it
    /// goes out as its value (onto another app's field). `key` is the
    /// field's id (`url:…` for a website).
    #[allow(clippy::too_many_arguments)]
    fn field_row(&self, cx: &mut Cx<Self>, item: &str, f: &ItemField, key: String, revealed: bool, mark: Option<Rc<Query>>, searched: &str) -> Element {
        let hovered = self.hover.as_deref() == Some(key.as_str());
        // (An SSH key the agent can't offer says why where it is, beside
        // its name: it was said in the log alone, and two of a person's
        // three keys were simply never offered to a host. 2026-11-23.)
        let unoffered: Option<SharedString> = (f.field_type == ItemFieldType::SshKey).then(|| why_not_offered(&f.value)).flatten().map(|why| olo_kit::tr!("can’t be offered to SSH: {}", why).into());
        let label: SharedString = if f.title.is_empty() { edit::kind_label(f.field_type).to_lowercase() } else { f.title.clone() }.into();
        let (value, mono) = shown(f, revealed);
        let value: SharedString = value.replace('\n', " ⏎ ").into();
        // (A long value read whole, an SSH key's public key or its
        // fingerprint, wraps to a second line rather than being cut where
        // keys differ; a longer one's, an RSA key's, ends with the value's
        // own end, after "…". Opus's look, 2026-11-24: "the row hides the
        // useful part of it".)
        let lines: Vec<SharedString> = if mono && f.field_type == ItemFieldType::Text {
            // (A cell of the monospaced face: one glyph's advance, looked up.)
            let cell = style::text_width_app("0", style::PLAIN_SIZE, &style::mono_font(FontWeight::NORMAL));
            let per = ((self.width - 2.0 * m::WINDOW_INSET) / cell.max(1.0)).floor().max(8.0) as usize;
            wrapped(&value, per).into_iter().map(SharedString::from).collect()
        } else {
            vec![value.clone()]
        };
        let height = FIELD_ROW + (lines.len() - 1) as f32 * FIELD_LINE + if unoffered.is_some() { FIELD_NOTE } else { 0.0 };
        let link = f.field_type == ItemFieldType::Url || (f.field_type == ItemFieldType::Text && f.value.starts_with("http"));
        let url = link.then(|| if f.value.contains("://") { f.value.clone() } else { format!("https://{}", f.value) });
        let secret = matches!(f.field_type, ItemFieldType::Concealed | ItemFieldType::SshKey | ItemFieldType::CreditCardNumber);
        let buttons_w = if hovered { (if secret { 2.0 } else { 1.0 }) * FIELD_BUTTON + if secret { m::STACK } else { 0.0 } } else { 0.0 };
        let totp = (f.field_type == ItemFieldType::Totp).then(|| onepassword::totp::Totp::parse(&f.value).ok()).flatten();
        let value_font = move || if mono { style::mono_font(FontWeight::NORMAL) } else { style::ui_font(FontWeight::NORMAL) };
        // (A code's pie turns each second: its row is drawn each time.)
        let face_key = totp.is_none().then(|| style::key((&label, &value, &lines, hovered, link, secret, mono, buttons_w.to_bits(), mark.is_some().then_some(searched), &unoffered)));
        let (face_label, face_value, face_lines) = (label.clone(), value.clone(), lines.clone());
        let mut face = canvas(move |g, b| {
            let p = theme::palette();
            let (label, value) = (&face_label, &face_value);
            if hovered {
                // (Square, as a list's selection is; `BAND_PAD` past the
                // text and the buttons all round.)
                let side = m::WINDOW_INSET - BAND_PAD;
                let top = FIELD_LABEL_Y - olo_kit::widgets::SMALL_BUTTON_HEIGHT / 2.0 - BAND_PAD;
                let lit = style::snap(g, Bounds::from_corners(b.origin + point(px(side), px(top)), b.bottom_right() - point(px(side), px(1.0))));
                // (Towards the text in dark: a shade of a dark ground was
                // all but unseen there.)
                let ground = if p.mode == olo_theme::ThemeMode::Dark { c(olo_theme::mix(p.document_background, p.document_text, 0.07)) } else { style::shade(&p, p.document_background, 1.04) };
                g.paint_quad(fill(lit, ground));
            }
            let x = b.left() + px(m::WINDOW_INSET);
            // What the search looks for, marked (not in a secret, which
            // it doesn't look in).
            let runs = marked(label, mark.as_deref(), style::ui_font(FontWeight::NORMAL), dim(&p), &p);
            let l = style::label_runs(g, x, b.top() + px(FIELD_LABEL_Y), style::Align::Left, label.clone(), style::SMALL_SIZE, &runs);
            // (Why an SSH key can't be offered, on a line of its own under
            // its value, whole, whether the pointer is there or not: on its
            // label's line it was cut short, mid-word, as Show and Copy
            // came. Opus's look, 2026-11-24.)
            if let Some(why) = &unoffered {
                let room = (b.right() - x - px(m::WINDOW_INSET)).max(px(0.0));
                let ink = c(olo_theme::readable(p.warning, p.document_background, 4.5));
                let y = FIELD_VALUE_Y + (face_lines.len() - 1) as f32 * FIELD_LINE + FIELD_NOTE;
                style::label_fit(g, x, b.top() + px(y), style::Align::Left, why.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), ink, room);
            }
            let color = if link { c(p.keyboard_navigation) } else { c(p.document_text) };
            // (The whole width: its buttons are on the label's line.)
            let room = (b.right() - x - px(m::WINDOW_INSET)).max(px(0.0));
            let mut v: Option<Bounds<Pixels>> = None;
            for (i, line) in face_lines.iter().enumerate() {
                let runs = marked(line, mark.as_deref().filter(|_| !secret), value_font(), color, &p);
                let r = style::label_runs_fit(g, x, b.top() + px(FIELD_VALUE_Y + i as f32 * FIELD_LINE), style::Align::Left, line.clone(), style::PLAIN_SIZE, &runs, room);
                v = Some(v.map_or(r, |v| v.union(&r)));
            }
            let v = v.unwrap_or(l);
            agent::record(g, agent::Node { role: "Label", name: Some(label.clone()), value: Some(value.clone()), bounds: l.union(&v), enabled: true, clickable: true, ..Default::default() });
            // A little pie of the code's time left, a ring round it.
            if let Some(t) = &totp {
                let left = t.now().1 as f32 / t.period.max(1) as f32;
                let centre = point(v.right() + px(m::SPACING + 7.0), v.center().y);
                let ink = if left < 0.2 { c(p.failure) } else { dim(&p) };
                g.paint_sector(centre, px(5.5), px(6.5), 0.0, std::f32::consts::TAU, dim(&p));
                g.paint_sector(centre, px(0.0), px(5.0), 0.0, std::f32::consts::TAU * left, ink);
            }
        });
        if let Some(key) = face_key {
            face = face.paint_key(key);
        }
        let face = face.absolute().inset_0();
        // Pressed: a click copies (or opens a link's value); moved, a drag
        // out. (Where it was pressed is the pane's: the row is drawn again
        // as the pointer comes onto it.)
        let (hover_key, down_key, move_key, up_key) = (key.clone(), key.clone(), key.clone(), key.clone());
        let (move_item, up_item) = (item.to_owned(), item.to_owned());
        let click_value = value.clone();
        let mut row = div()
            .id(SharedString::from(format!("field-{key}")))
            .relative()
            .w_full()
            .h(px(height))
            .flex_shrink_0()
            .child(face)
            // The pointer onto it, or off it: its buttons come and go.
            .on_hover(cx.listener(move |d: &mut Detail, over: &bool, cx| {
                let here = d.hover.as_deref() == Some(hover_key.as_str());
                if *over && !here {
                    d.hover = Some(hover_key.clone());
                    cx.invalidate();
                } else if !*over && here {
                    d.hover = None;
                    cx.invalidate();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |d: &mut Detail, e: &MouseDownEvent, _| {
                    d.press = Some((down_key.clone(), e.position));
                }),
            )
            .moves_matter_while_pressed()
            .on_mouse_move(cx.listener(move |d: &mut Detail, e: &MouseMoveEvent, cx| {
                let from = d.press.as_ref().filter(|(k, _)| *k == move_key).map(|(_, at)| *at);
                if let Some(at) = from
                    && e.pressed_button == Some(MouseButton::Left)
                    && ((e.position.x - at.x).abs() > px(3.0) || (e.position.y - at.y).abs() > px(3.0))
                {
                    d.press = None;
                    d.drag(&move_item, &move_key, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |d: &mut Detail, e: &MouseUpEvent, cx| {
                    let pressed = d.press.take().is_some_and(|(k, _)| k == up_key);
                    if !pressed {
                        return;
                    }
                    // (Not on its buttons, which do their own.)
                    let b = cx.listener_bounds();
                    if buttons_w > 0.0
                        && e.position.x >= b.right() - px(m::WINDOW_INSET + buttons_w + m::TIGHT)
                        && e.position.y <= b.top() + px(FIELD_LABEL_Y + olo_kit::widgets::SMALL_BUTTON_HEIGHT / 2.0 + m::TIGHT)
                    {
                        return;
                    }
                    // On a link's value (where it was drawn: its text, on
                    // its line): opened.
                    let on_value = || {
                        let x = b.left() + px(m::WINDOW_INSET);
                        let room = (b.right() - x - px(m::WINDOW_INSET)).max(px(0.0));
                        let wide = style::text_width(click_value.clone(), style::PLAIN_SIZE, value_font()).min(room);
                        let half = px(style::PLAIN_SIZE * style::LINE_HEIGHT / 2.0);
                        let line = b.top() + px(FIELD_VALUE_Y);
                        e.position.x >= x && e.position.x <= x + wide && e.position.y >= line - half && e.position.y <= line + half
                    };
                    match &url {
                        Some(url) if on_value() => crate::open_url(url),
                        _ => app().copy_field(&up_item, &up_key),
                    }
                }),
            );
        if hovered {
            // (Small, on the label's line, as a second thought beside the
            // value rather than a main action, and leaving the value its
            // room: full-size beside it, they cut it again as the pointer
            // came, and the text under it moved. Opus's look, 2026-11-24.)
            let mut buttons = div().absolute().right(px(m::WINDOW_INSET)).top(px(FIELD_LABEL_Y - olo_kit::widgets::SMALL_BUTTON_HEIGHT / 2.0)).flex().flex_row().gap(px(m::STACK));
            if secret {
                let k = key.clone();
                buttons = buttons.child(
                    Button::new(if revealed { "Hide" } else { "Show" }).id(format!("show-{key}")).small().min_width(FIELD_BUTTON).on_click(move |_: &ClickEvent, _| app().toggle_revealed(k.clone())),
                );
            }
            let (k, it) = (key.clone(), item.to_owned());
            buttons = buttons.child(Button::new("Copy").id(format!("copy-{key}")).small().min_width(FIELD_BUTTON).on_click(move |_: &ClickEvent, _| app().copy_field(&it, &k)));
            row = row.child(buttons);
        }
        // Right-click: the value copied, or its `op://` reference (for the
        // `op` command, `op read`, `op inject`).
        if !key.starts_with("url:") {
            let (menu_key, menu_item) = (key.clone(), item.to_owned());
            row = row.on_mouse_down(MouseButton::Right, move |e: &MouseDownEvent, cx| {
                let m = Menu::new("Field").item("Copy", "copy").item("Copy Reference", "reference");
                let (k, it) = (menu_key.clone(), menu_item.clone());
                menu::context_menu(cx, m, e.position, move |cmd, _| {
                    let mut a = app();
                    match cmd {
                        "reference" => a.copy_reference(&it, Some(&k)),
                        _ => a.copy_field(&it, &k),
                    }
                });
            });
        }
        if link {
            row = row.cursor_pointer();
        }
        row
    }
}

impl View for Detail {
    type Message = DetailMsg;

    fn message(&mut self, _: DetailMsg, _: &mut Cx<Self>) {}

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        let e = edge(cx);
        let mut a = app();
        self.take_asks(&mut a, cx);
        // How wide the pane's content is, as the main view shares the
        // window (`panes_for`).
        let pane = detail_width(f32::from(cx.viewport_size().width), f32::from(cx.viewport_size().height), e);
        self.width = pane;
        if a.editor.is_some() && self.form.is_some() {
            let focus_title = std::mem::take(&mut a.focus_title);
            let focus_field = a.focus_field.take();
            self.wake.at(None, cx, |_, _| {});
            let (Some(editor), Some(form)) = (&a.editor, &self.form) else { return div() };
            if focus_title {
                form.title.focus(cx);
            }
            if let Some(i) = focus_field {
                form.focus_field(editor, i, cx);
            }
            let vaults: Vec<_> = a.vaults.iter().map(|v| onepassword::VaultOverview { title: a.vault_name(v), ..v.clone() }).collect();
            // (An SSH key already in another item: which, said under it.)
            let mine = editor.item_id();
            let same_key: std::collections::HashMap<String, String> = editor
                .fields
                .iter()
                .filter(|f| f.kind == ItemFieldType::SshKey && !f.value.is_empty())
                .filter_map(|f| {
                    let print = derived_of(&f.value)?.fingerprint;
                    let (id, _) = a.index.iter().find(|(id, s)| Some(id.as_str()) != mine && s.fingerprint.as_deref() == Some(print.as_str()))?;
                    Some((f.id.clone(), a.overview(id)?.title.clone()))
                })
                .collect();
            let content = edit::view(editor, form, &vaults, pane - 2.0 * m::WINDOW_INSET, &same_key, cx);
            drop(a);
            let view = ScrollView::new(&self.editor_scroll).border(false).auto_hide(true).child(div().p(px(m::WINDOW_INSET)).child(content));
            return well(e, p.document_background, view);
        }
        if a.selected_ids.len() >= 2 {
            self.wake.at(None, cx, |_, _| {});
            let targets = a.selected_overviews();
            if targets.len() >= 2 {
                let n = targets.len();
                let any_active = targets.iter().any(|t| t.state == ItemState::Active);
                let any_archived = targets.iter().any(|t| t.state == ItemState::Archived);
                let mut cats: std::collections::BTreeMap<&'static str, usize> = std::collections::BTreeMap::new();
                let mut vaults_seen: Vec<String> = Vec::new();
                for t in &targets {
                    *cats.entry(t.category.label()).or_default() += 1;
                    let place = if t.state == ItemState::Archived { crate::item_archive().to_owned() } else { a.vault_title(&t.vault_id) };
                    if !place.is_empty() && !vaults_seen.contains(&place) {
                        vaults_seen.push(place);
                    }
                }
                let cat_summary = cats
                    .into_iter()
                    .map(|(label, count)| {
                        let label = words::tr(label);
                        if count == 1 { label.to_owned() } else { olo_kit::tr!("{} × {}", label, count) }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let where_summary = match vaults_seen.as_slice() {
                    [] => String::new(),
                    [one] => olo_kit::tr!("in {}", one),
                    [a, b] => olo_kit::tr!("in {} and {}", a, b),
                    many => words::count(many.len() as u64, "in one location", "across {n} locations"),
                };
                let subtitle = if where_summary.is_empty() { cat_summary } else { format!("{cat_summary} · {where_summary}") };
                let titles: Vec<String> = targets.iter().take(6).map(|t| t.title.clone()).collect();
                let overflow = n.saturating_sub(titles.len());
                let move_menu = a.move_to_submenu(&targets);
                let shared = crate::on_screen();
                drop(a);

                let heading_text: SharedString = olo_kit::words::count(n as u64, "1 item selected", "{n} items selected").into();
                let face = canvas({
                    let heading_text = heading_text.clone();
                    move |g, b| {
                        let p = theme::palette();
                        icons::paint(g, style::snap_centred(g, point(b.center().x, b.top() + px(24.0)), 48.0, 48.0), "passwords");
                        let t = style::label_fit(
                            g,
                            b.center().x,
                            b.top() + px(48.0 + m::SPACING + 11.0),
                            style::Align::Center,
                            heading_text.clone(),
                            16.0,
                            style::ui_font(FontWeight::BOLD),
                            c(p.document_text),
                            b.size.width,
                        );
                        agent::record(g, agent::Node { role: "Heading", name: Some(heading_text.clone()), bounds: t, enabled: true, ..Default::default() });
                    }
                })
                .paint_key(style::key(&heading_text))
                .w_full()
                .h(px(48.0 + m::SPACING + 22.0))
                .flex_shrink_0();

                let mut names = div().w_full().flex().flex_col().items_center().gap(px(2.0));
                for title in titles {
                    names = names.child(div().w_full().text_center().child(StringView::new(title).wrap(true).color(c(p.document_text))));
                }
                if overflow > 0 {
                    names = names.child(div().w_full().text_center().child(StringView::new(olo_kit::tr!("and {} more", overflow)).wrap(true).dim(true)));
                }

                let bw = {
                    let mut w = olo_kit::widgets::button_width("Merge Items…", false)
                        .max(olo_kit::widgets::button_width("Move to", false) + olo_kit::widgets::MENU_MARK_ROOM)
                        .max(olo_kit::widgets::button_width("Delete…", false));
                    if any_archived {
                        w = w.max(olo_kit::widgets::button_width("Unarchive", false));
                    }
                    if any_active {
                        w = w.max(olo_kit::widgets::button_width("Move to Archive", false));
                    }
                    (w / 2.0).ceil() * 2.0
                };
                let mut actions = div().w(px(2.0 * bw + m::SPACING + 4.0)).max_w_full().flex().flex_row().flex_wrap().justify_center().gap(px(m::SPACING));
                if !shared {
                    actions = actions.child(Button::new("Merge Items…").min_width(bw).on_click(|_: &ClickEvent, _| app().open_merge()));
                    actions = actions.child(Button::new("Move to").menu().min_width(bw).on_click(move |_: &ClickEvent, cx| {
                        let b = cx.listener_bounds();
                        menu::popup(cx, move_menu.clone(), b, Corner::BottomLeft, |cmd, _| app().command(cmd));
                    }));
                    if any_archived {
                        actions = actions.child(Button::new("Unarchive").min_width(bw).on_click(|_: &ClickEvent, _| app().unarchive_selected()));
                    }
                    if any_active {
                        actions = actions.child(Button::new("Move to Archive").min_width(bw).on_click(|_: &ClickEvent, _| app().archive_selected()));
                    }
                    actions = actions.child(Button::new("Delete…").min_width(bw).on_click(|_: &ClickEvent, _| app().confirm_delete()));
                }

                let content = div().w_full().flex().flex_col().items_center().px(px(m::WINDOW_INSET)).py(px(m::WINDOW_INSET * 2.0)).child(
                    div()
                        .w(px(440.0))
                        .max_w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(m::SPACING))
                        .child(face)
                        .child(div().w_full().text_center().child(StringView::new(subtitle).wrap(true).dim(true)))
                        .child(div().mt(px(m::TIGHT)).mb(px(m::TIGHT)).w_full().child(names))
                        .child(actions),
                );
                let view = ScrollView::new(&self.scroll).border(false).auto_hide(true).child(content);
                return well(e, p.document_background, view);
            }
        }
        let Some(id) = a.selected.clone() else {
            let text = if a.loading { "" } else { olo_kit::tr!("No item selected") };
            self.wake.at(None, cx, |_, _| {});
            let empty = canvas(move |g, b| {
                let p = theme::palette();
                let r = style::label(g, b.center().x, b.center().y, style::Align::Center, text, style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), dim(&p));
                agent::record(g, agent::Node::label(text, r));
            })
            .paint_key(style::key(text))
            .size_full();
            return well(e, p.document_background, empty);
        };
        let Some(overview) = a.overview(&id).cloned() else { return well(e, p.document_background, div()) };
        let vault = a.vault_title(&overview.vault_id);
        let Some(item) = a.details.get(&id).cloned() else {
            let (text, color) = match a.missing.get(&id) {
                Some(e) => (olo_kit::tr!("Couldn’t open this item: {}", e), c(p.failure)),
                None => ("Loading…".to_string(), dim(&p)),
            };
            let content = div()
                .flex()
                .flex_col()
                .child(header(&overview.title, overview.category, &vault, None, pane))
                .child(div().px(px(m::WINDOW_INSET)).pt(px(m::SPACING)).child(StringView::new(text).wrap(true).color(color)));
            return well(e, p.document_background, content);
        };
        // What the search looks for, marked; and with `section:` or
        // `field:`, only the sections and fields it asks for.
        let searched = a.search.clone();
        let query = Rc::new(Query::parse(&searched, &search::keys(&a.facets_rc())));
        let revealed: HashSet<String> = item.fields.iter().filter(|f| a.revealed(&f.id)).map(|f| f.id.clone()).collect();
        let locked = a.lock.locked;
        // (Which of its files are here, to save; the rest come with the
        // next sync.)
        let kept_files: HashSet<String> = a.index.get(&id).map(|s| s.kept_files.clone()).unwrap_or_default();
        // (The rest is made from what was read: the app isn't held.)
        drop(a);

        let archived = overview.state == ItemState::Archived;
        let header_action = if crate::on_screen() {
            None
        } else if archived {
            Some(Button::new("Unarchive").min_width(84.0).on_click(|_: &ClickEvent, _| app().unarchive_selected()))
        } else {
            Some(Button::new("Edit").min_width(64.0).on_click(|_: &ClickEvent, _| app().edit_selected()))
        };
        // (Some room under the header's rule: the first field was set
        // nearer it than the last is to the dates' rule. Opus's look.)
        let mut col = div().w_full().flex().flex_col().child(header(&item.title, item.category, &vault, header_action, pane)).child(div().h(px(m::TIGHT)).flex_shrink_0());
        if archived {
            col = col.child(italic_note(words::tr("This item is in the Archive.")));
        }
        let ask = Asked::of(&query);
        if ask.narrows() {
            col = col.child(italic_note("Only the sections and fields the search asks for."));
        }
        let mark = (!query.is_empty()).then(|| query.clone());
        let mut counting = false;
        // Built-in fields first, then each section's.
        let mut groups: Vec<(Option<String>, Vec<&ItemField>)> = vec![(None, Vec::new())];
        for f in &item.fields {
            let key = f.section_id.clone().filter(|s| item.sections.iter().any(|x| &x.id == s && !x.title.is_empty()));
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, list)) => list.push(f),
                None => groups.push((key, vec![f])),
            }
        }
        for (section, fields) in &groups {
            let title = section.as_ref().and_then(|s| item.sections.iter().find(|x| &x.id == s)).map(|s| s.title.clone());
            let fields: Vec<&ItemField> = fields.iter().copied().filter(|f| ask.shows(title.as_deref().unwrap_or_default(), &f.title)).collect();
            if fields.is_empty() {
                continue;
            }
            if let Some(title) = title {
                col = col.child(section_heading(title, mark.clone(), &searched));
            }
            let passkey = (section.as_deref() == Some(crate::passkey::SECTION)).then(|| crate::passkey::shown(&fields));
            let fields: Vec<&ItemField> = match &passkey {
                Some(shown) => shown.iter().collect(),
                None => fields,
            };
            for f in fields {
                if f.value.is_empty() && f.field_type != ItemFieldType::Totp {
                    continue;
                }
                counting |= f.field_type == ItemFieldType::Totp;
                // (An SSH key's public key and fingerprint over it and its
                // kind under it, worked out from it, as 1Password shows
                // them: only its private key showed, and only the log said
                // which key it was. Ben, 2026-11-22: "olo passwords should
                // show/have/sync all the same stuff as 1p for ssh keys".)
                let read = (f.field_type == ItemFieldType::SshKey && !f.value.is_empty()).then(|| derived_of(&f.value));
                let derived = read.clone().flatten().map(|d| crate::agent::derived_fields(&item, f, &d)).unwrap_or_default();
                if let Some(None) = read {
                    col = col.child(unread_public_key(why_not_offered(&f.value).unwrap_or_default()));
                }
                let (over, under): (Vec<&ItemField>, Vec<&ItemField>) = derived.iter().partition(|x| x.id != crate::agent::KEY_TYPE);
                for x in over {
                    col = col.child(self.field_row(cx, &id, x, x.id.clone(), true, mark.clone(), &searched));
                }
                col = col.child(self.field_row(cx, &id, f, f.id.clone(), revealed.contains(&f.id), mark.clone(), &searched));
                for x in under {
                    col = col.child(self.field_row(cx, &id, x, x.id.clone(), true, mark.clone(), &searched));
                }
            }
        }
        if !item.websites.is_empty() && !ask.narrows() {
            col = col.child(section_heading("Websites".into(), None, &searched));
            for w in &item.websites {
                let f = ItemField::new("", &w.label, ItemFieldType::Url, &w.url);
                col = col.child(self.field_row(cx, &id, &f, format!("url:{}", w.url), true, mark.clone(), &searched));
            }
        }
        // (Files attached to it, 1Password's: an SSH key's two, a scan;
        // each with its size, saved where the person chooses from what's
        // kept here. Ben, 2026-11-22: "olo passwords should show/have/sync
        // all the same stuff as 1p".)
        if !item.files.is_empty() && !ask.narrows() {
            col = col.child(section_heading(olo_kit::words::tr("Files").into(), None, &searched));
            // (A little room under the heading: a band over the first row
            // nearly met its letters.)
            col = col.child(div().h(px(4.0)).flex_shrink_0());
            for f in &item.files {
                col = col.child(self.file_row(cx, f, kept_files.contains(&f.attributes.id)));
            }
        }
        if !item.notes.is_empty() && !ask.narrows() {
            let ink = c(p.document_text);
            col = col
                .child(section_heading("Notes".into(), None, &searched))
                .child(div().px(px(m::WINDOW_INSET)).pt(px(m::TIGHT)).pb(px(m::SPACING)).child(StringView::new(item.notes.clone()).wrap(true).color(ink)));
        }
        if !item.tags.is_empty() && !ask.narrows() {
            let tags: SharedString = item.tags.join(", ").into();
            let key = style::key(&tags);
            col = col.child(section_heading("Tags".into(), None, &searched)).child(
                canvas(move |g, b| {
                    let p = theme::palette();
                    let r = style::label_fit(
                        g,
                        b.left() + px(m::WINDOW_INSET),
                        b.center().y,
                        style::Align::Left,
                        tags.clone(),
                        style::PLAIN_SIZE,
                        style::ui_font(FontWeight::NORMAL),
                        c(p.document_text),
                        b.size.width - px(2.0 * m::WINDOW_INSET),
                    );
                    agent::record(g, agent::Node::label(tags.clone(), r));
                })
                .paint_key(key)
                .w_full()
                .h(px(22.0))
                .flex_shrink_0(),
            );
        }
        // One line when it fits, else Modified and Created a line each.
        let (modified, created) = (olo_kit::tr!("Modified {}", date(item.updated_at)), olo_kit::tr!("Created {}", date(item.created_at)));
        let both = format!("{modified}   ·   {created}");
        let font = style::ui_font(FontWeight::NORMAL);
        let room = pane - 2.0 * m::WINDOW_INSET;
        let lines: Vec<SharedString> = if f32::from(style::text_width(both.clone(), style::SMALL_SIZE, font.clone())) <= room { vec![both.into()] } else { vec![modified.into(), created.into()] };
        let step = style::SMALL_SIZE + m::TIGHT * 2.0;
        let n = lines.len();
        let key = style::key(&lines);
        let dates = canvas(move |g, b| {
            let p = theme::palette();
            let (l, r) = (b.left() + px(m::WINDOW_INSET), b.right() - px(m::WINDOW_INSET));
            style::hline(g, l, r, b.top(), style::shade(&p, p.document_background, 1.15));
            for (i, text) in lines.iter().enumerate() {
                let t = style::label(g, l, b.top() + px(17.0 + step * i as f32), style::Align::Left, text.clone(), style::SMALL_SIZE, font.clone(), dim(&p));
                agent::record(g, agent::Node::label(text.clone(), t));
            }
        })
        .paint_key(key)
        .w_full()
        .h(px(34.0 + step * (n - 1) as f32))
        .flex_shrink_0();
        col = col.child(div().h(px(m::SPACING)).flex_shrink_0()).child(dates);
        // One-time codes count down: the pane says what it shows again on
        // the second, as their periods turn (it alone, and only while one
        // shows).
        if counting && !locked {
            let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            let to_next = Duration::from_millis(1000 - (since.as_millis() % 1000) as u64);
            self.wake.at(Some(Instant::now() + to_next), cx, |_, cx| cx.invalidate());
        } else {
            self.wake.at(None, cx, |_, _| {});
        }
        let view = ScrollView::new(&self.scroll).border(false).auto_hide(true).child(col);
        well(e, p.document_background, view)
    }
}

const REVIEW_ROW: f32 = 42.0;

/// A window's message, list and buttons, as an alert's are laid out.
pub(crate) fn sheet(message: String, list: impl IntoElement, buttons: impl IntoElement) -> Element {
    div().size_full().flex().flex_col().gap(px(m::SPACING)).p(px(m::WINDOW_INSET)).child(StringView::new(message).wrap(true)).child(div().flex_1().min_h_0().child(list)).child(buttons)
}

/// The Review Sync window: every change a sync would make, both ways,
/// and nothing happens until Apply.
pub struct ReviewView {
    list: ScrollHandle,
    focus: FocusHandle,
    /// The pointer is over the line that says what couldn't be read.
    over_note: bool,
}

impl ReviewView {
    pub fn new(cx: &mut Cx<Self>) -> ReviewView {
        let focus = FocusHandle::new();
        focus.focus(cx);
        ReviewView { list: ScrollHandle::new(), focus, over_note: false }
    }
}

impl View for ReviewView {
    type Message = ();

    fn message(&mut self, _: (), cx: &mut Cx<Self>) {
        cx.invalidate();
    }

    fn window_closing(&mut self, _: &mut Cx<Self>) {
        // Closed from its tab: as Cancel.
        app().review_closed();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let a = app();
        let Some(review) = &a.review else { return div() };
        let here = review.rows.iter().filter(|r| r.here).count();
        let there = review.rows.len() - here;
        let count = |n: usize| if n == 1 { "1 change".to_string() } else { format!("{n} changes") };
        let mut sides = Vec::new();
        if here > 0 {
            sides.push(olo_kit::tr!("{} on this computer", count(here)));
        }
        if there > 0 {
            sides.push(format!("{} in 1Password", count(there)));
        }
        let message = olo_kit::tr!("Syncing with {} makes {}. Nothing changes on either side until you apply them.", a.account_label(), sides.join(" and "));
        let mut rows = div().w_full().flex().flex_col();
        for row in &review.rows {
            let title = if row.vault.is_empty() { row.title.clone() } else { format!("{}  ·  {}", row.title, row.vault) };
            let mut action = row.action().to_string();
            if !row.detail.is_empty() {
                action = format!("{action}: {}", row.detail);
            }
            let warn = matches!(row.what, crate::sync::What::Delete | crate::sync::What::Conflict);
            // (A vault's own row: the sources' vault icon.)
            let glyph = if row.of_vault { "vault" } else { icon(row.category) };
            let (title, action): (SharedString, SharedString) = (title.into(), action.into());
            let key = style::key((&title, &action, warn, glyph));
            rows = rows.child(
                canvas(move |g, b| {
                    let p = theme::palette();
                    icons::paint(g, style::snap_centred(g, point(b.left() + px(m::SPACING + 16.0), b.center().y), 32.0, 32.0), glyph);
                    let x = b.left() + px(m::SPACING * 2.0 + 32.0);
                    let width = (b.right() - x - px(m::SPACING)).max(px(0.0));
                    let font = style::ui_font(FontWeight::NORMAL);
                    let t = style::label_fit(g, x, b.center().y - px(8.0), style::Align::Left, title.clone(), style::PLAIN_SIZE, font.clone(), c(p.list_item_text), width);
                    let d = style::label_fit(g, x, b.center().y + px(8.0), style::Align::Left, action.clone(), style::SMALL_SIZE, font, if warn { c(p.failure) } else { dim(&p) }, width);
                    agent::record(g, agent::Node { role: "ListItem", name: Some(title.clone()), value: Some(action.clone()), bounds: t.union(&d), enabled: true, ..Default::default() });
                })
                .paint_key(key)
                .w_full()
                .h(px(REVIEW_ROW))
                .flex_shrink_0(),
            );
        }
        let p = theme::palette();
        let list = ScrollView::new(&self.list).background(p.list_background).child(rows);
        let n = review.rows.len();
        let apply = olo_kit::words::count(n as u64, "Apply Change", "Apply {n} Changes");
        let mut buttons = button_row();
        // What couldn't be read: a line on the left, the list a click away.
        if !review.problems.is_empty() {
            let list = review.problems.clone();
            buttons = buttons.child(
                problems_note(&review.problems, self.over_note)
                    .on_hover(cx.listener(|v: &mut ReviewView, over: &bool, cx| {
                        v.over_note = *over;
                        cx.invalidate();
                    }))
                    .on_click(move |_: &ClickEvent, _| app().show_problems(list.clone())),
            );
            buttons = buttons.child(div().flex_1());
        }
        drop(a);
        buttons = buttons
            .child(Button::new("Cancel").on_click(|_: &ClickEvent, _| app().answer_review(false)))
            .child(Button::new(apply).default(true).on_click(|_: &ClickEvent, _| app().answer_review(true)));
        sheet(message, list, buttons).track_focus(&self.focus).on_key_down(|e: &KeyDownEvent, cx| {
            if e.keystroke.key == "escape" {
                cx.stop_propagation();
                app().answer_review(false);
            }
        })
    }
}

/// "⚠ 3 problems reading 1Password…", in the window's own text, as a
/// link to the Sync Problems window (underlined under the pointer).
fn problems_note(list: &[crate::sync::Problem], over: bool) -> Element {
    let failed = list.iter().filter(|p| !p.note).count();
    let (icon_name, text): (&'static str, SharedString) = match failed {
        0 => ("info", olo_kit::words::tr("Some items are left out…").into()),
        n => ("warning", olo_kit::words::count(n as u64, "1 problem reading 1Password…", "{n} problems reading 1Password…").into()),
    };
    let key = style::key((icon_name, &text, over));
    let face = canvas(move |g, b| {
        let p = theme::palette();
        icons::paint(g, style::snap_centred(g, point(b.left() + px(8.0), b.center().y), 16.0, 16.0), icon_name);
        let x = b.left() + px(16.0 + m::SPACING / 2.0);
        let t = style::label(g, x, b.center().y, style::Align::Left, text.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), c(p.panel_text));
        if over {
            style::hline_above(g, t.left(), t.right(), t.bottom() + px(1.0), c(p.panel_text));
        }
        agent::record(g, agent::Node { clickable: true, ..agent::Node::label(text.clone(), t) });
    })
    .paint_key(key)
    .size_full();
    div().id("passwords-problems-note").h(px(m::CONTROL_HEIGHT)).w(px(260.0)).cursor_pointer().child(face)
}

/// The Sync Problems window: what a sync couldn't do, grouped by vault,
/// each with its reason in plain words.
pub struct ProblemsView {
    list: ScrollHandle,
    focus: FocusHandle,
}

impl ProblemsView {
    pub fn new(cx: &mut Cx<Self>) -> ProblemsView {
        let focus = FocusHandle::new();
        focus.focus(cx);
        ProblemsView { list: ScrollHandle::new(), focus }
    }
}

impl View for ProblemsView {
    type Message = ();

    fn message(&mut self, _: (), cx: &mut Cx<Self>) {
        cx.invalidate();
    }

    fn window_closing(&mut self, _: &mut Cx<Self>) {
        app().problems_gone();
    }

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        let a = app();
        let Some(problems) = &a.problems else { return div() };
        let list = &problems.list;
        let failed = list.iter().filter(|p| !p.note).count();
        // While a review waits, nothing has synced yet.
        let reviewing = a.review.is_some();
        let message = match (reviewing, failed) {
            (true, 0) => "These are left out of the sync under review:",
            (true, _) => "These parts of 1Password couldn’t be read, so they aren’t in the sync under review:",
            (false, 0) => "Everything else synced. These were left out:",
            (false, 1) => "Everything else synced, but this couldn’t be:",
            (false, _) => "Everything else synced, but these couldn’t be:",
        };
        let p = theme::palette();
        let mut rows = div().w_full().flex().flex_col();
        let mut vault: Option<&str> = None;
        for problem in list {
            if vault != Some(problem.vault.as_str()) {
                vault = Some(problem.vault.as_str());
                let name: SharedString = if problem.vault.is_empty() { olo_kit::words::tr("Not in a vault").into() } else { problem.vault.clone().into() };
                let key = style::key(&name);
                rows = rows.child(
                    canvas(move |g, b| {
                        let p = theme::palette();
                        let t = style::label_fit(
                            g,
                            b.left() + px(m::SPACING),
                            b.center().y + px(2.0),
                            style::Align::Left,
                            name.clone(),
                            style::PLAIN_SIZE,
                            style::ui_font(FontWeight::BOLD),
                            c(p.list_item_text),
                            b.size.width - px(2.0 * m::SPACING),
                        );
                        agent::record(g, agent::Node { role: "Heading", name: Some(name.clone()), bounds: t, enabled: true, ..Default::default() });
                        style::hline_above(g, b.left(), b.right(), b.bottom(), dim(&p).opacity(0.4));
                    })
                    .paint_key(key)
                    .w_full()
                    .h(px(26.0))
                    .flex_shrink_0(),
                );
            }
            rows = rows.child(problem_row(problem, &p));
        }
        let shown = ScrollView::new(&self.list).background(p.list_background).child(rows);
        let text = crate::sync::as_text(list);
        let mut buttons = button_row().child(Button::new("Copy").on_click(move |_: &ClickEvent, _| olo_kit::clipboard::write(olo_kit::ClipboardItem::new_string(text.clone()))));
        if failed > 0 && !reviewing {
            buttons = buttons.child(Button::new("Sync Again").on_click(|_: &ClickEvent, _| {
                let mut a = app();
                a.close_problems();
                a.sync_and_review();
            }));
        }
        drop(a);
        buttons = buttons.child(Button::new("Close").default(true).on_click(|_: &ClickEvent, _| app().close_problems()));
        sheet(message.to_owned(), shown, buttons).track_focus(&self.focus).on_key_down(|e: &KeyDownEvent, cx| {
            if e.keystroke.key == "escape" {
                cx.stop_propagation();
                app().close_problems();
            }
        })
    }
}

/// One problem: its icon, the item (or the reason, for the whole
/// vault) and the reason under it, wrapped. The icon and the line beside
/// it share a row of a whole, even height, so they are level at every
/// scale (a line of text's own height isn't whole: the two were a pixel
/// apart at 1×).
fn problem_row(problem: &crate::sync::Problem, p: &olo_theme::Palette) -> Element {
    const LINE: f32 = 18.0;
    let x = m::SPACING * 2.0 + 16.0;
    let icon_name = if problem.note { "info" } else { "warning" };
    let titled = problem.item.is_some();
    let reason_color = if titled { dim(p) } else { c(p.list_item_text) };
    let mut text = div().flex_1().min_w_0().flex().flex_col().gap(px(1.0));
    if let Some(item) = &problem.item {
        let item: SharedString = item.clone().into();
        let key = style::key(&item);
        text = text.child(
            canvas(move |g, b| {
                let p = theme::palette();
                let t = style::label_fit(g, b.left(), b.center().y, style::Align::Left, item.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), c(p.list_item_text), b.size.width);
                agent::record(g, agent::Node::label(item.clone(), t));
            })
            .paint_key(key)
            .w_full()
            .h(px(LINE))
            .flex_shrink_0(),
        );
    }
    let reason = StringView::new(problem.reason.clone()).wrap(true).color(reason_color);
    // (Alone, its first line is the one beside the icon: in the middle
    // of the icon's row.)
    text = text.child(if titled { div().text_size(px(style::SMALL_SIZE)).child(reason) } else { div().pt(px((LINE - style::PLAIN_SIZE * style::LINE_HEIGHT) / 2.0)).child(reason) });
    let mark = canvas(move |g, b| {
        icons::paint(g, style::snap_centred(g, b.center(), 16.0, 16.0), icon_name);
    })
    .paint_key(style::key(icon_name))
    .w(px(16.0))
    .h(px(LINE))
    .flex_shrink_0();
    div().w_full().flex().flex_row().items_start().py(px(5.0)).pl(px(m::SPACING)).pr(px(m::SPACING)).gap(px(x - m::SPACING - 16.0)).child(mark).child(text)
}

#[cfg(test)]
mod cost {
    /// What saying why an SSH key can't be offered costs a field row: the
    /// first time (the key read) and each time after (looked up), for the
    /// keys in `OLO_KEY_COST` (files, `:` between). `OLO_KEY_COST=KEY:KEY
    /// cargo test --release -p olo-passwords why_not_offered_cost --
    /// --ignored --nocapture`.
    #[test]
    #[ignore]
    fn why_not_offered_cost() {
        let Some(files) = std::env::var_os("OLO_KEY_COST") else { return };
        for file in std::env::split_paths(&files) {
            let text = std::fs::read_to_string(&file).unwrap();
            let t = std::time::Instant::now();
            let why = super::why_not_offered(&text);
            let first = t.elapsed();
            let n = 10_000;
            let t = std::time::Instant::now();
            for _ in 0..n {
                std::hint::black_box(super::why_not_offered(std::hint::black_box(&text)));
            }
            let after = t.elapsed() / n;
            println!("{}: first {first:?}, after {after:?} ({why:?})", file.display());
            // And its public key, fingerprint and type, shown over and
            // under it (and its fingerprint in the list, worked out once
            // as the index is made: `crate::agent::derived` once).
            let t = std::time::Instant::now();
            let derived = super::derived_of(&text);
            let first = t.elapsed();
            let t = std::time::Instant::now();
            for _ in 0..n {
                std::hint::black_box(super::derived_of(std::hint::black_box(&text)));
            }
            let after = t.elapsed() / n;
            println!("  derived: first {first:?}, after {after:?} ({:?})", derived.map(|d| d.kind));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::wrapped;

    #[test]
    fn local_dates_item_dates_keep_their_calendar_day() {
        crate::test_language::in_language("ja", || {
            let field = super::ItemField::new("date", "Amber", super::ItemFieldType::Date, "2026-11-14");
            assert_eq!(super::shown(&field, false).0, "2026年11月14日");
            let at = "2026-11-14T15:21:00Z".parse().unwrap();
            olo_kit::clock::set_twenty_four_hour(false);
            assert_eq!(super::date(at), "2026年11月14日 午後3:21");
        });
    }

    /// A value wraps at the characters a line holds, two lines at most: a
    /// longer one keeps its start and, after "…", its end.
    #[test]
    fn a_long_value_wraps_and_keeps_its_end() {
        assert_eq!(wrapped("SHA256:abc", 40), ["SHA256:abc"]);
        let ed = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPF/l1l1Yjf1ZDo7S9YRDQzknw0RUiTw94W3wGF8Pv31";
        let two = wrapped(ed, 50);
        assert_eq!(two.len(), 2);
        assert_eq!(two.concat(), ed);
        assert_eq!(two[0].chars().count(), 50);
        let rsa: String = std::iter::repeat_n("AbCd", 180).collect::<String>() + "Tail";
        let cut = wrapped(&rsa, 50);
        assert_eq!(cut.len(), 2);
        assert_eq!(cut[0].chars().count(), 50);
        assert_eq!(cut[1].chars().count(), 50);
        assert!(cut[1].starts_with('…') && cut[1].ends_with("Tail"), "{cut:?}");
        assert!(rsa.ends_with(cut[1].trim_start_matches('…')));
        // (Never fewer than eight a line, however narrow the pane.)
        assert_eq!(wrapped("0123456789abcdef", 2), ["01234567", "89abcdef"]);
    }
}
