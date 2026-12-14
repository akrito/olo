//! The window, one split view under its menu bar (as Tracker's and
//! To-Do's: panes set flush, a line between, not boxes on a panel):
//! down the left the mailboxes (every account's together, then each
//! account's own, each with what it has unread); beside them the
//! conversations of the one chosen, under its name and the search
//! field; then the conversation open (reader.rs); and at the right, when
//! asked for, the assistant. What's beside the conversations gives way
//! to them, never squeezing them (CLAUDE.md, "Every tiling layout"):
//! first the assistant, then the mailboxes, each brought in front by
//! View ▸ Show with a way back; in a third of a screen the list alone,
//! the conversation in front of it once one is opened.

use olo_kit::{
    ClickEvent, Cx, Element, Hsla, InteractiveElement as _, IntoElement as _, KeyDownEvent, MenuBar, ParentElement as _, Styled as _, View as _, canvas, div, metrics as m, px, style, theme,
    widgets::{ArrowButton, Button, Panes, StringView},
};
use olo_mail::book::Place;

use crate::{Mail, list, reader};

/// The mailboxes' column, and the least it's any use at.
pub const SIDEBAR: f32 = 212.0;
pub const SIDEBAR_MIN: f32 = 168.0;
/// The conversations' column beside the one open, and its least.
pub const LIST: f32 = 340.0;
pub const LIST_MIN: f32 = 286.0;
/// What the conversation open keeps beside the list: a line of a
/// message and its header's buttons.
pub const READER_LEAST: f32 = 360.0;
/// The widest the conversations' column grows to, given room the
/// reader's measure doesn't need (previews it had room for were cut:
/// Opus's look); the reader's room past which it grows (its measure and
/// insets).
pub const LIST_MOST: f32 = 420.0;
pub const READER_ROOM: f32 = 640.0 + 2.0 * m::WINDOW_INSET;
/// Under this width (points), the assistant opening folds the mailboxes
/// away (to the list's Mailboxes button): four columns crushed the reader
/// to a third of the window (Opus's look).
pub const FOLD_UNDER: f32 = 1400.0;
/// The assistant's column, and its least.
pub const ASSISTANT: f32 = 288.0;
pub const ASSISTANT_MIN: f32 = 232.0;
/// The window's least: a third of the smallest screen, either way, as
/// tiling has it beside Deskbar (349 points of content across).
pub const MIN_WIDTH: f32 = 346.0;
pub const MIN_HEIGHT: f32 = 220.0;
/// A pane's header, over what it shows.
pub const HEADER: f32 = 46.0;

/// A line between the window's parts, on the panel's ground.
pub fn line(p: &olo_theme::Palette) -> Hsla {
    style::c(olo_theme::mix(p.panel_background, p.panel_text, 0.22))
}

/// A line between rows on the document's ground.
pub fn rule(p: &olo_theme::Palette) -> Hsla {
    style::c(olo_theme::mix(p.document_background, p.panel_text, if p.mode == olo_theme::ThemeMode::Light { 0.10 } else { 0.18 }))
}

/// Neutral slate, for small marks that mustn't take a colour's meaning
/// (a paperclip).
pub fn slate(p: &olo_theme::Palette) -> Hsla {
    style::c(if p.is_dark() { [0x8C, 0x9D, 0xB3, 0xFF] } else { [0x5E, 0x6E, 0x84, 0xFF] })
}

/// A line across, a point high, in the rows' colour.
pub fn hairline() -> Element {
    canvas(|g, b| {
        let p = theme::palette();
        style::hline(g, b.left(), b.right(), b.top(), rule(&p));
    })
    .paint_key(1)
    .size_full()
    .into_element()
}

/// A line across, in the rows' colour, as a row of its own.
pub fn hairline_over() -> Element {
    div().w_full().h(px(1.0)).flex_shrink_0().child(hairline()).into_element()
}

/// `content` under a line across its top (a pane's header's).
pub fn rule_top(content: Element) -> Element {
    let top = canvas(|g, b| {
        let p = theme::palette();
        style::fill_rect(g, b, style::c(p.document_background));
        style::hline(g, b.left(), b.right(), b.top(), line(&p));
    })
    .paint_key(2)
    .absolute()
    .inset_0();
    div().relative().flex_1().min_h_0().size_full().child(top).child(div().absolute().inset_0().top(px(1.0)).flex().flex_col().child(content)).into_element()
}

/// A band (a pane's header) with a line across its foot, a device
/// line's height, on the panel's ground: the assistant's, as the list's
/// and the reader's are.
pub fn rule_under(content: Element, scale: f32) -> Element {
    band(content, scale, false)
}

