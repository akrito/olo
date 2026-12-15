//! Weather: the forecast for the places a person keeps, every detail of
//! it, and an assistant to ask about it (Ben, 2026-11-14: "create an olo
//! weather native app that has configurable data providers and comes with
//! for now tomorrow.io as the provider … the weather app needs to be
//! extremely detailed, showing the data from every core data layer … it
//! needs to support saving locations, showing current weather and rest of
//! the day weather as well as next 3 days and next 7 days … i will use
//! this not just for personal needs like knowing when the rain might stop
//! but also to know when the clouds might be high enough to skydive or
//! when the cloud bases are not too low or when it's likely to be socked
//! in all day … the app needs to be very intuitive and beautifully
//! designed").
//!
//! - provider.rs: where forecasts come from (tomorrow.rs, demo.rs), the
//!   cache; model.rs: a forecast, every layer; units.rs: what's read.
//! - key.rs: the provider's key, in Passwords (kept, or a reference).
//! - places.rs: the places kept, and finding one.
//! - assistant.rs: questions about the forecast, answered from all of it.
//! - view.rs: the window; dialogs.rs: Add Place and Data Provider.
//!
//! `olo-weather --print [PLACE]` prints a kept place's forecast as JSON
//! (the cached one; with `--fetch`, fetched now), for agents and scripts,
//! with no window.

mod assistant;
mod demo;
mod dialogs;
mod glance;

#[cfg(test)]
#[path = "../../../tools/dev/test_language.rs"]
mod test_language;
mod key;
mod model;
mod places;
mod provider;
#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;
mod tomorrow;
mod units;
mod view;

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use olo_kit::{
    Child, Cx, Element, Messenger, ScrollHandle, View, WindowHandle, WindowOptions,
    instance::{self, Launch},
    widgets::{TextField, TextFieldEvent, text_field},
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    model::Forecast,
    places::Place,
    provider::{Error, Provider},
    units::Units,
};

pub const APP_ID: &str = "olo.weather";
/// How old a forecast may be before it's fetched again.
pub const FRESH: i64 = 30 * 60;

/// What Weather keeps (`$XDG_CONFIG_HOME/olo/weather.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub provider: String,
    pub key: key::Source,
    pub places: Vec<Place>,
    pub chosen: usize,
    pub units: Units,
    /// Rest of Today, Next 3 Days, Next 7 Days.
    pub tab: usize,
    /// The assistant shown beside the forecast.
    pub assistant: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { provider: "tomorrow.io".into(), key: key::Source::None, places: Vec::new(), chosen: 0, units: Units::default(), tab: 0, assistant: true }
    }
}

fn settings_path() -> std::path::PathBuf {
    olo_kit::config_dir().join("weather.json")
}

/// The demo: a made-up place and forecast, nothing saved
/// (`OLO_WEATHER_DEMO=1`: tests, screenshots, agent screens).
fn demo() -> bool {
    std::env::var("OLO_WEATHER_DEMO").is_ok_and(|v| !v.is_empty() && v != "0")
}

/// A place's forecast, and how fetching it goes.
#[derive(Default)]
pub struct Entry {
    pub forecast: Option<Arc<Forecast>>,
    /// The fetch under way: its number, its stop, and what it's doing.
    pub fetching: Option<(u64, Arc<AtomicBool>, &'static str)>,
    /// What the fetch under way obtains its key for.
    pub fetch_for: Option<key::Binding>,
    pub error: Option<Error>,
    /// The cache has been asked for, and has answered.
    pub loaded: bool,
    pub read: bool,
    /// After a fetch failed: not before then (seconds).
    pub retry_at: Option<i64>,
}

/// A question being answered.
pub struct Asking {
    pub n: u64,
    pub cancel: Arc<AtomicBool>,
    pub question: String,
    pub so_far: String,
    pub model: String,
}

#[derive(Clone)]
pub enum Msg {
    /// What the cache had for a place (by its id).
    Loaded(String, Option<Arc<Forecast>>),
    /// What fetch `n` is doing now.
    Stage(u64, &'static str),
    /// Fetch `n` reads its key now, for this (the manager named).
    Reading(u64, key::Binding),
    /// Fetch `n` for a place is done: the key, if it was read for it, and
    /// what the key was for.
    Fetched(u64, String, Result<Arc<Forecast>, Error>, Option<Arc<Zeroizing<String>>>, key::Binding),
    /// Time to look whether the shown forecast is old (by its number).
    Due(u64),
    Asked(assistant::Asked),
    /// A place to keep (Add Place).
    AddPlace(Place),
    /// A provider and where its key is (Data Provider).
    Provider(String, key::Source),
    /// A place's time zone and height looked up (by its id), for one found
    /// without them.
    Located(String, Result<(Option<String>, Option<f64>), Error>),
    /// A kept place's own name (Rename Place; empty: the name it was
    /// found as).
    RenamePlace(usize, String),
    /// The password manager chosen in Preferences ▸ Security, now and
    /// after each change.
    Manager(olo_protocol::PasswordManager),
}

pub struct Weather {
    pub settings: Settings,
    demo: bool,
    pub entries: HashMap<String, Entry>,
    /// The key held, the manager chosen, and which reads still count.
    keys: key::Keys,
    fetches: u64,
    due: u64,
    /// Each range's own scroll (each keeps its place).
    pub scrolls: [ScrollHandle; 3],
    pub chat_scroll: ScrollHandle,
    /// The places' column and the assistant's: beside the forecast while
    /// there's room, else giving way, in front alone when asked for (the
    /// kit's SidePane; View ▸ Show Places and Show Assistant).
    pub places_pane: olo_kit::widgets::SidePane,
    pub assistant_pane: olo_kit::widgets::SidePane,
    pub question: Child<TextField>,
    pub turns: Vec<assistant::Turn>,
    pub asking: Option<Asking>,
    asks: u64,
    /// The spans the last answer pointed to, marked on the chart.
    pub spans: Vec<assistant::Window>,
    key_dialog: Option<WindowHandle<dialogs::KeyDialog>>,
    add_dialog: Option<WindowHandle<dialogs::AddPlace>>,
    rename_dialog: Option<WindowHandle<dialogs::RenamePlace>>,
    /// The places whose time zone is being looked up, by id.
    locating: std::collections::HashSet<String>,
}

/// What's kept across an upgrade in place.
#[derive(Serialize, Deserialize, Default)]
struct Saved {
    chosen: usize,
    tab: usize,
    assistant: bool,
    turns: Vec<(String, String, bool)>,
}

/// Where the place at `i` is once the one at `from` moved to `to`.
pub fn moved_index(i: usize, from: usize, to: usize) -> usize {
    if i == from {
        to
    } else if from < i && i <= to {
        i - 1
    } else if to <= i && i < from {
        i + 1
    } else {
        i
    }
}

/// A place's id (its cache's and its entry's).
pub fn place_id(p: &Place) -> String {
    format!("{:.3},{:.3}", p.lat, p.lon)
}

impl Weather {
    fn new(cx: &mut Cx<Self>) -> Weather {
        let demo = demo();
        let mut settings: Settings = if demo { Settings::default() } else { olo_kit::store::load(&settings_path()).unwrap_or_default() };
        if demo {
            settings.provider = "demo".into();
            settings.places = vec![Place::demo()];
        }
        let saved: Option<Saved> = olo_kit::restored_state().and_then(|s| serde_json::from_str(&s).ok());
        let mut turns = Vec::new();
        if let Some(s) = &saved {
            settings.chosen = s.chosen;
            settings.tab = s.tab;
            settings.assistant = s.assistant;
            turns = s.turns.iter().map(|(q, a, failed)| assistant::Turn { question: q.clone(), answer: a.clone(), windows: Vec::new(), failed: *failed }).collect();
        }
        let question = text_field(cx, |f| f.name("Question").hint("Ask about the weather…"));
        cx.subscribe(&question, |v: &mut Weather, e: &TextFieldEvent, cx| {
            if matches!(e, TextFieldEvent::Entered) {
                v.ask_typed(cx);
            }
        });
        let mut w = Weather {
            settings,
            demo,
            entries: HashMap::new(),
            keys: key::Keys::default(),
            fetches: 0,
            due: 0,
            scrolls: [ScrollHandle::new(), ScrollHandle::new(), ScrollHandle::new()],
            chat_scroll: ScrollHandle::new(),
            places_pane: olo_kit::widgets::SidePane::new(view::SIDEBAR, view::SIDEBAR).first(olo_kit::widgets::Front::Rest),
            assistant_pane: olo_kit::widgets::SidePane::new(view::ASSISTANT, view::ASSISTANT_MIN).first(olo_kit::widgets::Front::Rest),
            question,
            turns,
            asking: None,
            asks: 0,
            spans: Vec::new(),
            key_dialog: None,
            add_dialog: None,
            rename_dialog: None,
            locating: Default::default(),
        };
        if !demo {
            // (Told only of a change of manager, not of every setting.)
            let to_view = cx.messenger();
            let last = std::sync::Mutex::new(None);
            olo_kit::settings::watch(move |s| {
                let manager = s.security.passwords.manager;
                if last.lock().unwrap_or_else(|e| e.into_inner()).replace(manager) != Some(manager) {
                    to_view.send(Msg::Manager(manager));
                }
            });
        }
        w.refresh(false, cx);
        w.locate_missing(cx);
        w
    }

