//! Local time and calendar labels in the language of the desktop.
//! The C library supplies the time zone.

use std::sync::{OnceLock, atomic::{AtomicBool, Ordering}};

use crate::words;

/// A moment, local.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Local {
    pub year: i32,
    /// 0–11.
    pub month: i32,
    /// 1–31.
    pub day: i32,
    /// 0 (Sunday)–6.
    pub weekday: i32,
    pub hour: i32,
    pub minute: i32,
    pub second: i32,
}

#[repr(C)]
struct CTm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: i64,
    tm_zone: *const std::ffi::c_char,
}

unsafe extern "C" {
    fn localtime_r(t: *const i64, out: *mut CTm) -> *mut CTm;
}

/// `secs` since the epoch, local.
pub fn local(secs: i64) -> Local {
    let mut c = CTm { tm_sec: 0, tm_min: 0, tm_hour: 0, tm_mday: 1, tm_mon: 0, tm_year: 70, tm_wday: 4, tm_yday: 0, tm_isdst: 0, tm_gmtoff: 0, tm_zone: std::ptr::null() };
    // SAFETY: both pointers valid for the call; localtime_r is reentrant.
    if unsafe { localtime_r(&secs, &mut c) }.is_null() {
        return Local::default();
    }
    Local { year: c.tm_year + 1900, month: c.tm_mon, day: c.tm_mday, weekday: c.tm_wday, hour: c.tm_hour, minute: c.tm_min, second: c.tm_sec }
}

/// Now, local.
pub fn now() -> Local {
    local(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64))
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
    }).as_deref().or_else(|| territory(words::current().locale)).unwrap_or("US")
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
        "AG" | "AS" | "BD" | "BR" | "BS" | "BT" | "BW" | "BZ" | "CA" | "CO" | "DM" | "DO" | "ET" | "GT" | "GU" | "HK" | "HN"
        | "ID" | "IL" | "IN" | "IS" | "JM" | "JP" | "KE" | "KH" | "KR" | "LA" | "MH" | "MM" | "MO" | "MT" | "MX" | "MZ"
        | "NI" | "NP" | "PA" | "PE" | "PH" | "PK" | "PR" | "PT" | "PY" | "SA" | "SG" | "SV" | "TH" | "TT" | "TW" | "UM"
        | "US" | "VE" | "VI" | "WS" | "YE" | "ZA" | "ZW" => 6,
        _ => 0,
    }
}

/// The first weekday in the session's region, 0 Monday through 6 Sunday.
pub fn week_start() -> u8 {
    week_start_of(region())
}

const MONTHS_IN_DATES: [&str; 12] = ["January in a date", "February in a date", "March in a date", "April in a date", "May in a date", "June in a date", "July in a date", "August in a date", "September in a date", "October in a date", "November in a date", "December in a date"];

/// The kit sets this on startup and when app_server sends new settings.
/// A clock in a list row must never need a round trip.
static TWENTY_FOUR_HOUR: AtomicBool = AtomicBool::new(false);

pub fn twenty_four_hour() -> bool {
    TWENTY_FOUR_HOUR.load(Ordering::Relaxed)
}

pub fn set_twenty_four_hour(on: bool) -> bool {
    TWENTY_FOUR_HOUR.swap(on, Ordering::Relaxed) != on
}

/// Zero is Monday, as in the calendar.
pub fn weekday_name(monday_zero: u8, short: bool) -> &'static str {
    words::tr((if short { &SHORT_WEEKDAYS } else { &WEEKDAYS })[monday_zero as usize % 7])
}

/// Standalone month, counting from January = 1.
pub fn month_name(month: u8, short: bool) -> &'static str {
    let i = (month as usize + 11) % 12;
    if !short && i == 4 {
        // English uses May for both lengths. Spanish needs “may.” and
        // “mayo”, and Russian headings need “май” instead of “мая”.
        return words::tr_keyed("May as a month", "May");
    }
    words::tr((if short { &SHORT_MONTHS } else { &MONTHS })[i])
}

pub fn month_in_date(month: u8, short: bool) -> &'static str {
    if short {
        return month_name(month, true);
    }
    // A long date takes the genitive in Russian. A heading keeps the nominative.
    let i = (month as usize + 11) % 12;
    words::tr_keyed(MONTHS_IN_DATES[i], MONTHS[i])
}

pub fn month_year(year: i32, month: u8, short: bool) -> String {
    let name = month_name(month, short);
    words::fill(words::tr_keyed("Month {0} {1}", "{0} {1}"), &[&name, &year])
}

/// A written date follows the desktop language, even when a numeric
/// date field uses another region's order. English has both orders.
pub fn written_date(year: i32, month: u8, day: u8, short: bool, with_year: bool) -> String {
    let month = month_in_date(month, short);
    let british = words::current().code == "en" && date_order() != DateOrder::MonthDayYear;
    if with_year {
        let pattern = words::tr_keyed("Date {0} {1} {2}", if british { "{1} {0} {2}" } else { "{0} {1}, {2}" });
        words::fill(pattern, &[&month, &day, &year])
    } else {
        let pattern = words::tr_keyed("Date {0} {1}", if british { "{1} {0}" } else { "{0} {1}" });
        words::fill(pattern, &[&month, &day])
    }
}