/// A band (a pane's foot: the assistant's question) with a line across
/// its top.
pub fn rule_over(content: Element, scale: f32) -> Element {
    band(content, scale, true)
}

fn band(content: Element, scale: f32, line_on_top: bool) -> Element {
    let lw = style::line_pixels(scale) / scale;
    let rule = div()
        .h(px(lw))
        .w_full()
        .flex_shrink_0()
        .child(
            canvas(|g, b| {
                let p = theme::palette();
                style::fill_rect(g, b, line(&p));
            })
            .paint_key(4)
            .size_full(),
        )
        .into_element();
    let p = theme::palette();
    let band = div().flex_shrink_0().w_full().bg(style::c(p.panel_background)).child(content);
    let col = div().flex_shrink_0().w_full().flex().flex_col();
    if line_on_top { col.child(rule).child(band).into_element() } else { col.child(band).child(rule).into_element() }
}

/// A pane standing behind a line at its left: what it shows starts
/// where the line ends, on the display's own pixels (a point in from it
/// left a pixel's seam at 1.5×, where the line is a pixel and a point is
/// one and a half).
fn edged(content: Element, width: Option<f32>, scale: f32) -> Element {
    let edge = canvas(|g, b| {
        let p = theme::palette();
        style::vline(g, b.left(), b.top(), b.bottom(), line(&p));
    })
    .paint_key(3)
    .absolute()
    .inset_0();
    let d = match width {
        Some(w) => div().relative().w(px(w)).flex_shrink_0().h_full(),
        None => div().relative().flex_1().min_w_0().h_full(),
    };
    let lw = style::line_pixels(scale) / scale;
    d.child(edge).child(div().absolute().inset_0().left(px(lw)).child(content)).into_element()
}

