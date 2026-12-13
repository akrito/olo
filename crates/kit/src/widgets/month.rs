//! A month to pick a day from: its name and year over the days of its
//! weeks, the days of the months either side dim at its ends, today
//! marked, a span of days chosen, and a dot under each day that has
//! something on it. Calendar's small month beside its views; a date
//! field's; anything that asks "which day?".
//!
//! BeOS had no such control (its Time preferences drew a month of their
//! own); this is the one every desktop since has had, in Olo's look: no
//! frames round the days, the chosen ones bold on the list's selection,
//! today in a fine outline of the look's highlight, the box a chosen
//! day's ground fills: outlined is today, filled is chosen. (Today was a
//! disc of the mark colour, the heaviest thing in the month, then a
//! ring: louder than the day chosen, and another shape. Where a day is
//! picked from a month, the one chosen is what it's for. Opus's reviews
//! of To-Do's, 2026-11-19.)
//!
//! The widget keeps nothing: the month shown, the days chosen and
//! what's marked are its owner's, which is told of a day picked
//! ([`MonthGrid::on_pick`]) and of the month turned
//! ([`MonthGrid::on_turn`]).

use std::{rc::Rc, sync::OnceLock};

use olo_interface::{
    Bounds, Element, FontWeight, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, SharedString, Styled as _, WindowCx, agent, canvas, point, px, size,
};
use olo_kit_base::metrics as m;

use crate::{style, theme, words};

/// A day of the calendar (the proleptic Gregorian one).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Day {
    pub year: i32,
    /// 1 to 12.
    pub month: u8,
    /// 1 to 31.
    pub day: u8,
}

pub const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
pub const WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

const SHORT_MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const SHORT_WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateOrder {
    MonthDayYear,
    DayMonthYear,
    YearMonthDay,
}

fn territory(locale: &str) -> Option<&str> {
    let locale = locale.split(['.', '@']).next()?;
    let (_, region) = locale.rsplit_once(['_', '-'])?;
    (region.len() == 2 && region.bytes().all(|b| b.is_ascii_alphabetic())).then_some(region)
}

fn environment_region<'a>(lc_all: Option<&'a str>, lc_time: Option<&'a str>, lang: Option<&'a str>) -> Option<&'a str> {
    let locale = [lc_all, lc_time, lang].into_iter().flatten().find(|locale| !locale.is_empty())?;
    territory(locale)
}

fn region() -> &'static str {
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    ENV.get_or_init(|| {
        let [all, time, lang] = ["LC_ALL", "LC_TIME", "LANG"].map(|name| std::env::var(name).ok());
        environment_region(all.as_deref(), time.as_deref(), lang.as_deref()).map(str::to_ascii_uppercase)
    })
    .as_deref()
    .or_else(|| territory(words::current().locale))
    .unwrap_or("US")
}

impl DateOrder {
    fn of(region: &str) -> Self {
        match region {
            "US" | "PH" | "FM" | "PW" | "MH" => Self::MonthDayYear,
            "CN" | "HK" | "HU" | "JP" | "KR" | "LT" | "SE" | "TW" => Self::YearMonthDay,
            _ => Self::DayMonthYear,
        }
    }
}

/// The date order in the session's region.
pub fn date_order() -> DateOrder {
    DateOrder::of(region())
}

fn week_start_of(region: &str) -> u8 {
    // Unicode CLDR 49 weekData/firstDay for calendar pages.
    match region {
        "MV" => 4,
        "AF" | "BH" | "DJ" | "DZ" | "EG" | "IQ" | "IR" | "JO" | "KW" | "LY" | "OM" | "QA" | "SD" | "SY" => 5,
        "AG" | "AS" | "BD" | "BR" | "BS" | "BT" | "BW" | "BZ" | "CA" | "CO" | "DM" | "DO" | "ET" | "GT" | "GU" | "HK" | "HN" | "ID" | "IL" | "IN" | "IS" | "JM" | "JP" | "KE" | "KH" | "KR" | "LA"
        | "MH" | "MM" | "MO" | "MT" | "MX" | "MZ" | "NI" | "NP" | "PA" | "PE" | "PH" | "PK" | "PR" | "PT" | "PY" | "SA" | "SG" | "SV" | "TH" | "TT" | "TW" | "UM" | "US" | "VE" | "VI" | "WS"
        | "YE" | "ZA" | "ZW" => 6,
        _ => 0,
    }
}

/// The first weekday in the session's region, 0 Monday through 6 Sunday.
pub fn week_start() -> u8 {
    week_start_of(region())
}