    /// The time zone and height of each place kept without them (found by
    /// its address, or typed as coordinates), looked up on a worker and
    /// kept: once each, or again at the next start if it couldn't be.
    fn locate_missing(&mut self, cx: &mut Cx<Self>) {
        if self.demo {
            return;
        }
        for p in &self.settings.places {
            let id = place_id(p);
            if p.timezone.is_some() || !self.locating.insert(id.clone()) {
                continue;
            }
            let (lat, lon) = (p.lat, p.lon);
            cx.work(move || places::locate(lat, lon), move |r| Msg::Located(id, r));
        }
    }

    pub fn provider(&self) -> &'static dyn Provider {
        provider::by_id(&self.settings.provider)
    }

    pub fn place(&self) -> Option<&Place> {
        self.settings.places.get(self.settings.chosen).or(self.settings.places.first())
    }

    pub fn entry(&self) -> Option<&Entry> {
        self.place().and_then(|p| self.entries.get(&place_id(p)))
    }

    /// Whether a key is wanted and not given.
    pub fn needs_key(&self) -> bool {
        self.provider().needs_key() && self.settings.key == key::Source::None
    }

    fn save(&self) {
        if !self.demo {
            olo_kit::store::save(settings_path(), &self.settings);
        }
    }

    /// Every place kept up to date (Ben, 2026-11-15: "they should also all
    /// refresh without needing a click on them"): each read from the cache
    /// once, then fetched when its forecast is 30 minutes old (`FRESH`;
    /// `force`, the shown one now), the shown one first, one fetch at a
    /// time (tomorrow.io takes three requests a second, and a fetch is two),
    /// a place whose fetch failed waited out by itself (a limit, all of
    /// them); then a look again when the next is due. Nothing runs between.
    fn refresh(&mut self, force: bool, cx: &mut Cx<Self>) {
        let now = provider::now();
        let provider = self.provider();
        let n = self.settings.places.len();
        let chosen = self.settings.chosen.min(n.saturating_sub(1));
        let order: Vec<usize> = std::iter::once(chosen).chain((0..n).filter(|i| *i != chosen)).filter(|i| *i < n).collect();
        let mut reading = false;
        for &i in &order {
            let place = self.settings.places[i].clone();
            let id = place_id(&place);
            let entry = self.entries.entry(id.clone()).or_default();
            if !entry.read {
                entry.read = true;
                cx.work(move || provider::cached(provider, &place).map(Arc::new), move |f| Msg::Loaded(id, f));
            }
            reading |= !entry.loaded;
        }
        // (What the cache has first: a fetch only for what it hasn't.)
        if reading || self.entries.values().any(|e| e.fetching.is_some()) {
            return;
        }
        let mut next: Option<i64> = None;
        for &i in &order {
            let place = self.settings.places[i].clone();
            let Some(e) = self.entries.get(&place_id(&place)) else { continue };
            let kept = e.forecast.as_ref().filter(|f| f.provider == self.settings.provider);
            let old_at = kept.map_or(now, |f| f.fetched + FRESH);
            let due = e.retry_at.map_or(old_at, |t| t.max(old_at));
            if due <= now || (force && i == chosen) {
                self.fetch(place, cx);
                return;
            }
            next = Some(next.map_or(due, |t| t.min(due)));
        }
        if let Some(t) = next {
            self.look_again_in(t - now, cx);
        }
    }

