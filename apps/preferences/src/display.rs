//! Display: an arrangement map of the connected screens (click one to pick
//! it, drag one to move it; it snaps edge to edge with the others), and the
//! chosen screen's resolution, refresh rate and scale. Changes apply at
//! once through app_server's ConfigureOutput; a new resolution (or HDR
//! turned on) reverts by itself unless kept within `KEEP_SECS`, in case
//! the screen went dark: an alert asks, counting down.
//! With more than one GPU, what each draws (Graphics: each display is
//! composed by the GPU it's wired to).

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use olo_kit::{
    Bounds, Cx, FontWeight, InteractiveElement as _, IntoElement as _, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Painter, ParentElement as _, Pixels, Point, SharedString,
    Styled as _, WindowCx, canvas, div, metrics as m, point, px, rgb, size,
    style::{self, c},
    theme,
    widgets::{Button, CheckBox, EmptyState, MenuField, Slider, StringView, TabView, Timeout, open_timed_alert},
};
use olo_protocol::{
    Client, GpuInfo, Mode, OutputConfig, OutputInfo, PowerStatus, Reply, Request,
    color::{self, ColorMode},
};

use crate::{PanelView, form::Ui, panel, server::Server};

#[derive(Default)]
pub struct State {
    selected: Option<String>,
    /// The screen whose brightness is being dragged, and the level
    /// (app_server's echo lags a little).
    brightness: Option<(String, f32, Instant)>,
    /// The screen whose SDR brightness in HDR is being dragged, as the
    /// brightness is.
    sdr_nits: Option<(String, f32, Instant)>,
    /// The tab beside the display's settings: its panel, or its colours.
    side_tab: usize,
    /// The screen being dragged in the map: where the press was and
    /// where the pointer is.
    drag: Option<(String, Point<Pixels>, Point<Pixels>)>,
    /// A change waiting to be kept, asked about in an alert.
    confirm: Option<Confirm>,
    /// The GPUs (app_server's `Request::Gpus`), once asked: None until
    /// it answers.
    gpus: Arc<Mutex<Option<Vec<GpuInfo>>>>,
    asked_gpus: bool,
}

/// The Colour tab shown beside the display's settings (the lint's).
#[cfg(test)]
pub(crate) fn colour_tab(st: &mut State) {
    st.side_tab = 1;
}

/// A change waiting to be kept: the screen, how to undo it, when it's
/// undone by itself, and the alert asking.
struct Confirm {
    preview: Arc<()>,
    changes: usize,
    name: String,
    undo: Undo,
    until: Rc<Cell<Instant>>,
    alert: Option<olo_kit::LocalWindow<olo_kit::widgets::Alert>>,
}

/// How a change waiting to be kept is undone.
#[derive(Clone)]
enum Undo {
    /// Back to the mode that worked.
    Mode(Mode),
    /// HDR off again (a display that went dark, or wrong, as it came on).
    Hdr,
}

/// Ask app_server for the GPUs, on a thread (the window not shown until
/// they're in, briefly: `hold`).
fn ask_gpus(st: &State, proxy: olo_kit::Proxy, hold: Option<olo_kit::FirstShowHold>) {
    // Tests (the layout lint): a hybrid laptop's two.
    if cfg!(test) {
        let gpu = |pci: &str, name: &str, driver: &str, boot: bool, connectors: &[&str]| GpuInfo {
            pci: pci.into(),
            name: name.into(),
            driver: driver.into(),
            boot,
            rendering: boot,
            connectors: connectors.iter().map(|c| c.to_string()).collect(),
            scanout_only: false,
            queue_priority: None,
        };
        *st.gpus.lock().unwrap() = Some(vec![
            gpu("0000:00:02.0", "Intel Graphics", "xe", true, &["eDP-1", "DP-1", "DP-2", "DP-3", "HDMI-A-1"]),
            gpu("0000:01:00.0", "NVIDIA RTX PRO 2000 Blackwell Generation Laptop GPU", "nvidia", false, &["HDMI-A-2"]),
        ]);
        return;
    }
    let into = st.gpus.clone();
    std::thread::spawn(move || {
        let gpus = Client::connect().ok().and_then(|mut c| match c.request(&Request::Gpus) {
            Ok(Reply::Gpus { gpus }) => Some(gpus),
            _ => None,
        });
        if gpus.is_some() {
            *into.lock().unwrap() = gpus;
            proxy.send(crate::Msg::Redraw);
        }
        drop(hold);
    });
}

/// The panel's state in its view.
fn state_of(v: &mut PanelView) -> Option<&mut State> {
    match &mut v.state {
        panel::State::Display(st) => Some(st),
        _ => None,
    }
}

/// How long a new resolution has to be kept before it reverts.
pub const KEEP_SECS: u64 = 15;

/// A logical rectangle (x, y, w, h).
type LRect = (f64, f64, f64, f64);

fn overlaps(a: LRect, b: LRect) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

/// Where a screen of size (w, h) dropped at (x, y) goes: against the
/// nearest edge of another screen, sharing at least a strip of that edge,
/// lined up with its edges or centre when close, and never overlapping.
pub fn snap((x, y, w, h): LRect, others: &[LRect]) -> Option<(i32, i32)> {
    const SHARE: f64 = 64.0;
    let align = 0.06 * w.max(h);
    let near = |v: f64, targets: [f64; 3]| targets.into_iter().filter(|t| (v - t).abs() < align).min_by(|a, b| (v - a).abs().total_cmp(&(v - b).abs())).unwrap_or(v);
    let mut best: Option<((f64, f64), f64)> = None;
    for &(ox, oy, ow, oh) in others {
        let yy = near(y.clamp(oy - h + SHARE, oy + oh - SHARE), [oy, oy + oh - h, oy + (oh - h) / 2.0]);
        let xx = near(x.clamp(ox - w + SHARE, ox + ow - SHARE), [ox, ox + ow - w, ox + (ow - w) / 2.0]);
        for cand in [(ox + ow, yy), (ox - w, yy), (xx, oy + oh), (xx, oy - h)] {
            if others.iter().any(|&o| overlaps((cand.0, cand.1, w, h), o)) {
                continue;
            }
            let d = (cand.0 - x).hypot(cand.1 - y);
            if best.is_none_or(|(_, bd)| d < bd) {
                best = Some((cand, d));
            }
        }
    }
    best.map(|((x, y), _)| (x.round() as i32, y.round() as i32))
}

pub const SCALES: &[f64] = &[1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];

fn mode_text(mode: &Mode) -> String {
    format!("{} × {}", mode.width, mode.height)
}

fn hz_text(refresh: i32) -> String {
    let hz = refresh as f64 / 1000.0;
    if (hz - hz.round()).abs() < 0.05 { format!("{hz:.0} Hz") } else { format!("{hz:.2} Hz") }
}

fn scale_text(scale: f64) -> String {
    let pct = (scale * 100.0).round() as i32;
    if (scale - 2.0).abs() < 1e-6 { "200% (Retina)".into() } else { format!("{pct}%") }
}