impl Day {
    pub fn new(year: i32, month: u8, day: u8) -> Day {
        Day { year, month, day }
    }

    /// Days from 1970-01-01.
    pub fn number(self) -> i64 {
        let (y, m, d) = (self.year as i64 - (self.month <= 2) as i64, self.month as i64, self.day as i64);
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    pub fn from_number(number: i64) -> Day {
        let z = number + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        Day { year: (yoe + era * 400 + (m <= 2) as i64) as i32, month: m as u8, day: d as u8 }
    }

    /// 0 Monday … 6 Sunday.
    pub fn weekday(self) -> u8 {
        (self.number() + 3).rem_euclid(7) as u8
    }

    pub fn plus(self, days: i64) -> Day {
        Day::from_number(self.number() + days)
    }

    /// Names in Olo's language. The short names fit in a date field.
    pub fn weekday_name(self, short: bool) -> &'static str {
        words::tr((if short { &SHORT_WEEKDAYS } else { &WEEKDAYS })[self.weekday() as usize])
    }

    pub fn month_name(self, short: bool) -> &'static str {
        words::tr((if short { &SHORT_MONTHS } else { &MONTHS })[(self.month as usize + 11) % 12])
    }

    pub fn month_year(self, short: bool) -> String {
        // The placeholder-only catalog keys here and in date_in are date formats.
        // The date-span keys are in apps/calendar/src/words.rs.
        let month = self.month_name(short);
        let year = self.year;
        if date_order() == DateOrder::YearMonthDay { crate::tr!("{0} {1}", year, month) } else { format!("{month} {year}") }
    }

    /// The date without a weekday, with month and day in regional order.
    pub fn date(self, short: bool, with_year: bool) -> String {
        self.date_in(date_order(), short, with_year)
    }

    fn date_in(self, order: DateOrder, short: bool, with_year: bool) -> String {
        let (y, m, d) = (self.year, self.month, self.day);
        let year = if y < 0 { format!("-{:04}", y.unsigned_abs()) } else { format!("{y:04}") };
        let month = self.month_name(short || words::current().code == "ru");
        match (order, with_year) {
            (DateOrder::MonthDayYear, true) => format!("{month} {d}, {year}"),
            (DateOrder::MonthDayYear, false) => format!("{month} {d}"),
            (DateOrder::DayMonthYear, true) => crate::tr!("{0} {1} {2}", d, month, year),
            (DateOrder::DayMonthYear, false) => crate::tr!("{1} {0}", month, d),
            (DateOrder::YearMonthDay, true) => format!("{year}-{m:02}-{d:02}"),
            (DateOrder::YearMonthDay, false) => format!("{m:02}-{d:02}"),
        }
    }

    /// Read a date as `date` with a year shows it, or an ISO date.
    pub fn parse_date(text: &str) -> Option<Self> {
        Self::parse_date_in(text, date_order())
    }

    fn parse_date_in(text: &str, order: DateOrder) -> Option<Self> {
        use chrono::{Datelike, NaiveDate};
        let normal = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        let text = normal(text);
        let unsigned = text.trim_start_matches(['-', '+']);
        if unsigned.len() == 10
            && unsigned.as_bytes()[4] == b'-'
            && unsigned.as_bytes()[7] == b'-'
            && let Ok(date) = text.parse::<NaiveDate>()
        {
            return Some(Self::new(date.year(), date.month() as u8, date.day() as u8));
        }
        for month in 1..=12 {
            for short in [true, false] {
                let name = normal(Self::new(2000, month, 1).month_name(short || words::current().code == "ru"));
                for (at, _) in text.match_indices(&name) {
                    let mut parts = [&text[..at], &text[at + name.len()..]].into_iter().flat_map(|part| part.split(|c: char| !c.is_ascii_digit() && c != '-').filter(|part| !part.is_empty()));
                    if let (Some(day), Some(year), None) = (parts.next(), parts.next(), parts.next())
                        && year.trim_start_matches('-').len() >= 4
                        && let (Ok(day), Ok(year)) = (day.parse::<u8>(), year.parse::<i32>())
                        && NaiveDate::from_ymd_opt(year, month.into(), day.into()).is_some()
                    {
                        let date = Self::new(year, month, day);
                        if normal(&date.date_in(order, short, true)) == text {
                            return Some(date);
                        }
                    }
                }
            }
        }
        None
    }

    /// The short weekday, then the month and day as `date` writes them
    /// without the year: "Mon May 22", "Mo. 22. Mai" in German. Deskbar's
    /// clock shows it.
    pub fn short_with_weekday(self) -> String {
        format!("{} {}", self.weekday_name(true), self.date(true, false))
    }

    /// A full date including weekday, e.g. "Wednesday, November 18, 2026".
    pub fn said(self) -> String {
        format!("{}, {}", self.weekday_name(false), self.date(false, true))
    }
}

