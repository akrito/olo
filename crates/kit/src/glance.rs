//! A glance drawn: what an app gives Deskbar to show of it
//! (`olo_protocol::glance`), the same wherever it's shown (Deskbar's row,
//! a cell beside other widgets, the tray, a preview).
//!
//! - [`height`]: how tall it is at a size, from what it has.
//! - [`paint`]: at a size in a row: small, its headline on one line;
//!   medium or large, the headline (an icon, the value big, the title
//!   after it, the detail under), a note, then its body: slots across
//!   (each a label over an icon over a value, and its level as a small
//!   column in the body's hue), or spans down (each a label, an icon, and
//!   its low to its high as a bar on one scale, coloured cold to warm).
//! - [`paint_cell`]: narrow, beside others: its icon and value, its
//!   title under. [`paint_tray`]: an icon's square.
//!
//! Everything said is recorded for agents as it's drawn (a label each
//! line, a list item each slot and span), so they read it as it shows.
//! Positions are on whole device pixels at every scale (icons through
//! `style::snap_centred`, at their device size: never resampled).

use olo_interface::{Bounds, ContentMask, Corners, CursorStyle, Font, FontWeight, Hsla, Painter, Pixels, Point, SharedString, fill, linear_color_stop, linear_gradient, point, px};
use olo_protocol::{
    deskbar::Size,
    glance::{Body, Glance, Slot, Span},
};
use olo_theme::{Hue, Palette};

use crate::{
    agent, icons,
    style::{self, Align},
    theme,
};

/// Above the headline, and under the last part.
const PAD: f32 = 4.0;
/// The headline's row, medium and large.
const HEAD: f32 = 40.0;
const HEAD_LARGE: f32 = 50.0;
/// The note's line.
const NOTE: f32 = 16.0;
/// Slots: their label, icon and value (with no icon among them, the label
/// over the value: Kache's hours); and their levels' columns under.
const SLOTS: f32 = 46.0;
const SLOTS_PLAIN: f32 = 30.0;
const LEVELS: f32 = 12.0;

/// How tall slots are: their row, and their levels' if any has one.
fn slots_height(slots: &[Slot]) -> f32 {
    let row = if slots.iter().any(|s| s.icon.is_some()) { SLOTS } else { SLOTS_PLAIN };
    row + if slots.iter().any(|s| s.level.is_some()) { LEVELS } else { 0.0 }
}
/// A span's row.
const SPAN: f32 = 18.0;
/// A small glance's one line.
const LINE: f32 = 24.0;

/// A plain headline's lines (`Glance::plain`): the value and title,
/// and the detail under them where there is one.
const HEAD_PLAIN: f32 = 20.0;
const HEAD_PLAIN_DETAIL: f32 = 15.0;

fn head(size: Size) -> f32 {
    if size == Size::Large { HEAD_LARGE } else { HEAD }
}

/// How tall `gl`'s headline is at `size`.
fn head_of(gl: &Glance, size: Size) -> f32 {
    match (gl.plain, gl.detail.is_empty()) {
        (true, true) => HEAD_PLAIN,
        (true, false) => HEAD_PLAIN + HEAD_PLAIN_DETAIL,
        (false, _) => head(size),
    }
}

/// How tall `glance` is drawn at `size` (one not come yet: its headline's).
pub fn height(glance: Option<&Glance>, size: Size) -> f32 {
    height_for(glance, size, Inbox::default())
}

/// [`height`], knowing an inbox's live state (a post-clear receipt keeps
/// the card's height even while no cards remain).
pub fn height_for(glance: Option<&Glance>, size: Size, inbox: Inbox) -> f32 {
    if let Some(Body::Inbox { preview, cards, .. }) = glance.and_then(|gl| gl.body.as_ref()) {
        return inbox_height_for(!cards.is_empty() || inbox.receipt.is_some(), *preview, size);
    }
    if size == Size::Small {
        return LINE;
    }
    let Some(gl) = glance else { return PAD + head(size) + PAD };
    let mut h = PAD + head_of(gl, size);
    if gl.note.is_some() {
        h += NOTE;
    }
    match &gl.body {
        Some(Body::Slots { slots, .. }) => h += slots_height(slots),
        Some(Body::Spans { spans, .. }) => h += 2.0 + spans.len() as f32 * SPAN,
        Some(Body::Lines { lines }) => h += 2.0 + lines.len() as f32 * SPAN,
        Some(Body::Inbox { .. }) | None => {}
    }
    h + PAD
}

/// The colours it's drawn in: words, and quieter words still read
/// (`style::secondary_text`, 4.5:1 on the panel).
fn inks(p: &Palette) -> (Hsla, Hsla) {
    (style::c(p.panel_text), style::secondary_text(p))
}

fn said(g: &mut Painter, text: &str, bounds: Bounds<Pixels>) {
    if !text.is_empty() {
        agent::record(g, agent::Node { role: "Label", name: Some(SharedString::from(text.to_owned())), bounds, enabled: true, ..Default::default() });
    }
}

/// Paint `glance` at `size` in row `r`, its words `inset` from each side.
pub fn paint(g: &mut Painter, r: Bounds<Pixels>, glance: &Glance, size: Size, inset: f32, inbox: Inbox) {
    let p = theme::palette();
    let (left, right) = (f32::from(r.left()) + inset, f32::from(r.right()) - inset);
    g.with_content_mask(Some(ContentMask { bounds: r }), |g| {
        if let Some(Body::Inbox { cards, preview, .. }) = &glance.body {
            paint_inbox(g, r, cards, *preview, size, inset, inbox, &p);
            return;
        }
        if size == Size::Small {
            paint_line(g, left, right, f32::from(r.center().y), glance, &p);
            return;
        }
        let mut y = f32::from(r.top()) + PAD;
        if glance.plain {
            paint_plain_head(g, left, right, y, glance, &p);
        } else {
            paint_head(g, left, right, y, glance, size, &p);
        }
        y += head_of(glance, size);
        if let Some(note) = &glance.note {
            let (ink, _) = inks(&p);
            let b = style::label_fit(g, px(left), px(y + NOTE / 2.0), Align::Left, note.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), ink, px(right - left));
            said(g, note, b);
            y += NOTE;
        }
        match &glance.body {
            Some(Body::Slots { slots, hue }) => paint_slots(g, left, right, y, slots, *hue, size, &p),
            Some(Body::Spans { spans, min, max }) => paint_spans(g, left, right, y + 2.0, spans, *min, *max, &p),
            Some(Body::Lines { lines }) => paint_lines(g, left, right, y + 2.0, lines, &p),
            Some(Body::Inbox { .. }) | None => {}
        }
    });
}

/// An inbox (`Body::Inbox`: Notifications' widget, Ben, 2026-11-17: "a
/// stack of cards that you can flip through, with two actions for each
/// one: Dismiss and Snooze ... to rapidly work through them to empty it
/// out"): the card on top is the one to deal with, the edges of two more
/// show under it while there are more; on it, whose it is (its app's
/// icon and name) and which of how many, a mark of its kind (the waiting
/// light's amber ring: something waiting in an app; a blue dot: a
/// notification), its title
/// and, if asked for, its text; under them, Previous and Next at the
/// left, Snooze and Dismiss at the right, small marks that light under
/// the pointer; and left of Snooze, apart as its own group, Clear All
/// where more than one unpinned notification is in the stack (Ben,
/// 2026-11-27: "add another icon button for clearing all notifications
/// not just the one on top"). Small, it is one line: the dot, the title,
/// Snooze and Dismiss. Empty, it says so in a line.
///
/// Around the stack.
const INBOX_PAD: f32 = 4.0;
/// Inside a card, at its sides and top: one margin for every row, the
/// foot's outer marks on it too (`INBOX_FOOT_OUT`). (The words stood 6.5
/// points in and the foot's marks 10: the looks of 2026-11-29.)
const INBOX_IN: f32 = 8.0;
/// A foot button's plate from the card's side: its mark (centred in it)
/// then stands on the card's inner margin.
const INBOX_FOOT_OUT: f32 = 1.5;
/// How far Previous's and Next's marks stand toward the card's left from
/// their places' centres (their plates where they are): "<" is narrow,
/// and centred, its ink began a point and a half further in than
/// Dismiss's "×" ends from the right, the row reading shifted right
/// (Opus's look, 2026-11-29). [`inbox_mark_place`].
const INBOX_NAV_INK: f32 = 1.5;
/// Its lines: whose, the title, each line of text, the buttons.
const INBOX_HEAD: f32 = 16.0;
const INBOX_TITLE: f32 = 19.0;
const INBOX_TEXT: f32 = 15.0;
/// (A point over its buttons' 20 and their 3 below: at 1.25× a card's
/// text came 5.4 points from them, under the least things keep apart.)
const INBOX_BAR: f32 = 25.0;
/// A button on it.
const INBOX_BUTTON: (f32, f32) = (22.0, 20.0);
/// Clear All stands on the card's centre line, its own group (browse |
/// clear the stack | this card), at least this far from Next's and
/// Snooze's plates, or isn't there. (It stood 12 points left of Snooze,
/// right of the middle and nearer the right pair: the looks of
/// 2026-11-29.)
const INBOX_ALL_APART: f32 = 12.0;
/// The cards under the top one: how many show, how much of each, and how
/// much narrower each is at either side.
const INBOX_UNDER: usize = 2;
const INBOX_PEEK: f32 = 3.0;
const INBOX_NARROWER: f32 = 4.0;
/// Small: its one card's height.
const INBOX_SMALL: f32 = 26.0;
/// The app's icon on a card, and the dot of its kind.
const INBOX_ICON: f32 = 16.0;
const INBOX_DOT: f32 = 3.5;
/// A card's picture (a screenshot's, [`inbox_picture_laid`]): this much
/// clear above and below it in the rows it stands beside; no wider than
/// this share of the card; this far from the words beside it; how tall on
/// a small card's one line; its frame's corners.
const INBOX_PICTURE_CLEAR: f32 = 2.0;
const INBOX_PICTURE_SHARE: f32 = 0.28;
const INBOX_PICTURE_GAP: f32 = 6.0;
const INBOX_PICTURE_SMALL: f32 = 18.0;
const INBOX_PICTURE_ROUND: f32 = 2.0;

/// What a post-clear receipt card on top of an inbox stack shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxReceipt {
    /// `count` notifications were cleared; `undoing` is true after Undo was
    /// clicked while waiting for the provider's authoritative list to return.
    Cleared { count: usize, undoing: bool },
    /// Clear All cleared nothing (service failure, timeout, or every target
    /// was already gone/pinned); cards were restored.
    NothingCleared,
    /// Undo could not restore the batch (service restarted, failed, or its
    /// entries were already put back or deleted).
    NothingToUndo,
}

/// How an inbox is shown: which card is on top, what the pointer is on,
/// which button is held down, and any post-clear receipt on top of the
/// stack.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Inbox {
    pub selected: usize,
    /// The pointer is on the widget.
    pub over: bool,
    pub hot: Option<InboxPart>,
    /// The button held down while the primary mouse button is pressed.
    pub pressed: Option<InboxPart>,
    /// Post-clear receipt on top of the stack (shown for 8 s with Undo, or
    /// briefly on failure/no-op).
    pub receipt: Option<InboxReceipt>,
}

/// A button on an inbox's card (or its post-clear receipt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InboxPart {
    Previous,
    Next,
    /// Every unpinned notification in the stack cleared, not only the one on top.
    ClearAll,
    Snooze,
    Dismiss,
    /// Undo on the post-clear receipt card.
    Undo,
}

impl InboxPart {
    pub fn name(self) -> &'static str {
        match self {
            InboxPart::Previous => "Previous",
            InboxPart::Next => "Next",
            InboxPart::ClearAll => "Clear All",
            InboxPart::Snooze => "Snooze",
            InboxPart::Dismiss => "Dismiss",
            InboxPart::Undo => "Undo",
        }
    }

    pub fn named(name: &str) -> Option<InboxPart> {
        [InboxPart::Previous, InboxPart::Next, InboxPart::ClearAll, InboxPart::Snooze, InboxPart::Dismiss, InboxPart::Undo].into_iter().find(|p| p.name() == name)
    }
}

/// Whether an inbox of `cards` offers Clear All: every notification card
/// carries pin-aware metadata (`instance != 0`: an older service or glance
/// helper omits `pinned` and `instance`, so Clear All is withheld during a
/// mixed-version upgrade), and more than one card is an unpinned notification
/// (what waits in an app isn't one and can't be cleared, a pinned one stays
/// put, and one alone has its ×).
pub fn inbox_clears_all(cards: &[olo_protocol::notifications::InboxCard]) -> bool {
    if cards.iter().any(|c| !c.attention && c.instance == 0) {
        return false;
    }
    cards.iter().filter(|c| !c.attention && !c.pinned).nth(1).is_some()
}

/// The Clear All action's words (button tooltip and context menu):
/// "Clear All {n} Notifications" (or "Clear Both Notifications" for two)
/// when nothing will remain in the stack, and "Clear {n} Notifications"
/// when pinned notifications or waiting cards will stay behind.
pub fn inbox_clear_all_label(count: usize, some_stay: bool) -> String {
    if some_stay {
        crate::words::count(count as u64, "Clear 1 Notification", "Clear {n} Notifications")
    } else if count == 2 {
        crate::words::tr("Clear Both Notifications").to_owned()
    } else {
        crate::words::count(count as u64, "Clear 1 Notification", "Clear All {n} Notifications")
    }
}

/// Clear All's tip: what its menu item says (`inbox_clear_all_label`), as
/// a sentence ("Clear all 6 notifications"), as the Inbox's other tips
/// are ("Snooze for 15 minutes", "6 notifications cleared"); the menu's
/// item keeps its title case (Opus's looks of 2026-11-27 to 29).
pub fn inbox_clear_all_tip(count: usize, some_stay: bool) -> String {
    if some_stay {
        crate::words::count(count as u64, "Clear 1 notification", "Clear {n} notifications")
    } else if count == 2 {
        crate::words::tr("Clear both notifications").to_owned()
    } else {
        crate::words::count(count as u64, "Clear 1 notification", "Clear all {n} notifications")
    }
}

/// Where an Inbox foot button `part`'s mark is centred, given its place
/// `b`: Previous's and Next's [`INBOX_NAV_INK`] toward the card's left,
/// every other's in its place.
fn inbox_mark_place(part: InboxPart, b: Bounds<Pixels>) -> Bounds<Pixels> {
    match part {
        InboxPart::Previous | InboxPart::Next => Bounds { origin: point(b.origin.x - px(INBOX_NAV_INK), b.origin.y), size: b.size },
        _ => b,
    }
}