/// Logical size (what apps lay out in) of an output at its mode, scale
/// and rotation.
pub(crate) fn logical(o: &OutputInfo) -> (f64, f64) {
    let (w, h) = o.current_mode.as_ref().map_or((1920, 1080), |m| (m.width, m.height));
    let (w, h) = if o.rotation % 180 == 90 { (h, w) } else { (w, h) };
    (w as f64 / o.scale.max(0.1), h as f64 / o.scale.max(0.1))
}

/// The name shown for `o`, with its connector when another screen would
/// have the same name.
/// A display's name, with the number it goes by among several ("D1
/// Studio Display", as Deskbar's workspace headings say "D1 Workspace
/// 2"); a mirror, which has none, with its connector if another is called
/// the same.
fn shown_name(o: &OutputInfo, all: &[OutputInfo]) -> String {
    let name = display_name(o);
    if let Some(n) = olo_protocol::display_number(all, &o.name) {
        return format!("{} {name}", olo_protocol::display_label(n));
    }
    if all.iter().filter(|x| display_name(x) == name).count() > 1 { format!("{name} ({})", o.name) } else { name }
}

fn display_name(o: &OutputInfo) -> String {
    o.display_name()
}

/// The panel: its window grows to a display's rows (its brightness, its
/// panel's notes), scrolling only past the screen's room (`panel::Fit`).
/// How wide Display's window is at least for the display's box and its
/// panel's side by side; narrower, one is over the other.
const TWO_COLUMNS: f32 = 880.0;

pub fn ui(ui: &mut Ui, outputs: &[OutputInfo], power: Option<&PowerStatus>, server: &Server, st: &mut State) {
    panel(ui, outputs, power, server, st);
}

/// A pop-up menu that does something other than change the settings;
/// its field `field` wide, if given (`popup_width`).
#[allow(clippy::too_many_arguments)]
fn menu(ui: &mut Ui, id: String, names: Vec<String>, selected: usize, label: &'static str, divider: f32, field: Option<f32>, on: impl Fn(usize) + 'static) {
    let names = names.into_iter().map(SharedString::from).collect();
    let mut f = MenuField::new(id, names, selected).label(label).divider(divider).enabled(ui.enabled()).on_change(move |i, _| on(*i));
    if let Some(field) = field {
        f = f.width(popup_width(label, divider, field));
    }
    ui.add(f);
}

/// The least a display's own pop-ups' fields are across (Resolution,
/// Refresh rate, Scale, Rotation): one width for the four, so their right
/// edges are one line ("ragged pop-ups", Opus's look at Display at 2×,
/// 2026-11-28: "all four 112 pt").
const FIELD: f32 = 112.0;

/// The width of the fields of pop-ups offering `choices`: `FIELD`, or as
/// wide as the widest choice among them needs (as `MenuField` sizes
/// itself: its text's inset, the words, the room for its mark), each as
/// written or in the language shown, the wider (some are offered
/// translated, some as they are: measured only translated, an English
/// one shown could be cut: Astra's review, 2026-11-29), on the two-point
/// grid (whole device pixels at 1×, 1.5× and 2×: "200% (Retina)" needs
/// 113).
fn field_width<'a>(choices: impl IntoIterator<Item = &'a String>) -> f32 {
    let font = style::ui_font(FontWeight::NORMAL);
    let w = |s: SharedString| f32::from(style::text_width(s, style::PLAIN_SIZE, font.clone()));
    let widest = choices.into_iter().map(|o| w(SharedString::from(o.clone())).max(w(olo_kit::words::of_text(o)))).fold(0.0, f32::max);
    (((m::TEXT_INSET + widest + FIELD_MARK) / 2.0).ceil() * 2.0).max(FIELD)
}

/// What a pop-up's field has after its words: the room before its mark,
/// and the mark's (`MenuField`'s own 12 and 18).
const FIELD_MARK: f32 = 30.0;

/// A pop-up's whole width for a field `field` wide after `label`, in a
/// column of labels `divider` wide (a longer label, another language's,
/// pushes its field over, as `MenuField` does).
fn popup_width(label: &str, divider: f32, field: f32) -> f32 {
    let own = f32::from(style::text_width(olo_kit::words::of_text(label), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL))).ceil() + m::LABEL_GAP;
    divider.max(own) + field
}

fn panel(ui: &mut Ui, outputs: &[OutputInfo], power: Option<&PowerStatus>, server: &Server, st: &mut State) {
    if outputs.is_empty() {
        ui.add(EmptyState::new("No displays reported by app_server.").icon("display"));
        return;
    }
    if st.selected.as_ref().is_none_or(|n| !outputs.iter().any(|o| &o.name == n)) {
        st.selected = Some(outputs[0].name.clone());
    }
    let all = outputs;
    map(ui, all, server, st);
    for mirror in all.iter().filter(|o| o.mirror_of.is_some()) {
        let source = all.iter().find(|x| Some(&x.name) == mirror.mirror_of.as_ref()).map(|x| shown_name(x, all)).unwrap_or_default();
        let shown = st.selected.as_deref() == Some(&mirror.name);
        let name = mirror.name.clone();
        let pick = ui.on_click_view(move |v, cx| {
            if let Some(st) = state_of(v) {
                st.selected = Some(name.clone());
                cx.notify();
            }
        });
        ui.row(|ui| {
            ui.note(format!("{} mirrors {source}.", shown_name(mirror, all)));
            if !shown {
                ui.button("Settings", pick);
            }
        });
    }
    // Displays switched off: out of the arrangement, each with a way to
    // its settings (Use as: to switch it on again).
    for off in all.iter().filter(|o| o.off) {
        let shown = st.selected.as_deref() == Some(&off.name);
        let name = off.name.clone();
        let pick = ui.on_click_view(move |v, cx| {
            if let Some(st) = state_of(v) {
                st.selected = Some(name.clone());
                cx.notify();
            }
        });
        ui.row(|ui| {
            ui.note(olo_kit::tr!("{} is switched off.", shown_name(off, all)));
            if !shown {
                ui.button("Settings", pick);
            }
        });
    }

    let Some(o) = outputs.iter().find(|o| st.selected.as_deref() == Some(&o.name)).cloned() else {
        return;
    };
    let label_w = olo_kit::widgets::divider_for(&["Resolution:", "Refresh rate:", "Scale:", "Rotation:", "Use as:", "Technology:", "Stripes:", "Text:", "Show sRGB:"]).max(90.0);
    let title = shown_name(&o, outputs);
    // The display's settings, and beside them its panel: what it is and
    // how Olo draws for it (side by side, so a laptop's short screen has
    // room for both).
    // (The window's pop-ups one width: the panel box's choices measured
    // first, the display's box gives the width for both.)
    let panel_field = o.panel.as_ref().map_or(0.0, |p| {
        let [techs, stripes, texts] = panel_choices(p);
        field_width(techs.iter().chain(&stripes).chain(&texts))
    });
    let mut field = panel_field;
    let settings = ui.collect(|ui| ui.bbox(&title, |ui| field = display_box(ui, &o, outputs, power, server, st, label_w, panel_field)));
    // The panel, and beside it in a tab its colours (when it says what
    // they are): the column as tall as one of them.
    let has_color = o.color.as_ref().is_some_and(|c| c.primaries().is_some());
    let facts = if has_color {
        let tab = st.side_tab.min(1);
        let items = ui.collect(|ui| if tab == 0 { panel_box(ui, &o, label_w, server, field) } else { color_box(ui, &o, &title, label_w, server, st) });
        let pick = ui.on_view(|v, i: &usize, cx| {
            if let Some(st) = state_of(v) {
                st.side_tab = *i;
            }
            cx.notify();
        });
        let tabs: Vec<SharedString> = ["Display Panel", "Colour"].into_iter().map(SharedString::from).collect();
        vec![TabView::new(format!("display-side-{}", o.name), tabs, tab).grows().on_select(pick).child(div().flex_1().flex().flex_col().gap(px(m::SPACING)).children(items)).into_element()]
    } else {
        ui.collect(|ui| ui.bbox("Display Panel", |ui| panel_box(ui, &o, label_w, server, field)))
    };
    // (Narrower than the two need, beside Deskbar at 2×: the panel's box
    // under the display's, scrolled only down; side by side, scrolled
    // across, "Panel" was cut to "Pane": Opus's look, 2026-11-28.)
    if f32::from(ui.cx.viewport_size().width) < TWO_COLUMNS {
        let column = |items: Vec<olo_kit::Element>| div().w_full().flex().flex_col().children(items);
        ui.add(div().w_full().flex().flex_col().gap(px(m::SPACING)).child(column(settings)).child(column(facts)));
    } else {
        let column = |items: Vec<olo_kit::Element>| div().flex_1().min_w_0().flex().flex_col().children(items);
        ui.add(div().flex().flex_row().items_start().gap(px(crate::form::COLUMN_GAP)).child(column(settings)).child(column(facts)));
    }
    forget_gone(ui, outputs, st);
    graphics(ui, outputs, st);
}

