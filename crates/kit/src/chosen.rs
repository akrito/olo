//! Acting on what's chosen: a list whose items can each be acted on,
//! of a few kinds that are acted on differently (Olo Doctor's problems,
//! fixed, and its suggestions, applied), where the person wants all of
//! it, one kind, either, some, or one.
//!
//! BeOS had a button on each thing and nothing for many at once. The
//! pattern here is Mac OS X's Software Update (each update with a check
//! box, one button "Install 3 Items"), Ubuntu's Software Updater, and
//! Xcode's Update to Recommended Settings (a check box on each change, an
//! optional one left unchecked, one Perform Changes):
//!
//! - Each item that can be acted on has a check box (`CheckBox::mark_only`
//!   beside its own title, named by it for agents), checked to begin
//!   with by its kind ([`Kind::by_default`]: what's needed, checked; what's
//!   only suggested, not), the person's own choice kept from then on
//!   ([`Chosen`]), as the list is looked at again.
//! - One default button does what's checked and says so, counted, in
//!   each kind's verb ([`label`]): "Fix 2 Problems", "Apply 3
//!   Suggestions", "Fix 2 and Apply 3"; dimmed with nothing checked.
//! - Beside it, Choose: All, each kind, None ([`choose`]; the two in a
//!   row, [`bar`]; the button alone, [`act`]): one click for both, either
//!   or neither, before choosing one by one. In a row too narrow for both
//!   ([`bar_within`]: a window a third of a screen wide), the links go in
//!   a row of their own over it, the button staying in it. The menus have the same,
//!   the button's command first ([`menu`]), Choose All on ⌘A (the app's
//!   `choose-all` in `app_keys`, so it's configurable; not Select All's
//!   command, which is Edit's).
//! - Each item keeps its own button too, to do just that one now.

use std::{collections::BTreeMap, rc::Rc};

use olo_interface::{ClickEvent, Corner, Element, FontWeight, IntoElement as _, ParentElement as _, PathBuilder, Styled as _, WindowCx, div, point, px};
use olo_kit_base::metrics as m;

use crate::{
    menu::{self, Menu},
    style, theme,
    widgets::{Button, LinkButton, StringView, button_width, buttons::focus_underline, control, link_button_width},
};

/// A kind of item, and what acting on it is called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kind {
    /// What the button does to it: "Fix", "Apply".
    pub verb: &'static str,
    /// Its name, one and many: "Problem", "Problems".
    pub one: &'static str,
    pub many: &'static str,
    /// Checked to begin with: what's needed is, what's only suggested
    /// isn't.
    pub by_default: bool,
}

/// What the person checked and unchecked, by item: an item they haven't
/// touched goes by its kind's default. What's gone from the list is
/// forgotten ([`Chosen::keep`]).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Chosen {
    changed: BTreeMap<String, bool>,
}

impl Chosen {
    /// Whether item `id`, of `kind`, is checked.
    pub fn is(&self, id: &str, kind: &Kind) -> bool {
        self.changed.get(id).copied().unwrap_or(kind.by_default)
    }

    /// Check item `id` (`on`) or uncheck it.
    pub fn set(&mut self, id: &str, kind: &Kind, on: bool) {
        if on == kind.by_default {
            self.changed.remove(id);
        } else {
            self.changed.insert(id.to_owned(), on);
        }
    }

    /// Choose: each of `items` (its id and kind) checked if `pick` picks
    /// its kind (All: every one; a kind: those of it; None: none).
    pub fn choose<'a>(&mut self, items: impl IntoIterator<Item = (&'a str, &'a Kind)>, pick: impl Fn(&Kind) -> bool) {
        for (id, kind) in items {
            self.set(id, kind, pick(kind));
        }
    }

    /// Only the items still listed are remembered.
    pub fn keep<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) {
        let ids: std::collections::BTreeSet<&str> = ids.into_iter().collect();
        self.changed.retain(|id, _| ids.contains(id.as_str()));
    }
}

