//! Days and times in words, as the window says them.

use jiff::civil::{Date, DateTime, Time};

pub use olo_kit::widgets::month::{Day, MONTHS, WEEKDAYS};

pub fn day_of(d: Date) -> Day {
    Day::new(d.year() as i32, d.month() as u8, d.day() as u8)
}

pub fn date_of(d: Day) -> Date {
    jiff::civil::date(d.year as i16, d.month as i8, d.day as i8)
}

pub fn weekday_name(d: Date) -> &'static str {
    day_of(d).weekday_name(false)
}

pub fn weekday_short(d: Date) -> &'static str {
    day_of(d).weekday_name(true)
}

pub fn weekday_initial(d: Date) -> &'static str {
    let short = weekday_short(d);
    &short[..short.chars().next().map_or(0, char::len_utf8)]
}

pub fn long_day(d: Date) -> String {
    day_of(d).said()
}

pub fn named_day(d: Date, short: bool, year: bool) -> String {
    let day = day_of(d);
    if short { day.brief(year) } else { day.named(false, year) }
}

pub fn month_forms(d: Date) -> Vec<String> {
    let day = day_of(d);
    vec![day.month_year(false), day.month_year(true)]
}

pub fn day_forms(d: Date) -> Vec<String> {
    let day = day_of(d);
    vec![long_day(d), named_day(d, true, true), day.written(true, true), day.written(true, false)]
}

pub fn span_forms(first: Date, last: Date) -> Vec<String> {
    let other_year = first.year() != last.year();
    vec![days_span(first, last), span(first, last, true, true), span(first, last, true, other_year)]
}

pub fn days_span(first: Date, last: Date) -> String {
    span(first, last, false, true)
}

fn span(first: Date, last: Date, short: bool, year: bool) -> String {
    day_of(first).span(day_of(last), short, year)
}

/// "14:05", or "2:05 PM" ("2 PM" on the hour).
pub fn time(t: Time, h24: bool) -> String {
    olo_kit::when::compact_time(t.hour() as u32, t.minute() as u32, h24)
}

/// An hour down the side of a day: "14:00", or "2 PM".
pub fn hour(h: i8, h24: bool) -> String {
    time(Time::constant(h.clamp(0, 23), 0, 0, 0), h24)
}

/// "14:00 – 15:30", for an event on one day; with the days where it's on
/// more than one, or all day.
pub fn when(start: DateTime, end: DateTime, all_day: bool, h24: bool) -> String {
    let short = |d: Date| day_of(d).named(true, false);
    if all_day {
        let last = end.date().yesterday().unwrap_or(end.date()).max(start.date());
        return if last == start.date() { olo_kit::tr!("{}, all day", short(last)) } else { format!("{} – {}", short(start.date()), short(last)) };
    }
    if start.date() == end.date() || (end.time() == Time::midnight() && end.date().yesterday().ok() == Some(start.date())) {
        format!("{} – {}", time(start.time(), h24), time(end.time(), h24))
    } else {
        format!("{} {} – {} {}", short(start.date()), time(start.time(), h24), short(end.date()), time(end.time(), h24))
    }
}

#[cfg(test)]
#[path = "../../../tools/dev/test_language.rs"]
mod test_language;

#[test]
fn localized_calendar_keeps_the_date_range_and_reads_back_the_event_time() {
    test_language::in_language("ja", || {
        let day = jiff::civil::date(2026, 12, 13);
        let at = day.at(15, 0, 0, 0);
        assert_eq!(when(at, at.checked_add(jiff::Span::new().minutes(45)).unwrap(), false, false), "午後3時 – 午後3:45");
        assert_eq!(crate::edit::time(&time(at.time(), false)), Some(at.time()));
        assert_eq!(named_day(day, true, false), "12月13日(日)");
        for (lang, expected) in [("ko", "오후 3시"), ("zh-Hans", "下午3点"), ("zh-Hant", "下午3點")] {
            olo_kit::words::set(lang);
            let said = time(at.time(), false);
            assert_eq!(said, expected);
            assert_eq!(crate::edit::time(&said), Some(at.time()));
        }
        olo_kit::words::set("de");
        assert_eq!(days_span(day, day.tomorrow().unwrap()), "13.–14. Dezember 2026");
        olo_kit::words::set("ru");
        assert_eq!(days_span(day, day.tomorrow().unwrap()), "13–14 декабря 2026 г.");
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn german_week_title_marks_both_days() {
        const CASE: &str = "OLO_CALENDAR_TEST_GERMAN_WEEK";
        if std::env::var_os(CASE).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "words::tests::german_week_title_marks_both_days", "--nocapture"])
                .env(CASE, "1")
                .env("LC_ALL", "de_DE.UTF-8")
                .env("LC_TIME", "en_US.UTF-8")
                .env("LANG", "en_US.UTF-8")
                .output()
                .unwrap();
            assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        olo_kit::words::set("de");
        let forms = span_forms(date(2026, 12, 7), date(2026, 12, 13));
        assert_eq!(forms, ["7.–13. Dezember 2026", "7.–13. Dez. 2026", "7.–13. Dez."]);
    }

    #[test]
    fn said() {
        let d = date(2026, 11, 18);
        assert_eq!(date_of(day_of(d)), d);
        assert_eq!(days_span(date(2026, 11, 16), date(2026, 11, 22)), "November 16 – 22, 2026");
        assert_eq!(days_span(date(2026, 11, 30), date(2026, 12, 6)), "November 30 – December 6, 2026");
        assert_eq!(days_span(date(2026, 12, 28), date(2027, 1, 3)), "December 28, 2026 – January 3, 2027");
        let t = |h, m| Time::constant(h, m, 0, 0);
        assert_eq!(
            [time(t(0, 0), false), time(t(9, 5), false), time(t(12, 0), false), time(t(14, 30), false), time(t(14, 30), true), time(t(0, 5), true)],
            ["12 AM", "9:05 AM", "12 PM", "2:30 PM", "14:30", "00:05"]
        );
        assert_eq!((hour(14, true), hour(14, false)), ("14:00".to_owned(), "2 PM".to_owned()));
        assert_eq!(when(d.at(14, 0, 0, 0), d.at(15, 30, 0, 0), false, true), "14:00 – 15:30");
        assert_eq!(when(d.at(19, 0, 0, 0), date(2026, 11, 19).at(0, 0, 0, 0), false, true), "19:00 – 00:00");
        assert_eq!(when(d.at(22, 0, 0, 0), date(2026, 11, 19).at(6, 0, 0, 0), false, false), "Wed Nov 18 10 PM – Thu Nov 19 6 AM");
        assert_eq!(when(d.at(0, 0, 0, 0), date(2026, 11, 19).at(0, 0, 0, 0), true, true), "Wed Nov 18, all day");
        assert_eq!(when(d.at(0, 0, 0, 0), date(2026, 11, 21).at(0, 0, 0, 0), true, true), "Wed Nov 18 – Fri Nov 20");
    }
}