/// Arrangement: every output to scale, in its logical position; a click
/// picks one, a drag moves it (snapped against the others when let go).
fn map(ui: &mut Ui, all: &[OutputInfo], server: &Server, st: &State) {
    // Mirrors show another screen's picture: they aren't in the arrangement.
    let placed: Vec<OutputInfo> = all.iter().filter(|o| o.mirror_of.is_none() && !o.off).cloned().collect();
    let names: Vec<String> = placed.iter().map(|o| shown_name(o, all)).collect();
    let selected = st.selected.clone();
    let drag = st.drag.clone();
    let colour = ui.s.workspace_color(0);
    let server = server.clone();
    // Where each display was drawn, and the map's scale: what a press
    // and a drag go by (the drawing finds them, its element's listeners
    // read them).
    let found: Rc<RefCell<(Vec<(String, Bounds<Pixels>)>, f32)>> = Rc::default();
    let draggable = placed.len() > 1;
    let (drawn, of_map) = (found.clone(), placed.clone());
    let paint = move |g: &mut Painter, map: Bounds<Pixels>| {
        let placed = &of_map;
        let p = theme::palette();
        style::fill_rect(g, map, c(p.document_background));
        style::sunken(g, map, &p, false);
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for o in placed.iter() {
            let (w, h) = logical(o);
            x0 = x0.min(o.position.0 as f64);
            y0 = y0.min(o.position.1 as f64);
            x1 = x1.max(o.position.0 as f64 + w);
            y1 = y1.max(o.position.1 as f64 + h);
        }
        // (Inside the well by a spacing, scaled to fit it and centred: a
        // lone display whole, never cut at the well's edge.)
        let inner = map.dilate(px(-m::SPACING));
        let k = (f32::from(inner.size.width) as f64 / (x1 - x0)).min(f32::from(inner.size.height) as f64 / (y1 - y0)) as f32;
        let (cw, ch) = ((x1 - x0) as f32 * k, (y1 - y0) as f32 * k);
        let off = point(inner.center().x - px(cw / 2.0), inner.center().y - px(ch / 2.0));
        let rect_of = |o: &OutputInfo| {
            let (w, h) = logical(o);
            let b = Bounds { origin: point(off.x + px((o.position.0 as f64 - x0) as f32 * k), off.y + px((o.position.1 as f64 - y0) as f32 * k)), size: size(px(w as f32 * k), px(h as f32 * k)) };
            // (Displays side by side kept `TIGHT` apart: told apart at a
            // glance.)
            b.dilate(px(-m::TIGHT / 2.0))
        };
        // The dragged screen is drawn last, over the others.
        let mut order: Vec<usize> = (0..placed.len()).collect();
        order.sort_by_key(|&i| drag.as_ref().is_some_and(|(n, ..)| *n == placed[i].name));
        let mut hits = Vec::new();
        for i in order {
            let o = &placed[i];
            let mut r = style::snap(g, rect_of(o));
            hits.push((o.name.clone(), r));
            if let Some((n, from, to)) = &drag
                && *n == o.name
            {
                let moved = Bounds { origin: point(r.origin.x + (to.x - from.x), r.origin.y + (to.y - from.y)), size: r.size };
                r = style::snap(g, moved.intersect(&map.dilate(px(-2.0))));
            }
            let chosen = selected.as_deref() == Some(&o.name);
            let [rr, gg, bb] = colour;
            style::fill_rect(g, r, rgb((u32::from(rr) << 16) | (u32::from(gg) << 8) | u32::from(bb)).into());
            let border = if chosen { c(p.keyboard_navigation) } else { c(p.frame_focused[0]) };
            style::frame_rect(g, r, border);
            if chosen {
                style::frame_rect(g, style::inset(g, r, 1.0), border);
            }
            // A strip along the top for Deskbar: every display has its own.
            let line = style::hairline(g) * if chosen { 2.0 } else { 1.0 };
            let bar = Bounds { origin: point(r.left() + line, r.top() + line), size: size(r.size.width - line * 2.0, px(4.0)) };
            style::fill_rect(g, bar, c(p.panel_background));
            // (Cut short to its screen, which may be small beside a big one.)
            let room = (r.size.width - px(2.0 * m::TIGHT)).max(px(0.0));
            style::label_fit(g, r.center().x, r.center().y, style::Align::Center, names[i].clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), c(p.desktop_text), room);
            olo_kit::agent::record(
                g,
                olo_kit::agent::Node { role: "Button", name: Some(names[i].clone().into()), bounds: r, enabled: true, clickable: true, selected: Some(chosen), ..Default::default() },
            );
        }
        *drawn.borrow_mut() = (hits, k);
    };
    let at = found.clone();
    let down = ui.cx.listener(move |v: &mut PanelView, e: &MouseDownEvent, cx| {
        let Some((name, _)) = at.borrow().0.iter().rev().find(|(_, r)| r.contains(&e.position)).cloned() else { return };
        if let Some(st) = state_of(v) {
            st.selected = Some(name.clone());
            if draggable {
                st.drag = Some((name, e.position, e.position));
            }
            cx.notify();
        }
    });
    let moved = ui.cx.listener(|v: &mut PanelView, e: &MouseMoveEvent, cx| {
        if let Some(st) = state_of(v)
            && let Some(d) = st.drag.as_mut()
        {
            d.2 = e.position;
            cx.notify();
        }
    });
    let up = ui.cx.listener(move |v: &mut PanelView, e: &MouseUpEvent, cx| {
        if e.button != MouseButton::Left {
            return;
        }
        if let Some(st) = state_of(v)
            && let Some((name, from, to)) = st.drag.take()
        {
            let d = (f32::from(to.x - from.x), f32::from(to.y - from.y));
            if d != (0.0, 0.0) {
                rearrange(&placed, &name, d, found.borrow().1, &server);
            }
            cx.notify();
        }
    });
    // (The press on the map; the drag wherever the pointer goes.)
    // Leave space for the sensor controls on a short screen. Keep the
    // map still when the user selects a different display.
    let sensors = all.iter().any(|o| o.auto_rotate.is_some() || o.auto_brightness.is_some());
    let height = if sensors { 150.0 - m::CONTROL_HEIGHT - m::SPACING } else { 150.0 };
    ui.add(canvas(paint).w_full().h(px(height)).flex_shrink_0().on_mouse_down(MouseButton::Left, down).on_drag_move(moved).on_window_mouse_up(up));
}

