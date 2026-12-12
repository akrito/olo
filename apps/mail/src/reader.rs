//! A conversation, open: its subject, then its messages down the pane,
//! the oldest first, as Apple Mail and Gmail show them: the newest and
//! those unread open whole, the others folded to a line each (who, the
//! first words, when), a click opening or folding one. An open message:
//! who it's from (their name, quieter their address) and when, who it
//! went to, its words (`body`), what it quotes folded behind Show Quoted
//! Text where the conversation has it already, and its attachments as a
//! row of buttons (Quick Look in the Viewer, Save). Over it all, Reply,
//! Reply All, Forward, Archive and Trash. Its words are selected with
//! the pointer and copied; a link opens.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    sync::Arc,
};

use olo_kit::{
    ClickEvent, Cx, Element, FontWeight, InteractiveElement as _, IntoElement as _, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement as _, Styled as _, agent, canvas, div, metrics as m, px,
    style, theme,
    widgets::{ArrowButton, Button, EmptyState, ScrollView, StringView, button_width},
};
use olo_mail::{
    book::{Book, Letter, Thread},
    mime::{self, Mail, Person},
    rich::{self, Block},
};

use crate::{Msg, body, composer::How, words};

/// A message read whole: what it says, as blocks, where what it quotes
/// begins, and its bytes (for its attachments).
pub struct Read {
    pub mail: Mail,
    pub blocks: Vec<Block>,
    pub tail: Option<usize>,
    pub raw: Arc<Vec<u8>>,
}

impl Read {
    pub fn of(raw: Vec<u8>) -> Read {
        let mail = mime::read(&raw);
        let blocks = rich::blocks(&mail);
        let tail = rich::quoted_tail(&blocks);
        Read { mail, blocks, tail, raw: Arc::new(raw) }
    }

    /// What keeping it costs, about: its bytes, its words read out (text,
    /// HTML) and its blocks (the bytes alone were counted, and one
    /// conversation's letters, decoded, held many times the budget:
    /// Astra's review).
    pub fn cost(&self) -> usize {
        let blocks: usize = self.blocks.iter().map(|b| b.runs.iter().map(|r| r.text.len() + 48).sum::<usize>() + 64).sum();
        self.raw.len() + self.mail.text.len() + self.mail.html.as_ref().map_or(0, String::len) + blocks
    }
}

/// The reader's state: what's open, what's read, what's selected.
#[derive(Default)]
pub struct Reading {
    /// The conversation it was opened for.
    pub thread: Option<String>,
    /// The letters shown whole (by key).
    pub expanded: HashSet<String>,
    pub bodies: HashMap<String, Arc<Read>>,
    /// The bodies kept, read longest ago first.
    order: Vec<String>,
    pub asked: HashSet<String>,
    pub failed: HashMap<String, String>,
    /// Letters whose quoted text shows.
    pub quoted: HashSet<String>,
    /// A reply waiting for its message to be read whole.
    pub compose_after: Option<(String, How)>,
    /// What's selected: a letter's, bytes of its words.
    pub selection: Option<(String, Range<usize>)>,
    anchor: Option<(String, usize)>,
    /// Each letter's words laid out: for a width, a look, a scale.
    laid: RefCell<HashMap<String, (u64, Rc<body::Laid>)>>,
    /// What each letter's words were read from: its copy's UID, or (a
    /// draft kept only here) when it was saved. A draft saved again has
    /// another: its old words were shown on (Astra's review).
    pub read_at: HashMap<String, u64>,
    /// Letters to read from their servers next time, not what's kept.
    pub fresh: HashSet<String>,
}

/// The most of messages' bytes kept read in memory (beyond it, those
/// read longest ago go, but this conversation's: what's kept on disk
/// reads them back).
const MOST_HELD: usize = 64 << 20;

impl Reading {
    /// A message read whole, kept: past [`MOST_HELD`] in all, those read
    /// longest ago let go of (not this conversation's). Each kept for
    /// the window's life, a run of big PDFs stayed in memory whole.
    pub fn keep(&mut self, key: String, read: Arc<Read>) {
        self.bodies.remove(&key);
        self.order.retain(|k| *k != key);
        self.bodies.insert(key.clone(), read);
        self.order.push(key);
        let mut held: usize = self.bodies.values().map(|r| r.cost()).sum();
        let mut i = 0;
        while held > MOST_HELD && i < self.order.len() {
            let k = self.order[i].clone();
            if self.expanded.contains(&k) {
                i += 1;
                continue;
            }
            if let Some(r) = self.bodies.remove(&k) {
                held = held.saturating_sub(r.cost());
            }
            self.order.remove(i);
        }
        // (Still over, with what's open: the letters open longest ago let
        // go of too, folded (the newest kept whole), so they're not read
        // again at once: every unread letter of a conversation open, each
        // whole, went past the budget many times: Astra's review.)
        while held > MOST_HELD && self.order.len() > 1 {
            let k = self.order.remove(0);
            self.expanded.remove(&k);
            if let Some(r) = self.bodies.remove(&k) {
                held = held.saturating_sub(r.cost());
            }
        }
    }

    /// Letter `key`'s words let go of, to be read afresh from its server
    /// (a draft saved again since they were read).
    pub fn forget(&mut self, key: &str) {
        self.bodies.remove(key);
        self.order.retain(|k| k != key);
        // (A read of it still out is of the old words: asked again now,
        // that one's answer is let go of when it comes.)
        self.asked.remove(key);
        self.read_at.remove(key);
        self.failed.remove(key);
        self.laid.borrow_mut().remove(key);
        self.fresh.insert(key.to_owned());
    }

