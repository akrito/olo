//! The conversations of the place chosen, the newest first, a row each:
//! who wrote (in bold while any of it is unread, its blue dot before),
//! how many messages, and when (a snoozed one: when it comes back), on
//! its first line; the subject on the second, its marks after it (a star,
//! a paperclip); its first words on the third. Whose account it is isn't
//! said on the row (the reader says it): "example.com" on every row was
//! the most repeated word on the screen, and two Gmail accounts had the
//! same (Opus's look). Rows are made as they come into view, each drawn
//! again only when what it shows changes (`row_key`). A click chooses
//! one; twice, or Return, opens it in front where the window is too
//! narrow for both. Several are chosen together as in any list
//! (`Choice`): ⌘-click adds one or takes it away, ⇧-click every row from
//! the last chosen, ⇧ with the arrows grows a range (⌘⇧ adds one to
//! those chosen); ⌘ with the arrows moves the keyboard alone, and ⌘Space
//! or X checks that row or unchecks it. With several chosen, or the
//! keyboard moved alone, the list is checking (`Mail::checking`): each
//! row has a check box in its gutter, BeOS's sunken one, checked where
//! it's chosen, and the highlight is only where the keyboard is. A click
//! on a box checks it or unchecks it. ⌘ is the profile's command key:
//! Ctrl with Windows' keys, the left Alt with BeOS's.

use olo_kit::{
    Bounds, ClickEvent, Cx, Element, Font, FontWeight, InteractiveElement as _, IntoElement as _, MouseButton, MouseDownEvent, ParentElement as _, Pixels, SharedString, Styled as _, agent, canvas,
    div, metrics as m, point, px, style, theme,
    widgets::{Button, EmptyState, ScrollView, StringView},
};
use olo_kit::list::{ListState, Mods};
use olo_mail::book::{Gathered, Place};

use crate::{Action, Mail, Msg, words};

/// A row's height: three lines and room round them.
pub const ROW: f32 = 64.0;
/// Where the unread dot starts: on the column's inset, with the band's
/// name and the search field (it stood 10 points in, nearer the divider
/// than anything else: Neon's look); where the words start, after it;
/// and the rows' right inset, the band's and the field's.
const DOT_X: f32 = m::WINDOW_INSET;
pub const TEXT_X: f32 = DOT_X + 14.0;
const RIGHT: f32 = m::WINDOW_INSET;

/// Where each row starts, a whole number of device pixels tall each.
fn tops(n: usize, scale: f32) -> std::rc::Rc<[f32]> {
    let row = (ROW * scale).round().max(1.0) / scale;
    olo_kit::row_tops(std::iter::repeat_n(row, n))
}

/// The conversations chosen together, by key (the rows move as mail
/// comes and goes; a key stays): those chosen, where a ⇧ range starts
/// and where the keyboard is. Changed through the kit's `ListState`
/// over the rows shown (`Mail::choose`), so a click, an arrow and a
/// range behave here as in every list of Olo's. One chosen is the one
/// open (`Mail::selected`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Choice {
    pub keys: std::collections::BTreeSet<String>,
    pub anchor: Option<String>,
    pub cursor: Option<String>,
    /// The keyboard moved alone (⌘ with an arrow): its row may not be
    /// chosen.
    pub roving: bool,
}

impl Choice {
    /// `key` alone (or nothing).
    pub fn one(key: Option<String>) -> Choice {
        Choice { keys: key.iter().cloned().collect(), anchor: key.clone(), cursor: key, roving: false }
    }

    /// As the kit's list selection over `v`'s rows: those not shown left
    /// out; with nothing chosen, the one `open`.
    pub fn state(&self, v: &Mail, open: Option<&str>) -> ListState {
        let at: std::collections::HashMap<&str, usize> = v.rows.iter().enumerate().map(|(i, &t)| (v.book.threads[t].key.as_str(), i)).collect();
        let find = |k: Option<&str>| k.and_then(|k| at.get(k).copied());
        let mut selected: std::collections::BTreeSet<usize> = self.keys.iter().filter_map(|k| at.get(k.as_str()).copied()).collect();
        if selected.is_empty()
            && let Some(o) = find(open)
        {
            selected.insert(o);
        }
        let open = find(open);
        ListState {
            selected,
            anchor: find(self.anchor.as_deref()).or(open),
            cursor: find(self.cursor.as_deref()).or(open),
            roving: self.roving,
            multiple: true,
            sort: None,
        }
    }

    /// The kit's list selection `l` over `v`'s rows, by key.
    pub fn of(v: &Mail, l: &ListState) -> Choice {
        let key = |i: usize| v.rows.get(i).map(|&t| v.book.threads[t].key.clone());
        Choice { keys: l.selected.iter().filter_map(|&i| key(i)).collect(), anchor: l.anchor.and_then(key), cursor: l.cursor.and_then(key), roving: l.roving }
    }
}