/// The button's words for `counts` checked of each kind: "Fix 2
/// Problems", "Apply 1 Suggestion", "Fix 2 and Apply 3" (kinds with one
/// verb counted together); none, the first kind's verb alone ("Fix").
pub fn label(counts: &[(&Kind, usize)]) -> String {
    // (Kinds that share a verb are counted together, in the order met.)
    let mut verbs: Vec<(&'static str, usize, Vec<&Kind>)> = Vec::new();
    for &(kind, n) in counts.iter().filter(|(_, n)| *n > 0) {
        match verbs.iter_mut().find(|(v, ..)| *v == kind.verb) {
            Some((_, total, kinds)) => {
                *total += n;
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
            None => verbs.push((kind.verb, n, vec![kind])),
        }
    }
    match &verbs[..] {
        [] => crate::words::tr(counts.first().map_or("Do It", |(k, _)| k.verb)).to_owned(),
        [(verb, n, kinds)] if kinds.len() == 1 => counted_label(verb, *n, Some(if *n == 1 { kinds[0].one } else { kinds[0].many })),
        [(verb, n, _)] => counted_label(verb, *n, None),
        more => {
            let parts: Vec<String> = more.iter().map(|(verb, n, _)| counted_label(verb, *n, None)).collect();
            let (last, rest) = parts.split_last().expect("two or more");
            crate::tr!("{} and {}", rest.join(", "), last)
        }
    }
}

fn counted_label(verb: &'static str, count: usize, kind: Option<&'static str>) -> String {
    let pattern = if kind.is_some() { format!("{verb} {{}} {{}}") } else { format!("{verb} {{}}") };
    let translated = crate::words::lookup(&pattern);
    let verb = crate::words::tr(verb);
    match (translated, kind.map(crate::words::tr)) {
        (Some(pattern), Some(kind)) => crate::words::fill(pattern, &[&count, &kind]),
        (Some(pattern), None) => crate::words::fill(pattern, &[&count]),
        (None, Some(kind)) => format!("{verb} {count} {kind}"),
        (None, None) => format!("{verb} {count}"),
    }
}

/// What a Choose link or menu item picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    All,
    /// The kinds' index in what was given.
    Kind(usize),
    None,
}

impl Choice {
    /// Whether it picks `kind`, the `i`th.
    pub fn picks(self, i: usize) -> bool {
        match self {
            Choice::All => true,
            Choice::Kind(k) => k == i,
            Choice::None => false,
        }
    }

    /// A menu command's choice ([`menu`]'s).
    pub fn of_command(command: &str) -> Option<Choice> {
        match command {
            "choose-all" => Some(Choice::All),
            "choose-none" => Some(Choice::None),
            c => c.strip_prefix("choose-kind-").and_then(|k| k.parse().ok()).map(Choice::Kind),
        }
    }
}

type OnChoice = Rc<dyn Fn(&Choice, &mut WindowCx)>;

/// How many of a kind are checked, of how many there are.
pub type Count<'a> = (&'a Kind, usize, usize);

fn checked<'a>(counts: &[Count<'a>]) -> Vec<(&'a Kind, usize)> {
    counts.iter().map(|&(k, n, _)| (k, n)).collect()
}

/// "Choose: All · Problems · Suggestions · None", as links: one click
/// for both, either or neither (`counts` gives the kinds, in order).
/// `id` names the links; `enabled` false while nothing can be chosen (a
/// fix running).
pub fn choose(id: &str, counts: &[Count], enabled: bool, on_choice: impl Fn(&Choice, &mut WindowCx) + 'static) -> Element {
    let on_choice: OnChoice = Rc::new(on_choice);
    let link = |label: &str, key: String, choice: Choice| {
        let f = on_choice.clone();
        // (In the language chosen: handed on as owned text, the links
        // stayed English, which the lint's own test found.)
        LinkButton::new(crate::words::of_text(label)).id(format!("{id}-{key}")).beside(style::PLAIN_SIZE).enabled(enabled).on_click(move |_: &ClickEvent, cx| f(&choice, cx)).into_element()
    };
    // (Its words and the links' on a push button's baseline: the row
    // reads as one line with the buttons beside it.)
    let quiet = |text: &'static str| StringView::new(text).dim(true).small(true).height(m::LABEL_ROW).beside(style::PLAIN_SIZE);
    let mut row = div().flex().items_center().gap(px(m::TIGHT)).child(quiet("Choose:"));
    // (A dot between each two: names of two words, "Security Updates Bug
    // Fixes", ran together with only a gap between them; a second look,
    // 2026-11-19.)
    row = row.child(link("All", "all".into(), Choice::All));
    for (i, (kind, ..)) in linked(counts).iter().enumerate() {
        row = row.child(quiet(SEPARATOR)).child(link(kind.many, format!("kind-{i}"), Choice::Kind(i)));
    }
    row.child(quiet(SEPARATOR)).child(link("None", "none".into(), Choice::None))
}