/// The month `by` months after (before, if negative) `year`'s `month`.
pub fn turned(year: i32, month: u8, by: i32) -> (i32, u8) {
    let n = year * 12 + month as i32 - 1 + by;
    (n.div_euclid(12), (n.rem_euclid(12) + 1) as u8)
}

type DayFn = Rc<dyn Fn(&Day, &mut WindowCx)>;
type TurnFn = Rc<dyn Fn(&(i32, u8), &mut WindowCx)>;

/// A column's width and a week's height.
pub const COLUMN: f32 = 24.0;
pub const ROW: f32 = 22.0;
/// The month's name's row, and the weekdays' (their letters' middle
/// [`NAMES_MIDDLE`] down it): from the letters' middle to the first
/// week's numbers' as far as from week to week, near enough (21 points
/// to a regular month's 22, 20 to a compact one's 19). (In an 18-point
/// row, the first week stood nearer the letters than the weeks to each
/// other, a compact month's against them: Neon's look, 2026-11-29.)
const TITLE: f32 = m::CONTROL_HEIGHT;
const NAMES: f32 = 21.0;
const NAMES_MIDDLE: f32 = 8.0;
/// Six weeks always, so nothing under it moves as the months turn.
const WEEKS: usize = 6;
/// An arrow's square.
const ARROW: f32 = 20.0;

pub const WIDTH: f32 = 7.0 * COLUMN;
pub const HEIGHT: f32 = TITLE + NAMES + WEEKS as f32 * ROW;
/// A week's height where the month is short of room
/// ([`MonthGrid::compact`]), and the month's then.
pub const COMPACT_ROW: f32 = 19.0;
pub const COMPACT_HEIGHT: f32 = TITLE + NAMES + WEEKS as f32 * COMPACT_ROW;

/// A marked day's dot: round, this wide, under its number in its box
/// ([`Marks`]). (Squares of the secondary grey a point under the numbers,
/// specks of dirt at 1×, the one under today on its outline in a compact
/// month: Opus's and Neon's looks, 2026-11-28.)
const DOT: f32 = 3.0;

/// The least room between a day's number's baseline and its dot's top, in a
/// regular month and in a compact one ([`Marks::under`]). (Compact, three
/// points left the number and the dot half a point from today's outline in
/// its 17-point box, set against its line; two leave a point clear:
/// measured in the final pass after Round 3's looks, 2026-11-29.)
const DOT_UNDER: f32 = 3.0;
const COMPACT_DOT_UNDER: f32 = 2.0;

/// Where a day's marks go in its cell, from the cell's top: the box that
/// is filled where it's chosen and outlined where it's today, the cell
/// less a point all round; in it, its number, and its dot
/// [`DOT_UNDER`] under the number's baseline ([`COMPACT_DOT_UNDER`] in a
/// compact month), the two in the box's middle together, a point clear of
/// today's outline above and below. So a day boxed has its dot inside its box, in the box's own
/// ink, never hanging under it beside the day below; two days marked side
/// by side, one over the other, or corner to corner keep two points
/// between them; and a dot is nearer its own number than the week under
/// it. (The box stopped above the dot, which hung a point and a half
/// under it, a bead beside the day under; a dot under 11 a point over
/// 18's box: Opus's and Neon's looks, 2026-11-29. Before that the marks
/// filled their cells, a chosen day's corner on today's, and the dot sat
/// a point and a half under the number: their looks, 2026-11-28.)
#[derive(Clone, Copy, Debug, PartialEq)]
struct Marks {
    /// The box's top and height.
    top: f32,
    box_h: f32,
    /// The room under the number before its dot ([`Marks::under`]).
    under: f32,
    /// The number's middle, and the dot's.
    number: f32,
    dot: f32,
}

/// How far in from a cell's sides, top and foot its box is.
const BOX_IN: f32 = 1.0;

impl Marks {
    /// The room between the number's baseline and its dot's top in a cell
    /// `pitch` tall: [`COMPACT_DOT_UNDER`] in a compact month's.
    fn under(pitch: f32) -> f32 {
        if pitch < ROW { COMPACT_DOT_UNDER } else { DOT_UNDER }
    }