    /// A repaired Message-ID can change both the letter key and the
    /// conversation it belongs to. Follow a copy only while the server
    /// still uses the same UID numbering for that account and mailbox.
    pub fn follow(&mut self, key: &str, old: &Book, next: &Book) -> Option<String> {
        let letter = &old.letters[old.letter(key)?];
        let account = &old.accounts[letter.account];
        let (index, mailbox) = next.accounts.iter().enumerate().find(|(_, a)| a.account == account.account)?;
        let pos = next.letters.iter().position(|l| {
            l.account == index
                && l.s.gm_id.zip(letter.s.gm_id).is_none_or(|(a, b)| a == b)
                && l.copies.iter().any(|c| {
                    let folder = &mailbox.folders[c.folder];
                    c.uid != 0 && folder.validity != 0 && letter.copies.iter().any(|before| {
                        let was = &account.folders[before.folder];
                        before.uid == c.uid && was.name == folder.name && was.validity == folder.validity
                    })
                })
        })?;
        let thread = &next.threads[next.thread_of(pos)?];
        let repaired = &next.letters[pos].key;
        if self.expanded.remove(key) {
            self.expanded.insert(repaired.clone());
        }
        if let Some(read) = self.bodies.remove(key) {
            self.order.retain(|k| k != key);
            self.keep(repaired.clone(), read);
        }
        // A reload must not mark a message read on a quiet look.
        self.open(next, thread);
        Some(thread.key.clone())
    }

    /// Opened for `t`: its newest message and those unread shown whole.
    pub fn open(&mut self, book: &Book, t: &Thread) {
        self.thread = Some(t.key.clone());
        let keys: Vec<String> = t.letters.iter().map(|&l| book.letters[l].key.clone()).collect();
        self.expanded.retain(|k| keys.contains(k));
        for &l in &t.letters {
            if book.letters[l].unread() {
                self.expanded.insert(book.letters[l].key.clone());
            }
        }
        self.expanded.insert(book.newest(t).key.clone());
        self.selection = None;
        self.anchor = None;
        // (Only this conversation's laid out words are kept.)
        self.laid.borrow_mut().retain(|k, _| keys.contains(k));
    }

    /// A letter's words laid out `width` wide (kept for the next frame).
    fn lay(&self, key: &str, blocks: &[Block], width: f32, scale: f32, p: &olo_theme::Palette) -> Rc<body::Laid> {
        let look = style::key((width.to_bits(), scale.to_bits(), p.is_dark(), p.document_text, blocks.len()));
        if let Some((k, laid)) = self.laid.borrow().get(key)
            && *k == look
        {
            return laid.clone();
        }
        let laid = Rc::new(body::lay(blocks, width, p));
        self.laid.borrow_mut().insert(key.to_owned(), (look, laid.clone()));
        laid
    }

    fn laid_of(&self, key: &str) -> Option<Rc<body::Laid>> {
        self.laid.borrow().get(key).map(|(_, l)| l.clone())
    }
}

/// The text selected, if any.
pub fn selected_text(v: &crate::Mail) -> Option<String> {
    let (key, range) = v.reading.selection.as_ref()?;
    let laid = v.reading.laid_of(key)?;
    laid.text.get(range.clone()).map(str::to_owned).filter(|s| !s.is_empty())
}

/// The open message's words all selected (the newest open one's).
pub fn select_all(v: &mut crate::Mail) {
    let Some(t) = v.thread() else { return };
    let Some(key) = t.letters.iter().rev().map(|&l| v.book.letters[l].key.clone()).find(|k| v.reading.expanded.contains(k)) else { return };
    if let Some(laid) = v.reading.laid_of(&key) {
        v.reading.selection = Some((key, 0..laid.text.len()));
    }
}