/// The anchor to give an Inbox foot button's tip, `w` points wide, for
/// the button `b` in row `r` (Deskbar's): the tip opens under it, as wide
/// as it, the platform's gap below it (`TipPlace::Below`, 4 points). So
/// it's centred on its button, kept 4 points inside the row, and its top
/// 2 points under the stack's peek. (Every tip had hung from its button's
/// right end, Clear All's over the desktop and every one against the
/// card: Opus's look, 2026-11-29.)
pub fn inbox_tip_anchor(r: Bounds<Pixels>, b: Bounds<Pixels>, w: f32, preview: bool, size: Size) -> Bounds<Pixels> {
    const EDGE: f32 = 4.0;
    const TIP_GAP: f32 = 4.0;
    const UNDER: f32 = 2.0;
    let peek = if size == Size::Small { 0.0 } else { INBOX_UNDER as f32 * INBOX_PEEK };
    let stack_bottom = f32::from(r.top()) + INBOX_PAD + inbox_card_height(preview, size) + peek;
    let left = (f32::from(b.center().x) - w / 2.0).max(f32::from(r.left()) + EDGE).min(f32::from(r.right()) - EDGE - w);
    let bottom = (stack_bottom + UNDER - TIP_GAP).max(f32::from(b.bottom()));
    Bounds::from_corners(point(px(left), b.top()), point(px(left + w), px(bottom)))
}

/// The post-clear receipt's header counter text saying what stayed behind
/// under the receipt: "1 pinned", "1 waiting", or "2 kept" when both kinds
/// (or mixed items) remain; `None` when the stack is empty.
pub fn inbox_kept_label(cards: &[olo_protocol::notifications::InboxCard]) -> Option<String> {
    if cards.is_empty() {
        return None;
    }
    let pinned = cards.iter().filter(|c| !c.attention && c.pinned).count();
    let waiting = cards.iter().filter(|c| c.attention).count();
    let n = cards.len() as u64;
    if pinned == cards.len() {
        Some(crate::words::count(n, "1 pinned", "{n} pinned"))
    } else if waiting == cards.len() {
        Some(crate::words::count(n, "1 waiting", "{n} waiting"))
    } else {
        Some(crate::words::count(n, "1 kept", "{n} kept"))
    }
}

/// Lines of a card's text at `size`, if it shows any.
fn inbox_lines(preview: bool, size: Size) -> usize {
    match (preview, size) {
        (false, _) | (_, Size::Small) => 0,
        (true, Size::Large) => 2,
        (true, Size::Medium) => 1,
    }
}

/// The top card's height.
fn inbox_card_height(preview: bool, size: Size) -> f32 {
    if size == Size::Small {
        return INBOX_SMALL;
    }
    INBOX_IN + INBOX_HEAD + INBOX_TITLE + inbox_lines(preview, size) as f32 * INBOX_TEXT + INBOX_BAR + 3.0
}

/// An inbox's height given only whether a card or post-clear receipt is
/// showing (`has_card_or_receipt`): zero-copy sizing for Deskbar's layout.
pub fn inbox_height_for(has_card_or_receipt: bool, preview: bool, size: Size) -> f32 {
    if !has_card_or_receipt {
        return LINE + PAD;
    }
    let under = if size == Size::Small { 0.0 } else { INBOX_UNDER as f32 * INBOX_PEEK };
    INBOX_PAD + inbox_card_height(preview, size) + under + INBOX_PAD + 2.0
}

/// Where an inbox's top card and its buttons are in row `r` (what's
/// painted, and what Deskbar's clicks land on); None with no card.
/// Every button keeps its own fixed slot from the card's right edge on
/// every kind of card: Dismiss at the right on notifications (left empty
/// on waiting cards, which can't be dismissed), Snooze/Later in its own
/// slot left of Dismiss on every card, and Clear All `INBOX_ALL_APART`
/// (12 pt) left of Snooze on Medium and Large cards whenever more than
/// one unpinned notification is in the stack ([`inbox_clears_all`]) and
/// there is room beside Previous and Next.
pub fn inbox_laid(r: Bounds<Pixels>, cards: usize, preview: bool, size: Size, inset: f32, waiting: bool, clear_all: bool) -> Option<(Bounds<Pixels>, Vec<(InboxPart, Bounds<Pixels>)>)> {
    if cards == 0 {
        return None;
    }
    // (The card's sides half way between the row's and its words': room
    // for its edge and shadow, its own words in line with the bar's.)
    let side = (inset / 2.0).max(4.0);
    let card = Bounds::new(point(r.left() + px(side), r.top() + px(INBOX_PAD)), olo_interface::size(r.size.width - px(side * 2.0), px(inbox_card_height(preview, size))));
    let (bw, bh) = INBOX_BUTTON;
    let button = |x: Pixels, cy: Pixels| Bounds::new(point(x, cy - px(bh / 2.0)), olo_interface::size(px(bw), px(bh)));
    let mut buttons = Vec::with_capacity(5);
    let cy = if size == Size::Small { card.center().y } else { card.bottom() - px(3.0 + INBOX_BAR / 2.0) };
    let out = INBOX_FOOT_OUT;
    if size != Size::Small && cards > 1 {
        buttons.push((InboxPart::Previous, button(card.left() + px(out), cy)));
        buttons.push((InboxPart::Next, button(card.left() + px(out + bw), cy)));
    }
    // Every button keeps its own distance from the card's right edge on
    // notification and waiting cards alike: Dismiss's slot stays empty on
    // waiting cards and Snooze/Later never shifts; Clear All on the card's
    // centre line, where it's clear of the pairs either side.
    let all_left = card.center().x - px(bw / 2.0);
    let clear = all_left >= card.left() + px(out + bw * 2.0 + INBOX_ALL_APART) && all_left + px(bw) <= card.right() - px(out + bw * 2.0 + INBOX_ALL_APART);
    if clear_all && size != Size::Small && clear {
        buttons.push((InboxPart::ClearAll, button(all_left, cy)));
    }
    buttons.push((InboxPart::Snooze, button(card.right() - px(out + bw * 2.0), cy)));
    if !waiting {
        buttons.push((InboxPart::Dismiss, button(card.right() - px(out + bw), cy)));
    }
    Some((card, buttons))
}

/// Where the top card's picture goes in row `r`, for a card that has one
/// (a notification's large picture, a screenshot's: what's painted, and
/// what Deskbar's press on it takes hold of to drag its file out): at
/// the right of the card beside its title and text, its words giving
/// way to it (on a small card, before its buttons); None with no card.
/// As tall as those rows, and as wide for its height as the picture is
/// where that is between 3:4 and 3:2 and it leaves the words their room
/// (else its middle shows, [`pictures::covering`](crate::pictures::covering)).
#[allow(clippy::too_many_arguments)]
pub fn inbox_picture_laid(
    r: Bounds<Pixels>,
    cards: usize,
    preview: bool,
    size: Size,
    inset: f32,
    waiting: bool,
    clear_all: bool,
    picture: &olo_protocol::notifications::CardPicture,
) -> Option<Bounds<Pixels>> {
    let (face, buttons) = inbox_laid(r, cards, preview, size, inset, waiting, clear_all)?;
    Some(inbox_picture_in(face, preview, size, buttons.iter().map(|(_, b)| b.left()).fold(face.right(), Pixels::min), picture))
}

/// [`inbox_picture_laid`], on the card `face` whose leftmost button in
/// its row (a small card's) begins at `buttons_left`.
fn inbox_picture_in(face: Bounds<Pixels>, preview: bool, size: Size, buttons_left: Pixels, picture: &olo_protocol::notifications::CardPicture) -> Bounds<Pixels> {
    let (top, h, right) = if size == Size::Small {
        (face.center().y - px(INBOX_PICTURE_SMALL / 2.0), INBOX_PICTURE_SMALL, buttons_left - px(crate::metrics::TIGHT))
    } else {
        let rows = INBOX_TITLE + inbox_lines(preview, size) as f32 * INBOX_TEXT;
        (face.top() + px(INBOX_IN + INBOX_HEAD + INBOX_PICTURE_CLEAR), rows - INBOX_PICTURE_CLEAR * 2.0, face.right() - px(INBOX_IN))
    };
    let shape = picture.size.filter(|(w, h)| *w > 0 && *h > 0).map_or(4.0 / 3.0, |(w, h)| w as f32 / h as f32).clamp(0.75, 1.5);
    let w = (h * shape).min(f32::from(face.size.width) * INBOX_PICTURE_SHARE).round();
    Bounds::new(point(right - px(w), top), olo_interface::size(px(w), px(h)))
}

/// A card's mark of its kind, centred on `centre`: a notification's dot
/// (`dot`, blue), draining as it fades (`fresh`); something waiting on
/// the person in an app (`waiting`), the kit's waiting light as it draws
/// it everywhere ([`Light::Waiting`](crate::widgets::light::Light), an
/// amber ring, hollow: a waiting card's dot had been error red, a failure
/// to the eye where nothing had failed, the looks of 2026-11-29), as wide
/// as the dot.
fn paint_inbox_mark(g: &mut Painter, centre: Point<Pixels>, waiting: bool, fresh: f32, dot: Hsla) {
    if waiting {
        crate::widgets::light::paint(g, centre, INBOX_DOT * 2.0, crate::widgets::light::Light::Waiting);
    } else {
        style::draining_dot(g, centre, INBOX_DOT, fresh, dot);
    }
}

/// The vacant Dismiss slot on a waiting card (where Dismiss stands on a
/// notification card, so a rapid second click after dismissing the last blue
/// card above a red one never opens the waiting item underneath). Returns
/// `None` when the stack is empty or the top card is not a waiting card.
pub fn inbox_vacant_dismiss(r: Bounds<Pixels>, cards: usize, preview: bool, size: Size, inset: f32, waiting: bool) -> Option<Bounds<Pixels>> {
    if cards == 0 || !waiting {
        return None;
    }
    let side = (inset / 2.0).max(4.0);
    let card = Bounds::new(point(r.left() + px(side), r.top() + px(INBOX_PAD)), olo_interface::size(r.size.width - px(side * 2.0), px(inbox_card_height(preview, size))));
    let (bw, bh) = INBOX_BUTTON;
    let cy = if size == Size::Small { card.center().y } else { card.bottom() - px(3.0 + INBOX_BAR / 2.0) };
    Some(Bounds::new(point(card.right() - px(INBOX_FOOT_OUT + bw), cy - px(bh / 2.0)), olo_interface::size(px(bw), px(bh))))
}

/// Where an inbox's post-clear receipt card and its Undo button sit in
/// row `r`: the card keeps the cleared card's exact height and bounds,
/// and Undo is sized to fit its translated label in every catalog (the
/// message giving way on Small). On Medium/Large cards Undo's visible
/// frame is inset by `INBOX_IN` (flush with the header counter's right
/// edge and equally inset from the card's bottom).
pub fn inbox_receipt_laid(r: Bounds<Pixels>, preview: bool, size: Size, inset: f32) -> (Bounds<Pixels>, Bounds<Pixels>) {
    inbox_receipt_laid_for(r, preview, size, inset, crate::words::tr("Undo"))
}

fn inbox_receipt_laid_for(r: Bounds<Pixels>, preview: bool, size: Size, inset: f32, label: &str) -> (Bounds<Pixels>, Bounds<Pixels>) {
    let side = (inset / 2.0).max(4.0);
    let card = Bounds::new(point(r.left() + px(side), r.top() + px(INBOX_PAD)), olo_interface::size(r.size.width - px(side * 2.0), px(inbox_card_height(preview, size))));
    let (bw, bh) = INBOX_BUTTON;
    let tw = style::text_width_app(label, style::DETAIL_SIZE, &style::ui_font(FontWeight::NORMAL));
    let edge_inset = if size == Size::Small { 3.0 } else { INBOX_IN };
    let max_w = (f32::from(card.size.width) - edge_inset * 2.0).max(bw * 2.0);
    let w = (tw + 14.0).ceil().clamp(bw * 2.0, max_w);
    let undo_top = if size == Size::Small { card.center().y - px(bh / 2.0) } else { card.bottom() - px(edge_inset + bh) };
    let undo = Bounds::new(point(card.right() - px(edge_inset + w), undo_top), olo_interface::size(px(w), px(bh)));
    (card, undo)
}

/// `text` as at most `lines` lines no wider than `width`, broken between
/// words, the last cut short with "…" where it must be.
fn inbox_wrap(g: &mut Painter, text: &str, lines: usize, width: f32, font: &olo_interface::Font, font_size: f32) -> Vec<SharedString> {
    let mut out: Vec<SharedString> = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() && out.len() < lines {
        if out.len() + 1 == lines {
            out.push(style::fit(g, SharedString::from(rest.to_owned()), font_size, font, px(width)));
            break;
        }
        // As many whole words as fit.
        let mut end = 0;
        for (i, _) in rest.match_indices(' ').chain(std::iter::once((rest.len(), ""))) {
            if f32::from(style::text_width(rest[..i].to_owned(), font_size, font.clone())) > width {
                break;
            }
            end = i;
        }
        if end == 0 {
            out.push(style::fit(g, SharedString::from(rest.to_owned()), font_size, font, px(width)));
            break;
        }
        out.push(SharedString::from(rest[..end].to_owned()));
        rest = rest[end..].trim_start();
    }
    out
}

/// Paint a rounded sunken pressed plate for an inbox button (foot icons
/// and Undo alike): an outer ring one line wide in the border role
/// (`ink.edge`: Undo's resting outline in light, the card's outline in
/// dark) keeping the hover plate's exact footprint in both looks, with a
/// 1-line shadow on top/left and 1-line highlight (`p.shine`) on
/// bottom/right strictly inside the ring, framing Deskbar's well colour.
fn paint_inbox_sunken(g: &mut Painter, plate: Bounds<Pixels>, radius: Pixels, p: &Palette, ink: style::CardInk) {
    let line = style::hairline(g);
    let bg = p.panel_background;
    let shadow = style::shade(p, bg, 1.25);
    let shine = style::c(p.shine);
    let well = style::shade(p, bg, 1.03);
    g.paint_quad(fill(plate, ink.edge).corner_radii(radius));
    let inside = style::inset(g, plate, 1.0);
    let r1 = (radius - line).max(px(0.0));
    g.paint_quad(fill(inside, shine).corner_radii(r1));
    let tl = Bounds::from_corners(inside.origin, point(inside.right() - line, inside.bottom() - line));
    g.paint_quad(fill(tl, shadow).corner_radii(r1));
    let inner = style::inset(g, plate, 2.0);
    g.paint_quad(fill(inner, well).corner_radii((radius - line * 2.0).max(px(0.0))));
}

/// The hover plate colour for an inbox footer button: in dark mode the
/// card's well lift; in light mode halfway between card paper and the
/// sunken pressed well so it reads clearly on white at every scale.
fn inbox_hover_plate(p: &Palette, ink: style::CardInk) -> Hsla {
    if p.mode == olo_theme::ThemeMode::Dark {
        ink.well
    } else {
        let (_, card) = style::card_paper(p);
        let well = p.shade(p.panel_background, 1.03);
        style::c(olo_theme::mix(card, well, 0.5))
    }
}

