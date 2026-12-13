//! Notifications: Do Not Disturb (now, and every day at set times), how
//! long banners stay, how the history fades away, and what each app's
//! notifications may do. The
//! settings live in their own file (`notifications.json`), which
//! olo-notifications and Deskbar's bell follow; a watcher thread keeps
//! the panel current when they change it.

use std::{
    sync::{
        Arc,
        mpsc::{Receiver, channel},
    },
    time::{Duration, Instant, SystemTime},
};

use olo_kit::{
    Bounds, Cx, FontWeight, Painter, ParentElement as _, ScrollHandle, SharedString, Styled as _, WindowCx, canvas, div, metrics as m, point, px, size,
    style::{self, c},
    theme,
    widgets::{CheckBox, MenuField, ScrollView, StringView},
};
use olo_protocol::{AppNotifications, ClockSettings, NotificationSettings};

use crate::{Msg, PanelView, form::Ui, panel};

/// What the watcher hands over: the settings and the apps known to have
/// sent notifications.
type Loaded = (NotificationSettings, Vec<String>);

pub struct State {
    settings: Option<NotificationSettings>,
    apps: Vec<String>,
    rx: Receiver<Loaded>,
    /// Our own last change: the watcher's echoes of older files are
    /// ignored for a moment after it.
    edited: Option<Instant>,
    /// The settings and the history, followed as they change while the
    /// panel is open (`olo_kit::watch`).
    _watch: Option<olo_kit::watch::Watch>,
    scroll: ScrollHandle,
    /// A frame is due as Do Not Disturb's minutes count down.
    ticking: bool,
}

impl State {
    pub fn new(_cx: &mut Cx<PanelView>) -> State {
        let (tx, rx) = channel();
        // Tests (the layout lint): the defaults and apps with long names,
        // not this account's files.
        if cfg!(test) {
            drop(tx);
            let apps = ["Telegram", "Google Chrome", "Olo Passwords", "Microsoft Teams (work or school)", "Visual Studio Code - Insiders"].map(str::to_owned).to_vec();
            return State { settings: Some(NotificationSettings::default()), apps, rx, edited: None, _watch: None, scroll: ScrollHandle::new(), ticking: false };
        }
        let proxy = olo_kit::proxy();
        let read = Arc::new(move || {
            // The settings, and the history (for apps new to it).
            let _ = tx.send((NotificationSettings::load(), known_apps()));
            proxy.send(Msg::Redraw);
        });
        let now = read.clone();
        std::thread::Builder::new().name("notifications-read".into()).spawn(move || now()).expect("thread");
        let history = olo_kit::state_dir().join("notifications").join("history.json");
        let watch = olo_kit::watch::watch([NotificationSettings::path(), history], move |_| read());
        State { settings: None, apps: Vec::new(), rx, edited: None, _watch: watch, scroll: ScrollHandle::new(), ticking: false }
    }
}

fn state_of(v: &mut PanelView) -> Option<&mut State> {
    match &mut v.state {
        panel::State::Notifications(st) => Some(st),
        _ => None,
    }
}

/// A change to the settings, saved (off the UI thread).
fn change(v: &mut PanelView, f: impl FnOnce(&mut NotificationSettings)) {
    let Some(st) = state_of(v) else { return };
    let Some(s) = st.settings.as_mut() else { return };
    let before = s.clone();
    f(s);
    if *s == before {
        return;
    }
    st.edited = Some(Instant::now());
    let s = s.clone();
    std::thread::spawn(move || {
        if let Err(e) = s.save() {
            tracing::warn!("notification settings: {e}");
        }
    });
}

/// A control's change to the settings.
fn set<T: Clone + 'static>(ui: &Ui, f: impl Fn(&mut NotificationSettings, T) + 'static) -> impl Fn(&T, &mut WindowCx) + 'static {
    ui.on_view(move |v, value: &T, cx| {
        change(v, |s| f(s, value.clone()));
        cx.notify();
    })
}

fn check(ui: &mut Ui, label: impl Into<SharedString>, on: bool, f: impl Fn(&mut NotificationSettings, bool) + 'static) {
    let c = CheckBox::new(label, on).enabled(ui.enabled()).on_toggle(set(ui, f));
    ui.add(c);
}