/// The chosen display's resolution, refresh rate, scale, rotation, use,
/// main display and brightness. Its pop-ups' fields one width with the
/// panel box's (`panel_field`, the widest of theirs): that width, which
/// the panel box's take too.
#[allow(clippy::too_many_arguments)]
fn display_box(ui: &mut Ui, o: &OutputInfo, outputs: &[OutputInfo], power: Option<&PowerStatus>, server: &Server, st: &mut State, label_w: f32, panel_field: f32) -> f32 {
    // Resolutions, largest first; the refresh rate is a separate choice.
    let mut sizes: Vec<(i32, i32)> = o.modes.iter().map(|m| (m.width, m.height)).collect();
    sizes.sort_by(|a, b| (b.0 * b.1).cmp(&(a.0 * a.1)).then(b.0.cmp(&a.0)));
    sizes.dedup();
    let Some(current) = o.current_mode.clone().or_else(|| o.modes.first().cloned()) else {
        ui.note("This display reports no modes.");
        return panel_field;
    };
    let names: Vec<String> = sizes.iter().map(|&(w, h)| mode_text(&Mode { width: w, height: h, refresh: 0 })).collect();
    let i = sizes.iter().position(|&(w, h)| (w, h) == (current.width, current.height)).unwrap_or(0);
    let mut rates: Vec<i32> = o.modes.iter().filter(|m| (m.width, m.height) == (current.width, current.height)).map(|m| m.refresh).collect();
    rates.sort_by(|a, b| b.cmp(a));
    rates.dedup();
    let rate_texts: Vec<String> = rates.iter().map(|&r| hz_text(r)).collect();
    let scale_texts: Vec<String> = SCALES.iter().map(|&s| scale_text(s)).collect();
    let rotation_texts = vec![olo_kit::tr!("Standard").to_owned(), "90°".into(), "180°".into(), "270°".into()];
    // With other displays: extend the desktop, or show another display's
    // picture.
    let sources: Vec<OutputInfo> = outputs.iter().filter(|x| x.name != o.name && x.mirror_of.is_none() && !x.off).cloned().collect();
    let mut uses: Vec<String> = vec![olo_kit::words::tr("Extended desktop").into()];
    uses.extend(sources.iter().map(|x| olo_kit::tr!("Mirror of {}", shown_name(x, outputs))));
    // Last, switched off: out of the desktop, its windows on the others
    // (offered only while another display is on to take them).
    let others_on = outputs.iter().any(|x| x.name != o.name && !x.off);
    if others_on {
        uses.push(olo_kit::words::tr("Off").into());
    }
    let uses = if outputs.len() > 1 { uses } else { Vec::new() };
    // (Every pop-up of the window one width, this box's and the panel's,
    // as wide as the widest of their choices, a mirror's too: two widths
    // side by side, 112 beside 240, read as a mistake, and a mirror's name
    // was cut short: both looks and Opus's review, 2026-11-29.)
    // Line up Identify with the right edge of Use as. Leave room for the
    // main display note or checkbox beside the button.
    let mut field = field_width(names.iter().chain(&rate_texts).chain(&scale_texts).chain(&rotation_texts).chain(&uses)).max(panel_field);
    if !uses.is_empty() && o.mirror_of.is_none() && !o.off {
        let note = style::text_width(olo_kit::tr!("Main display: the desktop is here."), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL));
        let left = olo_kit::widgets::check_box_width("Make this the main display").max(m::TEXT_INSET + f32::from(note).ceil());
        let row = left + m::SPACING + olo_kit::widgets::button_width("Identify", false);
        field = field.max((row / 2.0).ceil() * 2.0);
    }
    // A new mode, to be kept or reverted (to what worked before, even
    // after several changes).
    let change = {
        let (name, shown, current, server) = (o.name.clone(), shown_name(o, outputs), current.clone(), server.clone());
        move |v: &mut PanelView, chosen: Mode, cx: &mut Cx<PanelView>| {
            if chosen == current {
                return;
            }
            let preview = ask_to_keep(v, cx, &name, &shown, Undo::Mode(current.clone()), &server);
            server.preview_output(&name, OutputConfig { mode: Some(chosen), ..Default::default() }, preview);
        }
    };
    let change = std::rc::Rc::new(change);
    {
        let (modes, sizes, current, change) = (o.modes.clone(), sizes.clone(), current.clone(), change.clone());
        let on = ui.on_view(move |v, i: &usize, cx| {
            let (w, h) = sizes[*i];
            // Keep the refresh rate if the new size offers it, else the fastest.
            let chosen = modes.iter().filter(|m| (m.width, m.height) == (w, h)).min_by_key(|m| ((m.refresh - current.refresh).abs(), -m.refresh)).cloned().unwrap_or(current.clone());
            change(v, chosen, cx);
            cx.notify();
        });
        let names = names.into_iter().map(SharedString::from).collect();
        ui.add(MenuField::new(format!("res-{}", o.name), names, i).label("Resolution:").divider(label_w).width(popup_width("Resolution:", label_w, field)).on_change(on));
    }
    let rate_names: Vec<SharedString> = rate_texts.into_iter().map(SharedString::from).collect();
    let ri = rates.iter().position(|&r| r == current.refresh).unwrap_or(0);
    let several = rates.len() > 1;
    {
        let (rates, current, change) = (rates.clone(), current.clone(), change.clone());
        let on = ui.on_view(move |v, i: &usize, cx| {
            change(v, Mode { refresh: rates[*i], ..current.clone() }, cx);
            cx.notify();
        });
        ui.add(MenuField::new(format!("hz-{}", o.name), rate_names, ri).label("Refresh rate:").divider(label_w).width(popup_width("Refresh rate:", label_w, field)).enabled(several).on_change(on));
    }
    // A display that can vary its refresh rate (VRR): each frame shown as
    // it comes, within its range.
    if let Some(vrr) = o.vrr {
        let (name, to) = (o.name.clone(), server.clone());
        let check = CheckBox::new("Variable refresh rate", vrr).wrap().id(format!("vrr-{}", o.name)).on_toggle(move |on, _| to.configure_output(&name, OutputConfig { vrr: Some(*on), ..Default::default() }));
        ui.add(div().pl(px(label_w)).child(check));
    }

    // A mirror shows its source as it is: no scale or rotation of its own.
    let si = SCALES.iter().position(|&s| (s - o.scale).abs() < 0.01).unwrap_or(4);
    if o.mirror_of.is_none() && !o.off {
        let (name, to) = (o.name.clone(), server.clone());
        menu(ui, format!("scale-{}", o.name), scale_texts, si, "Scale:", label_w, Some(field), move |i| {
            to.configure_output(&name, OutputConfig { scale: Some(SCALES[i]), ..Default::default() });
        });
        let ri = olo_protocol::ROTATIONS.iter().position(|&r| r == o.rotation).unwrap_or(0);
        let (name, to) = (o.name.clone(), server.clone());
        menu(ui, format!("rotation-{}", o.name), rotation_texts, ri, "Rotation:", label_w, Some(field), move |i| {
            to.configure_output(&name, OutputConfig { rotation: Some(olo_protocol::ROTATIONS[i]), ..Default::default() });
        });
        // A computer that folds into a tablet (an accelerometer and a
        // tablet switch): its picture turned as it's held, in tablet mode.
        if let Some(turns) = o.auto_rotate {
            let (name, to) = (o.name.clone(), server.clone());
            let check = CheckBox::new("Rotate automatically in tablet mode", turns)
                .wrap()
                .id(format!("auto-rotate-{}", o.name))
                .on_toggle(move |on, _| to.configure_output(&name, OutputConfig { auto_rotate: Some(*on), ..Default::default() }));
            ui.add(div().pl(px(label_w)).child(check));
        }
    }
    // A touch screen on it (Ben, 2026-11-06): its touches taken, or not
    // (on by default; a pen goes on working).
    if let Some(touch) = o.touch {
        let (name, to) = (o.name.clone(), server.clone());
        let check = CheckBox::new("Touch screen", touch).id(format!("touch-{}", o.name)).on_toggle(move |on, _| to.configure_output(&name, OutputConfig { touch: Some(*on), ..Default::default() }));
        ui.add(div().pl(px(label_w)).child(check));
    }
    // Extend the desktop, or show another display's picture.
    if !uses.is_empty() {
        let now = if o.off { uses.len() - 1 } else { o.mirror_of.as_ref().and_then(|m| sources.iter().position(|x| &x.name == m)).map_or(0, |i| i + 1) };
        let off_at = others_on.then_some(uses.len() - 1);
        // A display others mirror can't mirror in turn.
        let mirrored = outputs.iter().any(|x| x.mirror_of.as_ref() == Some(&o.name));
        let (name, server) = (o.name.clone(), server.clone());
        ui.enabled_if(!mirrored, |ui| {
            menu(ui, format!("use-{}", o.name), uses, now, olo_kit::en!("Use as:"), label_w, Some(field), move |i| {
                if Some(i) == off_at {
                    server.configure_output(&name, OutputConfig { enabled: Some(false), mirror: Some(String::new()), ..Default::default() });
                    return;
                }
                let mirror = match i.checked_sub(1).and_then(|i| sources.get(i)) {
                    None => String::new(),
                    Some(x) if x.key.is_empty() => x.name.clone(),
                    Some(x) => x.key.clone(),
                };
                server.configure_output(&name, OutputConfig { mirror: Some(mirror), enabled: Some(true), ..Default::default() });
            });
        });
    }
    if o.mirror_of.is_none() && !o.off {
        let (cw, ch) = if o.rotation % 180 == 90 { (current.height, current.width) } else { (current.width, current.height) };
        let (lw, lh) = (cw as f64 / SCALES[si], ch as f64 / SCALES[si]);
        // Under the fields' text.
        ui.add(div().pl(px(label_w + m::TEXT_INSET)).child(StringView::new(olo_kit::tr!("Looks like {} × {}", format!("{:.0}", lw), format!("{:.0}", lh))).dim(true)));
    }
    if outputs.len() > 1 && o.mirror_of.is_none() && !o.off {
        let key = if o.key.is_empty() { o.name.clone() } else { o.key.clone() };
        let make_main = ui.edit(move |s, on: bool| {
            if on {
                s.display.main = Some(key.clone());
            }
        });
        let server = server.clone();
        // The note under the fields' text, the check box under the fields.
        let left = if o.main {
            div().pl(px(m::TEXT_INSET)).child(StringView::new("Main display: the desktop is here.").dim(true).wrap(true)).into_element()
        } else {
            CheckBox::new("Make this the main display", false).wrap().on_toggle(make_main).into_element()
        };
        ui.add(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(m::SPACING))
                .max_w(px(label_w + field))
                .pl(px(label_w))
                .child(div().flex_1().min_w_0().child(left))
                .child(Button::new("Identify").on_click(move |_, _| server.identify_outputs())),
        );
    }

    // Each display whose brightness app_server can set (the built-in
    // one's backlight, monitors controlled over USB).
    let builtin = power.and_then(|p| p.brightness).filter(|_| display_name(o) == "Built-in Display" || outputs.len() == 1);
    if let Some(level) = o.brightness.or(builtin).filter(|_| !o.off) {
        if st.brightness.as_ref().is_some_and(|(_, _, at)| at.elapsed() > crate::form::HELD) {
            st.brightness = None;
        }
        let v = st.brightness.as_ref().filter(|(n, ..)| *n == o.name).map_or(level, |(_, l, _)| *l);
        let (name, slid) = (o.name.clone(), server.clone());
        let on = ui.on_view(move |view, v: &f32, cx| {
            if let Some(st) = state_of(view) {
                st.brightness = Some((name.clone(), *v, Instant::now()));
            }
            slid.set_output_brightness(&name, *v);
            crate::form::again_once_let_go(cx);
            cx.notify();
        });
        ui.add(Slider::new(format!("brightness-{}", o.name), v, 0.0..=1.0).step(1.0 / 64.0).label("Brightness").value_text(format!("{:.0}%", v * 100.0)).on_change(on));
        // A light sensor: the brightness follows the room's light, and the
        // slider and keys move it above or below what the light gives.
        if let Some(follows) = o.auto_brightness {
            let (name, to) = (o.name.clone(), server.clone());
            let check = CheckBox::new("Adjust brightness automatically", follows)
                .wrap()
                .id(format!("auto-brightness-{}", o.name))
                .on_toggle(move |on, _| to.configure_output(&name, OutputConfig { auto_brightness: Some(*on), ..Default::default() }));
            ui.add(div().pl(px(label_w)).child(check));
        }
    }
    field
}