/// The Undo text button's hover plate colour on the receipt card: a step
/// stronger than its resting `ink.well` plate in both looks. By day, the
/// well a tenth of the way to the text: halfway to the card's paper, as
/// the marks' hover is, it was lighter than Undo at rest, a change hardly
/// seen beside the marks' plates (Gemini's look, 2026-11-27).
fn inbox_undo_hover_plate(p: &Palette, _ink: style::CardInk) -> Hsla {
    if p.mode == olo_theme::ThemeMode::Dark {
        // (A fifth of the way to the text: as plain a step up in dark as
        // light's step down. At an eighth it was hardly seen: the looks of
        // 2026-11-29.)
        let (_, card) = style::card_paper(p);
        style::c(olo_theme::mix(card, p.document_text, 0.2))
    } else {
        style::c(olo_theme::mix(p.shade(p.panel_background, 1.03), p.document_text, 0.10))
    }
}

/// A foot mark's stroke and box, in device pixels at scale `s`, by the
/// Clear All mark's rule, which every mark in the foot follows: one pixel
/// at 1× and 1.25× (pixel art there, 9 and 11 pixels square), a point
/// rounded to whole pixels above (2 at 1.5×, 1.75× and 2×) in a box of
/// two 4-point pitches and a stroke. (The clock, the × and the arrows
/// had been anti-aliased at a steady 1.4 points beside the mark drawn by
/// the pixel: at 1.25× the faintest and at 1.5× the boldest in the foot,
/// Opus's look of 2026-11-27.)
fn foot_metrics(s: f32) -> (f32, f32) {
    if s <= 1.125 {
        (1.0, 9.0)
    } else if s <= 1.375 {
        (1.0, 11.0)
    } else {
        let sw = s.round().max(1.0);
        (sw, 2.0 * (4.0 * s).round() + sw)
    }
}

/// An arrow's height and width in device pixels at scale `s` (from 1.5×):
/// 8 points by 4.5, in whole pixels.
fn chevron_box(s: f32) -> (f32, f32) {
    ((8.0 * s).round(), (4.5 * s).round())
}

/// The clock's hands, from its centre, in device pixels, in a mark `m`
/// pixels square drawn with a stroke of `sw` (from 1.5×): the minute
/// hand up to a pixel from the rim and the hour hand a pixel shorter in
/// the smallest box; else as they were, two strokes clear of the rim.
fn clock_hands(m: f32, sw: f32) -> (f32, f32) {
    let c = m / 2.0;
    if m < 16.0 {
        let reach = c - sw - 1.0;
        (reach, reach - 1.0)
    } else {
        // (The hour hand's run from the minute hand's edge as before.)
        (c - 2.0 * sw, c - 2.0 * sw - sw / 2.0)
    }
}

/// Where a foot button's mark and its plate are drawn in its place `b`,
/// both on device pixels: the mark's box (`foot_metrics`) centred on the
/// place, and the plate grown from it by the same whole number of pixels
/// on each side, the mark and an even number, within the place: so the
/// mark is centred in its plate at every scale (it was only at 2×, the
/// plate sized in points: Opus's look, 2026-11-27).
fn foot_boxes(g: &Painter, b: Bounds<Pixels>) -> (Bounds<Pixels>, Bounds<Pixels>) {
    let s = g.scale_factor();
    let (_, m) = foot_metrics(s);
    let (bw, bh) = (f32::from(b.size.width) * s, f32::from(b.size.height) * s);
    let mx = (f32::from(b.center().x) * s - m / 2.0).round();
    let my = (f32::from(b.center().y) * s - m / 2.0).round();
    let (kx, ky) = (((bw - m) / 2.0).floor().max(0.0), ((bh - m) / 2.0).floor().max(0.0));
    let at = |x: f32, y: f32| point(px(x / s), px(y / s));
    (Bounds::from_corners(at(mx, my), at(mx + m, my + m)), Bounds::from_corners(at(mx - kx, my - ky), at(mx + m + kx, my + m + ky)))
}

/// Pixels `pts` (columns and rows from `mark`'s top left, in device
/// pixels) filled: a foot mark's pixel art.
fn paint_pixels(g: &mut Painter, mark: Bounds<Pixels>, pts: &[(i32, i32)], color: Hsla) {
    let s = g.scale_factor();
    let (ox, oy) = ((f32::from(mark.origin.x) * s).round(), (f32::from(mark.origin.y) * s).round());
    for &(x, y) in pts {
        let (x, y) = (ox + x as f32, oy + y as f32);
        g.paint_quad(fill(Bounds::from_corners(point(px(x / s), px(y / s)), point(px((x + 1.0) / s), px((y + 1.0) / s))), color));
    }
}

/// The pixels a quarter covered beside `pts` on their lower right (right
/// and below, those not in `pts` already, each once): a pixel-art glyph's
/// row toward a point's weight at 1.25×.
fn quarter_row(pts: &[(i32, i32)]) -> Vec<(i32, i32)> {
    let mut out: Vec<(i32, i32)> = Vec::new();
    for &(x, y) in pts {
        for q in [(x + 1, y), (x, y + 1)] {
            if !pts.contains(&q) && !out.contains(&q) {
                out.push(q);
            }
        }
    }
    out
}

/// A rectangle of whole device pixels from `mark`'s top left (`x`, `y`,
/// `w` × `h` pixels): a foot mark's straight stroke.
fn paint_px_rect(g: &mut Painter, mark: Bounds<Pixels>, (x, y, w, h): (f32, f32, f32, f32), color: Hsla) {
    let s = g.scale_factor();
    let (ox, oy) = ((f32::from(mark.origin.x) * s).round(), (f32::from(mark.origin.y) * s).round());
    g.paint_quad(fill(Bounds::from_corners(point(px((ox + x) / s), px((oy + y) / s)), point(px((ox + x + w) / s), px((oy + y + h) / s))), color));
}

/// Paint the Clear All mark as one opaque shape centred inside `plate` to
/// the half pixel: exact pixel art with no anti-aliasing at 1× (9 × 9) and
/// 1.25× (11 × 11), and a single combined filled path with 1 pt strokes
/// rounded to whole pixels (2 px at 1.5×, 1.75×, 2×) where the × ends
/// strictly flush with the long row's right edge, row 2's top, and row 3's
/// bottom.
fn paint_clear_all_mark(g: &mut Painter, plate: Bounds<Pixels>, color: Hsla) {
    let s = g.scale_factor();
    let px0 = (f32::from(plate.origin.x) * s).round();
    let py0 = (f32::from(plate.origin.y) * s).round();
    let pw = (f32::from(plate.right()) * s).round() - px0;
    let ph = (f32::from(plate.bottom()) * s).round() - py0;
    // (Given its mark's own box, `foot_boxes`, it fills it: centred in its
    // plate as every foot mark is.)

    let quad_px = |g: &mut Painter, ox: f32, oy: f32, x: f32, y: f32, w: f32, h: f32| {
        let b = Bounds::from_corners(point(px((ox + x) / s), px((oy + y) / s)), point(px((ox + x + w) / s), px((oy + y + h) / s)));
        g.paint_quad(fill(b, color));
    };

    if s <= 1.125 {
        // 1×: 9 × 9 pixel art, no anti-aliasing. Rows 1 px at y = 0, 4, 8;
        // long row x = 0..=8, short rows x = 0..=2; 5 × 5 × at x = 4..=8,
        // y = 4..=8 with 1 px diagonals crossing on single pixel (6, 6).
        let (bw, bh) = (9.0, 9.0);
        let ox = px0 + ((pw - bw) / 2.0).floor();
        let oy = py0 + ((ph - bh) / 2.0).floor();
        quad_px(g, ox, oy, 0.0, 0.0, 9.0, 1.0);
        quad_px(g, ox, oy, 0.0, 4.0, 3.0, 1.0);
        quad_px(g, ox, oy, 0.0, 8.0, 3.0, 1.0);
        for (x, y) in [(4, 4), (5, 5), (6, 6), (7, 7), (8, 8), (8, 4), (7, 5), (5, 7), (4, 8)] {
            quad_px(g, ox, oy, x as f32, y as f32, 1.0, 1.0);
        }
        return;
    }

    if s <= 1.375 {
        // 1.25×: 11 × 11 pixel art, no anti-aliasing. Rows 1 px at y = 0, 5, 10;
        // long row 11 px, short rows 4 px; a 5 × 5 × at x = 6..=10, y = 6..=10,
        // its strokes crossing on one pixel (8, 8): 6 × 6, they had made a
        // 2 × 2 knot (the looks of 2026-11-29). A row a quarter covered on
        // each stroke's lower right, as the other marks have at 1.25×.
        let (bw, bh) = (11.0, 11.0);
        let ox = px0 + ((pw - bw) / 2.0).floor();
        let oy = py0 + ((ph - bh) / 2.0).floor();
        quad_px(g, ox, oy, 0.0, 0.0, 11.0, 1.0);
        quad_px(g, ox, oy, 0.0, 5.0, 4.0, 1.0);
        quad_px(g, ox, oy, 0.0, 10.0, 4.0, 1.0);
        let mut solid: Vec<(i32, i32)> = (0..11).map(|x| (x, 0)).chain((0..4).flat_map(|x| [(x, 5), (x, 10)])).collect();
        solid.extend((0..5).flat_map(|i| [(6 + i, 6 + i), (10 - i, 6 + i)]));
        for &(x, y) in &solid {
            quad_px(g, ox, oy, x as f32, y as f32, 1.0, 1.0);
        }
        for (x, y) in quarter_row(&solid) {
            let b = Bounds::from_corners(point(px((ox + x as f32) / s), px((oy + y as f32) / s)), point(px((ox + x as f32 + 1.0) / s), px((oy + y as f32 + 1.0) / s)));
            g.paint_quad(fill(b, color.opacity(0.25)));
        }
        return;
    }

    // 1.5×, 1.75×, 2× (and higher): its box laid out on strokes rounded to
    // whole pixels (2 px at 1.5×, 1.75×, 2×), its strokes a point wide
    // (`line`: the bars a pixel and the next as far covered as a point
    // reaches into it; the × as wide), painted as one combined opaque
    // filled path so the crossing never double-blends and the × lands
    // flush with the long row's right end, row 2's top, and row 3's bottom.
    let sw = s.round().max(1.0);
    let line = if s < 2.0 { s } else { sw };
    let pitch = (4.0 * s).round();
    let bh = 2.0 * pitch + sw;
    let bw = bh;
    let short_w = (3.0 * s).floor();
    let x_size = pitch + sw;
    let ox = px0 + ((pw - bw) / 2.0).floor();
    let oy = py0 + ((ph - bh) / 2.0).floor();

    let pt = |x: f32, y: f32| point(px((ox + x) / s), px((oy + y) / s));
    // The bars as whole pixels, each alike: square and crisp (as one path
    // with the ×, the long one had square corners and the short ones soft
    // ends at 2×: Gemini's look, 2026-11-27).
    let (whole_px, part) = (line.floor(), line - line.floor());
    for (x, y, w) in [(0.0, 0.0, bw), (0.0, pitch, short_w), (0.0, 2.0 * pitch, short_w)] {
        g.paint_quad(fill(Bounds::from_corners(pt(x, y), pt(x + w, y + whole_px)), color));
        if part > 0.0 {
            g.paint_quad(fill(Bounds::from_corners(pt(x, y + whole_px), pt(x + w, y + whole_px + 1.0)), color.opacity(part)));
        }
    }
    let mut path = olo_interface::PathBuilder::fill();

    let (x0, x1) = (bw - x_size, bw);
    let (y0, y1) = (pitch, bh);
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let a = line / std::f32::consts::SQRT_2;
    // Trace the × as one simple 16-vertex non-self-intersecting outer polygon
    // strictly inside `[x0, x1] × [y0, y1]`, so the crossing is solid under
    // every fill rule with zero double-blending and zero overshoot.
    path.move_to(pt(x0, y0));
    path.line_to(pt(x0 + a, y0));
    path.line_to(pt(cx, cy - a));
    path.line_to(pt(x1 - a, y0));
    path.line_to(pt(x1, y0));
    path.line_to(pt(x1, y0 + a));
    path.line_to(pt(cx + a, cy));
    path.line_to(pt(x1, y1 - a));
    path.line_to(pt(x1, y1));
    path.line_to(pt(x1 - a, y1));
    path.line_to(pt(cx, cy + a));
    path.line_to(pt(x0 + a, y1));
    path.line_to(pt(x0, y1));
    path.line_to(pt(x0, y1 - a));
    path.line_to(pt(cx - a, cy));
    path.line_to(pt(x0, y0 + a));
    path.close();
    if let Ok(built) = path.build() {
        g.paint_path(built, color);
    }
}