pub fn body(v: &mut Mail, cx: &mut Cx<Mail>) -> Element {
    let p = theme::palette();
    let vs = cx.viewport_size();
    let w = f32::from(vs.width);
    let bar = MenuBar::of(v, cx, |v, _| v.menus());
    let keys = cx.listener(|v: &mut Mail, e: &KeyDownEvent, cx| {
        let mods = &e.keystroke.modifiers;
        // (⇧ or ⌘ with the arrows, Home, End and Space choose: list.rs.
        // ⌘ is the profile's command key, Ctrl to an app.)
        let (shift, command) = (mods.shift, mods.control || mods.platform);
        if (shift || command) && !mods.alt && !mods.function && !(v.search.read(cx).is_focused(cx) || v.question.read(cx).is_focused()) {
            if list::choose_key(v, e.keystroke.key.as_str(), shift, command, cx) {
                cx.stop_propagation();
            }
            return;
        }
        if mods.modified() {
            return;
        }
        if e.keystroke.key == "escape" && v.answering.is_some() {
            v.stop_asking();
            cx.invalidate();
            cx.stop_propagation();
            return;
        }
        // (Typed into a field: the field's.)
        if v.search.read(cx).is_focused(cx) || v.question.read(cx).is_focused() {
            return;
        }
        let key = e.keystroke.key.as_str();
        let typed = e.keystroke.key_char.as_deref().filter(|c| c.chars().count() == 1).unwrap_or(key);
        if list::key(v, if typed == "#" || typed == "/" { typed } else { key }, cx) {
            cx.stop_propagation();
        }
    });
    // No account yet: what to do about it, alone, on the panel's ground:
    // Mail's envelope (as Deskbar shows it), a line, a sentence, and the
    // way to an account, the window's default (Return).
    if !v.loading && v.accounts.is_empty() {
        let scale = cx.scale_factor();
        let icon = canvas(|g, b| {
            olo_kit::icons::paint(g, b, "mail");
        })
        .paint_key(style::key(("mail", theme::palette().is_dark(), scale.to_bits())))
        .w(px(64.0))
        .h(px(64.0));
        let group = div()
            .w(px(320.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(m::TIGHT))
            .child(icon)
            .child(div().pt(px(m::TIGHT)).child(StringView::new("No mail accounts yet").size(15.0).bold(true)))
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_size(px(12.0))
                    .text_color(style::secondary_text(&p))
                    .line_height(olo_kit::relative(style::LINE_HEIGHT))
                    .child(olo_kit::words::tr("Add a Google, Fastmail or IMAP account to read its mail here.")),
            )
            .child(div().pt(px(m::SPACING)).child(Button::new("Add an Account…").id("add-account").default(true).on_click(|_: &ClickEvent, _| {
                // (The IMAP tab, and Add an IMAP Account over it: a Gmail or
                // Fastmail address typed there is sent on to its own tab.)
                if let Err(e) = olo_xdg::spawn_detached("olo-preferences integrations --tab IMAP --add-imap-account") {
                    tracing::warn!("Add an Account: {e}");
                }
            })));
        // (Its middle a third of the way down where there's room for it,
        // as a list's empty state has it: centred, it sat low.)
        let room = f32::from(cx.viewport_size().height) - m::CONTROL_HEIGHT;
        let lift = (room / 3.0).min((room - 200.0).max(0.0));
        return div()
            .size_full()
            .flex()
            .flex_col()
            .bg(style::c(p.panel_background))
            .child(bar)
            .child(div().flex_1().min_h_0().flex().flex_col().items_center().child(div().h_full().flex().flex_col().justify_center().pb(px(lift)).child(group)))
            .into_element();
    }
    v.assistant_pane.set_collapsed(!v.settings.assistant);
    v.mailboxes_folded = v.settings.assistant && v.settings.sidebar && w < FOLD_UNDER && !v.mailboxes_out;
    v.sidebar_pane.set_collapsed(!v.settings.sidebar || v.mailboxes_folded);
    v.list_pane.set_collapsed(false);
    let both = LIST_MIN + READER_LEAST;
    let assistant = v.assistant_pane.panes(w, both);
    let left = if assistant.width() > 0.0 { w - assistant.width() } else { w };
    let sidebar = if assistant == Panes::Pane { Panes::Rest } else { v.sidebar_pane.panes(left, both) };
    let main_w = left - sidebar.width();
    let list = v.list_pane.panes(main_w, READER_LEAST);
    let mut row = div().flex_1().min_h_0().flex().flex_row();
    if assistant == Panes::Pane {
        row = row.child(div().flex_1().min_w_0().h_full().child(crate::assistant::pane(v, w, true, cx)));
    } else if sidebar == Panes::Pane {
        row = row.child(div().flex_1().min_w_0().h_full().child(sidebar_column(v, true, cx)));
    } else {
        if let Panes::Both(sw) = sidebar {
            row = row.child(div().w(px(sw)).flex_shrink_0().h_full().child(sidebar_column(v, false, cx)));
        }
        let hidden_sidebar = sidebar != Panes::Both(sidebar.width()) || sidebar.width() == 0.0;
        match list {
            Panes::Both(lw) => {
                // (Room past what the reader's measure needs: the list's
                // first, up to its most.)
                let spare = main_w - lw - 1.0 - READER_ROOM;
                let lw = if spare > 0.0 && lw < LIST_MOST { (lw + spare).min(LIST_MOST).round() } else { lw };
                row = row.child(div().w(px(lw)).flex_shrink_0().h_full().child(list_column(v, lw, hidden_sidebar, cx)));
                let scale = cx.scale_factor();
                row = row.child(edged(reader::pane(v, main_w - lw - 1.0, false, cx), None, scale));
            }
            Panes::Pane => {
                row = row.child(div().flex_1().min_w_0().h_full().child(list_column(v, main_w, hidden_sidebar, cx)));
            }
            Panes::Rest => {
                row = row.child(div().flex_1().min_w_0().h_full().child(reader::pane(v, main_w, true, cx)));
            }
        }
        if let Panes::Both(aw) = assistant {
            let scale = cx.scale_factor();
            row = row.child(edged(crate::assistant::pane(v, aw - 1.0, false, cx), Some(aw), scale));
        }
    }
    // (The mouse's back and forward buttons go back and forward.)
    let back = cx.listener(|v: &mut Mail, _: &olo_kit::MouseDownEvent, cx| {
        v.command("back", cx);
    });
    let on = cx.listener(|v: &mut Mail, _: &olo_kit::MouseDownEvent, cx| {
        v.command("forward", cx);
    });
    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(style::c(p.panel_background))
        .on_window_key_down(keys)
        .on_mouse_down(olo_kit::MouseButton::Navigate(olo_kit::NavigationDirection::Back), back)
        .on_mouse_down(olo_kit::MouseButton::Navigate(olo_kit::NavigationDirection::Forward), on)
        .child(bar)
        .child(row)
        .into_element()
}

/// A place's name (an account's mailbox, with whose where there are
/// several accounts: its address).
pub fn place_name(v: &Mail, place: &Place) -> String {
    match place {
        Place::All { of } => crate::mailboxes::label(*of).to_owned(),
        Place::Folder { account, folder } => {
            let a = v.book.account(account);
            let name = a.and_then(|a| v.book.accounts[a].folders.iter().find(|f| f.name == *folder)).map(|f| f.shown()).unwrap_or_else(|| folder.clone());
            match a.filter(|_| v.book.accounts.len() > 1) {
                Some(a) => olo_kit::tr!("{} · {}", name, v.book.accounts[a].account.address),
                None => name,
            }
        }
    }
}

