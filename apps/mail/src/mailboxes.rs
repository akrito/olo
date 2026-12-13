//! The mailboxes down the window's left: every account's together (All
//! Inboxes, Unread, …), then each account's own under its name, which a
//! click folds away and back (a triangle in the margin says which). Text
//! only, as Lead's answer had it (no icon of their own): the rows' words
//! start where the accounts' names do, flush (the kit's Sidebar keeps an
//! icon's column, which empty read as icons missing: Opus's review). What
//! each has unread (Drafts and Snoozed: how many) at the right, worked
//! out once for each change of what's kept, not at each drawing (every
//! folder's count was a pass over every conversation, every frame).

use std::rc::Rc;

use olo_kit::{
    ClickEvent, Cx, Element, FontWeight, InteractiveElement as _, IntoElement as _, ParentElement as _, Styled as _, agent, control_canvas, div, metrics as m, px, style, theme, widgets::ScrollView,
};
use olo_mail::{
    Role,
    book::{Gathered, Place},
};

use crate::{Mail, Msg};

/// A row's height, and an account's name's (taller: a little room over
/// it, from the rows before).
const ROW: f32 = 24.0;
const HEADING: f32 = 28.0;

/// A row: a place (its words, its count), or an account's name (its id,
/// folded or not).
#[derive(Clone, PartialEq)]
enum Line {
    Place { place: Place, label: String, count: usize },
    Account { id: String, label: String, folded: bool },
}

/// The rows as they are now, and each place's count, made again only
/// when what's kept (or what's folded) changed.
pub struct Made {
    key: u64,
    lines: Rc<Vec<Line>>,
}

impl Mail {
    /// What changes the mailboxes' rows: the book (each change to it,
    /// counted, a snooze over among them), the snoozes, what's folded.
    fn mailboxes_key(&self) -> u64 {
        style::key((self.book_edits, self.snoozed.len(), &self.settings.folded))
    }
}

/// The archive is a mailbox here. The reader's Archive button is a command.
pub fn label(mailbox: Gathered) -> &'static str {
    match mailbox {
        Gathered::Archive => olo_kit::words::tr_keyed("Mail Archive", "Archive"),
        other => olo_kit::words::tr(other.name()),
    }
}

fn lines(v: &Mail) -> Vec<Line> {
    let mut out = Vec::new();
    for g in Gathered::ALL {
        let place = Place::All { of: g };
        let count = match g {
            Gathered::Snoozed | Gathered::Drafts => v.book.list(&place).len(),
            _ => v.book.unread(&place),
        };
        out.push(Line::Place { label: label(g).to_owned(), place, count });
    }
    for (ai, a) in v.book.accounts.iter().enumerate() {
        let id = a.account.id();
        let folded = v.settings.folded.contains(&id);
        // (Two of one address, a Gmail's and a Fastmail's: each says whose.)
        let shared = v.book.accounts.iter().filter(|b| b.account.address.eq_ignore_ascii_case(&a.account.address)).count() > 1;
        let label = if shared { format!("{} ({})", a.account.address, a.account.provider.name()) } else { a.account.address.clone() };
        out.push(Line::Account { id: id.clone(), label, folded });
        if folded {
            continue;
        }
        for f in v.book.folders_of(ai) {
            let folder = &a.folders[f];
            let place = Place::Folder { account: id.clone(), folder: folder.name.clone() };
            let count = if folder.role == Role::Drafts { v.book.list(&place).len() } else { v.book.unread(&place) };
            out.push(Line::Place { label: folder.shown(), place, count });
        }
    }
    out
}