/// Apps that have sent notifications (from the history), by name.
fn known_apps() -> Vec<String> {
    let path = olo_kit::state_dir().join("notifications").join("history.json");
    let v: serde_json::Value = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let mut apps: Vec<String> = v.as_array().into_iter().flatten().filter_map(|e| e["app"].as_str()).filter(|a| !a.is_empty()).map(str::to_owned).collect();
    apps.sort_by_key(|a| a.to_lowercase());
    apps.dedup();
    apps
}

/// "10:30 PM" or "22:30", as the clock shows times.
fn time_text(clock: &ClockSettings, minute: u16) -> String {
    olo_kit::when::civil_time(minute as u32 / 60, minute as u32 % 60, None, clock.twenty_four_hour)
}

/// A time of day in half hours.
fn time_menu(ui: &mut Ui, id: &str, label: &str, clock: &ClockSettings, value: u16, f: fn(&mut (u16, u16), u16)) -> MenuField {
    let names: Vec<SharedString> = (0..48).map(|i| time_text(clock, i * 30).into()).collect();
    let divider = f32::from(style::text_width(label.to_owned(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL))) + 8.0;
    let on = set(ui, move |s, i: usize| {
        if let Some(sched) = s.schedule.as_mut() {
            f(sched, i as u16 * 30);
        }
    });
    MenuField::new(id.to_owned(), names, (value / 30).min(47) as usize).label(label.to_owned()).divider(divider).width(divider + 130.0).on_change(on)
}