/// What sets the links apart.
const SEPARATOR: &str = "·";

/// The kinds a link or menu item each: none where there's only one (its
/// link would be All again).
fn linked<'a, 'b>(counts: &'b [Count<'a>]) -> &'b [Count<'a>] {
    if counts.len() > 1 { counts } else { &[] }
}

/// The counted default button: [`label`] of what's checked, dimmed with
/// nothing checked or `enabled` false. As wide as its widest words could
/// be (every one of each kind checked, in any mix), so nothing beside it
/// moves as it counts; the default always, its ring dimmed with it (the
/// ring's room is the button's in its row, `DEFAULT_RING`: made default
/// only when something was checked, it moved by the ring as it counted).
pub fn act(id: &str, counts: &[Count], enabled: bool, on_act: impl Fn(&ClickEvent, &mut WindowCx) + 'static) -> Element {
    let any = counts.iter().any(|(_, n, _)| *n > 0);
    Button::new(label(&checked(counts))).id(format!("{id}-act")).min_width(act_width(counts)).default(true).enabled(any && enabled).on_click(on_act).into_element()
}

/// How wide [`act`] is: its widest words, every one of each kind
/// checked, in any mix.
pub fn act_width(counts: &[Count]) -> f32 {
    (0u32..1 << counts.len())
        .map(|mask| {
            let all: Vec<(&Kind, usize)> = counts.iter().enumerate().map(|(i, &(k, _, of))| (k, if mask & (1 << i) != 0 { of } else { 0 })).collect();
            button_width(&label(&all), false)
        })
        .fold(0.0, f32::max)
}

/// How wide [`choose`] is, in the language it's shown in: "Choose:" and
/// its links, a tight gap apart.
pub fn choose_width(counts: &[Count]) -> f32 {
    let small = |text: &str| (f32::from(style::text_width(crate::words::of_text(text), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL))) / 2.0).ceil() * 2.0;
    let links: Vec<_> = std::iter::once("All").chain(linked(counts).iter().map(|(k, ..)| k.many)).chain(std::iter::once("None")).map(crate::words::of_text).collect();
    let dots = links.len().saturating_sub(1) as f32 * (small(SEPARATOR) + m::TIGHT);
    small("Choose:") + links.iter().map(|l| link_button_width(l) + m::TIGHT).sum::<f32>() + dots
}

/// How wide [`bar`] is: its button with its ring's room each side (a
/// default button's, `widgets::DEFAULT_RING`, kept in its row: counted
/// as the face alone, a row that "fit" ran 6 points past its room:
/// Astra's and Neon's reviews, 2026-11-28).
pub fn bar_width(counts: &[Count]) -> f32 {
    choose_width(counts) + m::SPACING + act_width(counts) + 2.0 * crate::widgets::DEFAULT_RING
}

/// The two in a row under such a list, the button at its right.
pub fn bar(id: &str, counts: &[Count], enabled: bool, on_choice: impl Fn(&Choice, &mut WindowCx) + 'static, on_act: impl Fn(&ClickEvent, &mut WindowCx) + 'static) -> Element {
    div().flex().items_center().gap(px(m::SPACING)).child(choose(id, counts, enabled, on_choice)).child(act(id, counts, enabled, on_act))
}