/// The reader's header: its actions, as many as there's room for; the
/// rest behind » (they went without a trace in a narrow window). Over a
/// column centred in a wide pane, its edges the column's (`margin` in
/// from each side, past `bar` at the right): the actions sat at the far
/// edge, far from what they act on (Opus's look).
fn header(v: &mut crate::Mail, width: f32, margin: f32, bar: f32, alone: bool, cx: &mut Cx<crate::Mail>) -> Element {
    // (Reply and its kind for the one open; Archive and Trash for it or
    // for several chosen together.)
    let has = v.thread().is_some();
    let ts = v.chosen_threads();
    let some = !ts.is_empty();
    let in_trash = v.trash_shown() && ts.iter().any(|t| v.book.in_role(t, olo_mail::Role::Trash));
    let in_inbox = ts.iter().any(|t| v.book.in_role(t, olo_mail::Role::Inbox));
    let right_bar = if margin > 0.0 { bar } else { 0.0 };
    let width = width - 2.0 * margin - right_bar;
    let mut row =
        div().w_full().h(px(crate::view::HEADER)).flex_shrink_0().flex().flex_row().items_center().gap(px(m::TIGHT)).pl(px(m::WINDOW_INSET + margin)).pr(px(m::WINDOW_INSET + margin + right_bar));
    let mut used = 2.0 * m::WINDOW_INSET;
    if alone {
        row = row.child(ArrowButton::back("Back to the Conversations").on_click(cx.listener(|v: &mut crate::Mail, _: &ClickEvent, cx| {
            v.list_pane.show_pane();
            cx.invalidate();
        })));
        used += 24.0 + m::TIGHT;
    }
    let first: [(&str, &str, bool); 3] = [("Reply", "reply", has), ("Reply All", "reply-all", has), ("Forward", "forward-message", has)];
    let after: [(&str, &str, bool); 2] = [("Archive", "archive", in_inbox), (if in_trash { "Delete" } else { "Trash" }, "trash", some)];
    let w = |label: &str| button_width(label, false);
    let button = |label: &'static str, command: &'static str, on: bool, cx: &mut Cx<crate::Mail>| {
        Button::new(label).id(command.to_owned()).enabled(on).on_click(cx.listener(move |v: &mut crate::Mail, _: &ClickEvent, cx| {
            use olo_kit::View as _;
            v.command(command, cx);
        }))
    };
    // (Archive and Trash at the right while there's room; then Reply,
    // Reply All, Forward in turn while they fit; what doesn't, behind ».)
    let more_w = more_width() + m::TIGHT;
    let after_w: f32 = after.iter().map(|(l, _, _)| w(l) + m::TIGHT).sum();
    let mut hidden: Vec<(&str, &str, bool)> = Vec::new();
    let mut shown = 0;
    for (i, (label, _, _)) in first.iter().enumerate() {
        let rest = first.len() - i - 1;
        let reserve = if rest > 0 { more_w } else { 0.0 };
        if used + w(label) + m::TIGHT + after_w + reserve > width {
            break;
        }
        used += w(label) + m::TIGHT;
        shown += 1;
    }
    for &(label, command, on) in &first[..shown] {
        row = row.child(button(label, command, on, cx));
    }
    hidden.extend_from_slice(&first[shown..]);
    let mut right = Vec::new();
    for &(label, command, on) in &after {
        if used + w(label) + m::TIGHT + if hidden.is_empty() { 0.0 } else { more_w } > width {
            hidden.push((label, command, on));
            continue;
        }
        used += w(label) + m::TIGHT;
        right.push((label, command, on));
    }
    row = row.child(div().flex_1());
    for (label, command, on) in right {
        row = row.child(button(label, command, on, cx));
    }
    if !hidden.is_empty() {
        let items: Vec<(String, String, bool)> = hidden.iter().map(|(l, c, on)| ((*l).to_owned(), (*c).to_owned(), *on)).collect();
        let view = cx.view_ref();
        row = row.child(Button::new("»").min_width(more_width()).id("more-actions").enabled(some).tip(olo_kit::words::tr("More")).on_click(move |e: &ClickEvent, cx| {
            let mut menu = olo_kit::Menu::new("More");
            for (label, command, on) in &items {
                menu = menu.item(label.clone(), command.clone()).enabled(*on);
            }
            olo_kit::menu::context_menu(cx, menu, e.position(), move |cmd, cx| {
                let cmd = cmd.to_owned();
                view.update(cx, move |v: &mut crate::Mail, cx| {
                    use olo_kit::View as _;
                    v.command(&cmd, cx);
                });
            });
        }));
    }
    row.into_element()
}

/// » 's width: its own (at the least a button's, it was as wide as
/// Archive beside it).
fn more_width() -> f32 {
    let tw = f32::from(style::text_width("»", style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL)));
    ((tw + 2.0 * m::CONTROL_PAD) / 2.0).ceil() * 2.0
}

/// A letter's header line, and the pitch of who it went to under it.
const HEAD: f32 = m::CONTROL_HEIGHT + 4.0;
const TO_PITCH: f32 = 18.0;

/// The widest the reader's words go (points): wider, a line is hard to
/// follow; the subject, the messages' headers and their words all keep
/// to it.
const MEASURE: f32 = 640.0;

fn thread_subject(t: &Thread, book: &Book, bodies: &HashMap<String, Arc<Read>>) -> String {
    if !t.subject.is_empty() {
        return t.subject.clone();
    }
    t.letters.iter().filter_map(|&li| bodies.get(&book.letters[li].key)).find(|r| !r.mail.subject.is_empty()).map_or_else(String::new, |r| r.mail.subject.clone())
}

fn letter_from<'a>(l: &'a Letter, read: Option<&'a Read>) -> &'a Person {
    if !l.s.from.address.is_empty() || !l.s.from.name.is_empty() { &l.s.from } else { read.map_or(&l.s.from, |r| &r.mail.from) }
}

fn letter_recipients<'a>(l: &'a Letter, read: Option<&'a Read>) -> (&'a [Person], &'a [Person]) {
    if !l.s.to.is_empty() || !l.s.cc.is_empty() {
        (l.s.to.as_slice(), l.s.cc.as_slice())
    } else {
        read.map_or((l.s.to.as_slice(), l.s.cc.as_slice()), |r| (r.mail.to.as_slice(), r.mail.cc.as_slice()))
    }
}

/// What's said under several conversations chosen: what to do with
/// them, and the profile's own keys for choosing more from the keyboard
/// (⌘Space and BeOS's Alt+Space are the palette's: X there).
fn several_keys() -> &'static str {
    use olo_protocol::Platform;
    match olo_kit::keys::platform() {
        Platform::Windows => "Archive, star or move the checked conversations together from the Message menu. Ctrl+↓ moves the highlight, and Ctrl+Space checks or unchecks the highlighted one.",
        Platform::Mac => "Archive, star or move the checked conversations together from the Message menu. ⌘↓ moves the highlight, and X checks or unchecks the highlighted one.",
        Platform::Beos => "Archive, star or move the checked conversations together from the Message menu. Alt+↓ moves the highlight, and X checks or unchecks the highlighted one.",
    }
}