    /// A cell `pitch` tall's marks.
    fn of(pitch: f32) -> Marks {
        let box_h = pitch - 2.0 * BOX_IN;
        let under = Marks::under(pitch);
        let (number, dot) = Marks::placed(box_h, under);
        Marks { top: BOX_IN, box_h, under, number: BOX_IN + number, dot: BOX_IN + dot }
    }

    /// Where the number's middle and its dot's go in a box `box_h` tall,
    /// from the box's top: from the capitals' top to the dot's foot, in
    /// the box's middle.
    fn placed(box_h: f32, under: f32) -> (f32, f32) {
        let half_cap = style::DETAIL_SIZE * style::CAP_HEIGHT / 2.0;
        let group = 2.0 * half_cap + under + DOT;
        let number = (box_h - group) / 2.0 + half_cap;
        (number, number + half_cap + under + DOT / 2.0)
    }

    /// The same in the box as it's drawn, `height` tall, its edges on
    /// whole device pixels. (Placed from the cell's top, they stood half a
    /// pixel high at 1.5×, the number against today's outline, two pixels
    /// thick there: measured in the final pass after Round 3, 2026-11-29.)
    fn in_box(&self, height: f32) -> (f32, f32) {
        Marks::placed(height, self.under)
    }
}

pub struct MonthGrid {
    name: SharedString,
    year: i32,
    month: u8,
    today: Day,
    chosen: Option<(Day, Day)>,
    marked: Rc<[Day]>,
    week_start: u8,
    on_pick: Option<DayFn>,
    on_turn: Option<TurnFn>,
    /// Its weeks [`COMPACT_ROW`] apart (`compact`).
    compact: bool,
}

impl MonthGrid {
    /// `year`'s `month` (1 to 12), with `today` marked.
    pub fn new(name: impl Into<SharedString>, year: i32, month: u8, today: Day) -> MonthGrid {
        MonthGrid { name: name.into(), year, month: month.clamp(1, 12), today, chosen: None, marked: Rc::from([]), week_start: week_start(), on_pick: None, on_turn: None, compact: false }
    }

    /// The days chosen: from the first to the last, both included.
    pub fn chosen(mut self, first: Day, last: Day) -> Self {
        self.chosen = Some((first.min(last), first.max(last)));
        self
    }

    /// Days with something on them (a dot under each), in order.
    pub fn marked(mut self, days: impl Into<Rc<[Day]>>) -> Self {
        self.marked = days.into();
        self
    }

    /// The day weeks start on: 0 Monday … 6 Sunday.
    pub fn week_start(mut self, day: u8) -> Self {
        self.week_start = day % 7;
        self
    }

    /// Its six weeks closer together, [`COMPACT_ROW`] apart rather than
    /// [`ROW`] ([`COMPACT_HEIGHT`] in all): where it's short of room (a
    /// window in a horizontal third), rather than its padding given up
    /// ("6-week months: tighten the pitch to 19pt": Opus 5.5's look at
    /// Calendar, 2026-11-28).
    pub fn compact(mut self, on: bool) -> Self {
        self.compact = on;
        self
    }

    /// Whether it is the compact one ([`MonthGrid::compact`]).
    pub fn is_compact(&self) -> bool {
        self.compact
    }

    /// A day was clicked.
    pub fn on_pick(mut self, f: impl Fn(&Day, &mut WindowCx) + 'static) -> Self {
        self.on_pick = Some(Rc::new(f));
        self
    }

    /// An arrow was clicked: the month to show now.
    pub fn on_turn(mut self, f: impl Fn(&(i32, u8), &mut WindowCx) + 'static) -> Self {
        self.on_turn = Some(Rc::new(f));
        self
    }
}

/// What the pointer can be over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Day(Day),
    Back,
    On,
}

/// Where its parts were drawn, and which the pointer is over.
#[derive(Default)]
struct State {
    /// Its parts as painted, each from the month's own corner
    /// ([`part_at`]): the painting is kept while nothing of it changes, and
    /// a column that scrolls it moves it without painting it again.
    parts: Vec<(Bounds<Pixels>, Part)>,
    hover: Option<Part>,
}

/// The part of a month under `position` (in the window), the month's own
/// corner now at `corner` there (`listener_bounds`). (By where its parts
/// were when painted, a month scrolled since by its column answered for
/// the days a week up: scrolled 19 points, a click on the 16th went to
/// the 9th. Found in Calendar's sidebar once its compact month showed
/// where the column scrolls: two reviews, 2026-11-29. There before.)
fn part_at(parts: &[(Bounds<Pixels>, Part)], corner: Point<Pixels>, position: Point<Pixels>) -> Option<Part> {
    let at = point(position.x - corner.x, position.y - corner.y);
    parts.iter().find(|(r, _)| r.contains(&at)).map(|(_, part)| *part)
}