/// The display's panel: what it is, how Olo draws for it and why, and
/// the person's corrections (`olo_protocol::panels`). (Its rows: in a
/// box of their own, or a tab beside Colour's.)
fn panel_box(ui: &mut Ui, o: &OutputInfo, label_w: f32, server: &Server, field: f32) {
    use olo_protocol::panels::{Source, Subpixel, Technology, TextMode};
    let Some(panel) = o.panel.clone() else { return };
    (|ui: &mut Ui| {
        // A label in the fields' label column, its value under their text,
        // a control's height (so beside the display's settings, the rows
        // go in step).
        let row = |ui: &mut Ui, label: &str, value: &str| {
            ui.add(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .min_h(px(m::CONTROL_HEIGHT))
                    .child(div().w(px(label_w + m::TEXT_INSET)).flex_shrink_0().child(StringView::new(olo_kit::words::of_text(label))))
                    .child(div().flex_1().min_w_0().child(StringView::new(value.to_owned()).wrap(true))),
            );
        };
        let maker = [o.make.as_str(), o.model.as_str()].iter().filter(|s| !s.is_empty() && **s != "Unknown").copied().collect::<Vec<_>>().join(" ");
        row(ui, "Make:", if maker.is_empty() { olo_kit::words::tr("Not told") } else { &maker });
        let (w, h) = o.physical_size_mm;
        let size = if w > 0 && h > 0 {
            let inches = ((w * w + h * h) as f64).sqrt() / 25.4;
            match panel.ppi {
                Some(ppi) => olo_kit::tr!("{}″ ({} × {} mm), {} pixels per inch", format!("{:.0}", inches), w, h, format!("{:.0}", ppi)),
                None => format!("{inches:.0}″ ({w} × {h} mm)"),
            }
        } else {
            olo_kit::words::tr("Not told").into()
        };
        row(ui, "Size:", &size);
        row(ui, "Refresh:", &format!("{:.0} Hz", panel.refresh_hz));

        // Each correction: Automatic (Olo's, with what it is) or a choice,
        // the field the window's one width (`field`: the display's box's
        // and this one's choices).
        let [techs, stripes, texts] = panel_choices(&panel);
        let current = panel.text.unwrap_or(TextMode::Hinted);

        let i = if panel.technology_from == Source::Setting { TECHS.iter().position(|t| *t == panel.technology).map_or(0, |i| i + 1) } else { 0 };
        let (name, server2) = (o.name.clone(), server.clone());
        menu(ui, format!("technology-{}", o.name), techs, i, "Technology:", label_w, Some(field), move |i| {
            let technology = Some(if i == 0 { Technology::Unknown } else { TECHS[i - 1] });
            server2.configure_output(&name, OutputConfig { technology, ..Default::default() });
        });

        let i = if panel.subpixel_from == Source::Setting { STRIPES.iter().position(|s| *s == panel.subpixel).map_or(0, |i| i + 1) } else { 0 };
        let (name, server2) = (o.name.clone(), server.clone());
        menu(ui, format!("stripes-{}", o.name), stripes, i, "Stripes:", label_w, Some(field), move |i| {
            let subpixel = Some(if i == 0 { Subpixel::Unknown } else { STRIPES[i - 1] });
            server2.configure_output(&name, OutputConfig { subpixel, ..Default::default() });
        });

        let i = if panel.text_from == Source::Setting { MODES.iter().position(|t| *t == current).map_or(0, |i| i + 1) } else { 0 };
        let (name, server2) = (o.name.clone(), server.clone());
        menu(ui, format!("text-{}", o.name), texts, i, "Text:", label_w, Some(field), move |i| {
            let text = Some(if i == 0 { TextMode::Auto } else { MODES[i - 1] });
            server2.configure_output(&name, OutputConfig { text, ..Default::default() });
        });
        // Why, under the fields' text.
        ui.add(div().pl(px(label_w + m::TEXT_INSET)).child(StringView::new(olo_kit::words::of_said(&panel.text_why)).dim(true).wrap(true)));
    })(ui);
}

