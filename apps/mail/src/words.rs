//! Times and dates as Mail says them, on the person's clock: a row's
//! ("9:41 AM", "Tue", "Nov 12"), a message's ("Today at 9:41 AM",
//! "Wed, Nov 18 at 9:41 AM"), a snooze's ("Tomorrow at 9 AM").

use jiff::{Timestamp, Zoned, tz::TimeZone};

/// `unix` on the person's clock.
pub fn zoned(unix: i64) -> Option<Zoned> {
    Timestamp::from_second(unix).ok().map(|t| t.to_zoned(TimeZone::system()))
}

/// A time of day ("9:41 AM", "09:41").
pub fn time(unix: i64, h24: bool) -> String {
    olo_kit::when::time(unix, h24)
}

/// The first midnight after `unix` on the person's clock: where a row's
/// "9:41 AM" becomes "Wed" (and a week-old "Wed" a date).
pub fn next_midnight(unix: i64) -> Option<i64> {
    let z = zoned(unix)?;
    let midnight = z.date().tomorrow().ok()?.to_zoned(z.time_zone().clone()).ok()?;
    Some(midnight.timestamp().as_second())
}

/// A list row's time: today's a time, this week's a day, then a date.
pub fn short(unix: i64, now: i64, h24: bool) -> String {
    olo_kit::when::short(unix, now, h24)
}

/// When a message was written, said in its header: "Today at 9:41 AM",
/// "Yesterday at …", "Monday at …", then "Wed, Nov 18, 2026 at …".
pub fn when(unix: i64, now: i64, h24: bool) -> String {
    let days = days_between(unix, now);
    if (0..7).contains(&days) {
        let said = olo_kit::when::day_at(unix, now, h24);
        let mut c = said.chars();
        return c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or(said);
    }
    written(unix, h24)
}

fn day(z: &Zoned) -> olo_kit::widgets::month::Day {
    olo_kit::widgets::month::Day::new(z.year().into(), z.month() as u8, z.day() as u8)
}

/// When a message was written, said whole, for what outlives today (a
/// quote's "On … wrote:"): "Wed, Nov 18, 2026 at 9:41 AM".
pub fn written(unix: i64, h24: bool) -> String {
    match zoned(unix) {
        Some(z) => olo_kit::tr!("{} at {}", day(&z).brief(true), time(unix, h24)),
        None => String::new(),
    }
}

/// Whole days from `unix`'s to `now`'s, on the person's calendar.
pub fn days_between(unix: i64, now: i64) -> i64 {
    match (zoned(unix), zoned(now)) {
        (Some(a), Some(b)) => (b.date() - a.date()).get_days() as i64,
        _ => 0,
    }
}

/// When a snooze ends, said: "Later today at 6 PM", "Tomorrow at 9 AM",
/// "Saturday at 9 AM", "Mon, Nov 30 at 9 AM".
pub fn until(unix: i64, now: i64, h24: bool) -> String {
    let at = time(unix, h24);
    match days_between(now, unix) {
        ..=0 => olo_kit::tr!("Later today at {}", at),
        1 => olo_kit::tr!("Tomorrow at {}", at),
        2..=6 => olo_kit::tr!("{} at {}", zoned(unix).map(|z| day(&z).weekday_name(false).to_owned()).unwrap_or_default(), at),
        _ => olo_kit::tr!("{} at {}", zoned(unix).map(|z| day(&z).brief(false)).unwrap_or_default(), at),
    }
}

/// When a snoozed conversation comes back, short, for its row (where
/// "9:00 AM" alone didn't say whether it came or comes then: Opus's
/// look): "Back 3:00 PM" today, "Back Mon 8:00 AM" within the week, "Back
/// Dec 7" after.
pub fn back(unix: i64, now: i64, h24: bool) -> String {
    let at = time(unix, h24);
    match days_between(now, unix) {
        ..=0 => olo_kit::tr!("Back {}", at),
        1..=6 => olo_kit::tr!("Back {} {}", zoned(unix).map(|z| day(&z).weekday_name(true).to_owned()).unwrap_or_default(), at),
        _ => olo_kit::tr!("Back {}", zoned(unix).map(|z| day(&z).written(true, false)).unwrap_or_default()),
    }
}

/// The times a conversation can be snoozed until, from `now`: later
/// today (in three hours, if that's before 8 PM), tomorrow at 9, this
/// weekend (Saturday at 9, before then), next week (Monday at 9).
pub fn snooze_times(now: i64) -> Vec<(&'static str, i64)> {
    let Some(z) = zoned(now) else { return Vec::new() };
    let at = |date: jiff::civil::Date, h: i8| date.at(h, 0, 0, 0).to_zoned(TimeZone::system()).ok().map(|z| z.timestamp().as_second());
    let today = z.date();
    let mut out = Vec::new();
    let later = now + 3 * 3600;
    if z.hour() < 17 {
        out.push(("Later Today", later - later.rem_euclid(1800)));
    }
    if let Some(t) = today.tomorrow().ok().and_then(|d| at(d, 9)) {
        out.push(("Tomorrow", t));
    }
    let weekday = today.weekday().to_monday_zero_offset();
    if weekday < 4
        && let Some(t) = today.checked_add(jiff::Span::new().days(i64::from(5 - weekday))).ok().and_then(|d| at(d, 9))
    {
        out.push(("This Weekend", t));
    }
    if let Some(t) = today.checked_add(jiff::Span::new().days(i64::from(7 - weekday))).ok().and_then(|d| at(d, 9)) {
        out.push(("Next Week", t));
    }
    out
}