/// A row's look, for it to be drawn again only when it changes. (Nothing
/// on it follows the place: what did, the account's name, is gone.)
pub fn row_key(v: &Mail, i: usize) -> u64 {
    let Some(&ti) = v.rows.get(i) else { return 0 };
    let t = &v.book.threads[ti];
    let newest = v.book.newest(t);
    let looks = (v.checking(), v.is_chosen(&t.key), v.is_highlighted(&t.key));
    style::key(((&t.key, t.unread, t.flagged, t.attachments, t.letters.len(), t.latest), (&newest.s.snippet, newest.s.flags.draft, looks, v.h24, t.snoozed, v.rows_version, &v.finding)))
}

/// What a search looks for, as a row marks it (in bold, why it was
/// found: Opus's look): its words wherever they are; who it's from or
/// to, among the people; its subject's words, in the subject.
pub struct Marks {
    pub people: Vec<String>,
    pub subject: Vec<String>,
    pub words: Vec<String>,
}

impl Marks {
    pub fn of(finding: &str) -> Marks {
        let q = olo_mail::book::Query::parse(finding);
        let low = |v: &[String]| v.iter().map(|w| w.to_lowercase()).filter(|w| !w.is_empty()).collect::<Vec<_>>();
        let words = low(&q.words);
        Marks { people: [low(&q.from), low(&q.to), words.clone()].concat(), subject: [low(&q.subject), words.clone()].concat(), words }
    }
}