/// The reader: `width` wide; `alone`, in front of the list (a back arrow
/// to it).
pub fn pane(v: &mut crate::Mail, width: f32, alone: bool, cx: &mut Cx<crate::Mail>) -> Element {
    let p = theme::palette();
    let bar = if v.reader_scroll.max_offset().height > px(0.5) { olo_kit::widgets::scroll::SCROLL_BAR } else { 0.0 };
    // (Its right edge on the toolbar's: the inset's; no wider than the
    // measure; in a pane wider than that and its insets, centred: it hugged
    // the left of a wide pane, white past it: Opus's look.)
    let inner = (width - 2.0 * m::WINDOW_INSET - bar).clamp(120.0, MEASURE);
    let margin = (((width - bar) - (inner + 2.0 * m::WINDOW_INSET)) / 2.0).max(0.0).floor();
    let head = header(v, width, margin, bar, alone, cx);
    let Some(t) = v.thread().cloned() else {
        // (In sentence case, as Olo's empty states are: Neon's look.)
        // (Several chosen together: how many, and what's done to them.)
        let many = v.choice.keys.len();
        let mut empty = if v.checking() {
            let title = if many == 0 { olo_kit::words::tr("No conversations checked").to_owned() } else { olo_kit::words::count(many as u64, "1 conversation checked", "{n} conversations checked") };
            EmptyState::new(title).detail(several_keys())
        } else {
            EmptyState::new(if v.rows.is_empty() { olo_kit::words::tr("Nothing to read") } else { olo_kit::words::tr("No message selected") })
        };
        empty = empty.icon("mail").compact(f32::from(cx.viewport_size().height) < 420.0);
        return div().size_full().flex().flex_col().child(head).child(crate::view::rule_top(div().flex_1().min_h_0().child(empty.into_element()))).into_element();
    };
    let scale = cx.scale_factor();
    let a = &v.book.accounts[t.account];
    let mut col = div().w(px(inner + 2.0 * m::WINDOW_INSET)).ml(px(margin)).flex().flex_col().px(px(m::WINDOW_INSET)).pt(px(m::SPACING)).pb(px(m::SECTION));
    // The subject, and where the conversation is.
    let subject = thread_subject(&t, &v.book, &v.reading.bodies);
    col = col.child(StringView::new(if subject.is_empty() { olo_kit::words::tr("(No Subject)").to_owned() } else { subject }).size(style::LEAD_SIZE + 2.0).bold(true).wrap(true));
    // (How many only where there are several: "1 message ·" over the one
    // message said nothing: Opus's look.)
    let mut said = Vec::new();
    if t.letters.len() > 1 {
        said.push(olo_kit::words::count(t.letters.len() as u64, "1 message", "{n} messages"));
    }
    if v.book.accounts.len() > 1 {
        said.push(a.account.address.clone());
    }
    if let Some(until) = t.snoozed {
        said.push(olo_kit::tr!("Snoozed until {}", words::until(until, crate::now(), v.h24)));
    }
    if said.is_empty() {
        col = col.child(div().h(px(m::SPACING)));
    } else {
        col = col.child(div().pt(px(2.0)).pb(px(m::SPACING)).child(StringView::new(said.join(" · ")).dim(true).cut(true)));
    }
    let now = crate::now();
    let me = a.account.address.clone();
    for (n, &li) in t.letters.iter().enumerate() {
        let l = &v.book.letters[li];
        let key = l.key.clone();
        let open = v.reading.expanded.contains(&key);
        let read = v.reading.bodies.get(&key).map(Arc::as_ref);
        // A line between messages.
        col = col.child(div().w_full().h(px(1.0)).mt(px(if n == 0 { 0.0 } else { m::TIGHT })).child(crate::view::hairline()));
        let sender = letter_from(l, read);
        let from = if sender.address.eq_ignore_ascii_case(&me) { olo_kit::words::tr("Me").to_owned() } else { sender.shown().to_owned() };
        let when = if open { words::when(l.s.date, now, v.h24) } else { words::short(l.s.date, now, v.h24) };
        let k = key.clone();
        // Its header: who, and when; open, who it went to under that, a
        // line's pitch down (a paragraph's, it floated: Opus's look). A
        // click opens or folds it.
        let unread = l.unread();
        let draft = l.s.flags.draft;
        // (Folded, a clip before when where it has files, as the list's
        // row has: the list promised one the reader never showed: Opus's
        // look.)
        let clip = !open && l.s.attachments > 0;
        let (to_list, cc_list) = letter_recipients(l, read);
        let to: Vec<String> = if open {
            to_list.iter().chain(cc_list).map(|p| if p.address.eq_ignore_ascii_case(&me) { olo_kit::words::tr("me").to_owned() } else { p.shown().to_owned() }).collect()
        } else {
            Vec::new()
        };
        let to_said = (!to.is_empty()).then(|| olo_kit::tr!("To {}", to.join(", ")));
        let head_key = style::key((&from, &when, unread, draft, open, &l.s.snippet, &to_said, clip));
        let (f2, w2, snippet) = (from.clone(), when.clone(), l.s.snippet.clone());
        let tall = HEAD + if to_said.is_some() { TO_PITCH } else { 0.0 };
        let line = canvas(move |g, b| {
            let p = theme::palette();
            let bold = style::ui_font(FontWeight::BOLD);
            let plain = style::ui_font(FontWeight::NORMAL);
            let y = b.top() + px(HEAD / 2.0);
            if let Some(t) = &to_said {
                let at = style::label_fit(g, b.left(), y + px(TO_PITCH), style::Align::Left, t.clone(), style::PLAIN_SIZE, plain.clone(), style::secondary_text(&p), b.size.width);
                g.agent(agent::Node { role: "Label", name: Some(t.clone().into()), bounds: at, enabled: true, ..Default::default() });
            }
            let mut right = style::label(g, b.right(), y, style::Align::Right, w2.clone(), style::PLAIN_SIZE, plain.clone(), style::secondary_text(&p));
            // (6 points before when, as the clock before a snoozed one's
            // time: at 4 its stroke nearly touched the "T": Neon's look.)
            if clip {
                crate::list::paint_clip(g, olo_kit::point(right.left() - px(6.0 + 3.0), y), style::secondary_text(&p));
                right.origin.x -= px(6.0 + 6.0);
            }
            // (No unread dot hung in the margin: it sat on the divider, a
            // bead on it rather than the name's: the list marks what's
            // unread, and this is the message being read: Opus's and
            // Neon's looks.)
            let x = b.left();
            let room = right.left() - px(m::SPACING) - x;
            let who = if draft { olo_kit::tr!("{} · Draft", f2) } else { f2.clone() };
            let at = style::label_fit(g, x, y, style::Align::Left, who, style::PLAIN_SIZE, bold, if draft { style::c(p.failure) } else { style::c(p.document_text) }, room);
            if !open {
                let rest = right.left() - px(m::SPACING) - at.right() - px(m::TIGHT);
                if rest > px(40.0) {
                    style::label_fit(g, at.right() + px(m::TIGHT), y, style::Align::Left, snippet.clone(), style::PLAIN_SIZE, plain, style::secondary_text(&p), rest);
                }
            }
            let value = if unread { olo_kit::tr!("{}, unread", w2) } else { w2.clone() };
            g.agent(agent::Node { role: "Button", name: Some(f2.clone().into()), value: Some(value.into()), bounds: b, enabled: true, clickable: true, ..Default::default() });
        })
        .paint_key(head_key)
        .w_full()
        .h(px(tall))
        .id(("letter", li))
        .on_mouse_down(MouseButton::Left, cx.listener(move |_: &mut crate::Mail, _: &MouseDownEvent, cx| cx.send(Msg::Expand(k.clone()))));
        col = col.child(div().pt(px(m::TIGHT)).child(line));
        if !open {
            continue;
        }
        col = col.child(div().h(px(m::TIGHT + 2.0)));
        match (v.reading.bodies.get(&key).cloned(), v.reading.failed.get(&key)) {
            (Some(read), _) => {
                // Its words, what it quotes folded where the conversation
                // has it (a reply to a message above).
                let fold = read.tail.filter(|_| n > 0 && !v.reading.quoted.contains(&key));
                let blocks: &[Block] = match fold {
                    Some(at) => &read.blocks[..at],
                    None => &read.blocks,
                };
                let laid = v.reading.lay(&key, blocks, inner, scale, &p);
                col = col.child(body_view(v, &key, laid, cx));
                if read.tail.is_some() && n > 0 {
                    let k = key.clone();
                    let label = if fold.is_some() { "Show Quoted Text" } else { "Hide Quoted Text" };
                    col = col.child(div().pt(px(m::SPACING)).flex().child(Button::new(label).id(format!("quoted-{li}")).on_click(cx.listener(move |v: &mut crate::Mail, _: &ClickEvent, cx| {
                        if !v.reading.quoted.remove(&k) {
                            v.reading.quoted.insert(k.clone());
                        }
                        cx.invalidate();
                    }))));
                }
                let files: Vec<&mime::Attachment> = read.mail.attachments.iter().filter(|a| !a.inline || !a.kind.starts_with("image/")).collect();
                if !files.is_empty() {
                    col = col.child(attachments(&key, &files, &read, inner, cx));
                }
            }
            (None, Some(why)) => {
                col = col.child(StringView::new(olo_kit::tr!("This message couldn’t be read: {}", why)).color(style::c(p.failure)).wrap(true));
            }
            (None, None) => {
                // (Its first words while the rest comes.)
                col = col.child(StringView::new(l.s.snippet.clone()).dim(true).wrap(true));
            }
        }
        col = col.child(div().h(px(m::SPACING)));
    }
    let scroller = ScrollView::new(&v.reader_scroll).border(false).auto_hide(true).background(p.document_background).child(col);
    div().size_full().flex().flex_col().child(head).child(crate::view::rule_top(div().flex_1().min_h_0().child(scroller))).into_element()
}