/// A size in bytes, as a file's is said ("12 KB", "1.4 MB").
/// Several sizes together, as the sum of what each says, in the total's
/// unit ("192 KB" and "192 KB" are "384 KB": the total of the bytes said
/// "385 KB" over them: Opus's look).
pub fn size_total(sizes: &[usize]) -> String {
    let total: usize = sizes.iter().sum();
    // (Where each is said in KB: one under a KB is said in bytes, and three
    // of 400 summed as "0 KB": Neon's review.)
    if (1000..1_000_000).contains(&total) && sizes.iter().all(|&s| s >= 1000) {
        let kb: f64 = sizes.iter().map(|&s| (s as f64 / 1000.0).round()).sum();
        return olo_kit::tr!("{} KB", kb);
    }
    size(total)
}

pub fn size(bytes: usize) -> String {
    let b = bytes as f64;
    if b < 1000.0 {
        olo_kit::tr!("{} bytes", bytes)
    } else if b < 1_000_000.0 {
        olo_kit::tr!("{} KB", (b / 1000.0).round())
    } else {
        olo_kit::tr!("{} MB", format!("{:.1}", b / 1_000_000.0))
    }
}

#[cfg(test)]
#[path = "../../../tools/dev/test_language.rs"]
mod test_language;

#[test]
fn localized_message_header_and_snooze_use_the_same_calendar() {
    test_language::in_language("ja", || {
        let at = jiff::civil::date(2026, 12, 13).at(15, 21, 0, 0).to_zoned(TimeZone::UTC).unwrap().timestamp().as_second();
        let week = 7 * 86_400;
        assert_eq!(when(at, at + week, false), "2026年12月13日(日) 午後3:21");
        assert_eq!(written(at, true), "2026年12月13日(日) 15:21");
        assert_eq!(until(at, at - week, true), "12月13日(日) 15:21");
        assert_eq!(until(at, at - 2 * 86_400, false), "日曜日 午後3:21");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sizes said together add up to what each says.
    #[test]
    fn sizes_add_up() {
        assert_eq!(size(192_400 + 192_400), "385 KB");
        assert_eq!(size_total(&[192_400, 192_400]), "384 KB");
        assert_eq!(size_total(&[600]), "600 bytes");
        assert_eq!(size_total(&[900_000, 900_000]), "1.8 MB");
        assert_eq!(size_total(&[400, 400, 400]), "1 KB");
    }

    /// The next midnight: after now, within a day, at 0:00 on the clock.
    #[test]
    fn midnight_next() {
        let now = 1_794_997_800;
        let m = next_midnight(now).unwrap();
        assert!(m > now && m <= now + 24 * 3600);
        let z = zoned(m).unwrap();
        assert_eq!((z.hour(), z.minute(), z.date()), (0, 0, zoned(now).unwrap().date().tomorrow().unwrap()));
        assert_eq!(next_midnight(m - 1), Some(m));
    }

    #[test]
    fn sizes() {
        assert_eq!(size(512), "512 bytes");
        assert_eq!(size(12_400), "12 KB");
        assert_eq!(size(1_400_000), "1.4 MB");
    }

    /// Snooze times are each later than now and in order.
    #[test]
    fn snooze_times_follow_now() {
        let now = jiff::civil::date(2026, 11, 18).at(10, 30, 0, 0).to_zoned(TimeZone::system()).unwrap().timestamp().as_second();
        let times = snooze_times(now);
        assert_eq!(times.iter().map(|(n, _)| *n).collect::<Vec<_>>(), ["Later Today", "Tomorrow", "This Weekend", "Next Week"]);
        assert!(times.windows(2).all(|w| w[0].1 < w[1].1) && times[0].1 > now);
        assert_eq!(until(times[1].1, now, false), "Tomorrow at 9:00 AM");
    }

    /// A snoozed row says when it comes back, not a bare time.
    #[test]
    fn snoozed_rows_say_when_they_come_back() {
        let at = |d: i8, h: i8| jiff::civil::date(2026, 11, d).at(h, 0, 0, 0).to_zoned(TimeZone::system()).unwrap().timestamp().as_second();
        // (Wednesday the 18th, mid-morning.)
        let now = at(18, 10);
        assert_eq!(back(at(18, 15), now, false), "Back 3:00 PM");
        assert_eq!(back(at(23, 8), now, false), "Back Mon 8:00 AM");
        assert_eq!(back(at(30, 9), now, false), "Back Nov 30");
    }
}