/// [`bar`] where a row leaves it `room` points; else (a window a third
/// of a screen wide: CLAUDE.md, "Every tiling layout") its links in a
/// row of their own, at the right, to go over the app's row (`row`
/// points wide), and the button alone in it; where the links don't fit
/// that either (OS Updates' five kinds), folded into "Choose ▾"
/// ([`choose_menu`]) beside the button. (The row over it, if any; what
/// goes in the row.) Nothing cut or squeezed, the button always there.
pub fn bar_within(
    id: &str,
    counts: &[Count],
    enabled: bool,
    room: f32,
    row: f32,
    on_choice: impl Fn(&Choice, &mut WindowCx) + 'static,
    on_act: impl Fn(&ClickEvent, &mut WindowCx) + 'static,
) -> (Option<Element>, Element) {
    if fits(counts, room) {
        (None, bar(id, counts, enabled, on_choice, on_act))
    } else if choose_width(counts) <= row {
        (Some(div().flex().justify_end().child(choose(id, counts, enabled, on_choice)).into_element()), act(id, counts, enabled, on_act))
    } else {
        (None, div().flex().items_center().gap(px(m::SPACING)).child(choose_menu(id, counts, enabled, on_choice)).child(act(id, counts, enabled, on_act)).into_element())
    }
}

/// [`choose`] folded into one link, "Choose ▾", its menu All, each kind
/// and None: where there's no room for the links (a pull-down, as
/// Tracker's and Mac OS's have it). Its word on a push button's
/// baseline, as the links' are. Id `{id}-menu`; agents find it as a
/// `Button` named "Choose", its menu's items as the links' words.
pub fn choose_menu(id: &str, counts: &[Count], enabled: bool, on_choice: impl Fn(&Choice, &mut WindowCx) + 'static) -> Element {
    let on_choice: OnChoice = Rc::new(on_choice);
    let word = crate::words::of_text("Choose");
    let kinds: Vec<&'static str> = linked(counts).iter().map(|(k, ..)| k.many).collect();
    let text_w = link_button_width(&word);
    let width = text_w + MENU_MARK;
    let (drawn, named) = (word.clone(), word.clone());
    control(format!("{id}-menu"), width, m::LABEL_ROW, move |g, r, s| {
        let p = theme::palette();
        // (The blue of links, readable on the panel: it is one.)
        let link = olo_theme::readable(p.hue(olo_theme::Hue::Blue), p.panel_background, 4.5);
        let color = if !s.enabled {
            style::disabled_text(&p)
        } else if s.pressed {
            style::shade(&p, link, 1.25)
        } else {
            style::c(link)
        };
        let font = style::ui_font(FontWeight::NORMAL);
        let on = style::baseline_at(g, r.center().y, style::PLAIN_SIZE);
        let text = style::label_on_baseline(g, r.left(), on, style::Align::Left, drawn.to_string(), style::DETAIL_SIZE, font, color);
        // The menu's mark: a small triangle, its middle on the words'
        // middle (their x-height's), on whole device pixels.
        let ax = style::snap_coord(g, r.left() + px(text_w + MENU_MARK / 2.0 + 1.0));
        let ay = style::snap_coord(g, text.center().y);
        let mut path = PathBuilder::fill();
        path.move_to(point(ax - px(3.5), ay - px(1.5)));
        path.line_to(point(ax + px(3.5), ay - px(1.5)));
        path.line_to(point(ax, ay + px(2.0)));
        path.close();
        if let Ok(path) = path.build() {
            g.paint_path(path, color);
        }
        if s.focused {
            focus_underline(g, text, &p);
        } else if s.hovered && s.enabled {
            style::hline_above(g, text.left(), text.right(), text.bottom(), color);
        }
    })
    .look((word, kinds.len()))
    .enabled(enabled)
    .focusable()
    .pointing()
    .agent("Button", named, None)
    .on_click(move |_, cx| {
        let at = cx.listener_bounds();
        let mut m = Menu::new("Choose").item("All", "choose-all");
        for (i, many) in kinds.iter().enumerate() {
            m = m.item(*many, format!("choose-kind-{i}"));
        }
        m = m.item("None", "choose-none");
        let f = on_choice.clone();
        menu::popup(cx, m, at, Corner::BottomLeft, move |cmd, cx| {
            if let Some(choice) = Choice::of_command(cmd) {
                f(&choice, cx);
            }
        });
    })
    .into_element()
}

/// The room "Choose ▾" keeps after its word for its mark.
const MENU_MARK: f32 = 12.0;

/// Whether [`bar`] fits in `room` points, the links beside the button.
pub fn fits(counts: &[Count], room: f32) -> bool {
    bar_width(counts) <= room
}

