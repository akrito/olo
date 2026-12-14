//! A banner: news to be seen at once, not read in a status line ("This
//! step is done"): a box across its column tinted for what it says
//! (green, red), a large round mark (a check, a cross), a bold title, a
//! line under it, and on its right what to do next (a `KeyHint`, a
//! button). For views whose outcome matters more than a mark beside a
//! sentence says: the palm trainer's finished step. Agents read it as a
//! "Status" node named by its title, its line the value.
//!
//! Of what is to be known rather than an outcome, a note (the panel's
//! own quiet colours, the "info" icon) or a warning (true amber, the
//! "warning" icon, its title in the warning's ink: never told by the
//! colour alone). [`Banner::inline`] is one among other content (a
//! pin's callout): its words at the text's size, wrapped whole, as tall
//! as they take.

use olo_interface::{Bounds, Element, Hsla, IntoElement, Painter, ParentElement as _, PathBuilder, Pixels, SharedString, Styled as _, agent, canvas, div, point, px};
use olo_kit_base::metrics as m;
use olo_theme::Rgba;

use crate::{icons, style, theme, widgets::StringView};

/// What a banner (or a mark) says: it went well, or it didn't; or a note,
/// or a warning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tone {
    Success,
    Failure,
    Note,
    Warning,
}

/// True amber: a warning's frame (its title in the palette's warning ink,
/// made readable on its fill), and the fill of the warning's triangle
/// ([`warning_mark`](super::warning_mark)). One colour in every look, light
/// and dark: the palette's `warning` is another, an ink each look makes to
/// be read as text on its panels.
pub const WARNING_AMBER: Rgba = [0xE3, 0xA0, 0x08, 0xFF];

impl Tone {
    fn ink(self, p: &olo_theme::Palette) -> Hsla {
        style::c(match self {
            Tone::Success => p.success,
            Tone::Failure => p.failure,
            Tone::Warning => WARNING_AMBER,
            Tone::Note => p.shade(p.panel_background, 1.22),
        })
    }

    /// The fill of a note's and a warning's banner, and of an inline one of
    /// any tone: the panel lifted a step, lighter in either look, neutral,
    /// the tone said by its frame, its mark and (a warning's) its title's
    /// ink. (A tint of amber or red on the panel read khaki and pink; the
    /// panel a shade darker sank into it by night. A success's and a
    /// failure's banner across a view keep their tint, as they always were.)
    pub fn fill(self, p: &olo_theme::Palette) -> Rgba {
        let lift = if p.mode == olo_theme::ThemeMode::Dark { 0.06 } else { 0.4 };
        olo_theme::mix(p.panel_background, olo_theme::WHITE, lift)
    }

    /// The ink of its title on [`Self::fill`]: the warning's for a warning,
    /// else the panel's text; readable on it (4.5:1) either way.
    pub fn title_ink(self, p: &olo_theme::Palette) -> Rgba {
        let base = if self == Tone::Warning { p.warning } else { p.panel_text };
        olo_theme::readable(base, self.fill(p), 4.5)
    }

    /// The ink of its words under the title, on [`Self::fill`].
    pub fn words_ink(self, p: &olo_theme::Palette) -> Rgba {
        olo_theme::readable(p.panel_text, self.fill(p), 4.5)
    }

    /// The icon a note's and a warning's mark is (alerts' own).
    fn icon(self) -> Option<&'static str> {
        match self {
            Tone::Note => Some("info"),
            Tone::Warning => Some("warning"),
            Tone::Success | Tone::Failure => None,
        }
    }
}