pub fn with_weekday(monday_zero: u8, date: &str, short: bool) -> String {
    let pattern = if short {
        words::tr_keyed("Short weekday {0} {1}", "{0} {1}")
    } else {
        words::tr_keyed("Long weekday {0} {1}", "{0}, {1}")
    };
    words::fill(pattern, &[&weekday_name(monday_zero, short), &date])
}

pub fn with_time(date: &str, time: &str) -> String {
    words::fill(words::tr_keyed("Date and time {0} {1}", "{0}, {1}"), &[&date, &time])
}

fn half_day(pm: bool) -> &'static str {
    if pm { words::tr("{} PM") } else { words::tr("{} AM") }
}

fn whole_hour(pm: bool) -> &'static str {
    if pm { words::tr_keyed("Whole hour {} PM", "{} PM") } else { words::tr_keyed("Whole hour {} AM", "{} AM") }
}

/// Try the whole hour first. In Japanese, for example, the editor
/// must remove both parts of “午後3時” before trying “午後3:30”.
pub fn split_period(text: &str) -> (&str, Option<bool>) {
    let text = text.trim();
    for pm in [false, true] {
        for pattern in [whole_hour(pm), half_day(pm)] {
            if let Some((before, after)) = pattern.split_once("{}")
                && !(before.is_empty() && after.is_empty())
                && let Some(digits) = text.strip_prefix(before).and_then(|s| s.strip_suffix(after))
            {
                return (digits.trim(), Some(pm));
            }
        }
    }
    (text, None)
}

/// Whole hours in narrow columns can omit “:00” when the period is shown.
pub fn compact_time(hour: u32, minute: u32, h24: bool) -> String {
    if !h24 && minute == 0 {
        words::fill(whole_hour(hour >= 12), &[&((hour + 11) % 12 + 1)])
    } else {
        time(hour, minute, None, h24)
    }
}

/// A local date with year, hour and minutes for a saved file or record.
pub fn full(unix: i64, h24: bool) -> String {
    let t = local(unix);
    let date = written_date(t.year, (t.month + 1) as u8, t.day as u8, true, true);
    with_time(&date, &time(t.hour as u32, t.minute as u32, None, h24))
}

/// A tick on an hourly chart. Keep the minutes for a half-hour slot
/// or a bucket that starts between hours in the viewer's time zone.
pub fn tick_time(hour: u32, minute: u32, h24: bool) -> String {
    if h24 && minute == 0 { format!("{hour:02}") } else { compact_time(hour, minute, h24) }
}

/// A clock reading in the caller's time zone. The preview in Preferences
/// uses the pending choice, even before it reaches other apps.
pub fn time(hour: u32, minute: u32, second: Option<u32>, h24: bool) -> String {
    clock_text(hour, minute, second, None, h24)
}

/// A log time with the fraction beside the seconds, inside the language's
/// morning or afternoon marker.
pub fn time_with_millis(hour: u32, minute: u32, second: u32, millis: u32, h24: bool) -> String {
    clock_text(hour, minute, Some(second), Some(millis), h24)
}

fn clock_text(hour: u32, minute: u32, second: Option<u32>, millis: Option<u32>, h24: bool) -> String {
    let mut text = if h24 { format!("{hour:02}:{minute:02}") } else { format!("{}:{minute:02}", (hour + 11) % 12 + 1) };
    if let Some(second) = second {
        use std::fmt::Write;
        let _ = write!(text, ":{:02}", second.min(59));
        if let Some(ms) = millis {
            let _ = write!(text, ".{ms:03}");
        }
    }
    if h24 { text } else { words::fill(half_day(hour >= 12), &[&text]) }
}

impl Local {
    /// The hour and minute without a period, for the old Rex record label.
    pub fn time(&self) -> String {
        let h = (self.hour + 11) % 12 + 1;
        format!("{h}:{:02}", self.minute)
    }

    pub fn clock(&self) -> String {
        time(self.hour as u32, self.minute as u32, None, twenty_four_hour())
    }

    pub fn date(&self) -> String {
        let date = written_date(self.year, (self.month + 1) as u8, self.day as u8, false, false);
        with_weekday((self.weekday + 6) as u8 % 7, &date, false)
    }
}

/// How long until the next minute begins (a clock's tick).
pub fn to_next_minute() -> std::time::Duration {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    std::time::Duration::from_secs(60 - secs % 60)
}

/// Why an [`Alarm`]'s wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Woke {
    /// Its time came.
    Due,
    /// Someone woke it ([`AlarmWaker::wake`]): what it waits for may have
    /// changed.
    Woken,
    /// The clock was set (by hand, by the network): look at the time again.
    ClockSet,
}