    /// Fetch `place`'s forecast on a worker (the key read from Passwords
    /// first, if it isn't held yet).
    fn fetch(&mut self, place: Place, cx: &mut Cx<Self>) {
        if self.needs_key() {
            return;
        }
        self.fetches += 1;
        let n = self.fetches;
        let stop = Arc::new(AtomicBool::new(false));
        let id = place_id(&place);
        let provider = self.provider();
        let binding = self.keys.binding(&self.settings.provider, &self.settings.key);
        let held = self.keys.held(&binding);
        let first = if held.is_none() && provider.needs_key() { key::waiting(&self.settings.key, self.keys.manager().unwrap_or_default()) } else { "Fetching…" };
        let entry = self.entries.entry(id.clone()).or_default();
        entry.fetching = Some((n, stop.clone(), first));
        entry.fetch_for = Some(binding.clone());
        let stage = cx.messenger();
        cx.work(
            move || {
                let got = key::obtain(provider, binding, held, &|b| {
                    stage.send(Msg::Reading(n, b.clone()));
                });
                let key = match got.key {
                    Ok(k) => k,
                    Err(e) => return (Err(e), None, got.used),
                };
                let read = got.read.then(|| key.clone());
                // (Retired while its key was read: nothing fetched or kept.)
                if stop.load(Ordering::Relaxed) {
                    return (Err(Error::Stopped), None, got.used);
                }
                stage.send(Msg::Stage(n, "Fetching…"));
                let result = provider.fetch(&key, &place, &stop).map(|f| {
                    provider::keep(&f, &place);
                    Arc::new(f)
                });
                (result, read, got.used)
            },
            move |(result, read, used)| Msg::Fetched(n, id, result, read, used),
        );
        cx.invalidate();
    }

    /// Stop the fetches under way for what isn't chosen now (another
    /// manager, provider or key source): what they bring would count for
    /// nothing. Whether any was.
    fn retire_superseded(&mut self) -> bool {
        let now = self.keys.binding(&self.settings.provider, &self.settings.key);
        let mut retired = false;
        for e in self.entries.values_mut() {
            if e.fetch_for.as_ref().is_some_and(|b| b.superseded_by(&now)) {
                if let Some((_, stop, _)) = e.fetching.take() {
                    stop.store(true, Ordering::Relaxed);
                    retired = true;
                }
                e.fetch_for = None;
            }
        }
        retired
    }

    /// Look again in `seconds` whether a forecast is old.
    fn look_again_in(&mut self, seconds: i64, cx: &mut Cx<Self>) {
        self.due += 1;
        cx.after(Duration::from_secs(seconds.clamp(60, FRESH) as u64), Msg::Due(self.due));
    }

    pub fn choose(&mut self, i: usize, cx: &mut Cx<Self>) {
        // (Chosen in the places in front of the forecast: the forecast.)
        self.places_pane.show_rest();
        if i < self.settings.places.len() && i != self.settings.chosen {
            self.settings.chosen = i;
            self.spans.clear();
            self.save();
            self.refresh(false, cx);
            cx.invalidate();
        }
    }

    pub fn set_tab(&mut self, tab: usize, cx: &mut Cx<Self>) {
        if tab < 3 && tab != self.settings.tab {
            self.settings.tab = tab;
            self.save();
            cx.invalidate();
        }
    }

    /// Mark `spans` on the chart, in a tab that shows them all: the
    /// narrowest (`always`), or another only if this one doesn't.
    fn mark(&mut self, spans: Vec<assistant::Window>, always: bool, cx: &mut Cx<Self>) {
        let now = provider::now();
        let wanted = self.place().cloned().zip(self.entry().and_then(|e| e.forecast.clone())).and_then(|(place, f)| {
            let want = view::tab_for(&place, &f, &spans, now)?;
            let shows = view::tab_range(&place, &f, self.settings.tab, now).1 >= spans.iter().map(|s| s.end).max()? as f64;
            (always || !shows).then_some(want)
        });
        self.spans = spans;
        if let Some(tab) = wanted {
            self.set_tab(tab, cx);
        }
        cx.invalidate();
    }

    /// Show turn `i`'s spans on the chart (a span under its answer
    /// clicked).
    pub fn show_spans(&mut self, i: usize, cx: &mut Cx<Self>) {
        // (From the assistant in front of the forecast: the forecast.)
        self.assistant_pane.show_rest();
        if let Some(t) = self.turns.get(i) {
            let spans = t.windows.clone();
            self.mark(spans, true, cx);
        }
    }

    pub fn remove_place(&mut self, i: usize, cx: &mut Cx<Self>) {
        if i >= self.settings.places.len() {
            return;
        }
        let gone = self.settings.places.remove(i);
        provider::forget(&gone);
        self.entries.remove(&place_id(&gone));
        if self.settings.chosen >= self.settings.places.len() {
            self.settings.chosen = self.settings.places.len().saturating_sub(1);
        }
        self.spans.clear();
        self.save();
        self.refresh(false, cx);
        cx.invalidate();
        cx.invalidate();
    }

    pub fn set_units(&mut self, units: Units, cx: &mut Cx<Self>) {
        if units != self.settings.units {
            self.settings.units = units;
            self.save();
            cx.invalidate();
        }
    }

    pub fn open_add_place(&mut self, cx: &mut Cx<Self>) {
        if olo_kit::raise(self.add_dialog.as_ref()) {
            return;
        }
        self.add_dialog = Some(dialogs::AddPlace::open(cx.messenger()));
    }

    /// Place `from` moved to `to` (dragged in the list, Move Up, Move
    /// Down; Ben, 2026-11-15: "places should be reorderable by dragging
    /// them"), the one shown still shown, kept.
    pub fn move_place(&mut self, from: usize, to: usize, cx: &mut Cx<Self>) {
        let n = self.settings.places.len();
        if from >= n || to >= n || from == to {
            return;
        }
        let shown = self.settings.chosen.min(n - 1);
        let place = self.settings.places.remove(from);
        self.settings.places.insert(to, place);
        self.settings.chosen = moved_index(shown, from, to);
        self.save();
        cx.invalidate();
    }

    /// Rename Place… for place `i`.
    pub fn open_rename(&mut self, i: usize, cx: &mut Cx<Self>) {
        if olo_kit::raise(self.rename_dialog.as_ref()) {
            return;
        }
        let Some(place) = self.settings.places.get(i) else { return };
        self.rename_dialog = Some(dialogs::RenamePlace::open(i, place, cx.messenger()));
    }