/// A round mark `d` points across centred in `b`: a white check on green
/// for success, a cross on red for failure; a note's and a warning's, the
/// alerts' "info" and "warning" icons.
pub fn verdict_mark(g: &mut Painter, b: Bounds<Pixels>, tone: Tone, d: f32, p: &olo_theme::Palette) {
    let c = b.center();
    if let Some(icon) = tone.icon() {
        icons::paint(g, Bounds::centered_at(c, olo_interface::size(px(d), px(d))), icon);
        return;
    }
    let mut disc = PathBuilder::fill();
    for k in 0..=48 {
        let t = k as f32 / 48.0 * std::f32::consts::TAU;
        let pt = point(c.x + px(d / 2.0 * t.cos()), c.y + px(d / 2.0 * t.sin()));
        if k == 0 { disc.move_to(pt) } else { disc.line_to(pt) }
    }
    disc.close();
    if let Ok(path) = disc.build() {
        g.paint_path(path, tone.ink(p));
    }
    let mut path = PathBuilder::stroke(px((d / 8.0).max(1.5)));
    let k = d / 2.0;
    if tone == Tone::Success {
        path.move_to(point(c.x - px(k * 0.45), c.y + px(k * 0.02)));
        path.line_to(point(c.x - px(k * 0.12), c.y + px(k * 0.36)));
        path.line_to(point(c.x + px(k * 0.48), c.y - px(k * 0.34)));
    } else {
        path.move_to(point(c.x - px(k * 0.36), c.y - px(k * 0.36)));
        path.line_to(point(c.x + px(k * 0.36), c.y + px(k * 0.36)));
        path.move_to(point(c.x + px(k * 0.36), c.y - px(k * 0.36)));
        path.line_to(point(c.x - px(k * 0.36), c.y + px(k * 0.36)));
    }
    if let Ok(path) = path.build() {
        g.paint_path(path, olo_interface::white());
    }
}

/// A banner's box in `b`: tinted for `tone`, or (None) a quiet one of the
/// panel's own colours, for what stands in the banner's place until it
/// comes (the palm trainer's line on the last touch), so nothing moves
/// when it does.
pub fn banner_back(g: &mut Painter, b: Bounds<Pixels>, tone: Option<Tone>, p: &olo_theme::Palette) {
    match tone {
        // (Opaque, as its words' ink is made readable on it.)
        Some(tone @ (Tone::Note | Tone::Warning)) => {
            style::fill_rect(g, b, style::c(tone.fill(p)));
            style::frame_rect(g, b, tone.ink(p));
        }
        Some(tone) => {
            let ink = tone.ink(p);
            style::fill_rect(g, b, ink.opacity(0.16));
            style::frame_rect(g, b, ink);
        }
        None => {
            style::fill_rect(g, b, style::shade(p, p.panel_background, 1.04));
            style::frame_rect(g, b, style::shade(p, p.panel_background, 1.22));
        }
    }
}

/// The banner's mark, across; an inline one's.
const MARK: f32 = 32.0;
const INLINE_MARK: f32 = 24.0;

/// A banner's height: its title's line and its own, inset.
pub fn banner_height() -> f32 {
    style::line_row(style::TITLE_SIZE) + m::TIGHT + style::line_row(style::LEAD_SIZE) + m::SPACING * 3.0
}

pub struct Banner {
    tone: Tone,
    title: SharedString,
    detail: SharedString,
    trailing: Option<Element>,
    inline: bool,
}

impl Banner {
    pub fn new(tone: Tone, title: impl Into<SharedString>, detail: impl Into<SharedString>) -> Banner {
        Banner { tone, title: crate::words::of(title), detail: crate::words::of(detail), trailing: None, inline: false }
    }

    /// One among other content (a pin's callout), not news across a view:
    /// its title and words at the text's own size, wrapped whole (never
    /// wider than it is given), its mark smaller, as tall as the words
    /// take. A title may be empty: the words alone. Words given as they
    /// are (an app's own are translated by it).
    pub fn inline(tone: Tone, title: impl Into<SharedString>, detail: impl Into<SharedString>) -> Banner {
        Banner { tone, title: title.into(), detail: detail.into(), trailing: None, inline: true }
    }