/// A button's mark on a card, in its mark's box `mark` (`foot_boxes`), by
/// the Clear All mark's rule (`foot_metrics`): pixel art at 1× and 1.25×,
/// strokes of whole device pixels above, its straight strokes on the
/// pixels at every scale (the clock's hands at three o'clock for that).
fn inbox_mark(g: &mut Painter, part: InboxPart, mark: Bounds<Pixels>, color: Hsla) {
    let s = g.scale_factor();
    let (sw, m) = foot_metrics(s);
    if part == InboxPart::ClearAll {
        return paint_clear_all_mark(g, mark, color);
    }
    if s <= 1.375 {
        // (9 pixels square at 1×, 11 at 1.25×.)
        let big = m > 9.0;
        let pts: Vec<(i32, i32)> = match (part, big) {
            (InboxPart::Previous, false) => vec![(5, 1), (4, 2), (3, 3), (2, 4), (3, 5), (4, 6), (5, 7)],
            (InboxPart::Previous, true) => vec![(6, 1), (5, 2), (4, 3), (3, 4), (2, 5), (3, 6), (4, 7), (5, 8), (6, 9)],
            (InboxPart::Next, false) => vec![(3, 1), (4, 2), (5, 3), (6, 4), (5, 5), (4, 6), (3, 7)],
            (InboxPart::Next, true) => vec![(4, 1), (5, 2), (6, 3), (7, 4), (8, 5), (7, 6), (6, 7), (5, 8), (4, 9)],
            (InboxPart::Dismiss, false) => (1..8).flat_map(|i| [(i, i), (8 - i, i)]).collect(),
            (InboxPart::Dismiss, true) => (1..10).flat_map(|i| [(i, i), (10 - i, i)]).collect(),
            // A clock at three: a ring, its hands up and to the right.
            (InboxPart::Snooze, false) => {
                let ring = [
                    (3, 0),
                    (4, 0),
                    (5, 0),
                    (1, 1),
                    (2, 1),
                    (6, 1),
                    (7, 1),
                    (1, 2),
                    (7, 2),
                    (0, 3),
                    (8, 3),
                    (0, 4),
                    (8, 4),
                    (0, 5),
                    (8, 5),
                    (1, 6),
                    (7, 6),
                    (1, 7),
                    (2, 7),
                    (6, 7),
                    (7, 7),
                    (3, 8),
                    (4, 8),
                    (5, 8),
                ];
                ring.into_iter().chain([(4, 2), (4, 3), (4, 4), (5, 4), (6, 4)]).collect()
            }
            (InboxPart::Snooze, true) => {
                let ring = [
                    (4, 0),
                    (5, 0),
                    (6, 0),
                    (2, 1),
                    (3, 1),
                    (7, 1),
                    (8, 1),
                    (1, 2),
                    (9, 2),
                    (1, 3),
                    (9, 3),
                    (0, 4),
                    (10, 4),
                    (0, 5),
                    (10, 5),
                    (0, 6),
                    (10, 6),
                    (1, 7),
                    (9, 7),
                    (1, 8),
                    (9, 8),
                    (2, 9),
                    (3, 9),
                    (7, 9),
                    (8, 9),
                    (4, 10),
                    (5, 10),
                    (6, 10),
                ];
                ring.into_iter().chain([(5, 2), (5, 3), (5, 4), (5, 5), (6, 5), (7, 5), (8, 5)]).collect()
            }
            _ => Vec::new(),
        };
        paint_pixels(g, mark, &pts, color);
        // (At 1.25×, a row a quarter covered on each stroke's lower right,
        // the same side in every glyph: a point's weight, where one pixel
        // alone was 0.8 of one and paler than the words beside it.)
        if big {
            paint_pixels(g, mark, &quarter_row(&pts), color.opacity(0.25));
        }
        return;
    }
    // 1.5× and up: the box `m` pixels (even), its strokes a point wide
    // (`line`: 1.5 and 1.75 pixels at 1.5× and 1.75×, where whole pixels
    // had made them 1.33 and 1.14 points, a jump from 1.25×'s 0.8: the
    // looks of 2026-11-29).
    let line = if s < 2.0 { s } else { sw };
    let w = px(line / s);
    let at = |x: f32, y: f32| point(mark.origin.x + px(x / s), mark.origin.y + px(y / s));
    let (c, half) = (m / 2.0, sw / 2.0);
    // An arrow's box: 8 points tall and 4.5 across at every scale, in whole
    // pixels (12 × 7 at 1.5×, 14 × 8 at 1.75×, 16 × 9 at 2×). Drawn in
    // strokes, it had been the same pixels at all three, taller than the
    // clock at 1.5× (the looks of 2026-11-29).
    let (ah, aw) = chevron_box(s);
    let (top, bottom) = (c - ah / 2.0 + half, c + ah / 2.0 - half);
    match part {
        InboxPart::Previous => {
            let (tip, back) = (c - aw / 2.0 + half, c + aw / 2.0 - half);
            g.paint_segments(&[(at(back, top), at(tip, c)), (at(tip, c), at(back, bottom))], w, true, color)
        }
        InboxPart::Next => {
            let (tip, back) = (c + aw / 2.0 - half, c - aw / 2.0 + half);
            g.paint_segments(&[(at(back, top), at(tip, c)), (at(tip, c), at(back, bottom))], w, true, color)
        }
        InboxPart::Dismiss => {
            let (a, b) = (sw + half, m - sw - half);
            g.paint_segments(&[(at(a, a), at(b, b)), (at(b, a), at(a, b))], w, true, color);
        }
        InboxPart::Snooze => {
            g.paint_sector(at(c, c), px((c - line) / s), px(c / s), 0.0, std::f32::consts::TAU, color);
            // (Its hands on the pixels: up, and to three o'clock; in the
            // smallest box, 1.5×'s, each reaching to a pixel from the rim,
            // or the two clotted in one block: the looks of 2026-11-29. A
            // point wide: a pixel, and the next as far covered as a point
            // reaches into it, on its lower right.)
            let (minute, hour) = clock_hands(m, sw);
            let part = line - line.floor();
            let solid = line.floor();
            paint_px_rect(g, mark, (c - half, c - minute, solid, minute + half), color);
            paint_px_rect(g, mark, (c - half, c - half, hour + half, solid), color);
            if part > 0.0 {
                paint_px_rect(g, mark, (c - half + solid, c - minute, 1.0, minute + half - solid), color.opacity(part));
                paint_px_rect(g, mark, (c - half + solid, c - half + solid, hour + half - solid, 1.0), color.opacity(part));
            }
        }
        InboxPart::ClearAll | InboxPart::Undo => {}
    }
}