/// The mailboxes, scrolling past the window's height.
pub fn view(v: &mut Mail, cx: &mut Cx<Mail>) -> Element {
    let key = v.mailboxes_key();
    if v.mailboxes.as_ref().is_none_or(|m| m.key != key) {
        v.mailboxes = Some(Made { key, lines: Rc::new(lines(v)) });
    }
    let made = v.mailboxes.as_ref().map(|m| m.lines.clone()).unwrap_or_default();
    let chosen = v.settings.place.clone();
    // (Its first row level with the band beside it: its words on the
    // conversations' name, and the reader's buttons.)
    let mut col = div().w_full().flex().flex_col().pt(px(crate::view::HEADER / 2.0 - ROW / 2.0)).pb(px(m::SPACING));
    for (i, line) in made.iter().enumerate() {
        let painted = line.clone();
        let selected = matches!(line, Line::Place { place, .. } if *place == chosen);
        let first = i == 0;
        let tall = match line {
            Line::Place { .. } => ROW,
            Line::Account { .. } => HEADING + if first { 0.0 } else { m::TIGHT },
        };
        let row = control_canvas(move |g, r, state| {
            let p = theme::palette();
            let (plain, bold) = (style::ui_font(FontWeight::NORMAL), style::ui_font(FontWeight::BOLD));
            let left = r.left() + px(m::WINDOW_INSET);
            let right = r.right() - px(m::SPACING);
            match &painted {
                Line::Place { label, count, .. } => {
                    if selected {
                        style::fill_rect(g, r, style::c(style::selection_ground(&p, p.panel_background, false)));
                    } else if state.hovered {
                        style::fill_rect(g, r, style::shade(&p, p.panel_background, 1.1));
                    }
                    // (On the baseline the band beside it sets its name on.)
                    let base = style::baseline_at(g, r.center().y, style::PLAIN_SIZE);
                    let mut room = right - left;
                    if *count > 0 {
                        let at = style::label_on_baseline(g, right, base, style::Align::Right, style::thousands(*count), style::PLAIN_SIZE, plain.clone(), style::secondary_text(&p));
                        room = at.left() - px(m::TIGHT) - left;
                    }
                    style::label_on_baseline_fit(g, left, base, style::Align::Left, label.clone(), style::PLAIN_SIZE, plain, style::c(p.panel_text), room);
                    g.agent(agent::Node {
                        role: "ListItem",
                        name: Some(label.clone().into()),
                        value: (*count > 0).then(|| count.to_string().into()),
                        bounds: r,
                        enabled: true,
                        clickable: true,
                        selected: Some(selected),
                        ..Default::default()
                    });
                }
                Line::Account { label, folded, .. } => {
                    // (Low in its row: over its own rows. Its triangle in the
                    // margin, its words where the rows' start.)
                    let y = r.bottom() - px(HEADING / 2.0 - 2.0);
                    let ink = style::secondary_text(&p);
                    let c = style::snap_centred(g, olo_kit::point(left - px(7.0), y), 7.0, 7.0);
                    let (a, b2, tip) = if *folded {
                        (c.origin, olo_kit::point(c.origin.x, c.bottom()), olo_kit::point(c.right(), c.center().y))
                    } else {
                        (c.origin, olo_kit::point(c.right(), c.origin.y), olo_kit::point(c.center().x, c.bottom()))
                    };
                    let mut tri = olo_kit::PathBuilder::fill();
                    tri.move_to(a);
                    tri.line_to(b2);
                    tri.line_to(tip);
                    tri.close();
                    if let Ok(path) = tri.build() {
                        g.paint_path(path, if state.hovered { style::c(p.panel_text) } else { ink });
                    }
                    let t = style::label_fit(g, left, y, style::Align::Left, label.clone(), style::SMALL_SIZE + 1.0, bold, ink, right - left);
                    g.agent(agent::Node {
                        role: "Heading",
                        name: Some(label.clone().into()),
                        value: Some((if *folded { "folded" } else { "open" }).into()),
                        bounds: t,
                        enabled: true,
                        clickable: true,
                        ..Default::default()
                    });
                }
            }
        });
        let what = line.clone();
        col = col.child(div().id(("mailbox", i)).w_full().h(px(tall)).flex_shrink_0().child(row.size_full()).on_click(cx.listener(move |v: &mut Mail, _: &ClickEvent, cx| match &what {
            Line::Place { place, .. } => cx.send(Msg::Place(place.clone())),
            Line::Account { id, .. } => {
                if !v.settings.folded.iter().any(|f| f == id) {
                    v.settings.folded.push(id.clone());
                } else {
                    v.settings.folded.retain(|f| f != id);
                }
                v.save();
                cx.invalidate();
            }
        })));
    }
    ScrollView::new(&v.mailbox_scroll).border(false).auto_hide(true).background(theme::palette().panel_background).child(col).into_element()
}