    /// What goes on its right: what to do next.
    pub fn trailing(mut self, e: impl IntoElement) -> Self {
        self.trailing = Some(e.into_element());
        self
    }
}

impl IntoElement for Banner {
    fn into_element(self) -> Element {
        if self.inline {
            return self.inline_element();
        }
        let (tone, title, detail) = (self.tone, self.title, self.detail);
        let (name, value) = (title.clone(), detail.clone());
        let back = canvas(move |g, b| {
            let p = theme::palette();
            banner_back(g, b, Some(tone), &p);
            g.agent(agent::Node { role: "Status", name: Some(name.clone()), value: Some(value.clone()), bounds: b, enabled: true, ..Default::default() });
        })
        .paint_key(style::key((tone, &title, &detail)))
        .absolute()
        .inset_0();
        let mark = canvas(move |g, b| verdict_mark(g, b, tone, MARK, &theme::palette())).paint_key(style::key(tone)).w(px(MARK)).h(px(MARK)).flex_shrink_0();
        let p = theme::palette();
        // (A note's and a warning's words in their own inks; a success's and a failure's as
        // they were.)
        let (title_view, detail_view) = (
            StringView::new(title).bold(true).size(style::TITLE_SIZE).height(style::line_row(style::TITLE_SIZE)),
            StringView::new(detail).size(style::LEAD_SIZE).height(style::line_row(style::LEAD_SIZE)),
        );
        let (title_view, detail_view) = match tone {
            Tone::Note | Tone::Warning => (title_view.color(style::c(tone.title_ink(&p))), detail_view.color(style::c(tone.words_ink(&p)))),
            Tone::Success | Tone::Failure => (title_view, detail_view),
        };
        let words = div().flex().flex_col().gap(px(m::TIGHT)).flex_1().min_w_0().child(title_view).child(detail_view);
        let mut row = div().flex().flex_row().items_center().gap(px(m::SPACING * 2.0)).px(px(m::SPACING * 2.0)).size_full().child(mark).child(words);
        if let Some(t) = self.trailing {
            row = row.child(div().flex_shrink_0().child(t));
        }
        div().relative().w_full().h(px(banner_height())).child(back).child(row)
    }
}

impl Banner {
    fn inline_element(self) -> Element {
        let (tone, title, detail) = (self.tone, self.title, self.detail);
        let (name, value) = if title.is_empty() { (detail.clone(), SharedString::default()) } else { (title.clone(), detail.clone()) };
        let back = canvas(move |g, b| {
            let p = theme::palette();
            // (Opaque in every tone: set on whatever holds it (a pin's box, not the panel),
            // its words' inks are made readable on this fill.)
            style::fill_rect(g, b, style::c(tone.fill(&p)));
            style::frame_rect(g, b, tone.ink(&p));
            g.agent(agent::Node { role: "Status", name: Some(name.clone()), value: (!value.is_empty()).then(|| value.clone()), bounds: b, enabled: true, ..Default::default() });
        })
        .paint_key(style::key(("inline-banner", tone, &title, &detail)))
        .absolute()
        .inset_0();
        // (Its mark level with the first line's words: centred on that line.)
        let line = style::line_row(style::PLAIN_SIZE);
        let mark =
            canvas(move |g, b| verdict_mark(g, b, tone, INLINE_MARK, &theme::palette())).paint_key(style::key(("inline-mark", tone))).w(px(INLINE_MARK)).h(px(INLINE_MARK.max(line))).flex_shrink_0();
        let p = theme::palette();
        let mut words = div().flex().flex_col().gap(px(m::TIGHT)).flex_1().min_w_0().pt(px(((INLINE_MARK - line) / 2.0).max(0.0)));
        if !title.is_empty() {
            words = words.child(StringView::new(title).bold(true).wrap(true).color(style::c(tone.title_ink(&p))));
        }
        if !detail.is_empty() {
            words = words.child(StringView::new(detail).wrap(true).color(style::c(tone.words_ink(&p))));
        }
        let mut row = div().flex().flex_row().items_start().gap(px(m::SPACING)).w_full().p(px(m::SPACING)).child(mark).child(words);
        if let Some(t) = self.trailing {
            row = row.child(div().flex_shrink_0().child(t));
        }
        div().relative().w_full().child(back).child(row)
    }
}