/// A message's words, drawn from what's laid out; the pointer selects,
/// a click on a link opens it.
fn body_view(v: &mut crate::Mail, key: &str, laid: Rc<body::Laid>, cx: &mut Cx<crate::Mail>) -> Element {
    let sel = v.reading.selection.as_ref().filter(|(k, _)| k == key).map(|(_, r)| r.clone());
    let h = laid.h.max(1.0);
    let (k1, k2, k3) = (key.to_owned(), key.to_owned(), key.to_owned());
    let drawn = laid.clone();
    let look = style::key((key, sel.clone(), laid.h.to_bits(), laid.width.to_bits(), laid.text.len()));
    let text = laid.text.clone();
    olo_kit::view_canvas::<crate::Mail>(move |v, g, b| {
        let p = theme::palette();
        let sel = v.reading.selection.as_ref().filter(|(k, _)| *k == k1).map(|(_, r)| r.clone());
        body::paint(&drawn, g, b.origin, &p, sel, true);
        g.agent(agent::Node { role: "Document", name: Some("Message".into()), value: Some(text.clone().into()), bounds: b, enabled: true, ..Default::default() });
    })
    .key_by::<crate::Mail>(move |_| look)
    .w_full()
    .h(px(h))
    .id(olo_kit::ElementId::from(olo_kit::SharedString::from(format!("body-{key}"))))
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(move |v: &mut crate::Mail, e: &MouseDownEvent, cx| {
            let b = cx.listener_bounds();
            let Some(laid) = v.reading.laid_of(&k2) else { return };
            let q = olo_kit::point(e.position.x - b.left(), e.position.y - b.top());
            if e.click_count == 1
                && let Some(url) = body::link_at(&laid, q)
            {
                open_link(&url);
                return;
            }
            let at = body::index_at(&laid, q);
            v.reading.selection = match e.click_count {
                2 => Some((k2.clone(), body::word_at(&laid.text, at))),
                n if n >= 3 => Some((k2.clone(), 0..laid.text.len())),
                _ => None,
            };
            v.reading.anchor = Some((k2.clone(), at));
            cx.invalidate();
        }),
    )
    .on_mouse_move(cx.listener(move |v: &mut crate::Mail, e: &MouseMoveEvent, cx| {
        if e.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let Some((k, from)) = v.reading.anchor.clone().filter(|(k, _)| *k == k3) else { return };
        let Some(laid) = v.reading.laid_of(&k) else { return };
        let b = cx.listener_bounds();
        let to = body::index_at(&laid, olo_kit::point(e.position.x - b.left(), e.position.y - b.top()));
        let range = from.min(to)..from.max(to);
        if v.reading.selection.as_ref().map(|(_, r)| r) != Some(&range) {
            v.reading.selection = Some((k, range));
            cx.invalidate();
        }
    }))
}