/// Paint the stack's peeking edges under `face` for `under` cards behind it.
fn paint_inbox_under(g: &mut Painter, face: Bounds<Pixels>, under: usize, p: &Palette, ink: style::CardInk) {
    for k in (1..=INBOX_UNDER.min(under)).rev() {
        let k = k as f32;
        let card = Bounds::new(point(face.left() + px(INBOX_NARROWER * k), face.top() + px(INBOX_PEEK * k)), olo_interface::size(face.size.width - px(INBOX_NARROWER * 2.0 * k), face.size.height));
        // (Each a shade further from the top one's paper, so the
        // stack reads on a panel as light as its cards.)
        let paper = olo_theme::mix(style::card_paper(p).1, p.document_text, 0.05 * k);
        let card = style::snap(g, card);
        g.paint_quad(fill(card, style::c(paper)).corner_radii(px(crate::metrics::CARD_RADIUS)).border_widths(style::hairline(g)).border_color(ink.edge));
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_inbox(g: &mut Painter, r: Bounds<Pixels>, cards: &[olo_protocol::notifications::InboxCard], preview: bool, size: Size, inset: f32, shown: Inbox, p: &Palette) {
    if let Some(receipt) = shown.receipt {
        let (face, undo) = inbox_receipt_laid(r, preview, size, inset);
        let face = style::snap(g, face);
        let ink = style::card_ink(p);
        if size != Size::Small && !cards.is_empty() {
            paint_inbox_under(g, face, cards.len(), p, ink);
        }
        style::card(g, face, p, false, false);
        let (left, right) = (face.left() + px(INBOX_IN), face.right() - px(INBOX_IN));
        let bold = style::ui_font(FontWeight::BOLD);
        let plain = style::ui_font(FontWeight::NORMAL);
        let (msg, show_undo, undoing) = match receipt {
            InboxReceipt::Cleared { count, undoing } => (crate::words::count(count as u64, "1 notification cleared", "{n} notifications cleared"), true, undoing),
            InboxReceipt::NothingCleared => (crate::words::tr("Nothing was cleared").to_owned(), false, false),
            InboxReceipt::NothingToUndo => (crate::words::tr("Nothing to undo").to_owned(), false, false),
        };
        let undo_label = crate::words::tr("Undo");
        let kept_text = inbox_kept_label(cards);
        if size == Size::Small {
            let cy = face.center().y;
            let room = if show_undo { undo.left() - px(crate::metrics::TIGHT) - left } else { right - left };
            style::label_fit(g, left, cy, Align::Left, msg.clone(), style::PLAIN_SIZE, bold, ink.text, room);
        } else {
            // Header row matching a notification card: Inbox icon + "Inbox"
            // on the left, and what stayed ("1 pinned", "1 waiting", "2 kept")
            // right-aligned in the counter slot.
            let head_cy_raw = face.top() + px(INBOX_IN + INBOX_HEAD / 2.0);
            let icon = style::snap_centred(g, point(left + px(INBOX_ICON / 2.0), head_cy_raw), INBOX_ICON, INBOX_ICON);
            icons::paint(g, icon, "notifications");
            let head_cy = icon.center().y;
            let mut name_right = right;
            if let Some(kept) = &kept_text {
                let b = style::label(g, right, head_cy, Align::Right, kept.clone(), style::DETAIL_SIZE, plain.clone(), ink.dim);
                name_right = b.left() - px(6.0);
            }
            let x = icon.right() + px(5.0);
            style::label_fit(g, x, head_cy, Align::Left, crate::words::tr("Inbox").to_owned(), style::DETAIL_SIZE, bold.clone(), ink.dim, name_right - x);
            // Message in the title's style (primary ink, bold, sentence case)
            // on the title's first baseline, wrapping if a translation or large
            // count exceeds one line.
            let title_cy = face.top() + px(INBOX_IN + INBOX_HEAD + INBOX_TITLE / 2.0 + 1.0);
            let lines = inbox_lines(preview, size);
            let long = lines > 0 && style::fit(g, msg.clone().into(), style::PLAIN_SIZE, &bold, right - left).as_ref() != msg.as_str();
            if long {
                for (i, line) in inbox_wrap(g, &msg, 2, f32::from(right - left), &bold, style::PLAIN_SIZE).into_iter().enumerate() {
                    style::label(g, left, title_cy + px((INBOX_TITLE / 2.0 - 1.0 + INBOX_TEXT / 2.0) * i as f32), Align::Left, line, style::PLAIN_SIZE, bold.clone(), ink.text);
                }
            } else {
                style::label_fit(g, left, title_cy, Align::Left, msg.clone(), style::PLAIN_SIZE, bold, ink.text, right - left);
            }
        }
        let remaining = kept_text.map(SharedString::from);
        agent::record(g, agent::Node { role: "ListItem", name: Some(SharedString::from(msg)), value: remaining, bounds: face, enabled: true, ..Default::default() });
        if show_undo {
            let plate = style::snap(g, undo);
            let hot = !undoing && shown.hot == Some(InboxPart::Undo);
            let pressed = !undoing && shown.pressed == Some(InboxPart::Undo) && hot;
            if pressed {
                paint_inbox_sunken(g, plate, px(4.0), p, ink);
            } else {
                let plate_fill = if hot { inbox_undo_hover_plate(p, ink) } else { ink.well };
                g.paint_quad(fill(plate, plate_fill).corner_radii(px(4.0)).border_widths(style::hairline(g)).border_color(ink.edge));
            }
            let off = if pressed { style::hairline(g) } else { px(0.0) };
            let inner_w = (plate.size.width - px(8.0)).max(px(0.0));
            let text_ink = if undoing { ink.dim } else { ink.text };
            style::label_fit(g, plate.center().x, plate.center().y + off, Align::Center, undo_label.to_owned(), style::DETAIL_SIZE, plain, text_ink, inner_w);
            if undoing {
                agent::record(g, agent::Node { role: "Button", name: Some(SharedString::from("Undo")), bounds: undo, enabled: false, ..Default::default() });
            } else {
                agent::record(g, agent::Node::button("Undo", undo));
            }
        }
        return;
    }
    let top_waits = cards.get(shown.selected.min(cards.len().saturating_sub(1))).is_some_and(|c| c.attention);
    let Some((face, buttons)) = inbox_laid(r, cards.len(), preview, size, inset, top_waits, inbox_clears_all(cards)) else {
        // Nothing to deal with: said quietly, where a headline would be.
        let (_, dim) = inks(p);
        let left = f32::from(r.left()) + inset;
        let icon = style::snap_centred(g, point(px(left + INBOX_ICON / 2.0), r.center().y), INBOX_ICON, INBOX_ICON);
        icons::paint_faded(g, icon, "notifications", 0.55);
        let b = style::label_fit(
            g,
            // (Where Deskbar's rows under it start their names: the review
            // found it two points short of them.)
            icon.right() + px(8.0),
            r.center().y,
            Align::Left,
            "Nothing new",
            style::PLAIN_SIZE,
            style::ui_font(FontWeight::NORMAL),
            dim,
            r.right() - px(inset) - icon.right() - px(8.0),
        );
        said(g, "Nothing new", b);
        return;
    };
    let at = shown.selected.min(cards.len() - 1);
    let card = &cards[at];
    let face = style::snap(g, face);
    let ink = style::card_ink(p);
    // The cards under it, the furthest first: an edge of each.
    if size != Size::Small {
        paint_inbox_under(g, face, cards.len() - 1, p, ink);
    }
    style::card(g, face, p, shown.over && shown.hot.is_none(), false);
    let (left, right) = (face.left() + px(INBOX_IN), face.right() - px(INBOX_IN));
    // Its picture, where it has one (a screenshot's), small at the right
    // of its words: the very file its notification came with, made off
    // this thread (`pictures::covering`). Gone or another's since: none,
    // and its words have the card's width.
    let picture = card.picture.as_ref().and_then(|pic| {
        let place = style::snap(g, inbox_picture_in(face, preview, size, buttons.iter().map(|(_, b)| b.left()).fold(face.right(), Pixels::min), pic));
        let inner = style::inset(g, place, 1.0);
        let s = g.scale_factor();
        let device = ((f32::from(inner.size.width) * s).round() as u32, (f32::from(inner.size.height) * s).round() as u32);
        match crate::pictures::covering(g, std::path::Path::new(&pic.image), pic.image_id, device) {
            crate::pictures::Small::Not => None,
            made => Some((pic, place, inner, made)),
        }
    });
    // (Where its title and text end: at the picture, or the card's margin.)
    let words_right = picture.as_ref().map_or(right, |(_, place, ..)| place.left() - px(INBOX_PICTURE_GAP));
    // (A title that is its picture's file name is cut as a name is, in
    // its stem's middle: its end tells one screenshot from the next, which
    // "screenshot4…" doesn't.)
    let names_file = picture.as_ref().is_some_and(|(pic, ..)| std::path::Path::new(&pic.file).file_name().is_some_and(|n| n.to_string_lossy() == card.title.as_str()));
    let title_fit = |g: &mut Painter, x: Pixels, cy: Pixels, font: Font, room: Pixels| {
        let said: SharedString = card.title.clone().into();
        if names_file {
            style::label_fit_name(g, x, cy, Align::Left, said, style::PLAIN_SIZE, font, ink.text, room)
        } else {
            style::label_fit(g, x, cy, Align::Left, said, style::PLAIN_SIZE, font, ink.text, room)
        }
    };
    let dot = style::c(p.notice);
    let kind = if card.attention { "waiting in its app" } else { "a notification" };
    // (A notification that fades away: its dot drains as it goes, as
    // Deskbar's beside its app does. The card itself stays whole.)
    let fresh = card.strength(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
    let bold = style::ui_font(FontWeight::BOLD);
    let plain = style::ui_font(FontWeight::NORMAL);
    let who = if card.app.trim().is_empty() { "Notification" } else { card.app.trim() };
    if size == Size::Small {
        // One line: the dot, the title, Snooze and Dismiss.
        let cy = face.center().y;
        paint_inbox_mark(g, style::snap_centred(g, point(left + px(INBOX_DOT), cy), INBOX_DOT * 2.0, INBOX_DOT * 2.0).center(), card.attention, fresh, dot);
        let x = left + px(INBOX_DOT * 2.0 + 5.0);
        let room = (buttons[0].1.left() - px(crate::metrics::TIGHT)).min(words_right) - x;
        title_fit(g, x, cy, bold, room);
    } else {
        // Whose it is, and which of how many.
        let mut y = face.top() + px(INBOX_IN);
        let cy = y + px(INBOX_HEAD / 2.0);
        let icon = style::snap_centred(g, point(left + px(INBOX_ICON / 2.0), cy), INBOX_ICON, INBOX_ICON);
        if !card.icons.iter().any(|n| icons::paint(g, icon, n)) {
            icons::paint(g, icon, "application");
        }
        // (Its words level with the icon where that landed on the pixels.)
        let cy = icon.center().y;
        let mut name_right = right;
        if cards.len() > 1 {
            let count = format!("{} of {}", at + 1, cards.len());
            let b = style::label(g, right, cy, Align::Right, count, style::DETAIL_SIZE, plain.clone(), ink.dim);
            name_right = b.left() - px(6.0);
        }
        let x = icon.right() + px(5.0);
        style::label_fit(g, x, cy, Align::Left, who.to_owned(), style::DETAIL_SIZE, bold.clone(), ink.dim, name_right - x);
        y += px(INBOX_HEAD);
        // What it is: on two lines where one won't hold it and the card
        // shows text (its second line in the first line of the text's
        // place, the card as tall as ever): cut short, "Claude Code needs
        // y…" lost the word that said what to do (Codex's look, 2026-11-19).
        let cy = y + px(INBOX_TITLE / 2.0 + 1.0);
        paint_inbox_mark(g, style::snap_centred(g, point(left + px(INBOX_DOT), cy), INBOX_DOT * 2.0, INBOX_DOT * 2.0).center(), card.attention, fresh, dot);
        let x = left + px(INBOX_DOT * 2.0 + 5.0);
        let lines = inbox_lines(preview, size);
        // (Measured as it's drawn: the window's text system.)
        // (Beside a picture a title stays on its line, its text under it:
        // a file's name is one word, cut in its stem's middle where it is long.)
        let long = lines > 0 && picture.is_none() && style::fit(g, card.title.clone().into(), style::PLAIN_SIZE, &bold, words_right - x).as_ref() != card.title.as_str();
        if long {
            for (i, line) in inbox_wrap(g, &card.title, 2, f32::from(words_right - x), &bold, style::PLAIN_SIZE).into_iter().enumerate() {
                style::label(g, x, cy + px((INBOX_TITLE / 2.0 - 1.0 + INBOX_TEXT / 2.0) * i as f32), Align::Left, line, style::PLAIN_SIZE, bold.clone(), ink.text);
            }
        } else {
            title_fit(g, x, cy, bold, words_right - x);
        }
        y += px(INBOX_TITLE);
        let taken = usize::from(long);
        // (Under the title, on its text's column: it had stood flush with
        // the dot and the icon, Gemini's look, 2026-11-27.)
        for (i, line) in inbox_wrap(g, &card.detail, lines - taken, f32::from(words_right - x), &plain, style::SMALL_SIZE).into_iter().enumerate() {
            style::label(g, x, y + px(INBOX_TEXT * ((i + taken) as f32 + 0.5)), Align::Left, line, style::SMALL_SIZE, plain.clone(), ink.dim);
        }
    }
    // For agents: the card as one item, its buttons after.
    let words = [who, card.title.as_str(), card.detail.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(": ");
    agent::record(
        g,
        agent::Node {
            role: "ListItem",
            name: Some(SharedString::from(words)),
            value: Some(SharedString::from(format!("{} of {}, {kind}", at + 1, cards.len()))),
            bounds: face,
            enabled: true,
            ..Default::default()
        },
    );
    // The picture in its frame (the well's colour while it's made), the
    // hand that takes hold of it over it, and for agents what it is and
    // the file a drag of it hands on.
    if let Some((pic, place, inner, made)) = picture {
        let line = style::hairline(g);
        g.paint_quad(fill(place, ink.well).corner_radii(px(INBOX_PICTURE_ROUND)).border_widths(line).border_color(ink.edge));
        if let crate::pictures::Small::Is(img) = made {
            let _ = g.paint_image(inner, Corners::all((px(INBOX_PICTURE_ROUND) - line).max(px(0.0))), img, 0, false);
        }
        g.set_cursor_style(CursorStyle::OpenHand, place);
        g.note_pointer_edge(place);
        let name = std::path::Path::new(&pic.file).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        agent::record(g, agent::Node { role: "Image", name: Some(SharedString::from(name)), value: Some(SharedString::from(pic.file.clone())), bounds: place, enabled: true, ..Default::default() });
    }
    // Opaque resolved secondary colour on the card's current surface so
    // intersecting glyph strokes never double-blend at their crossing.
    let card_bg = {
        let (_, base) = style::card_paper(p);
        if shown.over && shown.hot.is_none() { olo_theme::mix(base, p.document_text, 0.025) } else { base }
    };
    let rest_ink = style::c(olo_theme::mix(card_bg, p.document_text, 0.52));
    for (part, b) in buttons {
        let hot = shown.hot == Some(part);
        let pressed = shown.pressed == Some(part) && hot;
        // (Its mark centred in its plate to the pixel, `foot_boxes`; but
        // Previous's and Next's, on the card's inner margin: `inbox_mark_place`.)
        let (_, plate) = foot_boxes(g, b);
        let (mark, _) = foot_boxes(g, inbox_mark_place(part, b));
        if pressed {
            paint_inbox_sunken(g, plate, px(4.0), p, ink);
        } else if hot {
            g.paint_quad(fill(plate, inbox_hover_plate(p, ink)).corner_radii(px(4.0)));
        }
        inbox_mark(g, part, mark, if hot { ink.text } else { rest_ink });
        // (One clock, one name: a waiting card's Snooze snoozes until more
        // is waiting, as Deskbar's tip and menu say.)
        agent::record(g, agent::Node::button(part.name(), b));
    }
    // A waiting card's Dismiss, in its place but off (what waits is its
    // app's to deal with, its tip says so): no plate, never lit, in the
    // foot's slate at 40%. (It had gone, its place empty and the row
    // lopsided, Dismiss coming and going as the cards were paged: the
    // looks of 2026-11-29.)
    if top_waits && let Some(slot) = inbox_vacant_dismiss(r, cards.len(), preview, size, inset, true) {
        let (mark, _) = foot_boxes(g, slot);
        inbox_mark(g, InboxPart::Dismiss, mark, style::c(olo_theme::mix(card_bg, p.document_text, 0.52 * 0.4)));
        agent::record(g, agent::Node { role: "Button", name: Some(SharedString::from(InboxPart::Dismiss.name())), bounds: slot, enabled: false, ..Default::default() });
    }
}

fn paint_head(g: &mut Painter, left: f32, right: f32, top: f32, gl: &Glance, size: Size, p: &Palette) {
    let (ink, dim) = (inks(p).0, inks(p).1);
    let (icon_size, value_size) = if size == Size::Large { (40.0, 26.0) } else { (32.0, 21.0) };
    let h = head(size);
    let mut x = left;
    if let Some(icon) = &gl.icon {
        let b = style::snap_centred(g, point(px(left + icon_size / 2.0), px(top + h / 2.0)), icon_size, icon_size);
        icons::paint(g, b, icon);
        x += icon_size + 6.0;
    }
    // Two lines: the value and title, the detail under.
    let first = top + h / 2.0 - if size == Size::Large { 8.0 } else { 7.0 };
    let second = top + h / 2.0 + if size == Size::Large { 13.0 } else { 11.0 };
    let bold = style::ui_font(FontWeight::BOLD);
    let plain = style::ui_font(FontWeight::NORMAL);
    let mut after = x;
    if !gl.value.is_empty() {
        let b = style::label_fit(g, px(x), px(first), Align::Left, gl.value.clone(), value_size, bold.clone(), ink, px((right - x).max(0.0)));
        said(g, &gl.value, b);
        after = f32::from(b.right()) + 5.0;
    }
    if !gl.title.is_empty() && after < right {
        // (On the value's baseline, not its middle: smaller words beside
        // big figures.)
        let y = first + (value_size - style::PLAIN_SIZE) * 0.36;
        let b = style::label_fit(g, px(after), px(y), Align::Left, gl.title.clone(), style::PLAIN_SIZE, bold, ink, px(right - after));
        said(g, &gl.title, b);
    }
    if !gl.detail.is_empty() {
        let b = style::label_fit(g, px(x), px(second), Align::Left, gl.detail.clone(), style::SMALL_SIZE, plain, dim, px((right - x).max(0.0)));
        said(g, &gl.detail, b);
    }
}

/// A plain headline (`Glance::plain`): a small icon, the value and the
/// title on a line of ordinary words, the detail quieter under them.
fn paint_plain_head(g: &mut Painter, left: f32, right: f32, top: f32, gl: &Glance, p: &Palette) {
    let (ink, dim) = inks(p);
    let first = top + HEAD_PLAIN / 2.0;
    let mut x = left;
    if let Some(icon) = &gl.icon {
        let b = style::snap_centred(g, point(px(left + 8.0), px(first)), 16.0, 16.0);
        icons::paint(g, b, icon);
        x += 16.0 + 5.0;
    }
    let words = x;
    if !gl.value.is_empty() {
        let b = style::label_fit(g, px(x), px(first), Align::Left, gl.value.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::BOLD), ink, px((right - x).max(0.0)));
        said(g, &gl.value, b);
        x = f32::from(b.right()) + 5.0;
    }
    if !gl.title.is_empty() && x < right {
        let b = style::label_fit(g, px(x), px(first), Align::Left, gl.title.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), ink, px(right - x));
        said(g, &gl.title, b);
    }
    if !gl.detail.is_empty() {
        let second = top + HEAD_PLAIN + HEAD_PLAIN_DETAIL / 2.0 - 1.0;
        let b = style::label_fit(g, px(words), px(second), Align::Left, gl.detail.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), dim, px((right - words).max(0.0)));
        said(g, &gl.detail, b);
    }
}

/// Small: the headline on one line (icon, value, title).
fn paint_line(g: &mut Painter, left: f32, right: f32, cy: f32, gl: &Glance, p: &Palette) {
    let (ink, dim) = inks(p);
    let mut x = left;
    if let Some(icon) = &gl.icon {
        let b = style::snap_centred(g, point(px(left + 8.0), px(cy)), 16.0, 16.0);
        icons::paint(g, b, icon);
        x += 16.0 + 5.0;
    }
    if !gl.value.is_empty() {
        let b = style::label_fit(g, px(x), px(cy), Align::Left, gl.value.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::BOLD), ink, px((right - x).max(0.0)));
        said(g, &gl.value, b);
        x = f32::from(b.right()) + 5.0;
    }
    if !gl.title.is_empty() && x < right {
        let b = style::label_fit(g, px(x), px(cy), Align::Left, gl.title.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), dim, px(right - x));
        said(g, &gl.title, b);
    }
}

/// A hue by its name, or the accent.
fn hue_of(p: &Palette, hue: Option<Hue>) -> Hsla {
    style::c(hue.map_or(p.control_highlight, |h| p.hue(h)))
}

/// Slots across: each a label over an icon over a value; their levels'
/// columns under them, on a faint ground (0 shows as nothing on it).
#[allow(clippy::too_many_arguments)]
fn paint_slots(g: &mut Painter, left: f32, right: f32, top: f32, slots: &[Slot], hue: Option<Hue>, size: Size, p: &Palette) {
    if slots.is_empty() {
        return;
    }
    let (ink, dim) = inks(p);
    let plain = style::ui_font(FontWeight::NORMAL);
    let w = (right - left) / slots.len() as f32;
    let icon_size = if size == Size::Large { 24.0 } else { 20.0 };
    let levels = slots.iter().any(|s| s.level.is_some());
    let icons = slots.iter().any(|s| s.icon.is_some());
    let row = if icons { SLOTS } else { SLOTS_PLAIN };
    let colour = hue_of(p, hue);
    let ground = style::c(olo_theme::mix(p.panel_background, p.panel_text, 0.07));
    let s = g.scale_factor();
    // Keep every column and its accessible label. On a narrow strip
    // leave space between complete times instead of drawing “10:…”.
    let mut next_label = left;
    for (i, slot) in slots.iter().enumerate() {
        let cx = left + w * (i as f32 + 0.5);
        let cell = Bounds::from_corners(point(px(left + w * i as f32), px(top)), point(px(left + w * (i + 1) as f32), px(top + slots_height(slots))));
        let width = style::text_width_app(&slot.label, style::SMALL_SIZE, &plain);
        let x = (cx - width / 2.0).max(left);
        if x >= next_label && x + width <= right {
            style::label(g, px(x), px(top + 6.0), Align::Left, slot.label.clone(), style::SMALL_SIZE, plain.clone(), dim);
            next_label = x + width + 3.0;
        }
        if let Some(icon) = &slot.icon {
            let b = style::snap_centred(g, point(px(cx), px(top + 13.0 + 10.0)), icon_size, icon_size);
            icons::paint(g, b, icon);
        }
        style::label_fit(g, px(cx), px(top + if icons { 39.0 } else { 22.0 }), Align::Center, slot.value.clone(), style::SMALL_SIZE, plain.clone(), ink, px(w));
        let mut value = slot.value.clone();
        if levels {
            // A column as wide as a finger's breadth of the slot, its
            // height the level, rounded at its top.
            let bw = ((w - 8.0).min(12.0) * s).round() / s;
            let bottom = top + row + LEVELS - 2.0;
            let full = LEVELS - 3.0;
            let track = style::snap(g, Bounds::from_corners(point(px(cx - bw / 2.0), px(bottom - full)), point(px(cx + bw / 2.0), px(bottom))));
            g.paint_quad(fill(track, ground).corner_radii(px(1.5)));
            if let Some(level) = slot.level.map(|l| l.clamp(0.0, 1.0)).filter(|l| *l > 0.0) {
                // (At least a device pixel or two: a small chance shows.)
                let h = (full * level).max(2.0 / s);
                let bar = style::snap(g, Bounds::from_corners(point(px(cx - bw / 2.0), px(bottom - h)), point(px(cx + bw / 2.0), px(bottom))));
                g.paint_quad(fill(bar, colour).corner_radii(px(1.5)));
                value = format!("{value}, {}%", (level * 100.0).round());
            }
        }
        agent::record(g, agent::Node { role: "ListItem", name: Some(slot.label.clone().into()), value: Some(value.into()), bounds: cell, enabled: true, ..Default::default() });
    }
}