    /// Place `i` called `name` (empty, or the name it was found as: no
    /// name of its own), kept.
    pub fn rename_place(&mut self, i: usize, name: &str, cx: &mut Cx<Self>) {
        let Some(place) = self.settings.places.get_mut(i) else { return };
        let name = name.trim();
        place.label = (!name.is_empty() && name != place.name).then(|| name.to_owned());
        self.save();
        cx.invalidate();
    }

    pub fn open_key_dialog(&mut self, cx: &mut Cx<Self>) {
        if olo_kit::raise(self.key_dialog.as_ref()) {
            return;
        }
        self.key_dialog = Some(dialogs::KeyDialog::open(self.settings.provider.clone(), self.settings.key.clone(), self.keys.manager().unwrap_or_default(), cx.messenger()));
    }

    /// Ask what's typed in the assistant's field.
    pub fn ask_typed(&mut self, cx: &mut Cx<Self>) {
        let q = self.question.read(cx).text().trim().to_owned();
        if !q.is_empty() {
            self.question.update(cx, |f, cx| f.set_text("", cx));
            self.ask(q, cx);
        }
    }

    /// Ask the assistant `question` about the shown forecast.
    pub fn ask(&mut self, question: String, cx: &mut Cx<Self>) {
        let (Some(place), Some(forecast)) = (self.place().cloned(), self.entry().and_then(|e| e.forecast.clone())) else { return };
        self.stop_asking();
        if !self.settings.assistant {
            self.settings.assistant = true;
            self.save();
        }
        self.asks += 1;
        let n = self.asks;
        let cancel = Arc::new(AtomicBool::new(false));
        // (Answers that came: not what went wrong, nor one stopped before
        // a word.)
        let history: Vec<olo_ai::Turn> = self.turns.iter().filter(|t| !t.failed && !t.answer.is_empty()).map(|t| olo_ai::Turn { question: t.question.clone(), answer: t.answer.clone() }).collect();
        let system = assistant::system(&place, &forecast, &self.settings.units, provider::now());
        let send = cx.messenger();
        assistant::ask(n, question.clone(), system, history, cancel.clone(), move |a| {
            send.send(Msg::Asked(a));
        });
        self.asking = Some(Asking { n, cancel, question, so_far: String::new(), model: String::new() });
        self.chat_scroll.scroll_to_bottom(cx);
        cx.invalidate();
    }

    pub fn stop_asking(&mut self) {
        if let Some(a) = self.asking.take() {
            a.cancel.store(true, Ordering::Relaxed);
            // (What was asked stays, with as much as came: none, if it
            // was stopped before anything did.)
            let answer = if a.so_far.is_empty() { String::new() } else { format!("{} …", a.so_far) };
            self.turns.push(assistant::Turn { question: a.question, answer, windows: Vec::new(), failed: false });
        }
    }

    pub fn new_conversation(&mut self, cx: &mut Cx<Self>) {
        self.stop_asking();
        self.turns.clear();
        self.spans.clear();
        cx.invalidate();
    }

    /// The whole of what the window shows, as text (Edit ▸ Copy): the
    /// place, now, and each day.
    pub fn as_text(&self) -> String {
        view::summary(self)
    }

    pub fn menus(&self) -> Vec<olo_kit::Menu> {
        use olo_kit::Menu;
        let has = self.place().is_some();
        let u = self.settings.units;
        let unit = |label: &'static str, command: &'static str, on: bool| (label, command, on);
        let groups: [(&str, Vec<(&str, &str, bool)>); 6] = [
            ("Temperature", vec![unit("Celsius (°C)", "units:c", u.temperature == units::Temperature::Celsius), unit("Fahrenheit (°F)", "units:f", u.temperature == units::Temperature::Fahrenheit)]),
            (
                "Wind",
                vec![
                    unit("Kilometres an Hour", "units:kmh", u.speed == units::Speed::Kmh),
                    unit("Miles an Hour", "units:mph", u.speed == units::Speed::Mph),
                    unit("Metres a Second", "units:ms", u.speed == units::Speed::Ms),
                    unit("Knots", "units:kt", u.speed == units::Speed::Knots),
                ],
            ),
            ("Cloud Heights", vec![unit("Metres", "units:m", u.height == units::Height::Metres), unit("Feet", "units:ft", u.height == units::Height::Feet)]),
            ("Visibility", vec![unit("Kilometres", "units:km", u.distance == units::Distance::Km), unit("Miles", "units:mi", u.distance == units::Distance::Miles)]),
            ("Precipitation", vec![unit("Millimetres", "units:mm", u.precipitation == units::Precipitation::Mm), unit("Inches", "units:in", u.precipitation == units::Precipitation::Inches)]),
            ("Pressure", vec![unit("Hectopascals", "units:hpa", u.pressure == units::Pressure::Hpa), unit("Inches of Mercury", "units:inhg", u.pressure == units::Pressure::InHg)]),
        ];
        let mut units_menu = Menu::new("Units").item("All Metric", "units:metric").checked(u == Units::METRIC).item("All Imperial", "units:imperial").checked(u == Units::IMPERIAL);
        for (title, items) in groups {
            let mut m = Menu::new(title);
            for (label, command, on) in items {
                m = m.item(label, command).checked(on);
            }
            units_menu = units_menu.separator().submenu(m);
        }
        let asking = self.asking.is_some();
        vec![
            Menu::new("File")
                .app_items(Some("weather"))
                .item("Add Place…", "add-place")
                .key("n")
                .enabled(!self.needs_key())
                .item("Rename Place…", "rename-place")
                .enabled(has)
                .item("Remove Place", "remove-place")
                .enabled(has)
                .separator()
                .item("Data Provider…", "provider")
                .item("Refresh", "refresh")
                .key("r")
                .enabled(has && !self.needs_key())
                .close_quit(),
            Menu::new("Edit").item("Copy", "copy").key("c").enabled(self.entry().is_some_and(|e| e.forecast.is_some())),
            Menu::new("View")
                .item("Rest of Today", "tab:0")
                .key("1")
                .checked(self.settings.tab == 0)
                .item("Next 3 Days", "tab:1")
                .key("2")
                .checked(self.settings.tab == 1)
                .item("Next 7 Days", "tab:2")
                .key("3")
                .checked(self.settings.tab == 2)
                .separator()
                .submenu(units_menu)
                .separator()
                .item("Show Places", "places")
                .checked(self.places_pane.showing())
                .item("Show Assistant", "assistant")
                .key("j")
                .checked(self.assistant_pane.showing()),
            Menu::new("Assistant")
                .item("Ask…", "ask")
                .key("l")
                .enabled(has)
                .item("Stop", "stop")
                .enabled(asking)
                .separator()
                .item("New Conversation", "new-conversation")
                .enabled(!self.turns.is_empty() || asking),
        ]
    }
}

impl View for Weather {
    type Message = Msg;