/// A panel's technologies, stripes and text modes, as offered after
/// Automatic.
const TECHS: [olo_protocol::panels::Technology; 3] = {
    use olo_protocol::panels::Technology;
    [Technology::Lcd, Technology::MiniLed, Technology::Oled]
};
const STRIPES: [olo_protocol::panels::Subpixel; 5] = {
    use olo_protocol::panels::Subpixel;
    [Subpixel::Rgb, Subpixel::Bgr, Subpixel::VerticalRgb, Subpixel::VerticalBgr, Subpixel::None]
};
const MODES: [olo_protocol::panels::TextMode; 4] = {
    use olo_protocol::panels::{Subpixel, TextMode};
    [TextMode::Hinted, TextMode::Unhinted, TextMode::Subpixel(Subpixel::Rgb), TextMode::Subpixel(Subpixel::Bgr)]
};

/// The panel box's three pop-ups' choices, as they are offered:
/// Technology's, Stripes' and Text's, each Automatic (Olo's, with what
/// it takes it to be and why) and then each choice.
fn panel_choices(panel: &olo_protocol::panels::Panel) -> [Vec<String>; 3] {
    use olo_protocol::panels::{Source, Subpixel, TextMode};
    use olo_kit::words::tr;
    let from = |source: Source| match source {
        Source::Display => tr("the display says"),
        Source::Guess => tr("Olo's guess"),
        Source::Setting => tr("your choice"),
    };
    let automatic = || tr("Automatic").to_owned();
    let auto = |what, source| olo_kit::tr!("Automatic: {} ({})", tr(what), from(source));
    let mut techs = vec![if panel.technology_from == Source::Setting { automatic() } else { auto(panel.technology.label(), panel.technology_from) }];
    techs.extend(TECHS.iter().map(|t| tr(t.label()).to_owned()));
    let mut stripes = vec![if panel.subpixel_from == Source::Setting { automatic() } else { auto(panel.subpixel.label(), panel.subpixel_from) }];
    stripes.extend(STRIPES.iter().map(|s| tr(s.label()).to_owned()));
    let label = |t: TextMode| match t {
        TextMode::Subpixel(Subpixel::Bgr) => tr("Subpixel, BGR order"),
        TextMode::Subpixel(_) => tr("Subpixel, RGB order"),
        t => tr(t.label()),
    };
    let current = panel.text.unwrap_or(TextMode::Hinted);
    let mut texts = vec![if panel.text_from == Source::Setting { automatic() } else { olo_kit::tr!("Automatic: {}", label(current)) }];
    texts.extend(MODES.iter().map(|t| label(*t).to_owned()));
    [techs, stripes, texts]
}