/// Where `v` lies on the scale from cold (0) to warm (1), as a colour:
/// blue, teal, yellow, orange.
fn warmth(p: &Palette, t: f32) -> olo_theme::Rgba {
    let stops = [(0.0, p.hue(Hue::Blue)), (0.35, p.hue(Hue::Teal)), (0.65, p.hue(Hue::Yellow)), (1.0, p.hue(Hue::Orange))];
    let t = t.clamp(0.0, 1.0);
    for pair in stops.windows(2) {
        let ((a, ca), (b, cb)) = (pair[0], pair[1]);
        if t <= b {
            return olo_theme::mix(ca, cb, (t - a) / (b - a));
        }
    }
    stops[3].1
}

/// Spans down: each its label, its icon, its low, a bar from its low to
/// its high on the scale, its high.
#[allow(clippy::too_many_arguments)]
fn paint_spans(g: &mut Painter, left: f32, right: f32, top: f32, spans: &[Span], min: f32, max: f32, p: &Palette) {
    let (ink, dim) = inks(p);
    let plain = style::ui_font(FontWeight::NORMAL);
    let bold = style::ui_font(FontWeight::BOLD);
    // The columns: label, icon, low (to its right edge), bar, high.
    let label_w = spans.iter().map(|s| style::text_width_app(&s.label, style::SMALL_SIZE, &bold)).fold(0.0, f32::max).min(40.0) + 4.0;
    let figures = |f: &dyn Fn(&Span) -> &String| spans.iter().map(|s| style::text_width_app(f(s), style::SMALL_SIZE, &plain)).fold(0.0, f32::max);
    let (low_w, high_w) = (figures(&|s| &s.low_text), figures(&|s| &s.high_text));
    let icon_x = left + label_w;
    let low_right = icon_x + 16.0 + 4.0 + low_w;
    let (bar_left, bar_right) = (low_right + 5.0, right - high_w - 5.0);
    let range = (max - min).max(f32::EPSILON);
    let ground = style::c(olo_theme::mix(p.panel_background, p.panel_text, 0.07));
    let s = g.scale_factor();
    let thick = ((4.0 * s).round() / s).max(2.0 / s);
    for (i, span) in spans.iter().enumerate() {
        let cy = top + SPAN * (i as f32 + 0.5);
        let row = Bounds::from_corners(point(px(left), px(top + SPAN * i as f32)), point(px(right), px(top + SPAN * (i + 1) as f32)));
        style::label_fit(g, px(left), px(cy), Align::Left, span.label.clone(), style::SMALL_SIZE, bold.clone(), ink, px(label_w - 2.0));
        if let Some(icon) = &span.icon {
            let b = style::snap_centred(g, point(px(icon_x + 8.0), px(cy)), 16.0, 16.0);
            icons::paint(g, b, icon);
        }
        style::label(g, px(low_right), px(cy), Align::Right, span.low_text.clone(), style::SMALL_SIZE, plain.clone(), dim);
        style::label(g, px(right - high_w), px(cy), Align::Left, span.high_text.clone(), style::SMALL_SIZE, plain.clone(), ink);
        if bar_right > bar_left + 4.0 {
            let track = style::snap_centred(g, point(px((bar_left + bar_right) / 2.0), px(cy)), bar_right - bar_left, thick);
            g.paint_quad(fill(track, ground).corner_radii(px(thick / 2.0)));
            let at = |v: f32| ((v - min) / range).clamp(0.0, 1.0);
            let (a, b) = (at(span.low.min(span.high)), at(span.high.max(span.low)));
            let x0 = f32::from(track.left()) + a * f32::from(track.size.width);
            let x1 = (f32::from(track.left()) + b * f32::from(track.size.width)).max(x0 + thick);
            let seg = style::snap(g, Bounds::from_corners(point(px(x0), track.top()), point(px(x1), track.bottom())));
            let paint = linear_gradient(90.0, linear_color_stop(style::c(warmth(p, a)), 0.0), linear_color_stop(style::c(warmth(p, b)), 1.0));
            g.paint_quad(fill(seg, paint).corner_radii(px(thick / 2.0)));
        }
        let value = format!("{} to {}", span.low_text, span.high_text);
        agent::record(g, agent::Node { role: "ListItem", name: Some(span.label.clone().into()), value: Some(value.into()), bounds: row, enabled: true, ..Default::default() });
    }
}

/// Lines down: each its label (quiet, in a column as wide as the widest),
/// a mark in its colour, and its words as far as there's room.
fn paint_lines(g: &mut Painter, left: f32, right: f32, top: f32, lines: &[olo_protocol::glance::Line], p: &Palette) {
    let (ink, dim) = inks(p);
    let plain = style::ui_font(FontWeight::NORMAL);
    // (The labels' column no wider than half of it: the words keep room.)
    let label_w = lines.iter().map(|l| style::text_width_app(&l.label, style::SMALL_SIZE, &plain)).fold(0.0, f32::max).min((right - left) / 2.0);
    // (A ring is a little wider than a square: the words start after
    // whichever the lines have.)
    let half = if lines.iter().any(|l| l.ring) { 4.5 } else { 3.5 };
    let mark_x = left + label_w + 6.0 + half;
    let text_x = mark_x + half + 5.0;
    for (i, line) in lines.iter().enumerate() {
        let cy = top + SPAN * (i as f32 + 0.5);
        let row = Bounds::from_corners(point(px(left), px(top + SPAN * i as f32)), point(px(right), px(top + SPAN * (i + 1) as f32)));
        style::label_fit(g, px(left), px(cy), Align::Left, line.label.clone(), style::SMALL_SIZE, plain.clone(), dim, px(label_w));
        if line.ring {
            // (A to-do's: a ring of its colour, its line whole device
            // pixels wide, round a middle on one.)
            let s = g.scale_factor();
            let w = (1.5 * s).round().max(1.0) / s;
            let c = style::snap_centred(g, point(px(mark_x), px(cy)), 9.0, 9.0).center();
            let r = px(4.5 - w / 2.0);
            let mut ring = olo_interface::PathBuilder::stroke(px(w));
            ring.move_to(point(c.x + r, c.y));
            ring.arc_to(point(r, r), px(0.0), false, true, point(c.x - r, c.y));
            ring.arc_to(point(r, r), px(0.0), false, true, point(c.x + r, c.y));
            ring.close();
            if let Ok(path) = ring.build() {
                g.paint_path(path, hue_of(p, line.hue));
            }
        } else {
            let mark = style::snap_centred(g, point(px(mark_x), px(cy)), 7.0, 7.0);
            style::fill_rect(g, mark, hue_of(p, line.hue));
        }
        style::label_fit(g, px(text_x), px(cy), Align::Left, line.text.clone(), style::SMALL_SIZE, plain.clone(), if line.dim { dim } else { ink }, px((right - text_x).max(0.0)));
        agent::record(g, agent::Node { role: "ListItem", name: Some(line.text.clone().into()), value: Some(line.label.clone().into()), bounds: row, enabled: true, ..Default::default() });
    }
}

/// Narrow, beside other widgets: its icon and value on the first line, its
/// title under.
pub fn paint_cell(g: &mut Painter, r: Bounds<Pixels>, glance: &Glance) {
    let p = theme::palette();
    let (ink, dim) = inks(&p);
    let (left, right) = (f32::from(r.left()), f32::from(r.right()));
    let first = f32::from(r.top()) + 4.0 + 7.0;
    g.with_content_mask(Some(ContentMask { bounds: r }), |g| {
        let mut x = left;
        if let Some(icon) = &glance.icon {
            let b = style::snap_centred(g, point(px(left + 8.0), px(first)), 16.0, 16.0);
            icons::paint(g, b, icon);
            x += 16.0 + 4.0;
        }
        let b = style::label_fit(g, px(x), px(first), Align::Left, glance.value.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::BOLD), ink, px((right - x).max(0.0)));
        said(g, &glance.value, b);
        let b = style::label_fit(g, px(left), px(first + 15.0), Align::Left, glance.title.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), dim, px(right - left));
        said(g, &glance.title, b);
    });
}

/// In the tray, an icon's square: its icon (its value without one).
pub fn paint_tray(g: &mut Painter, r: Bounds<Pixels>, glance: &Glance) {
    match &glance.icon {
        Some(icon) => {
            let side = f32::from(r.size.width.min(r.size.height));
            let b = style::snap_centred(g, r.center(), side, side);
            icons::paint(g, b, icon);
        }
        None => {
            let (ink, _) = inks(&theme::palette());
            style::label(g, r.center().x, r.center().y, Align::Center, glance.value.clone(), 9.0, style::ui_font(FontWeight::BOLD), ink);
        }
    }
}

/// Run as app `app`'s provider (`olo_protocol::glance`: no window; Deskbar
/// starts it), until Deskbar asks for nothing or its folder goes: each
/// widget asked for made with `make` (all at once: they share what's
/// fetched) and written where Deskbar reads it, only when what it shows
/// changed; then asleep until the requests change, a path in `watched`
/// does (the app's settings, its cache: the files themselves, not their
/// folders, which change for everyone's reasons), or the time `make`
/// gave comes. One a folder at a time (a lock): a second ends at once.
///
/// `make` returns each widget's timeline by its id, and when to make them
/// again (None: when something changes).
pub fn serve(
    app: &str,
    watched: Vec<std::path::PathBuf>,
    make: impl FnMut(&[olo_protocol::glance::Request]) -> (Vec<(u32, olo_protocol::glance::Timeline)>, Option<std::time::Duration>),
) -> std::process::ExitCode {
    serve_following(app, move || watched.clone(), make)
}

/// [`serve`] for an app whose paths come and go (a store that is a
/// folder of folders: a watch of a folder tells of its items, not of
/// theirs): `follow` says which to follow, asked before each making, so
/// what is made is of paths already followed.
pub fn serve_following(
    app: &str,
    follow: impl FnMut() -> Vec<std::path::PathBuf>,
    make: impl FnMut(&[olo_protocol::glance::Request]) -> (Vec<(u32, olo_protocol::glance::Timeline)>, Option<std::time::Duration>),
) -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    olo_protocol::glance::follow_deskbar();
    // (A glance's words are the person's, in Olo's language: chosen as it
    // starts and again when the settings change, since a glance's process
    // isn't an app that follows them.)
    let settings = std::env::var_os("OLO_APP_SERVER_SETTINGS").map(std::path::PathBuf::from).unwrap_or_else(|| crate::config_dir().join("app_server.json"));
    serve_in(&olo_protocol::glance::dir(), &settings, app, follow, make)
}