    fn message(&mut self, message: Msg, cx: &mut Cx<Self>) {
        match message {
            Msg::Loaded(id, forecast) => {
                if let Some(e) = self.entries.get_mut(&id) {
                    e.loaded = true;
                    if e.forecast.is_none() {
                        e.forecast = forecast;
                    }
                }
                // Then fetched, what was kept that's old.
                self.refresh(false, cx);
            }
            Msg::Stage(n, stage) => {
                for e in self.entries.values_mut() {
                    if let Some((m, _, s)) = &mut e.fetching
                        && *m == n
                    {
                        *s = stage;
                    }
                }
            }
            Msg::Reading(n, used) => {
                let now = self.keys.binding(&self.settings.provider, &self.settings.key);
                let Some(e) = self.entries.values_mut().find(|e| e.fetching.as_ref().is_some_and(|(m, ..)| *m == n)) else { return };
                // Asked of a manager no longer chosen (app_server named it
                // to the read before Preferences changed): retired, and
                // asked of the one chosen now.
                if used.superseded_by(&now) {
                    if let Some((_, stop, _)) = e.fetching.take() {
                        stop.store(true, Ordering::Relaxed);
                    }
                    e.fetch_for = None;
                    self.refresh(false, cx);
                } else {
                    if let Some((_, _, s)) = &mut e.fetching {
                        *s = used.waiting();
                    }
                    e.fetch_for = Some(used);
                }
            }
            Msg::Fetched(n, id, result, read, used) => {
                let Some(e) = self.entries.get_mut(&id) else { return };
                if e.fetching.as_ref().is_none_or(|(m, ..)| *m != n) {
                    return;
                }
                e.fetching = None;
                e.fetch_for = None;
                // What was obtained for another manager, provider or key
                // source than is chosen now counts for nothing: not its
                // key, its forecast or its failure. The place is fetched
                // again for what is chosen.
                if !self.keys.counts(&used, &self.settings.provider, &self.settings.key) {
                    self.refresh(false, cx);
                    cx.invalidate();
                    return;
                }
                if let Some(k) = read {
                    self.keys.keep(used, k);
                    // A key read again ends every place's wait for one.
                    for other in self.entries.values_mut() {
                        if matches!(other.error, Some(Error::Key(_) | Error::Settings)) {
                            other.error = None;
                            other.retry_at = None;
                        }
                    }
                }
                let Some(e) = self.entries.get_mut(&id) else { return };
                match result {
                    Ok(f) => {
                        e.forecast = Some(f);
                        e.error = None;
                        e.retry_at = None;
                    }
                    Err(Error::Stopped) => {}
                    Err(err) => {
                        tracing::warn!("weather: {err}");
                        // A key refused is let go of, to be read again.
                        if matches!(err, Error::Key(_)) {
                            self.keys.forget();
                        }
                        let retry = match &err {
                            Error::Limit(_, Some(s)) => *s as i64,
                            Error::Limit(..) => 15 * 60,
                            Error::Unreachable(_) => 5 * 60,
                            Error::Settings => 60,
                            _ => FRESH,
                        };
                        let now = provider::now();
                        let at = now + retry;
                        e.retry_at = Some(at);
                        // A limit, a refused key or an unknown choice of
                        // manager is every place's: they all wait, so the
                        // person isn't asked again for each place until
                        // they try again (Refresh) or the settings change.
                        // A place with nothing fresh to show says why.
                        if matches!(err, Error::Limit(..) | Error::Key(_) | Error::Settings) {
                            let shared = !matches!(err, Error::Limit(..));
                            for other in self.entries.values_mut() {
                                other.retry_at = Some(other.retry_at.map_or(at, |t| t.max(at)));
                                let stale = other.forecast.as_ref().is_none_or(|f| f.provider != self.settings.provider || now - f.fetched >= FRESH);
                                if shared && stale {
                                    other.error = Some(err.clone());
                                }
                            }
                        }
                        if let Some(e) = self.entries.get_mut(&id) {
                            e.error = Some(err);
                        }
                    }
                }
                // The next place, or a look again when one's due.
                self.refresh(false, cx);
                cx.invalidate();
            }
            Msg::Due(n) => {
                if n == self.due {
                    self.refresh(false, cx);
                }
                return;
            }
            Msg::Asked(a) => match a {
                assistant::Asked::Model(n, model) => match &mut self.asking {
                    Some(asking) if asking.n == n => asking.model = model,
                    _ => return,
                },
                assistant::Asked::SoFar(n, words) => match &mut self.asking {
                    Some(asking) if asking.n == n => {
                        asking.so_far = words;
                        self.chat_scroll.scroll_to_bottom(cx);
                    }
                    _ => return,
                },
                assistant::Asked::Done(n, result) => {
                    let Some(asking) = self.asking.take_if(|a| a.n == n) else { return };
                    let turn = match result {
                        Ok((answer, windows)) => {
                            self.mark(windows.clone(), false, cx);
                            assistant::Turn { question: asking.question, answer, windows, failed: false }
                        }
                        Err(e) => assistant::Turn { question: asking.question, answer: e, windows: Vec::new(), failed: true },
                    };
                    self.turns.push(turn);
                    self.chat_scroll.scroll_to_bottom(cx);
                    cx.invalidate();
                }
            },
            Msg::AddPlace(place) => {
                let at = match self.settings.places.iter().position(|p| p.same(&place)) {
                    Some(i) => i,
                    None => {
                        self.settings.places.push(place);
                        self.settings.places.len() - 1
                    }
                };
                self.settings.chosen = usize::MAX;
                self.choose(at, cx);
                self.locate_missing(cx);
            }
            Msg::Located(id, result) => {
                self.locating.remove(&id);
                let Ok((zone, elevation)) = result else { return };
                let Some(p) = self.settings.places.iter_mut().find(|p| place_id(p) == id) else { return };
                if p.timezone.is_none() {
                    p.timezone = zone;
                }
                if p.elevation.is_none() {
                    p.elevation = elevation;
                }
                self.save();
                cx.invalidate();
            }
            Msg::RenamePlace(i, name) => self.rename_place(i, &name, cx),
            Msg::Manager(manager) => {
                let changed = self.keys.set_manager(manager);
                if let Some(dialog) = &self.key_dialog {
                    dialog.update(move |v, cx| v.set_manager(manager, cx));
                }
                // With a reference, the reads under way for the manager
                // before are retired, and what it refused (or what wasn't
                // asked while the choice was unknown) is asked of this one.
                if changed && matches!(self.settings.key, key::Source::Reference { .. }) {
                    // (A fetch retired is made again, for the manager now.)
                    let mut asked = self.retire_superseded();
                    for e in self.entries.values_mut() {
                        if matches!(e.error, Some(Error::Key(_) | Error::Settings)) {
                            e.error = None;
                            e.retry_at = None;
                            asked = true;
                        }
                    }
                    self.refresh(asked, cx);
                }
            }
            Msg::Provider(provider, source) => {
                let changed = provider != self.settings.provider || source != self.settings.key;
                self.settings.provider = provider;
                if source != key::Source::None || !self.provider().needs_key() {
                    self.settings.key = source;
                }
                self.keys.forget();
                self.retire_superseded();
                self.save();
                if changed {
                    for e in self.entries.values_mut() {
                        e.error = None;
                        e.retry_at = None;
                    }
                    self.refresh(true, cx);
                }
                cx.invalidate();
            }
        }
        cx.invalidate();
    }