pub fn ui(ui: &mut Ui, st: &mut State) {
    while let Ok((settings, apps)) = st.rx.try_recv() {
        if st.edited.is_none_or(|t| t.elapsed() > Duration::from_millis(1500)) {
            st.settings = Some(settings);
        }
        st.apps = apps;
    }
    let Some(s) = st.settings.clone() else {
        ui.note("Reading…");
        return;
    };
    let clock = ui.s.clock.clone();
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // Two columns: how notifications behave (when they're quiet, how long
    // a banner stays, what the history keeps), and where they show (the
    // bell, the dots, each app's). In one column the panel was 802 points
    // tall with five apps, taller than the smallest screen has room for,
    // from the day Unread Dots came (2026-12-01; the lint that would have
    // said so wasn't running Preferences' panels: tools/hooks/ui-lint).
    let left = ui.collect(|ui| {
        ui.bbox("Do Not Disturb", |ui| {
            ui.note("No banners and no sounds (errors still show).");
            let on = s.dnd && s.dnd_until.is_none_or(|t| now < t);
            let label = match s.dnd_until {
                Some(t) if on => {
                    // Counting down: shown again as the next minute goes.
                    if !st.ticking {
                        st.ticking = true;
                        let wait = Duration::from_secs(t.saturating_sub(now) % 60 + 1);
                        ui.cx.after_do(wait, |v, cx| {
                            if let Some(st) = state_of(v) {
                                st.ticking = false;
                            }
                            cx.notify();
                        });
                    }
                    olo_kit::words::count(t.saturating_sub(now).div_ceil(60), "Do Not Disturb (for 1 more minute)", "Do Not Disturb (for {n} more minutes)")
                }
                _ => olo_kit::words::tr("Do Not Disturb").to_owned(),
            };
            check(ui, label, on, |s, on| {
                s.dnd = on;
                s.dnd_until = None;
            });
            check(ui, "Every day at set times", s.schedule.is_some(), |s, daily| s.schedule = daily.then_some((22 * 60, 7 * 60)));
            if let Some((from, to)) = s.schedule {
                let from = time_menu(ui, "dnd-from", olo_kit::words::tr("From:"), &clock, from, |s, v| s.0 = v);
                let to = time_menu(ui, "dnd-to", olo_kit::words::tr_keyed("Until:", "to:"), &clock, to, |s, v| s.1 = v);
                // (Under the check box's words, not two points past them.)
                ui.add(div().flex().flex_row().gap(px(m::SPACING)).pl(px(m::MARK_SIZE + m::MARK_GAP)).child(from).child(to));
            }
            check(ui, "While sharing or recording the screen (errors wait too)", s.while_sharing, |s, v| s.while_sharing = v);
        });
        ui.bbox("Banners", |ui| {
            // 0: never (errors still show).
            const CHOICES: [u32; 6] = [3, 6, 10, 20, 30, 0];
            let mut names: Vec<SharedString> = CHOICES.iter().map(|&s| if s == 0 { "Never".into() } else { seconds_text(s).into() }).collect();
            let i = match CHOICES.iter().position(|&c| c == s.seconds) {
                Some(i) => i,
                None => {
                    names.push(seconds_text(s.seconds).into());
                    names.len() - 1
                }
            };
            let on = set(ui, |s, i: usize| {
                if let Some(&c) = CHOICES.get(i) {
                    s.seconds = c;
                }
            });
            ui.add(MenuField::new("banner-seconds", names, i).label("Show banners for:").divider(170.0).on_change(on));
            ui.note(if s.seconds == 0 { "Only errors show; the rest go to the history." } else { "Unless the app says; kept while the pointer is over it." });
        });
        ui.bbox("History", |ui| {
            const CHOICES: [u32; 8] = [15, 30, 60, 120, 240, 480, 1440, 10080];
            let mut names: Vec<SharedString> = CHOICES.iter().map(|&m| duration_text(m).into()).collect();
            let i = match CHOICES.iter().position(|&c| c == s.fade_minutes) {
                Some(i) => i,
                None => {
                    names.push(duration_text(s.fade_minutes).into());
                    names.len() - 1
                }
            };
            let on = set(ui, |s, i: usize| {
                if let Some(&c) = CHOICES.get(i) {
                    s.fade_minutes = c;
                }
            });
            // (As tall as the menu beside it: their labels level at 1.25×.)
            let fade = CheckBox::new("Tidy away read notifications after", s.fade).height(m::CONTROL_HEIGHT).on_toggle(set(ui, |s, v| s.fade = v));
            ui.add(div().flex().flex_row().items_center().gap(px(m::SPACING)).child(fade).child(MenuField::new("fade-minutes", names, i).width(110.0).enabled(s.fade).on_change(on)));
            let strip = s.clone();
            ui.add(canvas(move |g, b| fade_strip(g, b, &strip)).w_full().h(px(10.0 + style::SMALL_SIZE + 4.0)));
            ui.note(if s.fade { "Read ones fade, then move to Cleared; unread ones stay." } else { "Kept until you clear them (the last 200)." });
            check(ui, "Only the latest of the same notification", s.one_of_each, |s, v| s.one_of_each = v);
            ui.note("One like it again from the same app (its title and text) takes the earlier one's place while that's still showing or unread.");
        });
    });
    let right = ui.collect(|ui| {
        ui.bbox("Deskbar", |ui| {
            ui.note("Unread notifications put a blue dot beside their app.");
            // The count on the tray's bell: the look's own blue (the colour
            // of unread, as the dots are), or a hue.
            let hues = olo_theme::Hue::ALL;
            let names: Vec<SharedString> = std::iter::once("The look's own").chain(hues.iter().map(|h| h.name())).map(SharedString::from).collect();
            let at = s.badge.and_then(|b| hues.iter().position(|h| *h == b)).map_or(0, |i| i + 1);
            let on = set(ui, move |s, i: usize| s.badge = i.checked_sub(1).and_then(|i| hues.get(i).copied()));
            ui.add(MenuField::new("bell-badge", names, at).label("The bell's count in:").divider(170.0).on_change(on));
        });
        // A window's or a tab's red dot: whether it fades once read, and over
        // how long (Ben, 2026-12-01). The desktop's own setting, not the
        // notifications service's: app_server draws a window's and each app
        // its tabs' (`Settings::unread_dot_fade`).
        ui.bbox("Unread Dots", |ui| {
            const CHOICES: [u32; 7] = [1, 2, 3, 5, 10, 20, 30];
            let (fades, seconds) = (ui.s.unread_dot_fades, ui.s.unread_dot_fade_seconds);
            let mut names: Vec<SharedString> = CHOICES.iter().map(|&s| seconds_text(s).into()).collect();
            let i = match CHOICES.iter().position(|&c| c == seconds) {
                Some(i) => i,
                None => {
                    names.push(seconds_text(seconds).into());
                    names.len() - 1
                }
            };
            let on = ui.edit(|s, i: usize| {
                if let Some(&c) = CHOICES.get(i) {
                    s.unread_dot_fade_seconds = c;
                }
            });
            // (As tall as the menu beside it, as History's.)
            let fade = CheckBox::new("Fade out once looked at, over", fades).id("dot-fades").height(m::CONTROL_HEIGHT).on_toggle(ui.edit(|s, v: bool| s.unread_dot_fades = v));
            ui.add(div().flex().flex_row().items_center().gap(px(m::SPACING)).child(fade).child(MenuField::new("dot-fade-seconds", names, i).width(110.0).enabled(fades).on_change(on)));
            ui.note(if fades {
                "A red dot beside a window’s or a tab’s name says something there is unread."
            } else {
                "A red dot beside a window’s or a tab’s name says something there is unread. It goes the moment you look."
            });
        });
        apps_ui(ui, st, &s);
    });
    // (The apps' list takes what is spare under the right column's boxes,
    // to the left column's foot, and shrinks and scrolls where the apps
    // are more than the screen has room for: the row and its columns give
    // way, the boxes don't.)
    let column = |items: Vec<olo_kit::Element>| div().flex_1().min_w_0().min_h_0().flex().flex_col().gap(px(m::SPACING)).children(items);
    ui.add(div().flex_1().min_h_0().flex().flex_row().gap(px(crate::form::COLUMN_GAP)).child(column(left)).child(column(right)));
}