/// The display's colours: what it can show, how sRGB's colours are shown
/// on a wide one, and HDR on one that has it (app_server's `color`). (Its
/// rows, for the tab beside the panel's.)
fn color_box(ui: &mut Ui, o: &OutputInfo, shown: &str, label_w: f32, server: &Server, st: &mut State) {
    let Some(color) = o.color.clone() else { return };
    let Some(primaries) = color.primaries() else { return };
    (|ui: &mut Ui| {
        let row = |ui: &mut Ui, label: &str, value: String| {
            ui.add(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .min_h(px(m::CONTROL_HEIGHT))
                    .child(div().w(px(label_w + m::TEXT_INSET)).flex_shrink_0().child(StringView::new(olo_kit::words::of_text(label))))
                    .child(div().flex_1().min_w_0().child(StringView::new(value).wrap(true))),
            );
        };
        let gamut = match color.gamut() {
            Some((name, c)) if c < 0.995 => format!("{name} ({:.0}%)", c * 100.0),
            Some((name, _)) => name.to_string(),
            None => olo_kit::tr!("Narrower than sRGB ({}% of it)", format!("{:.0}", primaries.coverage(&olo_color::Primaries::SRGB) * 100.0)),
        };
        row(ui, "Colours:", gamut);
        if let Some(peak) = color.peak_nits {
            let light = match color.full_nits.filter(|f| (f - peak).abs() > 1.0) {
                Some(full) => olo_kit::tr!("{} cd/m² at most, {} over the whole screen", format!("{:.0}", peak), format!("{:.0}", full)),
                None => format!("{peak:.0} cd/m²"),
            };
            row(ui, "Light:", light);
        }
        // A wide display: sRGB's colours as meant, or stretched.
        if let Some(mode) = o.color_mode {
            let (name, to) = (o.name.clone(), server.clone());
            let i = usize::from(mode == ColorMode::Vivid);
            menu(ui, format!("colors-{}", o.name), vec!["Accurately".into(), "Vivid".into()], i, "Show sRGB:", label_w, None, move |i| {
                let color_mode = Some(if i == 1 { ColorMode::Vivid } else { ColorMode::Accurate });
                to.configure_output(&name, OutputConfig { color_mode, ..Default::default() });
            });
            let why = match mode {
                ColorMode::Accurate => "What's made for sRGB (nearly everything) looks as it was made; wider colours are for what has them.",
                ColorMode::Vivid => "sRGB's colours stretched over the panel's: brighter and more saturated than anything was made.",
            };
            ui.add(div().pl(px(label_w + m::TEXT_INSET)).child(StringView::new(why).dim(true).wrap(true)));
        }
        // A built-in panel whose HDR waits on a setting at start.
        if o.hdr.is_none() && o.hdr_needs_boot {
            ui.add(
                div()
                    .pl(px(label_w + m::TEXT_INSET))
                    .child(StringView::new("HDR needs a setting at the computer's start: Olo Doctor offers it (“The built-in display's HDR is off”).").dim(true).wrap(true)),
            );
        }
        // HDR, kept only once seen to work (an alert asks, and reverts it).
        if let Some(hdr) = o.hdr {
            let (name, shown, to) = (o.name.clone(), shown.to_owned(), server.clone());
            let on = ui.on_view(move |v, on: &bool, cx| {
                let config = OutputConfig { hdr: Some(*on), ..Default::default() };
                if *on {
                    let preview = ask_to_keep(v, cx, &name, &shown, Undo::Hdr, &to);
                    to.preview_output(&name, config, preview);
                } else {
                    to.configure_output(&name, config);
                }
                cx.notify();
            });
            ui.add(div().pl(px(label_w)).child(CheckBox::new("High dynamic range (HDR)", hdr).id(format!("hdr-{}", o.name)).on_toggle(on)));
            if hdr {
                let (name, to) = (o.name.clone(), server.clone());
                let nits = st.sdr_nits.as_ref().filter(|(n, _, at)| *n == o.name && at.elapsed() < crate::form::HELD).map_or(o.sdr_nits, |(_, v, _)| *v);
                let set = ui.on_view(move |view, v: &f32, cx| {
                    if let Some(st) = state_of(view) {
                        st.sdr_nits = Some((name.clone(), *v, Instant::now()));
                    }
                    to.configure_output(&name, OutputConfig { sdr_nits: Some(*v), ..Default::default() });
                    crate::form::again_once_let_go(cx);
                    cx.notify();
                });
                ui.add(
                    Slider::new(format!("sdr-{}", o.name), nits, color::MIN_SDR_NITS..=color::MAX_SDR_NITS)
                        .step(1.0)
                        .label("Everything else's brightness")
                        .value_text(format!("{nits:.0} cd/m²"))
                        .on_change(set),
                );
                let peak = color.peak_nits.unwrap_or(1000.0);
                // Level with the slider's label, which it draws at its own left.
                ui.add(StringView::new(olo_kit::tr!("HDR video and pictures shine up to {} cd/m²; everything else is shown this bright.", format!("{:.0}", peak))).dim(true).wrap(true));
            }
        }
    })(ui);
}

/// Move `name` by `delta` points in the map (`k` points per logical
/// pixel), snapped against the others. Every screen's position is sent so
/// the arrangement doesn't depend on which ones had been placed before.
fn rearrange(outputs: &[OutputInfo], name: &str, delta: (f32, f32), k: f32, server: &Server) {
    let Some(o) = outputs.iter().find(|o| o.name == name) else { return };
    let (w, h) = logical(o);
    let x = o.position.0 as f64 + (delta.0 / k) as f64;
    let y = o.position.1 as f64 + (delta.1 / k) as f64;
    let others: Vec<LRect> = outputs
        .iter()
        .filter(|x| x.name != name)
        .map(|x| {
            let (w, h) = logical(x);
            (x.position.0 as f64, x.position.1 as f64, w, h)
        })
        .collect();
    let Some(at) = snap((x, y, w, h), &others) else { return };
    if at == o.position {
        return;
    }
    for x in outputs.iter().filter(|x| x.name != name) {
        server.configure_output(&x.name, OutputConfig { position: Some(x.position), ..Default::default() });
    }
    server.configure_output(name, OutputConfig { position: Some(at), ..Default::default() });
}