    fn command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        match command {
            // (Off with no key yet, as its menu item says: the key first,
            // Data Provider… or the window's Give a Key…. Opening the key's
            // dialog, it said yes to a command its menu said was off;
            // Neon's review, 2026-11-28.)
            "add-place" if self.needs_key() => return false,
            "add-place" => self.open_add_place(cx),
            "remove-place" => self.remove_place(self.settings.chosen, cx),
            "rename-place" => self.open_rename(self.settings.chosen, cx),
            // (An agent's: the chosen place's own name, at once.)
            c if c.starts_with("rename:") => self.rename_place(self.settings.chosen, &c[7..], cx),
            // (An agent's: place FROM to TO, by their places in the list.)
            c if c.starts_with("move-place:") => {
                let Some((from, to)) = c[11..].split_once(':').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))) else { return false };
                self.move_place(from, to, cx);
            }
            "provider" => self.open_key_dialog(cx),
            "refresh" => self.refresh(true, cx),
            "copy" => olo_kit::clipboard::write(olo_kit::ClipboardItem::new_string(self.as_text())),
            "assistant" => {
                // (Too narrow for it beside the forecast: in front of it,
                // or back; shown so, it's on.)
                if self.assistant_pane.alone() {
                    self.assistant_pane.toggle();
                    self.places_pane.show_rest();
                    if self.assistant_pane.showing() && !self.settings.assistant {
                        self.settings.assistant = true;
                        self.save();
                    }
                } else {
                    self.settings.assistant = !self.settings.assistant;
                    self.save();
                }
                cx.invalidate();
            }
            // (The places give way only: in front of the forecast, or
            // back, where there's room for only one; beside it always
            // else.)
            "places" => {
                if self.places_pane.alone() {
                    self.places_pane.toggle();
                    self.assistant_pane.show_rest();
                } else {
                    self.places_pane.set_collapsed(false);
                }
                cx.invalidate();
            }
            "ask" => {
                if !self.settings.assistant {
                    self.settings.assistant = true;
                    self.save();
                    cx.invalidate();
                }
                if self.assistant_pane.alone() {
                    self.assistant_pane.show_pane();
                    cx.invalidate();
                }
                self.question.focus(cx);
            }
            "stop" => {
                self.stop_asking();
                cx.invalidate();
            }
            "new-conversation" => {
                self.new_conversation(cx);
                cx.invalidate();
            }
            "close" | "quit" => olo_kit::quit(),
            c if c.starts_with("tab:") => self.set_tab(c[4..].parse().unwrap_or(0), cx),
            c if c.starts_with("place:") => {
                // (An agent's: by its place in the list, or its name.)
                let which = &c[6..];
                let i = which.parse::<usize>().ok().or_else(|| self.settings.places.iter().position(|p| p.named(which)));
                match i {
                    Some(i) => self.choose(i, cx),
                    None => return false,
                }
            }
            c if c.starts_with("ask:") => self.ask(c[4..].trim().to_owned(), cx),
            c if c.starts_with("units:") => {
                let mut u = self.settings.units;
                match &c[6..] {
                    "metric" => u = Units::METRIC,
                    "imperial" => u = Units::IMPERIAL,
                    "c" => u.temperature = units::Temperature::Celsius,
                    "f" => u.temperature = units::Temperature::Fahrenheit,
                    "kmh" => u.speed = units::Speed::Kmh,
                    "mph" => u.speed = units::Speed::Mph,
                    "ms" => u.speed = units::Speed::Ms,
                    "kt" => u.speed = units::Speed::Knots,
                    "m" => u.height = units::Height::Metres,
                    "ft" => u.height = units::Height::Feet,
                    "km" => u.distance = units::Distance::Km,
                    "mi" => u.distance = units::Distance::Miles,
                    "mm" => u.precipitation = units::Precipitation::Mm,
                    "in" => u.precipitation = units::Precipitation::Inches,
                    "hpa" => u.pressure = units::Pressure::Hpa,
                    "inhg" => u.pressure = units::Pressure::InHg,
                    _ => return false,
                }
                self.set_units(u, cx);
            }
            _ => return false,
        }
        true
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        view::body(self, cx)
    }

    fn save_state(&mut self, _: &mut Cx<Self>) -> Option<String> {
        let turns = self.turns.iter().map(|t| (t.question.clone(), t.answer.clone(), t.failed)).collect();
        serde_json::to_string(&Saved { chosen: self.settings.chosen, tab: self.settings.tab, assistant: self.settings.assistant, turns }).ok()
    }

    fn window_closing(&mut self, _: &mut Cx<Self>) {
        self.stop_asking();
        for e in self.entries.values() {
            if let Some((_, stop, _)) = &e.fetching {
                stop.store(true, Ordering::Relaxed);
            }
        }
    }
}