/// A link opened with what opens its kind (a page in the browser, an
/// address in a new message).
fn open_link(url: &str) {
    let kind = if url.starts_with("mailto:") { olo_kit::links::Kind::Mail } else { olo_kit::links::Kind::Web };
    olo_kit::links::open(&olo_kit::links::Link { range: 0..0, kind, target: url.to_owned() });
}

/// Where Quick Look's copies of attachments go: a folder of this
/// person's only, what's there over a day old let go of each time
/// (kept for ever, with the usual permissions, another user could read
/// them: Astra's review).
fn look_dir() -> std::path::PathBuf {
    let dir = olo_xdg::cache_dir().join("mail-look");
    let day = std::time::Duration::from_secs(24 * 3600);
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age > day) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    dir
}

/// A message's attachments: a button each (its name and size), opening
/// it in the Viewer's Quick Look; Save All, to the Downloads folder.
/// How far in an attachment's tile its icon starts (its hover's ground
/// beyond it).
const TILE_PAD: f32 = 4.0;

/// How far in from its box icon `name`, `px` device pixels across, is
/// drawn: its first column of ink, in device pixels (0 while it loads).
/// Worked out once for each icon and size, and kept.
fn ink_left(name: &str, px: u32) -> u32 {
    thread_local! {
        static KEPT: RefCell<HashMap<(String, u32), u32>> = RefCell::new(HashMap::new());
    }
    if let Some(v) = KEPT.with(|k| k.borrow().get(&(name.to_owned(), px)).copied()) {
        return v;
    }
    let Some(image) = olo_kit::icons::bitmap(name, px) else { return 0 };
    let Some(bytes) = image.as_bytes(0) else { return 0 };
    let w = px as usize;
    if w == 0 || bytes.len() < w * w * 4 {
        return 0;
    }
    let first = (0..w).find(|&x| (0..w).any(|y| bytes[(y * w + x) * 4 + 3] > 24)).unwrap_or(0) as u32;
    KEPT.with(|k| k.borrow_mut().insert((name.to_owned(), px), first));
    first
}