/// Asks in an alert whether to keep a change just made to `name` (shown
/// as `shown`), undone by `undo` unless kept within `KEEP_SECS`: BeOS's
/// Screen preferences' "Do you wish to keep these settings?", an alert
/// rather than a line in the window, so it isn't missed. Changed again
/// while it asks (another resolution), it asks on with the time renewed,
/// undone to what worked before the first change; another change (another
/// display, HDR) keeps the first and asks about the new one.
fn ask_to_keep(v: &mut PanelView, cx: &mut Cx<PanelView>, name: &str, shown: &str, undo: Undo, server: &Server) -> Arc<()> {
    let Some(st) = state_of(v) else { return Arc::new(()) };
    let until = Instant::now() + Duration::from_secs(KEEP_SECS);
    if let Some(c) = &mut st.confirm
        && c.name == name
        && matches!((&c.undo, &undo), (Undo::Mode(_), Undo::Mode(_)) | (Undo::Hdr, Undo::Hdr))
    {
        c.until.set(until);
        c.changes += 1;
        return c.preview.clone();
    }
    if let Some(alert) = st.confirm.take().and_then(|c| c.alert) {
        alert.close(cx);
    }
    let until = Rc::new(Cell::new(until));
    let question = match undo {
        Undo::Mode(_) => olo_kit::tr!("Keep the new resolution of {}?", shown),
        Undo::Hdr => olo_kit::tr!("Keep HDR on for {}?", shown),
    };
    let says = Rc::new(|left: u64| if left == 1 { olo_kit::words::tr("Reverting in 1 second.").to_owned() } else { olo_kit::tr!("Reverting in {} seconds.", left) });
    let view = cx.view_ref();
    let answered = {
        let (name, undo, until, server) = (name.to_owned(), undo.clone(), until.clone(), server.clone());
        move |choice: &Option<usize>, cx: &mut WindowCx| {
            // Keep is the second button; Revert, Escape, the alert closed
            // or the time up undo it.
            if *choice != Some(1) {
                match &undo {
                    Undo::Mode(previous) => server.configure_output(&name, OutputConfig { mode: Some(previous.clone()), ..Default::default() }),
                    Undo::Hdr => server.configure_output(&name, OutputConfig { hdr: Some(false), ..Default::default() }),
                }
            }
            let until = until.clone();
            view.update(cx, move |v, cx| {
                if let Some(st) = state_of(v)
                    && st.confirm.as_ref().is_some_and(|c| Rc::ptr_eq(&c.until, &until))
                {
                    st.confirm = None;
                }
                cx.notify();
            });
        }
    };
    let alert = open_timed_alert(cx, "Display", "display", &question, &["Revert", "Keep"], Timeout { at: until.clone(), choice: 0, says }, answered);
    let preview = Arc::new(());
    if let Some(st) = state_of(v) {
        st.confirm = Some(Confirm { preview: preview.clone(), changes: 1, name: name.to_owned(), undo, until, alert });
    }
    preview
}

/// Several changes can share a countdown. Leave it running if any
/// change could still need reverting, including one awaiting a reply.
pub fn refused(v: &mut PanelView, cx: &mut Cx<PanelView>, preview: &Arc<()>) {
    if let Some(st) = state_of(v)
        && let Some(c) = &mut st.confirm
        && Arc::ptr_eq(&c.preview, preview)
    {
        c.changes -= 1;
        if c.changes == 0
            && let Some(alert) = st.confirm.take().and_then(|c| c.alert)
        {
            alert.close(cx);
        }
    }
}

/// A display asked about that's gone (unplugged): its alert closes.
fn forget_gone(ui: &mut Ui, outputs: &[OutputInfo], st: &mut State) {
    if st.confirm.as_ref().is_some_and(|c| !outputs.iter().any(|o| o.name == c.name))
        && let Some(alert) = st.confirm.take().and_then(|c| c.alert)
    {
        alert.close(ui.cx);
    }
}

/// With more than one GPU: what each drives (each display is composed by
/// the GPU it's wired to; app_server's `render_surface`).
fn graphics(ui: &mut Ui, outputs: &[OutputInfo], st: &mut State) {
    if !st.asked_gpus {
        st.asked_gpus = true;
        let hold = olo_kit::hold_first_show(ui.cx);
        ask_gpus(st, olo_kit::proxy(), hold);
    }
    let Some(gpus) = st.gpus.lock().unwrap().clone() else { return };
    // GPUs that draw: an Apple silicon Mac's display controller shows what
    // its one GPU draws, and is no second GPU.
    let gpus: Vec<GpuInfo> = gpus.into_iter().filter(|g| !g.scanout_only).collect();
    if gpus.len() < 2 {
        return;
    }
    let label_w = 90.0;
    let boot_known = gpus.iter().any(|g| g.boot);
    ui.bbox("Graphics", |ui| {
        for g in &gpus {
            // The displays connected to it now, by name; else its ports.
            // (Label and value laid out alike, as paragraphs: their first
            // lines level however the value wraps.)
            let shown: Vec<String> = outputs.iter().filter(|o| g.connectors.contains(&o.name)).map(|o| shown_name(o, outputs)).collect();
            let what = if shown.is_empty() { olo_kit::tr!("nothing now (its ports: {})", if g.connectors.is_empty() { olo_kit::words::tr("none").into() } else { g.connectors.join(", ") }) } else { shown.join(", ") };
            let label = if g.boot {
                "Built in:"
            } else if boot_known {
                "Second:"
            } else {
                "GPU:"
            };
            ui.add(
                div()
                    .flex()
                    .flex_row()
                    .child(div().w(px(label_w + m::TEXT_INSET)).flex_shrink_0().child(StringView::new(label).wrap(true)))
                    .child(div().flex_1().min_w_0().child(StringView::new(olo_kit::tr!("{} ({} driver) draws {}", g.name, g.driver, what)).wrap(true))),
            );
        }
        if boot_known {
            ui.add(
                div()
                    .pl(px(label_w + m::TEXT_INSET))
                    .child(StringView::new("Each display is drawn by the graphics it's wired to, so no frame crosses between them; the second sleeps while nothing uses it.").dim(true).wrap(true)),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The display's pop-ups are one width: 112 points, or as wide as the
    /// widest choice among them needs; a long label pushes its field over.
    #[test]
    fn its_popups_are_one_width() {
        let short: Vec<String> = vec!["60 Hz".into(), "Standard".into(), "90°".into()];
        assert_eq!(field_width(&short), FIELD);
        let long = vec!["Automatic: RGB stripes (Olo's guess)".to_owned(), "200% (Retina)".to_owned()];
        let wide = field_width(short.iter().chain(&long));
        assert!(wide > FIELD && wide % 2.0 == 0.0, "{wide}: wider, on the two-point grid");
        assert_eq!(popup_width("Scale:", 90.0, FIELD), 90.0 + FIELD);
        assert!(popup_width("A label much longer than its column:", 90.0, FIELD) > 90.0 + FIELD);
    }

    #[test]
    fn snaps_edge_to_edge() {
        let laptop = (0.0, 0.0, 1728.0, 1117.0);
        // Dropped a little above and right of the laptop's right edge: snaps against it.
        assert_eq!(snap((1750.0, -30.0, 1920.0, 1080.0), &[laptop]), Some((1728, 0)));
        // Dropped above, roughly centred: centred exactly on top.
        assert_eq!(snap((-80.0, -1050.0, 1920.0, 1080.0), &[laptop]), Some((-96, -1080)));
        // Dropped on top of it: moved to the nearest free edge.
        let (x, y) = snap((100.0, 900.0, 1920.0, 1080.0), &[laptop]).unwrap();
        assert!(!overlaps((x as f64, y as f64, 1920.0, 1080.0), laptop));
        assert_eq!(y, 1117);
        // Far away: still touching, sharing at least a strip of edge.
        assert_eq!(snap((1728.0, 5000.0, 1920.0, 1080.0), &[laptop]), Some((1728 - 64, 1117)));
    }
}