/// `olo-weather --print [PLACE] [--fetch]`: a kept place's forecast as
/// JSON (the first, or the one named), with no window.
fn print(args: &[String]) -> std::process::ExitCode {
    let fetch = args.iter().any(|a| a == "--fetch");
    let name = args.iter().skip(1).find(|a| !a.starts_with("--")).cloned();
    let settings: Settings = if demo() { Settings { provider: "demo".into(), places: vec![Place::demo()], ..Settings::default() } } else { olo_kit::store::load(&settings_path()).unwrap_or_default() };
    let Some(place) = (match &name {
        Some(n) => settings.places.iter().find(|p| p.named(n)),
        None => settings.places.get(settings.chosen).or(settings.places.first()),
    }) else {
        eprintln!("olo-weather: no such place kept{}", name.map(|n| format!(" (“{n}”)")).unwrap_or_default());
        return std::process::ExitCode::FAILURE;
    };
    let provider = provider::by_id(&settings.provider);
    let forecast = if fetch || provider::cached(provider, place).is_none() {
        let key = if provider.needs_key() {
            match key::manager_now().and_then(|manager| key::read(provider, &settings.key, manager)) {
                Ok(k) => k,
                Err(e) => {
                    eprintln!("olo-weather: {e}");
                    return std::process::ExitCode::FAILURE;
                }
            }
        } else {
            Zeroizing::new(String::new())
        };
        match provider.fetch(&key, place, &AtomicBool::new(false)) {
            Ok(f) => {
                provider::keep(&f, place);
                f
            }
            Err(e) => {
                eprintln!("olo-weather: {e}");
                return std::process::ExitCode::FAILURE;
            }
        }
    } else {
        provider::cached(provider, place).expect("just looked")
    };
    let out = view::as_json(place, &forecast, &settings.units);
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    std::process::ExitCode::SUCCESS
}

fn main() -> std::process::ExitCode {
    olo_crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--print") {
        return print(&args);
    }
    // Deskbar's widgets, with no window (`glance`).
    if args.first().is_some_and(|a| a == "--glance") {
        return glance::serve();
    }
    if instance::forward(APP_ID, &args) {
        return std::process::ExitCode::SUCCESS;
    }
    olo_kit::run(APP_ID, |app| {
        let window = olo_kit::open_window(WindowOptions::new("Weather", 1180.0, 760.0).min_size(view::MIN_WIDTH, view::MIN_HEIGHT).keep_size("main"), Weather::new);
        instance::listen(APP_ID, olo_kit::proxy());
        olo_kit::message_handler(app, move |message, _| {
            if message.is::<Launch>() {
                olo_kit::raise(Some(&window));
            }
        });
    });
    std::process::ExitCode::SUCCESS
}