/// A wait for a time on the wall's clock, for a program with a loop of
/// its own (a service that reminds of an event, that starts a job at an
/// hour): it ends when that time comes whatever happened meanwhile, the
/// computer asleep (a wait counted in elapsed time, `sleep` or a
/// condition's timeout, doesn't count the sleep: it ends that much
/// late) or the clock set (`Woke::ClockSet`); or when it's woken. The
/// kernel's own timer for the real-time clock (`timerfd`): no ticking,
/// nothing looked at meanwhile.
pub struct Alarm {
    timer: std::os::fd::OwnedFd,
    wake: std::sync::Arc<std::os::fd::OwnedFd>,
}

/// Wakes an [`Alarm`]'s wait from any thread.
#[derive(Clone)]
pub struct AlarmWaker(std::sync::Arc<std::os::fd::OwnedFd>);

impl AlarmWaker {
    pub fn wake(&self) {
        use std::os::fd::AsRawFd as _;
        let one = 1u64.to_ne_bytes();
        // SAFETY: eight bytes written to an eventfd of ours.
        unsafe { libc::write(self.0.as_raw_fd(), one.as_ptr().cast(), 8) };
    }
}

impl Alarm {
    pub fn new() -> std::io::Result<Alarm> {
        use std::os::fd::FromRawFd as _;
        // SAFETY: two descriptors made, each owned at once.
        unsafe {
            let timer = libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK);
            if timer < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let timer = std::os::fd::OwnedFd::from_raw_fd(timer);
            let wake = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            if wake < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Alarm { timer, wake: std::sync::Arc::new(std::os::fd::OwnedFd::from_raw_fd(wake)) })
        }
    }

    pub fn waker(&self) -> AlarmWaker {
        AlarmWaker(self.wake.clone())
    }

    /// Wait until `at` (seconds since 1970; None: until woken). A time
    /// already gone is due at once.
    pub fn wait(&self, at: Option<i64>) -> Woke {
        use std::os::fd::AsRawFd as _;
        let (timer, wake) = (self.timer.as_raw_fd(), self.wake.as_raw_fd());
        // (Armed for the time, or disarmed; told if the clock is set.)
        let spec = libc::itimerspec { it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 }, it_value: libc::timespec { tv_sec: at.map_or(0, |t| t.max(1)), tv_nsec: 0 } };
        // SAFETY: our timer set; a spec of ours read.
        unsafe { libc::timerfd_settime(timer, libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET, &spec, std::ptr::null_mut()) };
        loop {
            let mut fds = [libc::pollfd { fd: timer, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: wake, events: libc::POLLIN, revents: 0 }];
            // SAFETY: two descriptors of ours polled, for as long as it takes.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Woke::Woken;
            }
            let mut count = [0u8; 8];
            if fds[1].revents & libc::POLLIN != 0 {
                // SAFETY: the eventfd's count read (and so cleared).
                unsafe { libc::read(wake, count.as_mut_ptr().cast(), 8) };
                return Woke::Woken;
            }
            if fds[0].revents != 0 {
                // SAFETY: the timer's count read.
                let got = unsafe { libc::read(timer, count.as_mut_ptr().cast(), 8) };
                if got < 0 {
                    return match std::io::Error::last_os_error().raw_os_error() {
                        Some(libc::ECANCELED) => Woke::ClockSet,
                        Some(libc::EAGAIN) => continue,
                        _ => Woke::Woken,
                    };
                }
                return Woke::Due;
            }
        }
    }
}

#[cfg(test)]
mod alarm_tests {
    use super::*;

    fn unix() -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
    }

    /// Due when its time comes (one already gone, at once), woken from
    /// another thread before it, and with no time, only woken.
    #[test]
    fn due_at_its_time_or_woken() {
        let alarm = Alarm::new().unwrap();
        let t = std::time::Instant::now();
        assert_eq!(alarm.wait(Some(unix() - 5)), Woke::Due);
        assert!(t.elapsed() < std::time::Duration::from_millis(200));
        let t = std::time::Instant::now();
        assert_eq!(alarm.wait(Some(unix() + 2)), Woke::Due);
        assert!(t.elapsed() >= std::time::Duration::from_millis(900) && t.elapsed() < std::time::Duration::from_secs(4), "{:?}", t.elapsed());
        for at in [Some(unix() + 3600), None] {
            let waker = alarm.waker();
            let woke = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                waker.wake();
            });
            let t = std::time::Instant::now();
            assert_eq!(alarm.wait(at), Woke::Woken);
            assert!(t.elapsed() < std::time::Duration::from_secs(2));
            woke.join().unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn as_people_read_it() {
        crate::test_language::in_language("en", || {
            let l = Local { year: 2026, month: 10, day: 6, weekday: 5, hour: 0, minute: 7, second: 0 };
            assert_eq!((l.time(), l.date()), ("12:07".to_owned(), "Friday, November 6".to_owned()));
            assert_eq!(Local { hour: 21, minute: 41, ..l }.time(), "9:41");
        });
    }
}