/// "15 minutes", "1 hour", "8 hours", "1 day", "1 week", in the
/// person's language (each counted as it says it).
fn duration_text(minutes: u32) -> String {
    use olo_kit::words::count;
    match minutes {
        m if m > 0 && m % 10080 == 0 => count(u64::from(m / 10080), "1 week", "{n} weeks"),
        m if m > 0 && m % 1440 == 0 => count(u64::from(m / 1440), "1 day", "{n} days"),
        m if m > 0 && m % 60 == 0 => count(u64::from(m / 60), "1 hour", "{n} hours"),
        m => count(u64::from(m), "1 minute", "{n} minutes"),
    }
}

/// "6 seconds", in the person's language.
fn seconds_text(s: u32) -> String {
    olo_kit::words::count(u64::from(s), "1 second", "{n} seconds")
}

/// How the history fades: a sunken strip lit in the yellow of a tab in
/// front (as unread notifications are marked) where a notification is
/// new, fading as it ages, with now at its left and the end at its right
/// (with fading off, lit evenly and dimmed, as a disabled control is).
fn fade_strip(g: &mut Painter, r: Bounds<Pixels>, s: &NotificationSettings) {
    let p = theme::palette();
    let bar = style::snap(g, Bounds { origin: r.origin, size: size(r.size.width, px(10.0)) });
    g.with_element_opacity((!s.fade).then_some(0.4), |g| {
        style::fill_rect(g, bar, c(p.document_background));
        let span = s.fade_minutes.max(1) as u64 * 60;
        let steps = (f32::from(bar.size.width) / 2.0).ceil() as usize;
        for k in 0..steps {
            let x0 = bar.left() + px(k as f32 * 2.0);
            let strength = s.strength(span * k as u64 / steps as u64);
            let color = olo_kit::palette::mix(p.document_background, p.tab_focused, strength);
            style::fill_rect(g, Bounds::from_corners(point(x0, bar.top()), point((x0 + px(2.0)).min(bar.right()), bar.bottom())), c(color));
        }
        style::sunken(g, bar, &p, false);
    });
    let dim = style::disabled_text(&p);
    let y = bar.bottom() + px(3.0 + style::SMALL_SIZE / 2.0);
    // (Painted here, so asked for here: the kit doesn't translate a
    // painter's words.)
    let end = if s.fade { olo_kit::tr!("{} later: gone", duration_text(s.fade_minutes)) } else { olo_kit::words::tr("Never fade").to_owned() };
    let font = style::ui_font(FontWeight::NORMAL);
    style::label(g, bar.left(), y, style::Align::Left, olo_kit::words::tr("Now"), style::SMALL_SIZE, font.clone(), dim);
    style::label(g, bar.right(), y, style::Align::Right, end, style::SMALL_SIZE, font, dim);
}

use olo_kit::Pixels;

/// Each app's column of choices, as it is now.
fn columns(a: &AppNotifications) -> [bool; 3] {
    [a.banners, a.sounds, a.history]
}

/// App `app`'s choices with column `k` set to `v` (none kept for an app
/// with the defaults).
fn set_column(s: &mut NotificationSettings, app: &str, k: usize, v: bool) {
    let mut a = s.app(app);
    *[&mut a.banners, &mut a.sounds, &mut a.history][k] = v;
    if a == AppNotifications::default() {
        s.apps.remove(app);
    } else {
        s.apps.insert(app.to_owned(), a);
    }
}