fn attachments(key: &str, files: &[&mime::Attachment], read: &Arc<Read>, width: f32, cx: &mut Cx<crate::Mail>) -> Element {
    // A strip of its own under the words: how many and how much, and Save
    // All… at its right; under that a tile a file (its kind's icon, its
    // name, its size), a click opening it in Quick Look. (Button-faced,
    // the files read as commands; under the signature they ran into it.)
    let sizes: Vec<usize> = files.iter().map(|a| a.size).collect();
    let all: Vec<(Vec<u16>, String)> = files.iter().map(|a| (a.part.clone(), a.name.clone())).collect();
    let raw = read.raw.clone();
    // (The window's one size of button: it was a smaller one: Opus's look.)
    let save = Button::new(if files.len() == 1 { "Save…" } else { "Save All…" }).id(format!("save-{key}")).on_click(cx.listener(move |_: &mut crate::Mail, _: &ClickEvent, cx| {
        let (raw, all, send) = (raw.clone(), all.clone(), cx.messenger());
        std::thread::spawn(move || {
            let dir = olo_xdg::user_dir("DOWNLOAD").unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Downloads"));
            let saved: Vec<_> = all.iter().filter_map(|(part, name)| save_to(&dir, &raw, part, name, false)).collect();
            send.send(Msg::Say(match saved.as_slice() {
                [one] => olo_kit::tr!("Saved “{}” in {}.", one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), dir.display()),
                many => olo_kit::tr!("Saved {} attachments in {}.", many.len(), dir.display()),
            }));
        });
    }));
    let said = olo_kit::tr!("{} · {}", olo_kit::words::count(files.len() as u64, "1 attachment", "{n} attachments"), words::size_total(&sizes));
    let head = div().w_full().flex().flex_row().items_center().gap(px(m::SPACING)).child(div().flex_1().min_w_0().child(StringView::new(said).dim(true).cut(true))).child(save);
    let tile_w = 180.0f32.min(width);
    // (Each tile's icon 4 points in, the room its hover's ground has: the
    // row out by as much, the first icon on the words' edge: Neon's look.)
    let mut tiles = div().w_full().ml(px(-TILE_PAD)).flex().flex_row().flex_wrap().gap(px(m::TIGHT));
    for (i, a) in files.iter().enumerate() {
        let (raw, part, name) = (read.raw.clone(), a.part.clone(), a.name.clone());
        let icon = if a.kind.starts_with("image/") {
            "image"
        } else if a.kind == "application/pdf" {
            "pdf"
        } else if a.kind.starts_with("text/") {
            "text"
        } else {
            "document"
        };
        let (shown, size) = (a.name.clone(), words::size(a.size));
        let tile = olo_kit::control_canvas(move |g, b, state| {
            let p = theme::palette();
            if state.hovered || state.pressed {
                style::fill_rect(g, b, style::shade(&p, p.document_background, if state.pressed { 1.2 } else { 1.08 }));
            }
            // (The drawing's own edge on the tile's: its box out by the
            // margin the drawing has inside it.)
            let s = g.scale_factor();
            let ink = ink_left(icon, (32.0 * s).round() as u32) as f32 / s;
            let ic = olo_kit::Bounds { origin: olo_kit::point(b.left() + px(TILE_PAD - ink), b.center().y - px(16.0)), size: olo_kit::size(px(32.0), px(32.0)) };
            olo_kit::icons::paint(g, ic, icon);
            let x = ic.right() + px(m::TIGHT);
            let room = b.right() - px(4.0) - x;
            style::label_fit(g, x, b.center().y - px(8.0), style::Align::Left, shown.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), style::c(p.document_text), room);
            style::label_fit(g, x, b.center().y + px(9.0), style::Align::Left, size.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), style::secondary_text(&p), room);
            g.agent(agent::Node { role: "Button", name: Some(shown.clone().into()), value: Some(size.clone().into()), bounds: b, enabled: true, clickable: true, ..Default::default() });
        });
        tiles = tiles.child(div().id(olo_kit::SharedString::from(format!("attachment-{key}-{i}"))).w(px(tile_w)).h(px(44.0)).child(tile.size_full()).on_click(move |_: &ClickEvent, _| {
            let (raw, part, name) = (raw.clone(), part.clone(), name.clone());
            std::thread::spawn(move || {
                if let Some(path) = save_to(&look_dir(), &raw, &part, &name, true) {
                    let _ = olo_xdg::spawn_detached(&format!("olo-viewer --look '{}'", path.to_string_lossy().replace('\'', "'\\''")));
                }
            });
        }));
    }
    div().w_full().flex().flex_col().gap(px(m::TIGHT)).mt(px(m::SPACING)).pt(px(m::SPACING)).child(crate::view::hairline_over()).child(head).child(tiles).into_element()
}
/// Part `part` of `raw` written to `dir` as `name` (another name if one
/// is there): where it went.
fn save_to(dir: &std::path::Path, raw: &[u8], part: &[u16], name: &str, private: bool) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    let (_, bytes) = mime::part(raw, part)?;
    if private {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).ok()?;
        // (One made before, with the usual permissions: made private too.)
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).ok()?;
    } else {
        std::fs::create_dir_all(dir).ok()?;
    }
    let clean: String = name.chars().map(|c| if matches!(c, '/' | '\\' | '\0') { '_' } else { c }).collect();
    let clean = if clean.trim().is_empty() || clean.starts_with('.') { format!("Attachment{clean}") } else { clean };
    let (stem, ext) = match clean.rsplit_once('.') {
        Some((s, e)) => (s.to_owned(), format!(".{e}")),
        None => (clean.clone(), String::new()),
    };
    // (Each name taken whole or not at all (made new, never opened
    // as it was: two saves of one name each get their own, neither
    // written over, nor a link followed); a name taken, the next tried,
    // unless the file there is this one already, read only as far as
    // its size says it could be.)
    let mut path = dir.join(&clean);
    let mut n = 2;
    loop {
        match std::fs::OpenOptions::new().write(true).create_new(true).mode(if private { 0o600 } else { 0o666 }).open(&path) {
            Ok(mut f) => {
                use std::io::Write as _;
                if f.write_all(&bytes).is_err() {
                    let _ = std::fs::remove_file(&path);
                    return None;
                }
                return Some(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let same = std::fs::symlink_metadata(&path).is_ok_and(|md| md.is_file() && md.len() == bytes.len() as u64) && std::fs::read(&path).ok().as_deref() == Some(&bytes[..]);
                if same {
                    return Some(path);
                }
                path = dir.join(format!("{stem} {n}{ext}"));
                n += 1;
                if n > 10_000 {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A letter let go of (saved again since it was read) while a read
    /// of it is still out: asked for again, the old read's answer not
    /// waited on (it's let go of when it comes: `Msg::Whole`'s revision).
    #[test]
    fn a_letter_let_go_of_is_asked_again() {
        let mut r = Reading::default();
        r.asked.insert("k".into());
        r.read_at.insert("k".into(), 10);
        r.forget("k");
        assert!(!r.asked.contains("k") && !r.read_at.contains_key("k") && r.fresh.contains("k"));
    }

    #[test]
    fn attachments_saved_by_name() {
        let dir = std::path::PathBuf::from(format!("/var/tmp/olo-mail-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let raw = olo_mail::compose::message(&olo_mail::compose::Outgoing {
            attachments: vec![olo_mail::compose::Attached { name: "a/b.txt".into(), kind: "text/plain".into(), bytes: b"one".to_vec() }],
            ..Default::default()
        });
        let m = mime::read(&raw);
        let p = save_to(&dir, &raw, &m.attachments[0].part, &m.attachments[0].name, false).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"one");
        assert_eq!(p.file_name().unwrap(), "a_b.txt");
        // The same again: the same file.
        assert_eq!(save_to(&dir, &raw, &m.attachments[0].part, &m.attachments[0].name, false).unwrap(), p);
        // (A preview's: this person's only, its folder too.)
        let look = dir.join("look");
        let q = save_to(&look, &raw, &m.attachments[0].part, &m.attachments[0].name, true).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(&q).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&look).unwrap().permissions().mode() & 0o777, 0o700);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reader_falls_back_to_whole_mail_when_summary_is_blank() {
        let kept = olo_mail::store::Kept {
            account: olo_mail::Account { provider: olo_mail::Provider::Gmail, address: "ada@example.org".into() },
            folders: vec![(
                olo_mail::Folder { name: "INBOX".into(), role: olo_mail::Role::Inbox, ..olo_mail::Folder::default() },
                vec![olo_mail::Summary { uid: 1, id: "news-1@bookstore.example".into(), date: 1_700_000_000, ..olo_mail::Summary::default() }],
            )],
        };
        let book = Book::new(vec![kept], &[], 1_700_000_100);
        let raw = concat!(
            "From: Bookstore <news@bookstore.example>\r\n",
            "To: Ada <ada@example.org>\r\n",
            "Cc: Bob <bob@example.org>\r\n",
            "Subject: =?utf-8?Q?December=20Bookstore=20News?=\r\n",
            "Message-ID: <news-1@bookstore.example>\r\n",
            "\r\n",
            "New arrivals this week.\r\n",
        )
        .as_bytes()
        .to_vec();
        let read = Arc::new(Read::of(raw));
        let mut bodies = HashMap::new();
        let empty: &[Person] = &[];
        assert_eq!(thread_subject(&book.threads[0], &book, &bodies), "");
        assert_eq!(letter_from(&book.letters[0], None), &Person::default());
        assert_eq!(letter_recipients(&book.letters[0], None), (empty, empty));

        bodies.insert(book.letters[0].key.clone(), read.clone());
        assert_eq!(thread_subject(&book.threads[0], &book, &bodies), "December Bookstore News");
        assert_eq!(letter_from(&book.letters[0], Some(read.as_ref())), &Person::new("Bookstore", "news@bookstore.example"));
        let (to, cc) = letter_recipients(&book.letters[0], Some(read.as_ref()));
        assert_eq!(to, [Person::new("Ada", "ada@example.org")].as_slice());
        assert_eq!(cc, [Person::new("Bob", "bob@example.org")].as_slice());

        let populated = olo_mail::store::Kept {
            account: olo_mail::Account { provider: olo_mail::Provider::Gmail, address: "ada@example.org".into() },
            folders: vec![(
                olo_mail::Folder { name: "INBOX".into(), role: olo_mail::Role::Inbox, ..olo_mail::Folder::default() },
                vec![olo_mail::Summary {
                    uid: 2,
                    id: "news-1@bookstore.example".into(),
                    from: Person::new("Cached Sender", "cached@example.org"),
                    to: vec![Person::new("Cy", "cy@example.org")],
                    cc: vec![Person::new("Dee", "dee@example.org")],
                    subject: "Cached Subject".into(),
                    date: 1_700_000_000,
                    ..olo_mail::Summary::default()
                }],
            )],
        };
        let full_book = Book::new(vec![populated], &[], 1_700_000_100);
        let mut full_bodies = HashMap::new();
        full_bodies.insert(full_book.letters[0].key.clone(), read.clone());
        assert_eq!(thread_subject(&full_book.threads[0], &full_book, &full_bodies), "Cached Subject");
        assert_eq!(letter_from(&full_book.letters[0], Some(read.as_ref())), &Person::new("Cached Sender", "cached@example.org"));
        let (full_to, full_cc) = letter_recipients(&full_book.letters[0], Some(read.as_ref()));
        assert_eq!(full_to, [Person::new("Cy", "cy@example.org")].as_slice());
        assert_eq!(full_cc, [Person::new("Dee", "dee@example.org")].as_slice());
    }

    #[test]
    fn a_repaired_letter_stays_open_only_in_the_same_mailbox() {
        let book = |address: &str, name: &str, validity, uid, id: &str| {
            let account = olo_mail::Account { provider: olo_mail::Provider::Gmail, address: address.into() };
            let folder = olo_mail::Folder { name: name.into(), validity, role: olo_mail::Role::Inbox, ..Default::default() };
            let letter = olo_mail::Summary { uid, id: id.into(), ..Default::default() };
            Book::new(vec![olo_mail::store::Kept { account, folders: vec![(folder, vec![letter])] }], &[], 0)
        };
        let old = book("jo@example.org", "INBOX", 1, 7, "");
        let old_key = old.threads[0].key.clone();
        let mut reading = Reading::default();
        reading.open(&old, &old.threads[0]);
        for other in [
            book("zoe@example.org", "INBOX", 1, 7, "new@example.org"),
            book("jo@example.org", "Copies", 1, 7, "new@example.org"),
            book("jo@example.org", "INBOX", 2, 7, "new@example.org"),
            book("jo@example.org", "INBOX", 1, 8, "new@example.org"),
        ] {
            assert!(reading.follow(&old_key, &old, &other).is_none());
        }
        let next = book("jo@example.org", "INBOX", 1, 7, "new@example.org");
        assert_eq!(reading.follow(&old_key, &old, &next).as_deref(), Some(next.threads[0].key.as_str()));
        assert!(reading.expanded.contains(&next.letters[0].key));
    }
}