/// The same in a menu: the button's command (`act`, its words as the
/// button's), then Choose All (⌘A: list the app's `choose-all` in
/// `app_keys`), each kind, None.
pub fn menu(mut m: Menu, act: &str, counts: &[Count], enabled: bool) -> Menu {
    let any = counts.iter().any(|(_, n, _)| *n > 0);
    m = m.item(label(&checked(counts)), act.to_owned()).enabled(any && enabled).separator();
    // (⌘A unless the app's keys say otherwise: its own `choose-all`.)
    m = m.item("Choose All", "choose-all").key("a").enabled(enabled);
    for (i, (kind, ..)) in linked(counts).iter().enumerate() {
        m = m.item(format!("Choose {}", kind.many), format!("choose-kind-{i}")).enabled(enabled);
    }
    m.item("Choose None", "choose-none").enabled(enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIX: Kind = Kind { verb: "Fix", one: "Problem", many: "Problems", by_default: true };
    const APPLY: Kind = Kind { verb: "Apply", one: "Suggestion", many: "Suggestions", by_default: false };

    /// The button says what it will do, counted, in each kind's verb.
    #[test]
    fn the_button_says_what_it_does() {
        assert_eq!(label(&[(&FIX, 2), (&APPLY, 0)]), "Fix 2 Problems");
        assert_eq!(label(&[(&FIX, 0), (&APPLY, 1)]), "Apply 1 Suggestion");
        assert_eq!(label(&[(&FIX, 1), (&APPLY, 3)]), "Fix 1 and Apply 3");
        assert_eq!(label(&[(&FIX, 0), (&APPLY, 0)]), "Fix");
        // Two kinds with one verb: counted together.
        let urgent = Kind { one: "Critical Problem", many: "Critical Problems", ..FIX };
        assert_eq!(label(&[(&urgent, 1), (&FIX, 2)]), "Fix 3");
    }

    /// The bar is its links and its button a spacing apart, the button
    /// as wide as its widest words; it fits a row as wide, not one a
    /// point narrower, where the links go over the row.
    #[test]
    fn the_bar_knows_its_width() {
        let counts: [Count; 2] = [(&FIX, 2, 3), (&APPLY, 0, 2)];
        assert_eq!(bar_width(&counts), choose_width(&counts) + m::SPACING + act_width(&counts) + 2.0 * crate::widgets::DEFAULT_RING);
        assert!(act_width(&counts) >= button_width("Fix 3 and Apply 2", false));
        assert!(choose_width(&counts) > link_button_width("Suggestions"));
        assert!(fits(&counts, bar_width(&counts)) && !fits(&counts, bar_width(&counts) - 1.0));
        // One kind: All and None alone (its own link would be All again).
        let one: [Count; 1] = [(&FIX, 2, 3)];
        assert_eq!(choose_width(&one), choose_width(&[]));
    }

    /// Checked by its kind until the person says otherwise, and kept so;
    /// Choose sets every one; what's gone is forgotten.
    #[test]
    fn chosen_goes_by_kind_until_changed() {
        let mut c = Chosen::default();
        assert!(c.is("a", &FIX) && !c.is("s", &APPLY));
        c.set("a", &FIX, false);
        c.set("s", &APPLY, true);
        assert!(!c.is("a", &FIX) && c.is("s", &APPLY));
        let items = [("a", &FIX), ("b", &FIX), ("s", &APPLY)];
        c.choose(items, |k| *k == APPLY);
        assert!(!c.is("a", &FIX) && !c.is("b", &FIX) && c.is("s", &APPLY));
        c.choose(items, |_| true);
        assert!(items.iter().all(|(id, k)| c.is(id, k)));
        c.set("s", &APPLY, true);
        c.keep(["a"]);
        assert_eq!(c, Chosen::default(), "s gone, a as its kind has it");
        assert_eq!(Choice::of_command("choose-all"), Some(Choice::All));
        assert_eq!(Choice::of_command("choose-kind-1"), Some(Choice::Kind(1)));
        assert!(Choice::Kind(1).picks(1) && !Choice::Kind(1).picks(0) && !Choice::None.picks(0));
    }
}