/// The mailboxes: every account's together, then each account's own
/// under its name; `alone`, in front of the rest (a way back).
fn sidebar_column(v: &mut Mail, alone: bool, cx: &mut Cx<Mail>) -> Element {
    let list = crate::mailboxes::view(v, cx);
    let mut col = div().relative().size_full().flex().flex_col();
    if alone {
        col = col.child(
            div().flex().flex_row().items_center().gap(px(m::TIGHT)).h(px(HEADER)).px(px(m::WINDOW_INSET)).flex_shrink_0().child(back_to_list(cx)).child(StringView::new("Mailboxes").bold(true)),
        );
    }
    col.child(div().flex_1().min_h_0().child(list)).into_element()
}

fn back_to_list(cx: &mut Cx<Mail>) -> Element {
    ArrowButton::back("Back to the Conversations")
        .on_click(cx.listener(|v: &mut Mail, _: &ClickEvent, cx| {
            v.sidebar_pane.show_rest();
            cx.invalidate();
        }))
        .into_element()
}

/// Under this height (points), the conversations' band (their place's
/// name) gives way: a third of a screen high, it and its foot left two
/// rows and a half.
const SHORT: f32 = 420.0;

/// The conversations: a band as high as the reader's (the place's name,
/// and under it in quieter words what it has unread, what a search found,
/// or how things stand with the servers when they don't stand well; New
/// to write one), then on the list's own ground the search field, a row
/// of its own, and the rows. Short, the band gives way: its buttons
/// beside the field.
fn list_column(v: &mut Mail, width: f32, no_sidebar: bool, cx: &mut Cx<Mail>) -> Element {
    let short = f32::from(cx.viewport_size().height) < SHORT;
    let title = place_name(v, &v.settings.place);
    let (status, wrong) = v.status();
    // (What's said under the name: a word just said (Archived; ⌘Z takes
    // it back), what's wrong, what a search found, what's going on; else
    // what's unread. "Updated just now" isn't said: fresh is quiet.)
    let detail = if wrong || v.notice.is_some() || v.loading || v.searching_servers || v.standing.values().any(|s| s.progress.is_some()) {
        status
    } else if !v.finding.is_empty() {
        match v.rows.len() {
            0 => olo_kit::words::tr("nothing found").to_owned(),
            n => olo_kit::words::count(n as u64, "1 found", "{n} found"),
        }
    } else {
        match (v.book.unread(&v.settings.place), v.rows.len()) {
            // (Nothing unread, beside the mailboxes: how many there are,
            // the band's line alone.)
            (0, 0) => String::new(),
            (0, _) if no_sidebar => String::new(),
            (0, n) => olo_kit::words::count(n as u64, "1 conversation", "{n} conversations"),
            (n, _) => olo_kit::words::count(n as u64, "1 unread", "{n} unread"),
        }
    };
    // (The mailboxes away: a button by their name, not a bare ◀, read as
    // Back: Opus's look.)
    let mailboxes = |cx: &mut Cx<Mail>| {
        Button::new("Mailboxes").id("show-mailboxes").on_click(cx.listener(|v: &mut Mail, _: &ClickEvent, cx| {
            if v.sidebar_pane.alone() {
                v.sidebar_pane.show_pane();
            } else if v.mailboxes_folded {
                v.mailboxes_out = true;
            } else {
                v.settings.sidebar = true;
                v.save();
            }
            cx.invalidate();
        }))
    };
    let compose = |cx: &mut Cx<Mail>| Button::new("New").id("compose").on_click(cx.listener(|v: &mut Mail, _: &ClickEvent, cx| v.compose("", cx)));
    let mut col = div().id("conversations").size_full().flex().flex_col().track_focus(&v.focus);
    if !short {
        // (Its right edge the rows' times' too, the list's scroll bar come:
        // the search field followed it and New didn't, a step between them,
        // where a third had one edge: Opus's look.)
        let bar = if v.list_scroll.max_offset().height > px(0.5) { olo_kit::widgets::scroll::SCROLL_BAR } else { 0.0 };
        let mut head = div().w_full().h(px(HEADER)).flex_shrink_0().flex().flex_row().items_center().gap(px(m::TIGHT)).pl(px(m::WINDOW_INSET)).pr(px(m::WINDOW_INSET + bar));
        // (The mailboxes away: a way to them.)
        if no_sidebar {
            head = head.child(mailboxes(cx));
        }
        let key = style::key((&title, &detail, wrong, no_sidebar));
        let (t2, d2) = (title.clone(), detail.clone());
        let words = canvas(move |g, b| {
            let p = theme::palette();
            let base = style::baseline_at(g, b.center().y, style::PLAIN_SIZE);
            let ink = if wrong { style::c(p.failure) } else { style::secondary_text(&p) };
            let plain = style::ui_font(olo_kit::FontWeight::NORMAL);
            // (Beside the mailboxes, whose chosen row names the place, only
            // what it has: its name said again on the line read as a
            // stutter, "All Inboxes 5 · All Inboxes 5 unread": Opus's look.)
            let at = if no_sidebar {
                let bold = style::ui_font(olo_kit::FontWeight::BOLD);
                // (What it has 6 points after the name, the size it is
                // beside the mailboxes: smaller here, it read as another
                // style. Its room kept first: a long name is cut short
                // before what it has is let go of: Opus's look.)
                let said = if d2.is_empty() { px(0.0) } else { style::text_width(d2.clone(), style::PLAIN_SIZE, plain.clone()) + px(6.0) };
                let mut room = (b.size.width - said).max(b.size.width.min(px(48.0)));
                // (A point or two short of the whole name (New's button is
                // wider than its word): those taken from the room before
                // New, which stays 10 points at the least, rather than the
                // name cut: "All Inbox…".)
                let whole = style::text_width(t2.clone(), style::PLAIN_SIZE, bold.clone());
                let mut borrowed = px(0.0);
                if whole > room && whole <= room + px(2.0) {
                    borrowed = whole - room;
                    room = whole;
                }
                let at = style::label_on_baseline_fit(g, b.left(), base, style::Align::Left, t2.clone(), style::PLAIN_SIZE, bold, style::c(p.panel_text), room);
                let rest = b.right() + borrowed - at.right() - px(6.0);
                if !d2.is_empty() && rest > px(12.0) {
                    style::label_on_baseline_fit(g, at.right() + px(6.0), base, style::Align::Left, d2.clone(), style::PLAIN_SIZE, plain, ink, rest);
                }
                at
            } else {
                style::label_on_baseline_fit(g, b.left(), base, style::Align::Left, d2.clone(), style::PLAIN_SIZE, plain, ink, b.size.width)
            };
            g.agent(olo_kit::agent::Node { role: "Heading", name: Some(t2.clone().into()), value: Some(d2.clone().into()), bounds: at, enabled: true, ..Default::default() });
        })
        .paint_key(key)
        .flex_1()
        .min_w_0()
        .h_full();
        // (12 points from the Mailboxes button and before New: at the
        // buttons' own 6 the name ran on from the button's: Opus's look.)
        let words = if no_sidebar { words.ml(px(m::SPACING - m::TIGHT)).mr(px(m::SPACING - m::TIGHT)) } else { words.mr(px(m::SPACING - m::TIGHT)) };
        head = head.child(words).child(compose(cx));
        col = col.child(head);
    }
    // The search field: on the list's ground, the first of its rows, a
    // line under it. Short, it's the band, as high (every column's first
    // line of words on one level: the mailboxes', this one's, the
    // reader's), the band's buttons beside it.
    // (Its right edge the rows' times', the scroll bar come or gone: it
    // ran on over the bar: Opus's look.)
    let bar = if v.list_scroll.max_offset().height > px(0.5) { olo_kit::widgets::scroll::SCROLL_BAR } else { 0.0 };
    let mut search = div().w_full().flex().flex_row().items_center().gap(px(m::TIGHT)).pl(px(m::WINDOW_INSET)).pr(px(m::WINDOW_INSET + bar)).flex_shrink_0();
    if short && no_sidebar {
        search = search.child(mailboxes(cx));
    }
    search = search.child(div().flex_1().min_w_0().child(&v.search));
    if short {
        search = search.child(compose(cx));
        let rows = div().size_full().child(list::view(v, cx));
        return col.child(search.h(px(HEADER))).child(div().flex_1().min_h_0().child(rule_top(rows.into_element()))).into_element();
    }
    let search = search.py(px(m::TIGHT + 2.0));
    let list = div().size_full().flex().flex_col().child(search).child(hairline_over()).child(div().flex_1().min_h_0().child(list::view(v, cx)));
    let _ = width;
    col.child(div().flex_1().min_h_0().child(rule_top(list.into_element()))).into_element()
}