impl IntoElement for MonthGrid {
    fn into_element(self) -> Element {
        let MonthGrid { name, year, month, today, chosen, marked, week_start, on_pick, on_turn, compact } = self;
        let (pitch, height) = if compact { (COMPACT_ROW, COMPACT_HEIGHT) } else { (ROW, HEIGHT) };
        let first = Day::new(year, month, 1);
        // The grid starts on the week holding the 1st.
        let start = first.plus(-(((first.weekday() + 7 - week_start) % 7) as i64));
        let language = words::current().code;
        let key = style::key((year, month, today, chosen, &marked[..], week_start, compact, language));
        let (pickable, turnable) = (on_pick.is_some(), on_turn.is_some());
        let mut element = canvas(move |g, b| {
            let p = theme::palette();
            // (Three steps: the month's days, the weekdays' letters over
            // them quieter, the days of the months either side quietest.)
            let (text, quiet, dim) = (style::c(p.list_item_text), style::secondary_text(&p), style::disabled_text(&p));
            // The days chosen: the look's highlight, as a menu's item chosen
            // and its open title, the number on it readable, in both looks
            // (by night the list's dim navy was quieter than today's
            // outline, the order of light mode turned round: Opus's looks,
            // 2026-11-28 and 29). The dots in the accent; by night the
            // links' lighter blue, the accent dim on slate.
            let (chosen_ground, on_chosen) = (style::c(p.menu_selected_background), style::c(p.menu_selected_item_text));
            let accent = if p.is_dark() { style::c(olo_theme::readable(p.hue(olo_theme::Hue::Blue), p.panel_background, 4.5)) } else { style::c(p.control_highlight) };
            let marks = Marks::of(pitch);
            let hover = g.node_state::<State>().hover;
            let mut parts: Vec<(Bounds<Pixels>, Part)> = Vec::with_capacity(WEEKS * 7 + 2);
            let corner = b.origin;
            // Centred in what it's given, on device pixels.
            let b = style::snap(g, Bounds { origin: point(b.left() + (b.size.width - px(WIDTH)) / 2.0, b.top()), size: size(px(WIDTH), px(height)) });
            crate::review::own_grid(g, b);
            // Its month and year; the arrows that turn it.
            let title = first.month_year(false);
            let mid = b.top() + px(TITLE / 2.0);
            // (On the grid's left edge, the edge what's above and below it
            // share: seven points in, it stood on an edge of its own:
            // Opus's look, 2026-11-29.)
            let available = WIDTH - if turnable { 2.0 * ARROW + m::TIGHT } else { 0.0 };
            let t = style::label_fit(g, b.left(), mid, style::Align::Left, title.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::BOLD), text, px(available));
            g.agent(agent::Node { role: "Heading", name: Some(title.into()), bounds: t, enabled: true, ..Default::default() });
            if turnable {
                for (i, (part, said)) in [(Part::Back, "Previous Month"), (Part::On, "Next Month")].into_iter().enumerate() {
                    let r = style::snap(g, Bounds { origin: point(b.right() - px(ARROW * (2 - i) as f32), b.top() + px((TITLE - ARROW) / 2.0)), size: size(px(ARROW), px(ARROW)) });
                    if hover == Some(part) {
                        style::fill_rect(g, r, style::shade(&p, p.list_background, 0.9));
                    }
                    style::arrow(g, r, part == Part::Back, if hover == Some(part) { text } else { style::secondary_text(&p) });
                    g.agent(agent::Node::button(format!("{said} ({name})"), r));
                    g.note_pointer_edge(r);
                    parts.push((r, part));
                }
            }
            // The weekdays' letters.
            let top = b.top() + px(TITLE);
            for col in 0..7 {
                let x = b.left() + px(col as f32 * COLUMN + COLUMN / 2.0);
                let day = start.plus(col as i64);
                let short = day.weekday_name(true);
                let initial = &short[..short.chars().next().map_or(0, char::len_utf8)];
                let font = style::ui_font(FontWeight::NORMAL);
                let caption = if language == "en" || style::text_width(short, style::SMALL_SIZE, font.clone()) > px(COLUMN - 2.0) { initial } else { short };
                let bounds = style::label(g, x, top + px(NAMES_MIDDLE), style::Align::Center, caption, style::SMALL_SIZE, font, quiet);
                g.agent(agent::Node::label(day.weekday_name(false), bounds));
            }
            let top = top + px(NAMES);
            for i in 0..WEEKS * 7 {
                let day = start.plus(i as i64);
                let (row, col) = (i / 7, i % 7);
                let cell = style::snap(g, Bounds { origin: point(b.left() + px(col as f32 * COLUMN), top + px(row as f32 * pitch)), size: size(px(COLUMN), px(pitch)) });
                let inside = day.month == month && day.year == year;
                let picked = chosen.is_some_and(|(a, z)| a <= day && day <= z);
                let is_today = day == today;
                // Today's outline: a point wide in whole device pixels.
                let s = g.scale_factor();
                let line = px(s.round().max(1.0) / s);
                // Its box: a point in from the cell's sides and top.
                let mark = style::snap(g, Bounds { origin: point(cell.left() + px(BOX_IN), cell.top() + px(marks.top)), size: size(cell.size.width - px(2.0 * BOX_IN), px(marks.box_h)) });
                if picked {
                    style::fill_rect(g, mark, chosen_ground);
                } else if hover == Some(Part::Day(day)) && pickable {
                    style::fill_rect(g, mark, style::shade(&p, p.list_background, 0.93));
                }
                if is_today {
                    // Today: its box outlined in the look's highlight;
                    // chosen too, a device pixel of the list's ground
                    // inside the outline, so the two are still both seen.
                    g.paint_quad(olo_interface::outline(mark, style::c(p.control_highlight), Default::default()).border_widths(line));
                    if picked {
                        let gap = style::inset(g, mark, s.round().max(1.0));
                        g.paint_quad(olo_interface::outline(gap, style::c(p.list_background), Default::default()).border_widths(style::hairline(g)));
                    }
                }
                let ink = if picked {
                    on_chosen
                } else if inside || is_today {
                    text
                } else {
                    dim
                };
                let weight = if picked { FontWeight::BOLD } else { FontWeight::NORMAL };
                // (With its dot, in the middle of its box as it's drawn:
                // `Marks::in_box`.)
                let (number_at, dot_at) = marks.in_box(f32::from(mark.size.height));
                let mid = mark.top() + px(number_at);
                style::label(g, mark.center().x, mid, style::Align::Center, day.day.to_string(), style::DETAIL_SIZE, style::ui_font(weight), ink);
                // Something's on it: a dot under its number, inside its
                // box, in the box's own ink where it's boxed (white on the
                // chosen fill, the accent inside today's outline), dim
                // where its day is (Opus 5.5: "dim the dots under
                // out-of-month dates along with their numbers").
                if marked.binary_search(&day).is_ok() {
                    let dot = style::snap_centred(g, point(mark.center().x, mark.top() + px(dot_at)), DOT, DOT);
                    let dot_ink = if picked {
                        on_chosen
                    } else if inside || is_today {
                        accent
                    } else {
                        dim
                    };
                    g.paint_quad(olo_interface::fill(dot, dot_ink).corner_radii(dot.size.width / 2.0));
                }
                g.agent(agent::Node { role: "Button", name: Some(day.said().into()), bounds: cell, enabled: true, clickable: pickable, selected: Some(picked), ..Default::default() });
                if pickable {
                    g.note_pointer_edge(cell);
                }
                parts.push((cell, Part::Day(day)));
            }
            // (Kept from its own corner: `part_at`.)
            for (r, _) in &mut parts {
                r.origin = point(r.origin.x - corner.x, r.origin.y - corner.y);
            }
            g.node_state::<State>().parts = parts;
        })
        .paint_key(key)
        .w(px(WIDTH))
        .h(px(height))
        .flex_shrink_0()
        .moves_matter_at_edges()
        .on_mouse_move(|e: &MouseMoveEvent, cx| {
            let corner = cx.listener_bounds().origin;
            let state = cx.node_state::<State>();
            let over = part_at(&state.parts, corner, e.position);
            if state.hover != over {
                state.hover = over;
                cx.repaint();
            }
        })
        .on_hover(|over, cx| {
            if !over && cx.node_state::<State>().hover.take().is_some() {
                cx.repaint();
            }
        });
        if pickable || turnable {
            element = element.on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, cx| {
                let corner = cx.listener_bounds().origin;
                let over = part_at(&cx.node_state::<State>().parts, corner, e.position);
                match over {
                    Some(Part::Day(day)) => {
                        if let Some(f) = &on_pick {
                            f(&day, cx);
                        }
                    }
                    Some(part) => {
                        if let Some(f) = &on_turn {
                            f(&turned(year, month, if part == Part::Back { -1 } else { 1 }), cx);
                        }
                    }
                    None => return,
                }
                cx.stop_propagation();
            });
        }
        element
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A click goes to the day under it wherever the month's column has
    /// scrolled it to: by its parts from its own corner, not by where they
    /// were painted (scrolled up a compact week, a click on the 16th went
    /// to the 9th).
    #[test]
    fn a_month_scrolled_by_its_column_answers_for_the_day_under_the_pointer() {
        let cell = |row: f32| Bounds { origin: point(px(24.0), px(45.0 + row * COMPACT_ROW)), size: size(px(COLUMN), px(COMPACT_ROW)) };
        let (ninth, sixteenth) = (Day::new(2026, 11, 9), Day::new(2026, 11, 16));
        let parts = vec![(cell(1.0), Part::Day(ninth)), (cell(2.0), Part::Day(sixteenth))];
        // Painted with its corner at (10, 100); the pointer in the middle of the 16th's cell.
        let painted = point(px(10.0), px(100.0));
        let over_16 = |corner: Point<Pixels>| point(corner.x + px(24.0 + 12.0), corner.y + px(45.0 + 2.0 * COMPACT_ROW + 9.0));
        assert_eq!(part_at(&parts, painted, over_16(painted)), Some(Part::Day(sixteenth)));
        // Its column scrolled a week up: the same day, where it is now.
        let scrolled = point(px(10.0), px(100.0 - COMPACT_ROW));
        assert_eq!(part_at(&parts, scrolled, over_16(scrolled)), Some(Part::Day(sixteenth)));
        // (What the old reckoning did: the pointer taken against the cells as painted.)
        assert_eq!(part_at(&parts, painted, over_16(scrolled)), Some(Part::Day(ninth)), "a week up: the fault");
        assert_eq!(part_at(&parts, scrolled, point(px(0.0), px(0.0))), None);
    }

    /// In a regular month and a compact one, a day's box is its cell less
    /// a point all round (two between neighbours); its number and its dot
    /// in the box's middle together, the dot its room (`Marks::under`)
    /// under the baseline, both a point clear of the outline's line inside
    /// the box (a boxed day's dot never hangs under it, nor sits on its
    /// line), nearer its own number than the week under it; and the first
    /// week about a week's pitch under the weekdays' letters (Opus's and
    /// Neon's looks, 2026-11-29).
    #[test]
    fn a_days_marks_keep_their_room() {
        for pitch in [ROW, COMPACT_ROW] {
            let m = Marks::of(pitch);
            let half_cap = style::DETAIL_SIZE * style::CAP_HEIGHT / 2.0;
            let (cap_top, baseline) = (m.number - half_cap, m.number + half_cap);
            let (dot_top, dot_foot) = (m.dot - DOT / 2.0, m.dot + DOT / 2.0);
            let (box_top, box_foot) = (m.top, m.top + m.box_h);
            // (The weekdays' letters to the first week's numbers about a
            // week's pitch.)
            let first = NAMES - NAMES_MIDDLE + m.number;
            assert!((first - pitch).abs() <= 1.0 + 1e-3, "{pitch}: the first week {first} under the letters");
            // A point in from the cell all round: two between neighbours.
            assert_eq!((box_top, pitch - box_foot), (BOX_IN, BOX_IN), "{pitch}: the box a point in");
            // The dot clear of the number by its room under it; the number
            // and the dot inside the box, a point clear of the line today's
            // outline draws inside it (a point thick), not set against it.
            assert!(dot_top - baseline >= Marks::under(pitch) - 1e-3, "{pitch}: the dot {} under the baseline", dot_top - baseline);
            assert!(box_foot - dot_foot >= 2.0 - 1e-3, "{pitch}: the dot {} over the box's foot: its line, then a point clear", box_foot - dot_foot);
            assert!(cap_top - box_top >= 2.0 - 1e-3, "{pitch}: the number {} under the box's top: its line, then a point clear", cap_top - box_top);
            // Number and dot in the box's middle together.
            assert!(((cap_top + dot_foot) / 2.0 - (box_top + box_foot) / 2.0).abs() < 1e-3, "{pitch}: centred");
            // Nearer its own number than the week under it.
            let next_cap_top = pitch + cap_top;
            assert!(next_cap_top - dot_foot > dot_top - baseline, "{pitch}: nearer its own day");
        }
    }

    /// A day's number and dot stay in the middle of its box as it's drawn,
    /// whatever height its edges on whole device pixels give it at each
    /// scale (the floor or the ceiling of its height in pixels), and clear
    /// of today's outline (a point in whole device pixels: two at 1.5×).
    #[test]
    fn marks_sit_in_the_box_as_drawn() {
        let half_cap = style::DETAIL_SIZE * style::CAP_HEIGHT / 2.0;
        for pitch in [ROW, COMPACT_ROW] {
            let m = Marks::of(pitch);
            let (number, dot) = m.in_box(m.box_h);
            assert!((number - (m.number - m.top)).abs() < 1e-4 && (dot - (m.dot - m.top)).abs() < 1e-4, "{pitch}: drawn as laid out at a whole scale");
            for s in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
                let line = s.round().max(1.0) / s;
                for height in [(m.box_h * s).floor() / s, (m.box_h * s).ceil() / s] {
                    let (number, dot) = m.in_box(height);
                    let (cap_top, dot_foot) = (number - half_cap, dot + DOT / 2.0);
                    assert!((cap_top - (height - dot_foot)).abs() < 1e-3, "{pitch} at {s}×, {height}: centred");
                    assert!(cap_top - line >= 0.5 - 1e-3, "{pitch} at {s}×, {height}: the number {} clear of the line", cap_top - line);
                }
            }
        }
    }

    #[test]
    fn locale_precedence_sets_date_order_and_first_weekday() {
        let region = |all, clock, lang| environment_region(all, clock, lang).unwrap_or("DE");
        for (all, clock, lang, order, first) in [
            (Some("en_US.UTF-8"), Some("de_DE.UTF-8"), Some("ja_JP"), DateOrder::MonthDayYear, 6),
            (None, Some("ja_JP.UTF-8"), Some("en_US"), DateOrder::YearMonthDay, 6),
            (None, None, Some("fa_IR"), DateOrder::DayMonthYear, 5),
            (None, Some("ar_AE"), Some("en_US"), DateOrder::DayMonthYear, 0),
            (None, Some("en_AU"), Some("en_US"), DateOrder::DayMonthYear, 0),
            (None, Some("is_IS.UTF-8"), Some("en_US"), DateOrder::DayMonthYear, 6),
            (None, Some("dv_MV"), Some("en_US"), DateOrder::DayMonthYear, 4),
            (Some("C.UTF-8"), Some("en_US"), Some("ja_JP"), DateOrder::DayMonthYear, 0),
            (Some("POSIX"), None, Some("en_US"), DateOrder::DayMonthYear, 0),
            (None, None, None, DateOrder::DayMonthYear, 0),
        ] {
            let named = region(all, clock, lang);
            assert_eq!((DateOrder::of(named), week_start_of(named)), (order, first));
        }
    }

    #[test]
    fn a_date_as_shown_can_be_typed_back() {
        let leap = Day::new(2028, 2, 29);
        for order in [DateOrder::MonthDayYear, DateOrder::DayMonthYear, DateOrder::YearMonthDay] {
            for short in [false, true] {
                assert_eq!(Day::parse_date_in(&leap.date_in(order, short, true), order), Some(leap));
            }
        }
        assert_eq!(Day::parse_date_in("Feb 29, 2027", DateOrder::MonthDayYear), None);
        assert_eq!(Day::parse_date_in("26-12-03", DateOrder::DayMonthYear), None);
    }

    #[test]
    fn days_counted_and_named() {
        assert_eq!(Day::new(1970, 1, 1).number(), 0);
        assert_eq!(Day::new(2026, 11, 18).number(), 20_775);
        for n in [-800_000, -1, 0, 59, 60, 11_016, 20_775, 47_540, 2_932_896] {
            assert_eq!(Day::from_number(n).number(), n);
        }
        assert_eq!(Day::from_number(11_016), Day::new(2000, 2, 29));
        assert_eq!((Day::new(2026, 11, 18).weekday(), Day::new(2026, 11, 22).weekday(), Day::new(1970, 1, 1).weekday()), (2, 6, 3));
        assert_eq!(Day::new(2026, 12, 31).plus(1), Day::new(2027, 1, 1));
        assert_eq!(Day::new(2028, 3, 1).plus(-1), Day::new(2028, 2, 29));
        assert_eq!((turned(2026, 12, 1), turned(2026, 1, -1), turned(2026, 11, -23), turned(2026, 6, 0)), ((2027, 1), (2025, 12), (2024, 12), (2026, 6)));
    }
}