/// For the dialogs: the main view's messages.
pub type ToMain = Messenger<Msg>;

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        sync::mpsc,
        time::{Duration, Instant},
    };

    use olo_protocol::PasswordManager;

    use super::*;

    const HANG_GUARD: Duration = Duration::from_secs(75);
    const REFERENCE: &str = "op://Personal/GitHub/password";
    /// What the 1Password stand-in holds there.
    const ONEPASSWORD_KEY: &str = "tusk-Ample-dimly-9-Rover";

    /// A key read through a reference belongs to the manager it came from.
    /// Each choice of manager below comes as app_server's watch delivers it,
    /// and each read goes to a stand-in: Olo Passwords (which answers only
    /// when the test says, the barrier for a read in flight), the 1Password
    /// app, and tomorrow.io, which tells the key each forecast was asked
    /// with. Before the fix, a key read from Olo Passwords was used after
    /// 1Password was chosen, a read in flight held back the new manager's,
    /// each place with an old forecast asked again after a refusal, and an
    /// open Data Provider dialog kept the manager it opened with.
    #[test]
    #[ignore = "live: rendering, headless windows"]
    fn a_key_read_from_one_manager_is_not_used_once_another_is_chosen() {
        use onepassword::fake::{Fake, UUID, local_account, sample};
        const CHILD: &str = "OLO_TEST_WEATHER_MANAGERS";
        if std::env::var_os(CHILD).is_none() {
            let home = crate::test_dir::new("weather-managers");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture", "--include-ignored"])
                .env_clear()
                .env(CHILD, "1")
                .env("HOME", home.path())
                .env("TMPDIR", home.path())
                .env("XDG_RUNTIME_DIR", home.path())
                .env("OLO_KEYCHAIN_SOCKET", home.path().join("keys"))
                .env("OLO_1PASSWORD_DATA", home.path())
                .env("OLO_1PASSWORD_SOCKET", format!("olo-weather-managers-{}", std::process::id()))
                .output()
                .unwrap();
            let report = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && report.contains("test result: ok. 1 passed;"), "{report}{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        let (keys, key_used) = mpsc::channel();
        let url = tomorrow_io(keys);
        // SAFETY: set before any thread of this child process reads the
        // environment (none but the stand-in's, which doesn't, has started).
        unsafe { std::env::set_var("OLO_WEATHER_TOMORROW_URL", url) };
        std::thread::spawn(|| {
            std::thread::sleep(HANG_GUARD);
            std::process::exit(2);
        });
        let (asked, passwords_asked) = mpsc::channel();
        let (answer, answers) = mpsc::channel();
        passwords(&olo_keychain::socket_path(), asked, answers);
        let account = sample("Home");
        assert_eq!(account.uuid, UUID);
        let data = std::path::PathBuf::from(std::env::var_os("OLO_1PASSWORD_DATA").unwrap());
        onepassword::accounts::write_fixture(&data.join("1password.sqlite"), &[local_account(&account)]).unwrap();
        let onepassword = Fake::start(&std::env::var("OLO_1PASSWORD_SOCKET").unwrap(), account).unwrap();
        let asked_of_1password = || onepassword.requests.load(Ordering::SeqCst);

        // Two places, the second's forecast old: both are fetched.
        let second = Place { name: "Second Field".into(), lat: 46.0, lon: 8.0, ..Place::demo() };
        let settings = Settings { provider: "tomorrow.io".into(), key: key::Source::Reference { reference: REFERENCE.into() }, places: vec![Place::demo(), second.clone()], ..Settings::default() };
        olo_kit::store::write(&settings_path(), &serde_json::to_vec(&settings).unwrap()).unwrap();
        provider::keep(&crate::tomorrow::parse(&serde_json::json!({ "forecast": { "timelines": {} } }), 0).unwrap(), &second);

        let passwords_is_asked = || assert_eq!(passwords_asked.recv_timeout(HANG_GUARD).expect("Passwords is asked for the key"), "reference");
        // (Each forecast is two requests; then the window takes it in.)
        let fetched_with = |window: &WindowHandle<Weather>, key: &str, places: usize| {
            for _ in 0..places * 2 {
                assert_eq!(key_used.recv_timeout(HANG_GUARD).expect("tomorrow.io is asked"), key);
            }
            until(window, "the forecasts fetched are taken in", |w| w.entries.values().all(|e| e.fetching.is_none()));
        };

        let _lint = olo_kit::lint::Lint::new();
        let window = olo_kit::open_window(WindowOptions::new("Weather", 960.0, 640.0), Weather::new);

        // Outside Olo the reference is Olo Passwords'. Refused there, the
        // place with an old forecast waits too, asking nothing more.
        passwords_is_asked();
        answer.send(serde_json::json!({ "type": "error", "message": "Weather isn’t allowed it" })).unwrap();
        until(&window, "both places say the key was refused", |w| w.entries.len() == 2 && w.entries.values().all(|e| e.fetching.is_none() && matches!(e.error, Some(Error::Key(_)))));
        assert!(passwords_asked.try_recv().is_err(), "Passwords was asked again for the second place");

        // Refresh tries again, and the key read serves both places.
        ask(&window, |w, cx| w.command("refresh", cx));
        passwords_is_asked();
        answer.send(serde_json::json!({ "type": "secrets", "values": ["olo-key"] })).unwrap();
        fetched_with(&window, "olo-key", 2);
        until(&window, "both forecasts come", |w| w.entries.values().all(|e| e.error.is_none() && e.forecast.as_ref().is_some_and(|f| f.fetched > 0)));

        // 1Password chosen: Olo Passwords' key is let go of, and the next
        // fetch reads 1Password's.
        let before = asked_of_1password();
        ask(&window, |w, cx| {
            w.message(Msg::Manager(PasswordManager::OnePassword), cx);
            w.command("refresh", cx);
        });
        fetched_with(&window, ONEPASSWORD_KEY, 1);
        assert!(asked_of_1password() > before);
        assert!(passwords_asked.try_recv().is_err());

        // Olo Passwords again, its read held back; 1Password chosen while it
        // waits: 1Password is asked at once, and the late answer is no use.
        ask(&window, |w, cx| {
            w.message(Msg::Manager(PasswordManager::Olo), cx);
            w.command("refresh", cx);
        });
        passwords_is_asked();
        ask(&window, |w, cx| w.message(Msg::Manager(PasswordManager::OnePassword), cx));
        fetched_with(&window, ONEPASSWORD_KEY, 1);
        answer.send(serde_json::json!({ "type": "secrets", "values": ["olo-late"] })).unwrap();
        let before = asked_of_1password();
        ask(&window, |w, cx| w.command("refresh", cx));
        fetched_with(&window, ONEPASSWORD_KEY, 1);
        assert_eq!(asked_of_1password(), before, "1Password's key is held");
        assert!(passwords_asked.try_recv().is_err());
        assert!(key_used.try_iter().all(|k| k != "olo-late"));

        // The Data Provider dialog follows the manager chosen, keeping what
        // its fields hold.
        ask(&window, |w, cx| w.open_key_dialog(cx));
        let dialog = ask(&window, |w, _| w.key_dialog.clone().expect("the dialog opens"));
        let shows = |dialog: &WindowHandle<dialogs::KeyDialog>, words: &str| {
            let guard = Instant::now() + HANG_GUARD;
            loop {
                let nodes = olo_kit::lint::nodes(dialog);
                if nodes.iter().any(|n| n.name.as_deref() == Some(words)) {
                    return nodes;
                }
                assert!(Instant::now() < guard, "the dialog doesn't say {words:?}: {:?}", nodes.iter().filter_map(|n| n.name.clone()).collect::<Vec<_>>());
            }
        };
        shows(&dialog, "Use a key already in 1Password");
        ask(&window, |w, cx| w.message(Msg::Manager(PasswordManager::Olo), cx));
        let nodes = shows(&dialog, "Use a key already in Passwords");
        assert!(nodes.iter().any(|n| n.value.as_deref() == Some(REFERENCE)), "the reference field kept its text");
        dialog.close();
        window.close();
    }

    /// `f` done in Weather's window, and what it answers.
    fn ask<R: Send + 'static>(window: &WindowHandle<Weather>, f: impl FnOnce(&mut Weather, &mut Cx<Weather>) -> R + Send + 'static) -> R {
        let (tx, rx) = mpsc::channel();
        window.update(move |w, cx| {
            let _ = tx.send(f(w, cx));
        });
        rx.recv_timeout(HANG_GUARD).expect("Weather's window answers")
    }

    /// Asks the window until `done` holds of it (what its workers bring
    /// comes to it in its own time).
    fn until(window: &WindowHandle<Weather>, what: &str, done: fn(&Weather) -> bool) {
        let guard = Instant::now() + HANG_GUARD;
        while !ask(window, move |w, _| done(w)) {
            assert!(Instant::now() < guard, "{what}");
        }
    }

    /// A stand-in for Olo Passwords at `socket`: each request's type told to
    /// `asked`, and answered with what `answers` gives next, once it does.
    fn passwords(socket: &std::path::Path, asked: mpsc::Sender<String>, answers: mpsc::Receiver<serde_json::Value>) {
        let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                asked.send(request["type"].as_str().unwrap_or_default().to_owned()).unwrap();
                let Ok(answer) = answers.recv() else { return };
                writeln!(stream, "{answer}").unwrap();
            }
        });
    }

    /// A stand-in for tomorrow.io: each request answered with an empty
    /// forecast, and the key it was asked with told to `keys`. Its URL.
    fn tomorrow_io(keys: mpsc::Sender<String>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let keys = keys.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(&stream);
                    let (mut first, mut length) = (String::new(), 0);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        if line == "\r\n" {
                            break;
                        }
                        if first.is_empty() {
                            first = line;
                        } else if let Some((name, value)) = line.split_once(':')
                            && name.eq_ignore_ascii_case("content-length")
                        {
                            length = value.trim().parse().unwrap_or(0);
                        }
                    }
                    let _ = reader.read_exact(&mut vec![0; length]);
                    let key = first.split("apikey=").nth(1).and_then(|rest| rest.split(['&', ' ']).next()).unwrap_or_default();
                    let _ = keys.send(key.to_owned());
                    let body = r#"{"timelines":{}}"#;
                    let _ = write!(&stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        url
    }
}