/// A question asked in place, beside what it is about (a list's Remove
/// Account, confirmed under the list): BeOS's alert set into the view.
/// `tone`'s 32-point mark (a warning's "warning" icon, a failure's
/// cross), a bold title, the consequence under it, and `actions` (a
/// [`button_row`](super::button_row), the safe answer the default) on
/// the right under them, on the panel lifted a step ([`Tone::fill`]) in
/// a 1-point frame of the tone's ink. Its words wrap: it is as tall as
/// they take. Agents read it as an "Alert" named by its title, the
/// consequence its value.
pub fn alert_card(tone: Tone, title: impl Into<SharedString>, detail: impl Into<SharedString>, actions: Element) -> Element {
    let (title, detail): (SharedString, SharedString) = (title.into(), detail.into());
    let (name, value) = (title.clone(), detail.clone());
    let back = canvas(move |g, b| {
        let p = theme::palette();
        style::fill_rect(g, b, style::c(tone.fill(&p)));
        style::frame_rect(g, b, tone.ink(&p));
        g.agent(agent::Node { role: "Alert", name: Some(name.clone()), value: Some(value.clone()), bounds: b, enabled: true, ..Default::default() });
    })
    .paint_key(style::key(("alert-card", tone, &title, &detail)))
    .absolute()
    .inset_0();
    let mark = canvas(move |g, b| verdict_mark(g, b, tone, MARK, &theme::palette())).paint_key(style::key(("alert-card-mark", tone))).w(px(MARK)).h(px(MARK)).flex_shrink_0();
    let p = theme::palette();
    let words = div()
        .flex()
        .flex_col()
        .gap(px(m::TIGHT))
        .flex_1()
        .min_w_0()
        .child(StringView::new(title).bold(true).wrap(true).color(style::c(tone.title_ink(&p))))
        .child(StringView::new(detail).wrap(true).color(style::c(tone.words_ink(&p))))
        .child(div().pt(px(m::TIGHT)).w_full().child(actions));
    let row = div().flex().flex_row().items_start().gap(px(m::SPACING)).w_full().p(px(m::SPACING)).child(mark).child(words);
    div().relative().w_full().child(back).child(row).into_element()
}

/// A countdown to something about to be done by itself, with Stop: a
/// small raised panel of one line (`lead`, a mark saying what will be
/// done, then `text`, "Auto Approve answers Yes in 12 s") and a small
/// Stop button (`id`), for an app to set over the corner of what it is
/// about (Terminal's tab, Rex's pane). Agents read it as a Status, its
/// Stop a button. Redrawn by its app as the count goes; nothing of it
/// runs by itself. (Its padding even all round, its edge the raised
/// bevel in light and dark alike: it had a flat box with an outline in
/// light and no edge in dark, Opus's review, 2026-11-24.)
pub fn countdown_box(lead: Option<Element>, text: SharedString, id: SharedString, on_stop: impl Fn(&olo_interface::ClickEvent, &mut olo_interface::WindowCx) + 'static) -> Element {
    countdown_box_about(lead, text, None, None, id, on_stop)
}