/// Where `terms` are in `text` (any case), as byte ranges, in order and
/// apart. None where its lower case isn't as long as it (the places
/// wouldn't be its own).
pub fn marked_runs(text: &str, terms: &[String]) -> Vec<std::ops::Range<usize>> {
    let low = text.to_lowercase();
    if low.len() != text.len() || terms.is_empty() {
        return Vec::new();
    }
    let mut runs: Vec<std::ops::Range<usize>> = Vec::new();
    for t in terms {
        let mut from = 0;
        while let Some(at) = low[from..].find(t.as_str()) {
            let (s, e) = (from + at, from + at + t.len());
            if text.is_char_boundary(s) && text.is_char_boundary(e) {
                runs.push(s..e);
            }
            from = e.max(from + 1);
            while from < low.len() && !low.is_char_boundary(from) {
                from += 1;
            }
        }
    }
    runs.sort_by_key(|r| r.start);
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for r in runs {
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

/// `text` (cut to `room`) drawn from `x` on `base`, the runs of it a
/// search looked for in bold; its bounds. Cut as the bold is (wider), so
/// it fits however much of it is bold.
#[allow(clippy::too_many_arguments)]
fn label_marked(g: &mut olo_kit::Painter, x: Pixels, base: Pixels, text: String, font: &Font, room: Pixels, ink: olo_kit::Hsla, terms: &[String]) -> Bounds<Pixels> {
    let bold = style::ui_font(FontWeight::BOLD);
    let shown = fit_tidy(g, text.clone(), style::PLAIN_SIZE, if terms.is_empty() || marked_runs(&text, terms).is_empty() { font } else { &bold }, room);
    let runs = marked_runs(&shown, terms);
    if runs.is_empty() {
        return style::label_on_baseline(g, x, base, style::Align::Left, shown, style::PLAIN_SIZE, font.clone(), ink);
    }
    let (mut at, mut from) = (x, 0);
    let mut first: Option<Bounds<Pixels>> = None;
    let mut draw = |g: &mut olo_kit::Painter, piece: &str, f: &Font, at: &mut Pixels| {
        if piece.is_empty() {
            return;
        }
        let b = style::label_on_baseline(g, *at, base, style::Align::Left, SharedString::from(piece.to_owned()), style::PLAIN_SIZE, f.clone(), ink);
        *at = b.right();
        first = Some(match first {
            Some(f) => Bounds::from_corners(f.origin, point(b.right(), f.bottom().max(b.bottom()))),
            None => b,
        });
    };
    for r in runs {
        draw(g, &shown[from..r.start], font, &mut at);
        draw(g, &shown[r.clone()], &bold, &mut at);
        from = r.end;
    }
    draw(g, &shown[from..], font, &mut at);
    first.unwrap_or_default()
}

/// `text` cut to `room` as the kit cuts it, less the stops it came to
/// before its "…" ("Memoirs.…" read as four dots: Neon's look).
pub fn fit_tidy(g: &mut olo_kit::Painter, text: String, size: f32, font: &Font, room: Pixels) -> SharedString {
    let text: SharedString = text.into();
    let cut = style::fit(g, text.clone(), size, font, room);
    if cut == text {
        return cut;
    }
    tidy_cut(&cut).into()
}

/// A cut's "…" without a stop (or an ellipsis of the text's own, in
/// three stops) before it.
pub fn tidy_cut(cut: &str) -> String {
    match cut.strip_suffix('…') {
        Some(kept) if kept.ends_with(['.', '…']) => {
            let bare = kept.trim_end_matches(['.', '…']).trim_end();
            format!("{}…", if bare.is_empty() { kept } else { bare })
        }
        _ => cut.to_owned(),
    }
}

fn paint_row(v: &Mail, g: &mut olo_kit::Painter, r: Bounds<Pixels>, i: usize, focused: bool, marks: &Marks) {
    let Some(&ti) = v.rows.get(i) else { return };
    let p = theme::palette();
    let t = &v.book.threads[ti];
    let newest = v.book.newest(t);
    let selected = v.is_highlighted(&t.key);
    let ground = if selected { style::selection_ground(&p, p.document_background, focused) } else { p.document_background };
    let ink = |c: olo_theme::Rgba| style::c(if selected { style::selection_text(&p, c, focused) } else { c });
    // (Quiet words quiet on the row chosen too, as readable there: in
    // the selection's ink, the row read heavier rather than chosen, and
    // its clip went black: Opus's and Neon's looks.)
    let quiet = if selected {
        let own = style::selection_text(&p, p.document_text, focused);
        style::c(olo_theme::readable(olo_theme::mix(own, ground, if p.is_dark() { 0.37 } else { 0.42 }), ground, 4.5))
    } else {
        style::secondary_text(&p)
    };
    if selected {
        style::fill_rect(g, r, style::c(ground));
    }
    // (A line under each row, the rows' own, but none under the one
    // chosen nor over it.)
    let rule = crate::view::rule(&p);
    style::hline(g, r.left() + px(TEXT_X), r.right(), r.bottom() - style::hairline(g), rule);
    let (bold, plain) = (style::ui_font(FontWeight::BOLD), style::ui_font(FontWeight::NORMAL));
    let lh = 17.0;
    let top = r.top() + px((ROW - 3.0 * lh) / 2.0);
    let y = |n: f32| top + px(lh * n + lh / 2.0);
    // (Each line's words on one baseline, whatever their sizes: a count
    // or an account in the small size sat a pixel off the name beside
    // it, centred by its own capitals.)
    let base = |g: &olo_kit::Painter, n: f32| style::baseline_at(g, y(n), style::PLAIN_SIZE);
    let left = r.left() + px(TEXT_X);
    let right = r.right() - px(RIGHT);
    // First line: who, how many, when (snoozed: when it's back, a clock
    // before it).
    let now = crate::now();
    let when = match t.snoozed {
        Some(until) => words::back(until, now, v.h24),
        None => words::short(t.latest, now, v.h24),
    };
    let b0 = base(g, 0.0);
    let mut when_at = style::label_on_baseline(g, right, b0, style::Align::Right, when.clone(), style::PLAIN_SIZE, plain.clone(), quiet);
    if t.snoozed.is_some() {
        let c = point(when_at.left() - px(4.0 + 5.5), y(0.0));
        paint_clock(g, c, quiet);
        when_at.origin.x -= px(4.0 + 11.0);
    }
    let mut people: Vec<String> = v.book.people(t).iter().map(|p| p.shown().to_owned()).collect();
    // ("Me" where it starts the line, as the reader writes it.)
    if let Some(first) = people.first_mut().filter(|f| f.as_str() == "me") {
        *first = olo_kit::words::tr("Me").to_owned();
    }
    let who = if people.is_empty() { olo_kit::words::tr("(Nobody)").to_owned() } else { people.join(", ") };
    let count = (t.letters.len() > 1).then(|| t.letters.len().to_string());
    let count_w = count.as_ref().map_or(0.0, |c| f32::from(style::text_width(c.clone(), style::SMALL_SIZE, plain.clone())) + 8.0);
    let room = when_at.left() - px(m::SPACING + count_w) - left;
    let who_font = if t.unread > 0 { bold.clone() } else { plain.clone() };
    let at = label_marked(g, left, b0, who.clone(), &who_font, room, ink(p.document_text), if t.unread > 0 { &[] } else { &marks.people });
    if let Some(c) = &count {
        // (Small: on the row chosen in dark, a step nearer its text than
        // the quiet words, or it faded into the selection: Neon's look.)
        let count_ink = if selected && p.is_dark() { style::c(olo_theme::mix(style::selection_text(&p, p.document_text, focused), ground, 0.2)) } else { quiet };
        style::label_on_baseline(g, at.right() + px(6.0), b0, style::Align::Left, c.clone(), style::SMALL_SIZE, plain.clone(), count_ink);
    }
    if t.unread > 0 {
        let c = style::snap_centred(g, point(r.left() + px(DOT_X + 4.0), y(0.0)), 8.0, 8.0);
        // (Its blue on the row chosen too, as readable on its ground: the
        // selection's ink, black on the light selection, read as another
        // mark.)
        style::dot(g, c.center(), 8.0, style::c(olo_theme::readable(p.notice, ground, 3.0)));
    }
    let checked = v.checking().then(|| v.is_chosen(&t.key));
    if let Some(on) = checked {
        // (While checking, a box in the gutter by the subject, a check
        // box's gap from its words, as BeOS's beside its label. A frame
        // round the keyboard's row was a drop's mark in Olo's lists, and
        // its sender underlined read as a link.)
        olo_kit::widgets::buttons::check_box_look(g, check_well(g, r), &p, on);
    }
    // Second line: the subject, its marks after it (a star, a clip).
    let b1 = base(g, 1.0);
    let subject = if t.subject.is_empty() { olo_kit::words::tr("(No Subject)").to_owned() } else { t.subject.clone() };
    let marks_w = MARK * (u8::from(t.flagged) + u8::from(t.attachments)) as f32;
    let s = label_marked(g, left, b1, subject.clone(), &plain, right - left - px(marks_w + m::TIGHT), ink(p.document_text), &marks.subject);
    let mut mx = s.right() + px(m::TIGHT);
    if t.flagged {
        // (The star a state, not a mark: its orange on the row chosen too,
        // as readable there; quieted, the thread just starred looked
        // unstarred: Opus's and Neon's looks.)
        paint_star(g, point(mx + px(5.5), y(1.0)), style::c(olo_theme::readable(p.hues.orange, ground, 3.0)));
        mx += px(MARK);
    }
    if t.attachments {
        paint_clip(g, point(mx + px(4.0), y(1.0)), if selected { quiet } else { crate::view::slate(&p) });
    }
    // Third: its first words ("Draft:" before a draft's, in the failure's
    // red, as readable on the row: a draft looked like any message:
    // Opus's look).
    let b2 = base(g, 2.0);
    let mut x = left;
    if newest.s.flags.draft {
        let red = style::c(olo_theme::readable(p.failure, ground, 4.5));
        let d = style::label_on_baseline(g, left, b2, style::Align::Left, olo_kit::words::tr("Draft:").to_owned(), style::PLAIN_SIZE, plain.clone(), red);
        x = d.right() + style::text_width(" ", style::PLAIN_SIZE, plain.clone());
    }
    label_marked(g, x, b2, newest.s.snippet.clone(), &plain, right - x, quiet, &marks.words);
    let mut said = format!("{who}, {subject}, {when}");
    if t.unread > 0 {
        said.push_str(", unread");
    }
    if t.flagged {
        said.push_str(", starred");
    }
    if newest.s.flags.draft {
        said.push_str(", draft");
    }
    g.agent(agent::Node { role: "Row", name: Some(said.into()), value: Some(t.key.clone().into()), bounds: r, enabled: true, clickable: true, checked, selected: Some(selected), ..Default::default() });
}

/// Where row `r`'s check box goes: `MARK_GAP` before its words, its
/// middle on the subject's line, on the device grid.
fn check_well(g: &olo_kit::Painter, r: Bounds<Pixels>) -> Bounds<Pixels> {
    let middle = f32::from(r.top()) + ROW / 2.0;
    let top = style::snap_coord(g, px((middle - m::MARK_SIZE / 2.0).round()));
    let left = style::snap_coord(g, r.left() + px(CHECK_X));
    Bounds { origin: point(left, top), size: olo_kit::size(px(m::MARK_SIZE), px(m::MARK_SIZE)) }
}

/// Where a row's check box starts: `MARK_GAP` before its words.
const CHECK_X: f32 = TEXT_X - m::MARK_GAP - m::MARK_SIZE;

/// A clock face 11 points across about `c`, its hands at ten past twelve
/// (a snoozed conversation's time), every line on whole device pixels.
pub fn paint_clock(g: &mut olo_kit::Painter, c: olo_kit::Point<Pixels>, ink: olo_kit::Hsla) {
    let s = g.scale_factor();
    let k = style::snap_centred(g, c, 11.0, 11.0);
    style::ring(g, k.center(), 11.0, ink);
    let across = (11.0 * s).round();
    let line = s.round().max(1.0);
    let mid = ((across - line) / 2.0).floor();
    let (x0, y0) = (k.left() + px(mid / s), k.top() + px(mid / s));
    let w = px(line / s);
    let up = k.top() + px((3.0 * s).round() / s);
    let along = k.right() - px((3.5 * s).round() / s);
    style::fill_rect(g, Bounds::from_corners(point(x0, up), point(x0 + w, y0 + w)), ink);
    style::fill_rect(g, Bounds::from_corners(point(x0, y0), point(along.max(x0 + w), y0 + w)), ink);
}

/// A mark's room after the subject.
const MARK: f32 = 14.0;

/// A star, 11 points across, about `c` (a conversation starred).
pub fn paint_star(g: &mut olo_kit::Painter, c: olo_kit::Point<Pixels>, ink: olo_kit::Hsla) {
    let c = style::snap_centred(g, c, 11.0, 11.0).center();
    let mut path = olo_kit::PathBuilder::fill();
    for i in 0..10 {
        let r = if i % 2 == 0 { 5.5 } else { 2.3 };
        let a = std::f32::consts::PI * (i as f32 / 5.0) - std::f32::consts::FRAC_PI_2;
        let at = point(c.x + px(r * a.cos()), c.y + px(r * a.sin() + 0.4));
        if i == 0 {
            path.move_to(at);
        } else {
            path.line_to(at);
        }
    }
    path.close();
    if let Ok(path) = path.build() {
        g.paint_path(path, ink);
    }
}

/// A paperclip, 6 points across and 11 down, about `c` (attachments).
pub fn paint_clip(g: &mut olo_kit::Painter, c: olo_kit::Point<Pixels>, ink: olo_kit::Hsla) {
    let c = style::snap_centred(g, c, 6.0, 11.0).center();
    let w = (1.25 * g.scale_factor()).round().max(1.0) / g.scale_factor();
    let mut path = olo_kit::PathBuilder::stroke(px(w));
    let at = |x: f32, y: f32| point(c.x + px(x), c.y + px(y));
    // (Its inner loop, up from its foot; then round its top and down the
    // outer side, and round the outer foot.)
    path.move_to(at(0.8, -2.2));
    path.line_to(at(0.8, 2.6));
    path.arc_to(point(px(1.1), px(1.1)), px(0.0), false, true, at(-1.4, 2.6));
    path.line_to(at(-1.4, -3.4));
    path.arc_to(point(px(1.9), px(1.9)), px(0.0), false, true, at(2.4, -3.4));
    path.line_to(at(2.4, 3.0));
    path.arc_to(point(px(2.7), px(2.7)), px(0.0), false, true, at(-3.0, 3.0));
    path.line_to(at(-3.0, -1.6));
    if let Ok(path) = path.build() {
        g.paint_path(path, ink);
    }
}

/// The row at a point in the window.
fn row_at(v: &Mail, at: olo_kit::Point<Pixels>) -> Option<usize> {
    let b = v.list_scroll.bounds();
    if !b.contains(&at) {
        return None;
    }
    let y = f32::from(at.y - (b.top() + v.list_scroll.offset().y));
    let row = (ROW * v.tops_scale.max(1.0)).round() / v.tops_scale.max(1.0);
    let i = (y / row).floor();
    (i >= 0.0 && (i as usize) < v.rows.len()).then_some(i as usize)
}

/// Row `row` brought into view.
pub fn reveal(v: &mut Mail, row: usize) {
    let top = row as f32 * ROW;
    v.list_scroll.reveal_span(px(top), px(top + ROW));
}

/// What the place says when it has nothing.
fn empty(v: &Mail) -> (&'static str, &'static str) {
    if !v.finding.is_empty() {
        return ("Nothing found", "Only each mailbox's newest mail is kept here: search on the server for the rest, or everywhere kept with “in:anywhere”.");
    }
    match &v.settings.place {
        Place::All { of: Gathered::Inboxes } => ("All caught up", "Nothing's in any inbox. New mail shows here as it comes."),
        Place::All { of: Gathered::Unread } => ("Nothing unread", "Every conversation has been read."),
        Place::All { of: Gathered::Starred } => ("Nothing starred", "Star a conversation (S) to keep it here."),
        Place::All { of: Gathered::Snoozed } => ("Nothing snoozed", "Snooze a conversation (H) and it waits here until its time."),
        Place::All { of: Gathered::Sent } => ("Nothing sent", "What you send shows here."),
        Place::All { of: Gathered::Drafts } => ("No drafts", "Messages you're writing are kept here."),
        Place::All { of: Gathered::Archive } => ("Nothing archived", "Archive a conversation (E) and it's kept here."),
        Place::All { of: Gathered::Trash } => ("The trash is empty", "What you delete waits here before it goes for good."),
        Place::Folder { .. } => ("Nothing here", "This mailbox has no mail."),
    }
}

pub fn view(v: &mut Mail, cx: &mut Cx<Mail>) -> Element {
    let n = v.rows.len();
    if v.tops_scale != cx.scale_factor() || v.tops.len() != n + 1 {
        v.tops_scale = cx.scale_factor();
        v.tops = tops(n, v.tops_scale);
    }
    if n == 0 && !v.loading {
        let (text, detail) = empty(v);
        let e = EmptyState::new(text).icon("mail").detail(detail).compact(f32::from(cx.viewport_size().height) < 420.0);
        let empty = div().size_full().child(e.into_element());
        if !v.finding.is_empty() {
            // (The servers asked from under the empty list.)
            return div()
                .size_full()
                .flex()
                .flex_col()
                .child(div().flex_1().min_h_0().child(empty))
                .child(div().pl(px(TEXT_X)).pr(px(RIGHT)).pb(px(m::SPACING)).child(search_more(v, cx)))
                .into_element();
        }
        return empty.into_element();
    }
    // (The list has the keyboard wherever no field has it: the window's
    // keys are its. Its selection the full one then, as the sidebar's
    // is: it was the faintest on the screen: Opus's look.)
    let focused = v.focus.contains_focused(cx) || !(v.search.read(cx).is_focused(cx) || v.question.read(cx).is_focused());
    let marks = std::rc::Rc::new(Marks::of(&v.finding));
    let rows = olo_kit::sized_rows(v.tops.clone(), move |near| {
        near.map(|i| {
            let marks = marks.clone();
            olo_kit::view_canvas::<Mail>(move |v, g, r| paint_row(v, g, r, i, focused, &marks)).key_by::<Mail>(move |v| row_key(v, i) ^ u64::from(focused)).id(i).w_full()
        })
        .collect()
    })
    .row_key_by::<Mail>(move |v, i| row_key(v, i) ^ u64::from(focused))
    .absolute()
    .left(px(0.0))
    .right(px(0.0))
    .top(px(0.0));
    let grid = canvas(olo_kit::review::own_grid).absolute().inset_0();
    // (After what a search found here: the servers asked for more, in a
    // band of the list's own that it scrolls to.)
    let more = !v.finding.is_empty();
    let rows_h = v.tops.last().copied().unwrap_or(0.0);
    let mut inner = div().relative().w_full().h(px(rows_h + if more { SEARCH_MORE } else { 0.0 })).min_h_full().child(grid).child(rows);
    if more {
        inner = inner.child(div().absolute().left(px(TEXT_X)).right(px(RIGHT)).top(px(rows_h + m::SPACING)).child(search_more(v, cx)));
    }
    let inner = inner
        .on_mouse_down(MouseButton::Left, cx.listener(|v: &mut Mail, e: &MouseDownEvent, cx| press(v, e, cx)))
        .on_mouse_down(MouseButton::Right, cx.listener(|v: &mut Mail, e: &MouseDownEvent, cx| menu(v, e, cx)));
    let scroll = ScrollView::new(&v.list_scroll).border(false).auto_hide(true).background(theme::palette().document_background).child(inner);
    div().size_full().child(scroll).into_element()
}

/// The band under what a search found: a row of words (two lines of
/// them at the most) and a button, and room round it.
const SEARCH_MORE: f32 = 2.0 * m::SPACING + 2.0 * 17.0;

/// Under what a search found, a row: a word of where what's shown came
/// from, and the servers asked for more at its right (a button, the
/// window's size: it was a smaller one above its own words; the
/// attachments' row is so: Opus's look).
fn search_more(v: &Mail, cx: &mut Cx<Mail>) -> Element {
    // (By what the finds are kept by, its words and its place: by its
    // words alone it never said the server was asked: Neon's review.)
    let asked = v.found.as_ref().is_some_and(|(words, _)| *words == v.found_for());
    // (Words short enough to sit beside the button in the list as wide
    // as it starts, wrapped where they aren't: "Showing results on this
    // co…" was cut there.)
    let said = if v.searching_servers {
        "Searching the server…"
    } else if asked {
        "Found on this computer and the server"
    } else {
        "Found on this computer"
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(m::SPACING))
        .child(div().flex_1().min_w_0().child(StringView::new(said).dim(true).wrap(true)))
        .child(Button::new("Search on Server").id("search-servers").enabled(!v.searching_servers).on_click(cx.listener(|v: &mut Mail, _: &ClickEvent, cx| v.search_servers(cx))))
        .into_element()
}

fn press(v: &mut Mail, e: &MouseDownEvent, cx: &mut Cx<Mail>) {
    v.focus.focus(cx);
    // (A click in the list: Select All is the list's again, not the
    // reader's words.)
    v.reading.selection = None;
    let Some(row) = row_at(v, e.position) else { return };
    let mods = Mods { command: e.modifiers.control || e.modifiers.platform, shift: e.modifiers.shift };
    // (A click on a row's check box, or beside it in the gutter, while
    // checking: that row checked or unchecked, the keyboard moved to it.)
    if v.checking() && !mods.shift && e.position.x < v.list_scroll.bounds().left() + px(TEXT_X) {
        v.choose(
            |l, _| {
                l.move_cursor(row);
                l.toggle_cursor();
            },
            cx,
        );
        return;
    }
    if mods.command || mods.shift {
        v.choose(|l, _| l.click(row, mods), cx);
        return;
    }
    let key = v.book.threads[v.rows[row]].key.clone();
    v.select(Some(key.clone()), cx);
    // (Once in a narrow window, twice anywhere: it's opened in front.)
    if v.list_pane.alone() || e.click_count >= 2 {
        cx.send(Msg::Open(key));
    }
    cx.invalidate();
}

/// A conversation's menu (a secondary click): what the Message menu
/// says of it.
fn menu(v: &mut Mail, e: &MouseDownEvent, cx: &mut Cx<Mail>) {
    let Some(row) = row_at(v, e.position) else { return };
    let t = v.book.threads[v.rows[row]].clone();
    // (On one of several chosen: for all of them, as in Tracker.)
    if v.checking() && v.choice.keys.contains(&t.key) {
        many_menu(v, e, cx);
        return;
    }
    // (Chosen to look at: not marked read by it, or "Mark as Read",
    // made while it was unread, marked it unread again: Astra's review.
    // Each item says its conversation and what it makes it, not "the
    // other way, whatever it is when chosen".)
    v.look(Some(t.key.clone()), cx);
    let in_trash = v.trash_shown() && v.book.in_role(&t, olo_mail::Role::Trash);
    let key = &t.key;
    let mut snooze = olo_kit::Menu::new("Snooze");
    for (name, at) in words::snooze_times(crate::now()) {
        snooze = snooze.item(name, format!("snooze:{at}"));
    }
    let menu = olo_kit::Menu::new("Conversation")
        .item("Reply", "reply")
        .item("Reply All", "reply-all")
        .item("Forward", "forward-message")
        .separator()
        .item(if t.unread > 0 { "Mark as Read" } else { "Mark as Unread" }, format!("read:{}:{key}", t.unread > 0))
        .item(if t.flagged { "Unstar" } else { "Star" }, format!("star:{}:{key}", !t.flagged))
        .submenu(snooze)
        .separator()
        .item("Archive", "archive")
        .enabled(v.book.in_role(&t, olo_mail::Role::Inbox))
        .item(if in_trash { "Delete for Good…" } else { "Move to Trash" }, "trash");
    let view = cx.view_ref();
    olo_kit::menu::context_menu(cx, menu, e.position, move |cmd, cx| {
        let cmd = cmd.to_owned();
        view.update(cx, move |v: &mut Mail, cx| {
            use olo_kit::View as _;
            v.command(&cmd, cx);
        });
    });
}

/// The menu of a secondary click on one of several conversations chosen:
/// what the Message menu does to them all, said as what any of them is.
fn many_menu(v: &mut Mail, e: &MouseDownEvent, cx: &mut Cx<Mail>) {
    let ts = v.chosen_threads();
    let unread = ts.iter().any(|t| t.unread > 0);
    let starred = ts.iter().all(|t| t.flagged);
    let in_inbox = ts.iter().any(|t| v.book.in_role(t, olo_mail::Role::Inbox));
    let in_trash = v.trash_shown() && ts.iter().any(|t| v.book.in_role(t, olo_mail::Role::Trash));
    let mut snooze = olo_kit::Menu::new("Snooze");
    for (name, at) in words::snooze_times(crate::now()) {
        snooze = snooze.item(name, format!("snooze:{at}"));
    }
    let menu = olo_kit::Menu::new("Conversations")
        .item(if unread { "Mark as Read" } else { "Mark as Unread" }, format!("read:{unread}"))
        .item(if starred { "Unstar" } else { "Star" }, format!("star:{}", !starred))
        .submenu(snooze)
        .separator()
        .item("Archive", "archive")
        .enabled(in_inbox)
        .item(if in_trash { "Delete for Good…" } else { "Move to Trash" }, "trash");
    let view = cx.view_ref();
    olo_kit::menu::context_menu(cx, menu, e.position, move |cmd, cx| {
        let cmd = cmd.to_owned();
        view.update(cx, move |v: &mut Mail, cx| {
            use olo_kit::View as _;
            v.command(&cmd, cx);
        });
    });
}

/// The keys that choose, with ⇧ or ⌘ (the profile's command key, which
/// reaches apps as Ctrl): ⇧ with an arrow, Home or End grows a range from
/// the last chosen, ⌘⇧ adds that range to those chosen; ⌘ with an arrow,
/// Home or End moves the keyboard alone, and ⌘Space chooses its row or
/// takes it away. Plain, they're `key`'s.
pub fn choose_key(v: &mut Mail, key: &str, shift: bool, command: bool, cx: &mut Cx<Mail>) -> bool {
    let n = v.rows.len();
    if command && !shift && key == "space" {
        use olo_kit::View as _;
        v.command("choose-cursor", cx);
        return true;
    }
    let to = |l: &ListState| match key {
        "down" => l.step(1, n),
        "up" => l.step(-1, n),
        "home" => n.checked_sub(1).map(|_| 0),
        "end" => n.checked_sub(1),
        _ => None,
    };
    if !matches!(key, "down" | "up" | "home" | "end") || n == 0 {
        return false;
    }
    match (shift, command) {
        (true, false) => v.choose(|l, _| if let Some(r) = to(l) { l.move_to(r, true) }, cx),
        (false, true) => v.choose(|l, _| if let Some(r) = to(l) { l.move_cursor(r) }, cx),
        // (Windows Explorer's: the range from the last chosen added to
        // those chosen, as ⌘⇧-click adds it.)
        (true, true) => v.choose(|l, _| if let Some(r) = to(l) { l.click(r, Mods { command: true, shift: true }) }, cx),
        _ => return false,
    }
    true
}

/// The keys of the list (and the reader), where nothing typed in has
/// the keyboard: Gmail's and Superhuman's triage.
pub fn key(v: &mut Mail, key: &str, cx: &mut Cx<Mail>) -> bool {
    use olo_kit::View as _;
    let chosen = v.chosen_threads().iter().map(|t| t.key.clone()).collect::<Vec<_>>();
    match key {
        "j" | "down" => v.step(1, cx),
        "k" | "up" => v.step(-1, cx),
        "home" => v.choose(|l, n| if n > 0 { l.move_to(0, false) }, cx),
        "end" => v.choose(|l, n| if let Some(last) = n.checked_sub(1) { l.move_to(last, false) }, cx),
        // (Gmail's: the row the keyboard is on chosen too, or not.)
        "x" => {
            v.command("choose-cursor", cx);
        }
        "enter" | "o" => {
            if let Some(k) = v.selected.clone() {
                cx.send(Msg::Open(k));
            } else {
                v.step(0, cx);
            }
        }
        "e" | "y" => drop(v.act(&chosen, Action::Archive, cx)),
        "s" => {
            v.command("toggle-star", cx);
        }
        "u" => {
            v.command("toggle-read", cx);
        }
        "h" => {
            // (Snoozed till tomorrow morning; Message ▸ Snooze and the
            // row's menu offer the other times.)
            if let Some(&(_, at)) = words::snooze_times(crate::now()).iter().find(|(n, _)| *n == "Tomorrow") {
                let _ = v.act(&chosen, Action::Snooze(at), cx);
            }
        }
        "r" => v.reply(crate::composer::How::Reply, cx),
        "a" => v.reply(crate::composer::How::ReplyAll, cx),
        "f" => v.reply(crate::composer::How::Forward, cx),
        "c" => v.compose("", cx),
        "#" | "delete" | "backspace" => {
            v.command("trash", cx);
        }
        "/" => v.search.update(cx, |f, cx| f.focus(cx)),
        "escape" => {
            if v.checking() {
                v.command("select-none", cx);
            } else if v.list_pane.alone() && !v.list_pane.showing() {
                v.list_pane.show_pane();
                cx.invalidate();
            } else if !v.finding.is_empty() {
                v.search.update(cx, |f, cx| f.set_text("", cx));
                v.find(String::new(), cx);
            } else {
                return false;
            }
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a search looked for, marked where it is in a row's words: any
    /// case, every place, overlapping places as one; who it's from in the
    /// people's line only.
    #[test]
    fn found_words_are_marked() {
        let m = Marks::of("from:charles review");
        assert_eq!(
            (m.people.as_slice(), m.subject.as_slice(), m.words.as_slice()),
            (["charles".to_owned(), "review".to_owned()].as_slice(), ["review".to_owned()].as_slice(), ["review".to_owned()].as_slice())
        );
        assert_eq!(marked_runs("Charles Babbage, me", &m.people), vec![0..7]);
        assert_eq!(marked_runs("Design review on Thursday; Review", &m.subject), [7..13, 27..33]);
        assert_eq!(marked_runs("abcabc", &["abc".to_owned(), "bca".to_owned()]), vec![0..6]);
        assert!(marked_runs("İstanbul", &["stan".to_owned()]).is_empty(), "a lower case of another length: not marked");
        assert!(marked_runs("Nothing", &[]).is_empty());
    }
}
