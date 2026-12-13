//! Local dates and times for lists, conversations and status lines.
//! The settings watch keeps the Deskbar clock choice up to date.

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveTime, TimeZone, Timelike};

use crate::widgets::month::Day;
pub use crate::clock::{compact_time, time as civil_time, twenty_four_hour, with_time};
pub(crate) use crate::clock::set_twenty_four_hour;

fn local(unix: i64) -> DateTime<Local> {
    Local.timestamp_opt(unix, 0).single().unwrap_or_else(Local::now)
}

/// A local time in Deskbar's clock style, with seconds for scheduled starts.
pub fn clock_time(at: NaiveTime, h24: bool, show_seconds: bool) -> String {
    civil_time(at.hour(), at.minute(), show_seconds.then(|| at.second()), h24)
}

/// "1:05 PM" or "13:05".
pub fn time(unix: i64, h24: bool) -> String {
    clock_time(local(unix).time(), h24, false)
}

/// A calendar date such as a birthday has no time zone.
pub fn calendar(date: NaiveDate) -> Day {
    Day::new(date.year(), date.month() as u8, date.day() as u8)
}

/// The local day of a timestamp.
pub fn local_day(unix: i64) -> Day {
    calendar(local(unix).date_naive())
}

/// The date, including the year, and the time. For records that may be years apart.
pub fn full(unix: i64, h24: bool) -> String {
    let t = local(unix);
    with_time(&calendar(t.date_naive()).written(true, true), &clock_time(t.time(), h24, false))
}

/// Today's clock time, with the month and day for other dates.
pub fn date_and_time(unix: i64, now: i64, h24: bool) -> String {
    timestamp(local(unix), local(now).date_naive(), h24, false)
}

/// A future time. Include the year when the date crosses New Year.
pub fn ahead(unix: i64, now: i64, h24: bool) -> String {
    timestamp(local(unix), local(now).date_naive(), h24, true)
}

fn timestamp(t: DateTime<Local>, today: NaiveDate, h24: bool, year_if_different: bool) -> String {
    let at = clock_time(t.time(), h24, false);
    if t.date_naive() == today {
        return at;
    }
    let day = calendar(t.date_naive());
    let with_year = year_if_different && t.year() != today.year();
    with_time(&day.written(true, with_year), &at)
}

/// A list row shows the time today, a weekday for the last six days
/// and a date with a short month after that.
pub fn short(unix: i64, now: i64, h24: bool) -> String {
    let t = local(unix);
    let today = local(now).date_naive();
    if t.date_naive() >= today {
        clock_time(t.time(), h24, false)
    } else {
        past_day(t.date_naive(), today, true)
    }
}

fn past_day(date: NaiveDate, today: NaiveDate, short: bool) -> String {
    let day = calendar(date);
    if (today - date).num_days() <= 6 {
        day.weekday_name(short).into()
    } else {
        day.written(short, date.year() != today.year())
    }
}

/// A conversation's day heading in the selected language.
pub fn day(unix: i64, now: i64) -> String {
    let (date, today) = (local(unix).date_naive(), local(now).date_naive());
    match (today - date).num_days() {
        ..=0 => crate::words::tr("Today").into(),
        1 => crate::words::tr("Yesterday").into(),
        _ => past_day(date, today, false),
    }
}

/// [`day`] in English, for programs and agents (a conversation copied
/// as text).
pub fn day_en(unix: i64, now: i64) -> String {
    let (t, n) = (local(unix), local(now));
    match (n.date_naive() - t.date_naive()).num_days() {
        ..=0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => t.format("%A").to_string(),
        _ if t.year() == n.year() => t.format("%B %-d").to_string(),
        _ => t.format("%B %-d, %Y").to_string(),
    }
}

/// A date and time in a sentence, such as “yesterday at 1:05 PM”.
pub fn day_at(unix: i64, now: i64, h24: bool) -> String {
    let t = local(unix);
    let today = local(now).date_naive();
    let at = clock_time(t.time(), h24, false);
    match (today - t.date_naive()).num_days() {
        ..=0 => crate::tr!("today at {}", at),
        1 => crate::tr!("yesterday at {}", at),
        _ => crate::tr!("{} at {}", past_day(t.date_naive(), today, false), at),
    }
}