/// [`countdown_box`], with what it will answer on a line of its own
/// under its words (`about`: the words, and the most points they may
/// take, cut where a word ends past that), small and dim: a countdown
/// whose question nothing on the screen shows (Olo Agent Armada's over a
/// request its harness's hook holds, its box not drawn yet). Agents read
/// both in its Status's name. Set over a grid of rows (a terminal's),
/// `row` is a row's height: the box is then whole rows tall, its parts
/// centred in it (padded a little less or more than its own), so set on
/// a row's top it covers whole rows and cuts none at its edges.
pub fn countdown_box_about(
    lead: Option<Element>,
    text: SharedString,
    about: Option<(SharedString, f32)>,
    row: Option<f32>,
    id: SharedString,
    on_stop: impl Fn(&olo_interface::ClickEvent, &mut olo_interface::WindowCx) + 'static,
) -> Element {
    let name: SharedString = match &about {
        Some((about, _)) => format!("{text}: {about}").into(),
        None => text.clone(),
    };
    let key = style::key(&name);
    let back = canvas(move |g, b| {
        let p = theme::palette();
        // (Edged as a button is, a line round it and a bevel inside: the
        // bevel alone hardly showed in dark.)
        style::fill_rect(g, b, style::c(p.panel_background));
        style::frame_rect(g, b, style::shade(&p, p.panel_background, 1.6));
        style::bevel(g, style::inset(g, b, 1.0), style::c(p.shine), style::shade(&p, p.panel_background, 1.2));
        g.agent(agent::Node { role: "Status", name: Some(name.clone()), bounds: b, enabled: true, ..Default::default() });
    })
    .paint_key(key)
    .absolute()
    .inset_0();
    let stop = crate::widgets::Button::new("Stop").small().id(id).on_click(on_stop);
    let mut words = div().flex().flex_row().items_center().gap(px(m::MARK_GAP));
    if let Some(lead) = lead {
        words = words.child(lead);
    }
    let words = words.child(StringView::new(text));
    // (Its parts' height: its words' row, the line under it, and Stop's, shorter.)
    let parts = m::CONTROL_HEIGHT + if about.is_some() { m::LABEL_ROW } else { 0.0 };
    let words = match about {
        // (As wide as its words, to its most: a cut line is given its width.)
        Some((about, most)) => {
            let width = f32::from(style::text_width(about.clone(), style::SMALL_SIZE, style::ui_font(olo_interface::FontWeight::NORMAL))).ceil().min(most);
            div().flex().flex_col().child(words).child(div().w(px(width)).child(StringView::new(about).small(true).dim(true).cut_words(true).height(m::LABEL_ROW))).into_element()
        }
        None => words.into_element(),
    };
    let panel = div().relative().flex().flex_row().items_center().gap(px(m::LABEL_GAP)).child(back).child(words).child(stop);
    match row.filter(|r| *r >= 1.0) {
        // (The fewest rows that leave its parts 4 points at least above and below.)
        Some(row) => panel.px(px(m::TIGHT)).h(px(((parts + 8.0) / row).ceil() * row)).into_element(),
        None => panel.p(px(m::TIGHT)).into_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A banner's words read on its own fill in every look the kit is checked in (light,
    /// dark, night), whatever its tone (a note's and a warning's, and every tone's set
    /// inline): 4.5:1 at least (`olo_theme::contrast`), and the warning's title is in a
    /// warning's ink, not the panel's. (Fault: amber words on an amber tint, or a note's
    /// grey on its grey, too faint to read.)
    #[test]
    fn a_notes_and_a_warnings_words_read_on_their_fill() {
        for (look, p) in crate::lint::looks() {
            for tone in [Tone::Note, Tone::Warning, Tone::Success, Tone::Failure] {
                let fill = tone.fill(&p);
                for (what, ink) in [("title", tone.title_ink(&p)), ("words", tone.words_ink(&p))] {
                    let ratio = olo_theme::contrast(ink, fill);
                    assert!(ratio >= 4.5, "{look}: a {tone:?}'s {what} {} on {} is {ratio:.2}:1", olo_theme::to_hex(ink), olo_theme::to_hex(fill));
                }
            }
            assert_ne!(Tone::Warning.title_ink(&p), Tone::Warning.words_ink(&p), "{look}: a warning's title isn't in a warning's ink");
        }
    }
}