/// [`serve_following`], in the folder `dir`, with the desktop's settings
/// in the file `settings`.
///
/// What wakes it is its own business only: its requests' file (which
/// goes when the folder does) and the paths it follows. Never the
/// folder: every provider writes its widgets there, and a provider
/// woken by a write there (its own too) made its widgets again for
/// each, wrote any that said when they were made, and woke the others:
/// two of them kept each other at it twelve times a second for as long
/// as Deskbar ran (2026-11-21: Calendar's read every event and asked
/// the keyring each time, a third of a processor).
fn serve_in(
    dir: &std::path::Path,
    settings: &std::path::Path,
    app: &str,
    mut follow: impl FnMut() -> Vec<std::path::PathBuf>,
    mut make: impl FnMut(&[olo_protocol::glance::Request]) -> (Vec<(u32, olo_protocol::glance::Timeline)>, Option<std::time::Duration>),
) -> std::process::ExitCode {
    use std::{collections::HashMap, os::fd::AsRawFd as _, sync::mpsc, time::Duration};

    use olo_protocol::glance::{self as g, Requests};
    if std::fs::create_dir_all(dir).is_err() {
        return std::process::ExitCode::FAILURE;
    }
    let Ok(lock) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(g::lock_path(dir, app)) else { return std::process::ExitCode::FAILURE };
    // SAFETY: flock on a file this holds open.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return std::process::ExitCode::SUCCESS;
    }
    let _ = std::fs::write(g::lock_path(dir, app), std::process::id().to_string());
    let (tx, rx) = mpsc::channel::<()>();
    let requests = g::requests_path(dir, app);
    let tx = std::sync::Mutex::new(tx);
    let changed_at = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut chosen_for: Option<Option<std::time::SystemTime>> = None;
    let always = [requests.clone(), settings.to_path_buf()];
    let watch = olo_kit_base::watch::watch(always.iter().cloned().chain(follow()), move |_| {
        let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(());
    });
    // What each widget's file says now (what it shows: when it was made
    // is no news to anyone).
    let mut written: HashMap<u32, Vec<g::Entry>> = HashMap::new();
    loop {
        if !dir.is_dir() {
            break;
        }
        let asked: Requests = std::fs::read(&requests).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if asked.widgets.is_empty() {
            break;
        }
        let now = changed_at(settings);
        if chosen_for != Some(now) {
            crate::words::choose();
            chosen_for = Some(now);
        }
        // (What it follows, as it is now: only what differs from before
        // is looked at. Before the making, so that what changes after it
        // read is told.)
        if let Some(w) = &watch {
            w.set(always.iter().cloned().chain(follow()));
        }
        let (made, again) = make(&asked.widgets);
        for (id, timeline) in made {
            let path = g::content_path(dir, id);
            // (Written again too if its file has gone: a Deskbar that
            // cleared the folder reads what is there.)
            if (written.get(&id) != Some(&timeline.entries) || !path.exists()) && g::write_json(&path, &timeline).is_ok() {
                written.insert(id, timeline.entries);
            }
        }
        written.retain(|id, _| asked.widgets.iter().any(|r| r.widget == *id));
        // Asleep until something changes (a burst of changes at once: one
        // look, a moment after the first).
        let woke = match again {
            Some(d) => rx.recv_timeout(d).map_err(|e| matches!(e, mpsc::RecvTimeoutError::Disconnected)),
            None => rx.recv().map_err(|_| true),
        };
        if woke == Err(true) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        while rx.try_recv().is_ok() {}
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use olo_protocol::glance::{Body, Glance, Slot, Span};

    use super::*;

    #[test]
    fn a_provider_changes_clocks_with_deskbar() {
        use std::{io::{BufRead, BufReader, Write}, os::unix::net::UnixListener, time::Duration};
        use olo_protocol::glance as g;

        const CHILD: &str = "OLO_TEST_GLANCE_CLOCK";
        if std::env::var_os(CHILD).is_none() {
            let root = crate::test_dir::new("clk");
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "glance::tests::a_provider_changes_clocks_with_deskbar", "--nocapture"])
                .env(CHILD, root.path())
                .env("OLO_SOCKET", root.path().join("s"))
                .env_remove("OLO_LANGUAGE")
                .env("TZ", "UTC")
                .output()
                .unwrap();
            assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"), "{result:?}");
            return;
        }

        let root = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        let server = UnixListener::bind(root.join("s")).unwrap();
        std::thread::spawn(move || {
            for h24 in [true, false] {
                let (mut stream, _) = server.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let mut settings = olo_protocol::Settings { language: "ja".into(), ..Default::default() };
                settings.clock.twenty_four_hour = h24;
                writeln!(stream, "{}", serde_json::to_string(&olo_protocol::Reply::Settings { settings }).unwrap()).unwrap();
            }
        });
        let file = root.join("settings");
        let requests = g::requests_path(&root, "test");
        let widget = g::Request { widget: 1, kind: "clock".into(), options: Default::default(), size: Default::default() };
        g::write_json(&requests, &g::Requests { widgets: vec![widget] }).unwrap();
        let mut rows = Vec::new();
        let status = serve_in(&root, &file, "test", Vec::new, |_| {
            rows.push(crate::when::time(1_797_175_269, crate::when::twenty_four_hour()));
            match rows.len() {
                1 => std::fs::write(&file, "changed").unwrap(),
                2 => g::write_json(&requests, &g::Requests::default()).unwrap(),
                _ => panic!("the provider did not stop"),
            }
            (vec![], Some(Duration::ZERO))
        });
        assert_eq!(status, std::process::ExitCode::SUCCESS);
        assert_eq!(rows, ["15:21", "午後3:21"]);
    }

    /// A card's picture (a screenshot's) stands on the card clear of its
    /// buttons at every size, with text or without, whatever the
    /// picture's shape (a strip's middle shows: never a sliver, never
    /// wider than its share of the card), and leaves its words room.
    #[test]
    fn a_cards_picture_stands_clear_of_its_buttons() {
        use olo_protocol::notifications::{CardPicture, FileId};
        let r = Bounds::new(point(px(0.0), px(40.0)), olo_interface::size(px(172.0), px(120.0)));
        let picture = |size| CardPicture { image: "/p/s.png".into(), image_id: FileId(1, 2, 3), size, file: "/p/s.png".into(), file_id: FileId(1, 2, 3) };
        for size in [Size::Small, Size::Medium, Size::Large] {
            for preview in [false, true] {
                for shape in [Some((2560, 1600)), Some((1200, 20)), Some((20, 1200)), Some((0, 0)), None] {
                    let (face, buttons) = inbox_laid(r, 3, preview, size, 11.0, false, true).unwrap();
                    let place = inbox_picture_laid(r, 3, preview, size, 11.0, false, true, &picture(shape)).unwrap();
                    let said = format!("{size:?}, text {preview}, {shape:?}: {place:?}");
                    assert!(place.left() >= face.left() + px(INBOX_IN) && place.right() <= face.right() - px(INBOX_IN) && place.top() > face.top() && place.bottom() < face.bottom(), "{said}");
                    assert!(buttons.iter().all(|(_, b)| !b.intersects(&place)), "{said}");
                    let (w, h) = (f32::from(place.size.width), f32::from(place.size.height));
                    assert!(h >= 15.0 && w >= (h * 0.75).floor() && w <= f32::from(face.size.width) * INBOX_PICTURE_SHARE + 0.5, "{said}");
                    // (Its words: from after the dot to the picture, half the card at least.)
                    let words = f32::from(place.left() - face.left()) - INBOX_IN - INBOX_DOT * 2.0 - 5.0 - INBOX_PICTURE_GAP;
                    assert!(words >= if size == Size::Small { 40.0 } else { f32::from(face.size.width) / 2.0 - 4.0 }, "{said}: {words} points of words");
                }
            }
        }
        // (With no card there is none.)
        assert!(inbox_picture_laid(r, 0, true, Size::Medium, 11.0, false, false, &picture(None)).is_none());
    }

    /// Previous's and Next's marks stand on the card's inner margin, a
    /// point and a half left of their places' centres, 22 points apart as
    /// their places are; every other mark is centred in its place.
    #[test]
    fn the_foots_left_marks_stand_on_the_cards_margin() {
        let b = Bounds::new(point(px(10.0), px(50.0)), olo_interface::size(px(22.0), px(20.0)));
        let next = Bounds::new(point(px(32.0), px(50.0)), olo_interface::size(px(22.0), px(20.0)));
        assert_eq!(inbox_mark_place(InboxPart::Previous, b).center().x, b.center().x - px(INBOX_NAV_INK));
        assert_eq!(inbox_mark_place(InboxPart::Next, next).center().x - inbox_mark_place(InboxPart::Previous, b).center().x, px(22.0));
        for part in [InboxPart::ClearAll, InboxPart::Snooze, InboxPart::Dismiss] {
            assert_eq!(inbox_mark_place(part, b), b, "{part:?} moved");
        }
    }

    /// A foot tip's anchor: as wide as the tip, centred on its button where
    /// the row has room, kept 4 points inside the row where it hasn't, and
    /// low enough that the tip (the platform's 4 points under its anchor)
    /// starts 2 points under the stack's peek.
    #[test]
    fn a_foot_tip_is_centred_on_its_button_under_the_stack() {
        let row = Bounds::new(point(px(0.0), px(100.0)), olo_interface::size(px(172.0), px(160.0)));
        let (card, buttons) = inbox_laid(row, 3, true, Size::Medium, 8.0, false, true).expect("a card");
        let place = |p: InboxPart| buttons.iter().find(|(q, _)| *q == p).map(|(_, b)| *b).unwrap();
        let peek_bottom = f32::from(card.bottom()) + INBOX_UNDER as f32 * INBOX_PEEK;
        // Clear All, mid-card: centred on it.
        let all = place(InboxPart::ClearAll);
        let a = inbox_tip_anchor(row, all, 120.0, true, Size::Medium);
        assert_eq!(a.size.width, px(120.0));
        assert!((f32::from(a.center().x) - f32::from(all.center().x)).abs() < 0.01, "not centred on its button: {a:?} for {all:?}");
        assert!((f32::from(a.bottom()) + 4.0 - (peek_bottom + 2.0)).abs() < 0.01, "the tip's top isn't 2 points under the peek");
        // Snooze, at the right: in from the row's end, not past it.
        let a = inbox_tip_anchor(row, place(InboxPart::Snooze), 130.0, true, Size::Medium);
        assert_eq!(a.right(), row.right() - px(4.0));
        // Previous, at the left, with a wide tip: in from the row's start.
        let a = inbox_tip_anchor(row, place(InboxPart::Previous), 100.0, true, Size::Medium);
        assert_eq!(a.left(), row.left() + px(4.0));
    }

    /// Clear All on an inbox's card: there for a stack with more than one
    /// unpinned notification, 12 pt left of Snooze's slot in its own fixed
    /// place on every card (notification or waiting, so a waiting card
    /// arriving on top never moves Clear All under a pointer resting on
    /// Snooze), the other buttons where they were; not on the small card,
    /// not where the card is too narrow for it beside Previous and Next,
    /// not for one unpinned notification beside pinned or waiting cards;
    /// and the post-clear receipt keeps the card height with Undo clear of
    /// Clear All's old slot.
    #[test]
    fn clear_all_stands_left_of_snooze_where_a_stack_has_notifications() {
        use olo_protocol::notifications::InboxCard;
        let note = |id: u32, attention: bool, pinned: bool| InboxCard {
            id,
            app: "Rex".into(),
            title: "Agent finished".into(),
            attention,
            pinned,
            instance: if attention { 0 } else { u64::from(id) },
            ..InboxCard::default()
        };
        assert!(!inbox_clears_all(&[]));
        assert!(!inbox_clears_all(&[note(1, false, false)]), "one: its ×");
        assert!(!inbox_clears_all(&[note(1, true, false), note(2, false, false)]), "one notification and what waits in an app");
        assert!(!inbox_clears_all(&[note(1, false, true), note(2, false, false)]), "one pinned and one ordinary: only one clearable");
        assert!(!inbox_clears_all(&[note(1, false, true), note(2, false, true)]), "two pinned: none clearable");
        assert!(inbox_clears_all(&[note(1, false, false), note(2, false, false)]));
        assert!(inbox_clears_all(&[note(1, false, true), note(2, false, false), note(3, false, false)]), "pinned plus two ordinary");
        assert!(inbox_clears_all(&[note(1, true, false), note(2, false, false), note(3, false, false)]));
        // Older producer that omitted pin metadata (`instance == 0`): Clear All withheld (Astra 17).
        let legacy = |id: u32| InboxCard { id, app: "Rex".into(), title: "Old".into(), attention: false, pinned: false, instance: 0, ..InboxCard::default() };
        assert!(!inbox_clears_all(&[legacy(1), legacy(2)]), "older service without pin metadata must not offer Clear All");
        assert!(!inbox_clears_all(&[legacy(1), note(2, false, false), note(3, false, false)]), "any legacy card without pin metadata withholds Clear All");

        assert_eq!(inbox_clear_all_label(2, false), "Clear Both Notifications");
        assert_eq!(inbox_clear_all_label(3, false), "Clear All 3 Notifications");
        // Its tip says it as a sentence, as the Inbox's other tips are.
        assert_eq!(inbox_clear_all_tip(6, false), "Clear all 6 notifications");
        assert_eq!(inbox_clear_all_tip(2, false), "Clear both notifications");
        assert_eq!(inbox_clear_all_tip(3, true), "Clear 3 notifications");
        assert_eq!(inbox_clear_all_label(2, true), "Clear 2 Notifications");
        assert_eq!(inbox_clear_all_label(3, true), "Clear 3 Notifications");

        assert_eq!(inbox_kept_label(&[]), None);
        assert_eq!(inbox_kept_label(&[note(1, false, true)]).as_deref(), Some("1 pinned"));
        assert_eq!(inbox_kept_label(&[note(1, false, true), note(2, false, true)]).as_deref(), Some("2 pinned"));
        assert_eq!(inbox_kept_label(&[note(1, true, false)]).as_deref(), Some("1 waiting"));
        assert_eq!(inbox_kept_label(&[note(1, true, false), note(2, true, false)]).as_deref(), Some("2 waiting"));
        assert_eq!(inbox_kept_label(&[note(1, false, true), note(2, true, false)]).as_deref(), Some("2 kept"));

        let row = |width: f32| Bounds::new(point(px(0.0), px(0.0)), olo_interface::size(px(width), px(120.0)));
        let laid = |width: f32, cards: usize, size: Size, waiting: bool, all: bool| inbox_laid(row(width), cards, true, size, 12.0, waiting, all).unwrap().1;
        let at = |buttons: &[(InboxPart, Bounds<Pixels>)], part: InboxPart| buttons.iter().find(|(p, _)| *p == part).map(|(_, b)| *b);
        let (bw, _) = INBOX_BUTTON;

        // Without it: the buttons exactly where they were.
        let before = laid(172.0, 3, Size::Medium, false, false);
        assert_eq!(before.iter().map(|(p, _)| *p).collect::<Vec<_>>(), [InboxPart::Previous, InboxPart::Next, InboxPart::Snooze, InboxPart::Dismiss]);
        // With it: the same four in the same places, and Clear All on the card's centre line, on their line.
        let with = laid(172.0, 3, Size::Medium, false, true);
        for (part, b) in &before {
            assert_eq!(at(&with, *part), Some(*b), "{part:?} moved");
        }
        let (all, snooze, dismiss, next) =
            (at(&with, InboxPart::ClearAll).unwrap(), at(&with, InboxPart::Snooze).unwrap(), at(&with, InboxPart::Dismiss).unwrap(), at(&with, InboxPart::Next).unwrap());
        let (card_172, _) = inbox_laid(row(172.0), 3, true, Size::Medium, 12.0, false, true).unwrap();
        assert_eq!(all.center().x, card_172.center().x, "on the card's centre line");
        assert!(f32::from(snooze.left() - all.right()) >= INBOX_ALL_APART && f32::from(all.left() - next.right()) >= INBOX_ALL_APART, "apart from both pairs");
        assert_eq!((all.top(), all.size), (snooze.top(), snooze.size));
        // The foot's outer marks on the card's inner margin: Previous's
        // plate and Dismiss's as far out as each other.
        let previous = at(&with, InboxPart::Previous).unwrap();
        assert_eq!(f32::from(previous.left() - card_172.left()), INBOX_FOOT_OUT);
        assert_eq!(f32::from(card_172.right() - dismiss.right()), INBOX_FOOT_OUT);
        // Every button keeps the same distance from the card's right edge on
        // every kind of card: on a waiting card Dismiss's slot stays empty,
        // Snooze/Later keeps Snooze's exact slot, and Clear All stays on
        // the card's centre line.
        let (card_with, _) = inbox_laid(row(172.0), 3, true, Size::Medium, 12.0, false, true).unwrap();
        let (card_wait, waits) = inbox_laid(row(172.0), 3, true, Size::Medium, 12.0, true, true).unwrap();
        let (card_wait_solo, waits_solo) = inbox_laid(row(172.0), 1, true, Size::Medium, 12.0, true, false).unwrap();
        let (card_note_solo, note_solo) = inbox_laid(row(172.0), 1, true, Size::Medium, 12.0, false, false).unwrap();
        assert_eq!(waits.iter().map(|(p, _)| *p).collect::<Vec<_>>(), [InboxPart::Previous, InboxPart::Next, InboxPart::ClearAll, InboxPart::Snooze]);
        let waits_all = at(&waits, InboxPart::ClearAll).unwrap();
        let waits_later = at(&waits, InboxPart::Snooze).unwrap();
        assert_eq!(card_wait.right() - waits_all.right(), card_with.right() - all.right(), "Clear All distance from right edge invariant");
        assert_eq!(card_wait.right() - waits_later.right(), card_with.right() - snooze.right(), "Snooze/Later distance from right edge invariant");
        assert_eq!(card_wait_solo.right() - at(&waits_solo, InboxPart::Snooze).unwrap().right(), card_with.right() - snooze.right());
        assert_eq!(card_note_solo.right() - at(&note_solo, InboxPart::Snooze).unwrap().right(), card_with.right() - snooze.right());
        assert_eq!(card_note_solo.right() - at(&note_solo, InboxPart::Dismiss).unwrap().right(), card_with.right() - dismiss.right());
        assert_eq!(waits_all.center().x, card_wait.center().x, "on the centre line on waiting cards too");
        assert_eq!(at(&waits, InboxPart::Dismiss), None, "Dismiss slot empty on waiting cards");
        assert_eq!(inbox_vacant_dismiss(row(172.0), 3, true, Size::Medium, 12.0, true), Some(dismiss), "vacant Dismiss slot matches notification Dismiss rect");
        assert_eq!(inbox_vacant_dismiss(row(172.0), 3, true, Size::Medium, 12.0, false), None);
        assert_eq!(inbox_vacant_dismiss(row(172.0), 0, true, Size::Medium, 12.0, true), None);
        assert!(!waits_all.contains(&snooze.center()), "stationary pointer on Snooze must not land on Clear All");
        // Small card also keeps Snooze in its own slot on waiting cards.
        let (card_sm_n, sm_n) = inbox_laid(row(172.0), 2, true, Size::Small, 12.0, false, true).unwrap();
        let (card_sm_w, sm_w) = inbox_laid(row(172.0), 2, true, Size::Small, 12.0, true, true).unwrap();
        assert_eq!(card_sm_w.right() - at(&sm_w, InboxPart::Snooze).unwrap().right(), card_sm_n.right() - at(&sm_n, InboxPart::Snooze).unwrap().right());
        assert_eq!(inbox_vacant_dismiss(row(172.0), 2, true, Size::Small, 12.0, true), at(&sm_n, InboxPart::Dismiss));
        // Receipt card keeps exact card bounds & height, with Undo inset by
        // `INBOX_IN` on both right and bottom (matching header counter edge)
        // and clear of Clear All's old slot in English.
        let (receipt_card, undo) = inbox_receipt_laid(row(172.0), true, Size::Medium, 12.0);
        assert_eq!(receipt_card, card_with);
        assert_eq!(f32::from(receipt_card.right() - undo.right()), INBOX_IN, "Undo right edge aligned with content inset");
        assert_eq!(f32::from(receipt_card.bottom() - undo.bottom()), INBOX_IN, "Undo bottom edge aligned with content inset");
        assert!(undo.left() > all.right(), "a second click where Clear All stood must not hit Undo");
        let empty_inbox = Glance { body: Some(Body::Inbox { cards: vec![], snooze_minutes: 15, preview: true }), ..Default::default() };
        let full_inbox = Glance { body: Some(Body::Inbox { cards: vec![note(1, false, false)], snooze_minutes: 15, preview: true }), ..Default::default() };
        assert_eq!(
            height_for(Some(&empty_inbox), Size::Medium, Inbox { receipt: Some(InboxReceipt::Cleared { count: 3, undoing: false }), ..Default::default() }),
            height(Some(&full_inbox), Size::Medium)
        );
        assert_eq!(inbox_height_for(true, true, Size::Medium), height(Some(&full_inbox), Size::Medium));
        assert_eq!(inbox_height_for(false, true, Size::Medium), LINE + PAD);
        assert_eq!(height(Some(&empty_inbox), Size::Medium), LINE + PAD);
        // The small card is one line: never. A card too narrow for it beside Previous and Next: left out, the rest as they were.
        assert_eq!(at(&laid(172.0, 3, Size::Small, false, true), InboxPart::ClearAll), None);
        // (The least card it fits: both pairs, it, and the gaps either side.)
        let narrow = 2.0 * 6.0 + 2.0 * (INBOX_FOOT_OUT + bw * 2.0 + INBOX_ALL_APART) + bw - 1.0;
        assert_eq!(laid(narrow, 3, Size::Medium, false, true).iter().map(|(p, _)| *p).collect::<Vec<_>>(), [InboxPart::Previous, InboxPart::Next, InboxPart::Snooze, InboxPart::Dismiss]);
        assert!(at(&laid(narrow + 1.0, 3, Size::Medium, false, true), InboxPart::ClearAll).is_some());
        // The arrows 8 points tall at every scale from 1.5× (the same 16
        // pixels at all three had been 10.7 points at 1.5×), as tall as
        // the clock's box or less; the clock's hands at 1.5× longer than
        // their stroke, each clear of the rim and of each other.
        for s in [1.5f32, 1.75, 2.0] {
            let (ah, aw) = chevron_box(s);
            assert!((ah / s - 8.0).abs() <= 0.5 / s && (aw / s - 4.5).abs() <= 0.5 / s, "{s}: {ah} × {aw}");
            let (sw, m) = foot_metrics(s);
            assert!(ah <= m, "{s}: taller than the clock");
            let (minute, hour) = clock_hands(m, sw);
            assert!(minute >= sw + 2.0 && hour >= sw + 1.0, "{s}: hands {minute}, {hour} clot in a stroke of {sw}");
            assert!(minute <= m / 2.0 - sw - 1.0, "{s}: the minute hand into the rim");
        }
        // By name, as Deskbar's hits and agents have it.
        assert_eq!(InboxPart::named("Clear All"), Some(InboxPart::ClearAll));
        assert_eq!(InboxPart::named("Undo"), Some(InboxPart::Undo));
    }

    /// Undo fits its translated label without truncation in every catalog
    /// (Astra 25: Dutch "Ongedaan maken", German "Widerrufen"), and Russian
    /// preserves the "all" distinction for 21 (Astra 26). Reads catalog files
    /// directly without mutating the process-global language so parallel tests
    /// stay isolated.
    #[test]
    fn undo_fits_all_catalogs_and_russian_plural_keeps_all() {
        let row = Bounds::new(point(px(0.0), px(0.0)), olo_interface::size(px(172.0), px(120.0)));
        let plain = style::ui_font(FontWeight::NORMAL);
        let words_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/words");
        let lookup = |text: &str, key: &str| -> Option<String> {
            for block in text.split("\n\n") {
                let mut lines = block.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#'));
                if lines.next() == Some(key) {
                    return lines.next().map(str::to_owned);
                }
            }
            None
        };
        for lang in &olo_kit_base::words::LANGUAGES {
            let label = if lang.code == "en" {
                "Undo".to_owned()
            } else {
                let text = std::fs::read_to_string(words_dir.join(format!("{}.txt", lang.code))).unwrap();
                lookup(&text, "Undo").unwrap_or_else(|| panic!("{}: missing Undo translation", lang.code))
            };
            let tw = style::text_width_app(&label, style::DETAIL_SIZE, &plain);
            for sz in [Size::Small, Size::Medium, Size::Large] {
                let (card, undo) = inbox_receipt_laid_for(row, true, sz, 12.0, &label);
                let inner_w = f32::from(undo.size.width) - 8.0;
                assert!(inner_w >= tw, "{}: {sz:?} Undo label {label:?} ({tw:.1} pt) truncated in {inner_w:.1} pt", lang.code);
                assert!(undo.left() >= card.left(), "{}: Undo escaped left edge of card", lang.code);
            }
        }
        // Russian 21 (Slavic `one` form) still distinguishes Clear All from partial Clear.
        let ru = std::fs::read_to_string(words_dir.join("ru.txt")).unwrap();
        let all_one = lookup(&ru, "Clear All {n} Notifications").unwrap();
        let some_one = lookup(&ru, "Clear {n} Notifications").unwrap();
        assert_ne!(all_one, some_one, "Russian `one` form (used for 21) must distinguish all vs partial: {all_one:?}");
        assert!(all_one.contains("все"), "Russian all `one` form should say все: {all_one:?}");
    }

    #[test]
    fn heights_follow_what_it_has() {
        let mut gl = Glance { value: "44°".into(), ..Glance::default() };
        assert_eq!(height(None, Size::Small), LINE);
        assert_eq!(height(Some(&gl), Size::Small), LINE, "small: one line, whatever it has");
        assert_eq!(height(Some(&gl), Size::Medium), PAD + HEAD + PAD);
        assert_eq!(height(None, Size::Medium), height(Some(&gl), Size::Medium), "not come yet: as tall as its headline");
        gl.note = Some("Rain stopping in 34 minutes".into());
        gl.body = Some(Body::Slots { slots: vec![Slot { label: "14".into(), icon: Some("weather".into()), ..Slot::default() }; 6], hue: None });
        assert_eq!(height(Some(&gl), Size::Medium), PAD + HEAD + NOTE + SLOTS + PAD);
        gl.body = Some(Body::Slots { slots: vec![Slot { level: Some(0.4), icon: Some("weather".into()), ..Slot::default() }; 6], hue: None });
        assert_eq!(height(Some(&gl), Size::Large), PAD + HEAD_LARGE + NOTE + SLOTS + LEVELS + PAD);
        // No icon among them: the label over the value.
        gl.body = Some(Body::Slots { slots: vec![Slot { label: "14".into(), value: "17".into(), level: Some(0.6), ..Slot::default() }; 6], hue: None });
        assert_eq!(height(Some(&gl), Size::Medium), PAD + HEAD + NOTE + SLOTS_PLAIN + LEVELS + PAD);
        gl.note = None;
        gl.body = Some(Body::Spans { spans: vec![Span::default(); 7], min: 0.0, max: 1.0 });
        assert_eq!(height(Some(&gl), Size::Medium), PAD + HEAD + 2.0 + 7.0 * SPAN + PAD);
        gl.body = Some(Body::Lines { lines: vec![olo_protocol::glance::Line::default(); 5] });
        assert_eq!(height(Some(&gl), Size::Medium), PAD + HEAD + 2.0 + 5.0 * SPAN + PAD);
        assert_eq!(height(Some(&gl), Size::Small), LINE);
        // A plain headline: a line of ordinary words, and its detail's
        // under it where it has one; the same at every size but Small.
        gl.plain = true;
        assert_eq!(height(Some(&gl), Size::Medium), PAD + HEAD_PLAIN + 2.0 + 5.0 * SPAN + PAD);
        assert_eq!(height(Some(&gl), Size::Large), height(Some(&gl), Size::Medium));
        gl.detail = "Today · Room 2".into();
        gl.body = None;
        assert_eq!(height(Some(&gl), Size::Medium), PAD + HEAD_PLAIN + HEAD_PLAIN_DETAIL + PAD);
        assert_eq!(height(Some(&gl), Size::Small), LINE);
    }

    #[test]
    fn warmth_runs_blue_to_orange() {
        let p = theme::palette();
        assert_eq!(warmth(&p, 0.0), p.hue(Hue::Blue));
        assert_eq!(warmth(&p, 1.0), p.hue(Hue::Orange));
        assert_eq!(warmth(&p, 2.0), p.hue(Hue::Orange), "past the end: the end's");
    }

    /// A provider makes its widgets when it is asked and when a path of
    /// its own changes, and writes one only when what it shows changed:
    /// not for anything else written in the folder (its own widgets,
    /// another provider's widgets and requests), nor for a file beside
    /// one it follows; and it ends when it is asked for nothing.
    #[test]
    fn a_provider_wakes_for_its_own_business_only() {
        use std::{
            os::unix::fs::MetadataExt as _,
            sync::mpsc,
            time::{Duration, Instant},
        };

        use olo_protocol::glance::{self as g, Entry, Request, Requests, Timeline};
        const PROVIDER_HANG_GUARD: Duration = Duration::from_secs(75);
        let root = crate::test_dir::new("glance-serve-");
        let dir = root.path().join("glance");
        std::fs::create_dir_all(&dir).unwrap();
        let (own, settings) = (root.path().join("own.json"), root.path().join("app_server.json"));
        std::fs::write(&own, "1").unwrap();
        std::fs::write(&settings, "{}").unwrap();
        let ask = |widgets: Vec<u32>| {
            let widgets = widgets.into_iter().map(|widget| Request { widget, kind: "k".into(), options: Default::default(), size: Default::default() }).collect();
            g::write_json(&g::requests_path(&dir, "test"), &Requests { widgets }).unwrap();
        };
        ask(vec![7]);
        let file = g::content_path(&dir, 7);
        let other = g::content_path(&dir, 9);
        // The provider can make a timeline without writing it. Listen for both
        // changes before the provider starts so we also see the first write.
        let (made_one, callbacks) = mpsc::channel();
        let (wrote, changes) = mpsc::channel();
        let _watch = olo_kit_base::watch::watch([file.clone(), other.clone()], move |_| {
            let _ = wrote.send(());
        })
        .expect("watch the two widget files");
        let (finished, exit) = mpsc::channel();
        let served = {
            let (dir, settings, own) = (dir.clone(), settings.clone(), own.clone());
            std::thread::spawn(move || {
                let mut inputs = Vec::new();
                let status = serve_in(
                    &dir,
                    &settings,
                    "test",
                    || vec![own.clone()],
                    |asked| {
                        // Only the time changes. Each widget still shows 44°.
                        let n = inputs.len() as i64;
                        let widgets = asked.iter().map(|r| r.widget).collect::<Vec<_>>();
                        inputs.push((std::fs::read_to_string(&own).unwrap(), std::fs::read_to_string(&settings).unwrap(), widgets));
                        let _ = made_one.send(());
                        let entries = vec![Entry { from: 0, glance: Glance { value: "44°".into(), ..Glance::default() } }];
                        (asked.iter().map(|r| (r.widget, Timeline { made: n, entries: entries.clone() })).collect(), None)
                    },
                );
                let _ = finished.send(status);
                inputs
            })
        };
        let next = || callbacks.recv_timeout(PROVIDER_HANG_GUARD).expect("provider to make the requested widgets");
        let written = |path: &std::path::Path| {
            let deadline = Instant::now() + PROVIDER_HANG_GUARD;
            while !path.exists() {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() || changes.recv_timeout(left).is_err() {
                    assert!(path.exists(), "provider hang guard expired waiting for {}", path.display());
                    break;
                }
            }
        };
        next();
        written(&file);
        let first = std::fs::File::open(&file).unwrap();
        // Spread unrelated writes over a burst while the provider watches.
        for n in 0..20 {
            g::write_json(&g::content_path(&dir, 8), &Timeline { made: n, ..Default::default() }).unwrap();
            g::write_json(&g::requests_path(&dir, "other"), &Requests::default()).unwrap();
            std::fs::write(root.path().join("someone-elses.json"), n.to_string()).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        // Replace each input in one step so a callback sees the whole file.
        let replace = |path: &std::path::Path, value: &str| {
            let tmp = path.with_extension("new");
            std::fs::write(&tmp, value).unwrap();
            std::fs::rename(tmp, path).unwrap();
        };
        replace(&own, "2");
        next();
        replace(&settings, "{ }");
        next();
        // By the third callback the provider has finished any writes from
        // the second. Keep the first file open so its inode cannot be reused.
        assert_eq!(std::fs::metadata(&file).unwrap().ino(), first.metadata().unwrap().ino(), "rewrote an unchanged widget");
        drop(first);
        // Its file gone (a Deskbar that cleared the folder): there again
        // at the next making.
        std::fs::remove_file(&file).unwrap();
        replace(&own, "3");
        next();
        written(&file);
        // Asked for another widget: made for it.
        ask(vec![7, 9]);
        next();
        written(&other);
        // Asked for nothing: it ends.
        ask(vec![]);
        assert_eq!(exit.recv_timeout(PROVIDER_HANG_GUARD).expect("provider to exit after the last request was removed"), std::process::ExitCode::SUCCESS);
        let inputs = served.join().unwrap();
        assert_eq!(
            inputs,
            [
                // Provider file, desktop settings and requested widgets, in call order.
                ("1".into(), "{}".into(), vec![7]),
                ("2".into(), "{}".into(), vec![7]),
                ("2".into(), "{ }".into(), vec![7]),
                ("3".into(), "{ }".into(), vec![7]),
                ("3".into(), "{ }".into(), vec![7, 9]),
            ]
        );
    }
}