/// The day `unix` falls on (to tell days apart).
pub fn day_number(unix: i64) -> i32 {
    local(unix).date_naive().num_days_from_ce()
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_one_road_headings_under_us_time() {
        const CASE: &str = "OLO_TEST_DAY_HEADINGS";
        if std::env::var_os(CASE).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "when::tests::dates_one_road_headings_under_us_time", "--nocapture"])
                .env(CASE, "1")
                .env("TZ", "UTC")
                .env_remove("LC_ALL")
                .env("LC_TIME", "en_US.UTF-8")
                .output()
                .unwrap();
            assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"), "{result:?}");
            return;
        }
        let at = 1_797_175_269;
        for (lang, expected) in [
            ("de", "13. Dezember"),
            ("en", "December 13"),
            ("es", "13 de diciembre"),
            ("fr", "13 décembre"),
            ("hi", "13 दिसंबर"),
            ("it", "13 dicembre"),
            ("ja", "12月13日"),
            ("ko", "12월 13일"),
            ("nl", "13 december"),
            ("pt-BR", "13 de dezembro"),
            ("ru", "13 декабря"),
            ("zh-Hans", "12月13日"),
            ("zh-Hant", "12月13日"),
        ] {
            crate::words::set(lang);
            assert_eq!(day(at, at + 7 * 86_400), expected, "{lang}");
        }

        // English has only one word for May. A calendar heading, a
        // short date and a long date can need different words elsewhere.
        let may = Day::new(2026, 5, 13);
        crate::words::set("es");
        assert_eq!(may.written(true, false), "13 de may.");
        assert_eq!(may.written(false, false), "13 de mayo");
        crate::words::set("ru");
        assert_eq!(may.month_year(false), "май 2026 г.");
        assert_eq!(may.written(false, true), "13 мая 2026 г.");
    }

    #[test]
    fn dates_use_the_catalog_and_the_selected_clock() {
        // The catalog and time zone belong to the process. Keep the
        // other kit tests in their original language.
        const CASE: &str = "OLO_TEST_WHEN_LANGUAGE";
        let Ok(lang) = std::env::var(CASE) else {
            for lang in ["en", "en_GB", "de", "ja", "ko", "zh-Hans"] {
                let result = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "when::tests::dates_use_the_catalog_and_the_selected_clock", "--nocapture"])
                    .env(CASE, lang)
                    .env("TZ", "UTC")
                    .env_remove("LC_ALL")
                    .env("LC_TIME", if lang == "en_GB" { "en_GB" } else { "C" })
                    .output()
                    .unwrap();
                assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"), "{lang}: {result:?}");
            }
            return;
        };
        crate::words::set(if lang == "en_GB" { "en" } else { &lang });
        let at = |y, m, d, hour| chrono::Utc.with_ymd_and_hms(y, m, d, hour, 21, 9).unwrap().timestamp();
        let friday = at(2026, 12, 18, 15);
        let before = at(2026, 12, 12, 12);
        let monday = at(2026, 12, 21, 0);
        let next_year = at(2027, 1, 2, 15);
        let (reset, rollover, brief, heading, older, prior, today, yesterday) = match lang.as_str() {
            "en" => ("Dec 18, ", "Jan 2, 2027, ", "Fri", "Friday at ", "December 18", "December 18, 2026", "Today", "Yesterday"),
            "en_GB" => ("18 Dec, ", "2 Jan 2027, ", "Fri", "Friday at ", "18 December", "18 December 2026", "Today", "Yesterday"),
            "de" => ("18. Dez., ", "2. Jan. 2027, ", "Fr.", "Freitag um ", "18. Dezember", "18. Dezember 2026", "Heute", "Gestern"),
            "ja" => ("12月18日 ", "2027年1月2日 ", "金", "金曜日 ", "12月18日", "2026年12月18日", "今日", "昨日"),
            "ko" => ("12월 18일 ", "2027년 1월 2일 ", "금", "금요일 ", "12월 18일", "2026년 12월 18일", "오늘", "어제"),
            "zh-Hans" => ("12月18日 ", "2027年1月2日 ", "五", "星期五 ", "12月18日", "2026年12月18日", "今天", "昨天"),
            _ => unreachable!(),
        };
        let (afternoon, midnight, noon) = match lang.as_str() {
            "ja" => ("午後3:21", "午前12:21", "午後12:21"),
            "ko" => ("오후 3:21", "오전 12:21", "오후 12:21"),
            "zh-Hans" => ("下午3:21", "上午12:21", "下午12:21"),
            _ => ("3:21 PM", "12:21 AM", "12:21 PM"),
        };
        for (h24, clock) in [(false, afternoon), (true, "15:21")] {
            assert_eq!(ahead(friday, before, h24), format!("{reset}{clock}"));
            assert_eq!(ahead(next_year, before, h24), format!("{rollover}{clock}"));
            assert_eq!(date_and_time(friday, monday, h24), format!("{reset}{clock}"));
            assert_eq!(date_and_time(friday, friday, h24), clock);
            assert_eq!(short(friday, monday, h24), brief);
            assert_eq!(day_at(friday, monday, h24), format!("{heading}{clock}"));
        }
        assert_eq!(day(friday, friday), today);
        assert_eq!(day(friday, friday + 86_400), yesterday);
        assert_eq!(day(friday, friday + 7 * 86_400), older);
        assert_eq!(day(friday, next_year), prior);
        if matches!(lang.as_str(), "ja" | "ko" | "zh-Hans") {
            assert_eq!(short(friday, next_year, true), prior);
            assert_eq!(day_at(friday, next_year, true), format!("{prior} 15:21"));
        }
        assert_eq!(day_en(friday, monday), "Friday");
        assert_eq!(time(monday, false), midnight);
        assert_eq!(time(before, false), noon);
    }
}