/// The apps, each with what its notifications may do.
fn apps_ui(ui: &mut Ui, st: &mut State, s: &NotificationSettings) {
    let p = theme::palette();
    let mut apps: Vec<String> = st.apps.iter().chain(s.apps.keys()).cloned().collect();
    apps.sort_by_key(|a| a.to_lowercase());
    apps.dedup();
    const NAMES: [&str; 3] = ["Banners", "Sounds", "History"];
    const COLUMN: f32 = 62.0;
    let dim = style::disabled_text(&p);
    // The heading, the columns' names smaller on its line.
    let mut head = div().flex().flex_row().items_end().h(px(m::LIST_ROW)).child(div().flex_1().child(StringView::new("Applications").bold(true)));
    for name in NAMES {
        head = head.child(div().w(px(COLUMN)).flex().justify_center().child(StringView::new(name).color(dim).small(true).beside(style::PLAIN_SIZE)));
    }
    ui.add(head.pr(px(2.0 + 14.0 - COLUMN / 2.0 + COLUMN / 2.0)));
    if apps.is_empty() {
        ui.add(
            div().flex_1().min_h(px(60.0)).child(
                canvas(move |g, b| {
                    let p = theme::palette();
                    style::fill_rect(g, b, c(p.document_background));
                    style::sunken(g, b, &p, false);
                    style::label(
                        g,
                        b.center().x,
                        b.center().y,
                        style::Align::Center,
                        olo_kit::words::tr("Apps appear here once they have sent a notification."),
                        style::SMALL_SIZE,
                        style::ui_font(FontWeight::NORMAL),
                        style::disabled_text(&p),
                    );
                })
                .size_full(),
            ),
        );
        return;
    }
    // All of them at once: each column checked if every app's is, mixed
    // if some are; a click sets the column for every app.
    let all: Vec<[bool; 3]> = apps.iter().map(|a| columns(&s.app(a))).collect();
    // (In by the view's frame too, as its marks are at the right: its name
    // over the apps' names. It was two points left of them.)
    let mut row = div().flex().flex_row().items_center().h(px(m::LIST_ROW)).pl(px(2.0 + 6.0)).child(div().flex_1().child(StringView::new("All Apps").bold(true)));
    for k in 0..NAMES.len() {
        let on = all.iter().filter(|a| a[k]).count();
        let names = apps.clone();
        let toggle = set(ui, move |s, v: bool| {
            for app in &names {
                set_column(s, app, k, v);
            }
        });
        row = row.child(div().w(px(COLUMN)).flex().justify_center().child(CheckBox::new("", on == all.len()).id(format!("all-apps-{k}")).mixed(on > 0 && on < all.len()).on_toggle(toggle)));
    }
    // (Its marks over the apps' in the scroll view below: the view's
    // frame and its bar, as the heading.)
    ui.add(row.pr(px(2.0 + olo_kit::widgets::SCROLL_BAR)));
    let mut rows = Vec::new();
    for app in &apps {
        let a = s.app(app);
        let color = if a.blocked() { dim } else { c(p.document_text) };
        let mut r = div().flex().flex_row().items_center().h(px(m::LIST_ROW)).pl(px(6.0)).child(div().flex_1().overflow_hidden().child(StringView::new(app.clone()).color(color)));
        for (k, v) in columns(&a).into_iter().enumerate() {
            let name = app.clone();
            let toggle = set(ui, move |s, v: bool| set_column(s, &name, k, v));
            r = r.child(div().w(px(COLUMN)).flex().justify_center().child(CheckBox::new("", v).id(format!("app-{app}-{k}")).on_toggle(toggle)));
        }
        rows.push(r);
    }
    ui.add(div().flex_1().min_h_0().child(ScrollView::new(&st.scroll).background(p.document_background).child(div().flex().flex_col().children(rows))));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(duration_text(15), "15 minutes");
        assert_eq!(duration_text(60), "1 hour");
        assert_eq!(duration_text(480), "8 hours");
        assert_eq!(duration_text(1440), "1 day");
        assert_eq!(duration_text(10080), "1 week");
        assert_eq!(duration_text(90), "90 minutes");
    }

    #[test]
    fn local_dates_quiet_hours_use_the_pending_choice() {
        crate::test_language::in_language("ja", || {
            olo_kit::clock::set_twenty_four_hour(true);
            let clock = ClockSettings { twenty_four_hour: false, ..Default::default() };
            assert_eq!(time_text(&clock, 22 * 60 + 30), "午後10:30");
        });
    }

    #[test]
    fn times() {
        let mut clock = ClockSettings { twenty_four_hour: true, ..Default::default() };
        assert_eq!(time_text(&clock, 22 * 60 + 30), "22:30");
        clock.twenty_four_hour = false;
        assert_eq!(time_text(&clock, 7 * 60), "7:00 AM");
    }
}
