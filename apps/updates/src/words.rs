//! Words for what the daemon gives in numbers: dates, "an hour ago",
//! kinds of update, severities, who did something.

use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or_default()
}

pub fn date(t: i64) -> String {
    if t <= 0 { String::new() } else { olo_kit::when::local_day(t).written(true, true) }
}

pub fn date_time(t: i64) -> String {
    if t <= 0 { String::new() } else { olo_kit::when::full(t, olo_kit::when::twenty_four_hour()) }
}

/// "just now", "5 minutes ago", "3 hours ago", "on 15 Nov 2026": said
/// again as it changes (`olo_kit::ago`), in a view's body.
pub fn ago(t: i64) -> String {
    olo_kit::ago::ago_secs(t, move |age| {
        let d = age.as_secs() as i64;
        match d {
            0..60 => olo_kit::words::tr("just now").into(),
            60..120 => olo_kit::words::tr("a minute ago").into(),
            120..3600 => olo_kit::tr!("{} minutes ago", d / 60),
            3600..7200 => olo_kit::words::tr("an hour ago").into(),
            7200..86_400 => olo_kit::tr!("{} hours ago", d / 3600),
            _ => olo_kit::tr!("on {}", date(t)),
        }
    })
}

/// An advisory's kind as people say it.
pub fn kind(kind: &str) -> &'static str {
    olo_kit::words::tr(match kind {
        "security" => "Security",
        "bugfix" => "Bug Fix",
        "enhancement" => "Enhancement",
        "newpackage" => "New Package",
        _ => "Other",
    })
}

/// How pressing a severity is (0 most).
pub fn severity_rank(s: &str) -> u8 {
    match s.to_ascii_lowercase().as_str() {
        "critical" => 0,
        // (Arch's tracker says High and Medium.)
        "important" | "high" => 1,
        "moderate" | "medium" => 2,
        "low" => 3,
        _ => 4,
    }
}

/// A severity worth saying ("" for none).
pub fn severity(s: &str) -> &str {
    if s.is_empty() || s.eq_ignore_ascii_case("none") { "" } else { s }
}

/// The severity on screen. Sorting and filters use the daemon's code.
pub fn severity_label(s: &str) -> &str {
    match severity_rank(s) {
        0 => olo_kit::words::tr("Critical"),
        1 => olo_kit::words::tr("Important"),
        2 => olo_kit::words::tr("Moderate"),
        3 => olo_kit::words::tr("Low"),
        _ => s,
    }
}

/// Who a user id is ("root", "ben"; the number when unknown).
pub fn user(uid: i64) -> String {
    if uid < 0 {
        return String::new();
    }
    // SAFETY: getpwuid_r writes into the buffers given.
    unsafe {
        let mut pw: libc::passwd = std::mem::zeroed();
        let mut buf = vec![0 as libc::c_char; 1024];
        let mut out: *mut libc::passwd = std::ptr::null_mut();
        if libc::getpwuid_r(uid as libc::uid_t, &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) == 0 && !out.is_null() && !pw.pw_name.is_null() {
            return std::ffi::CStr::from_ptr(pw.pw_name).to_string_lossy().into_owned();
        }
    }
    format!("user {uid}")
}

/// "1 package", "3 packages".
pub fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

#[cfg(test)]
mod tests {
    #[test]
    fn local_dates_history_includes_the_year_and_minutes() {
        crate::test_language::in_language("ja", || {
            olo_kit::clock::set_twenty_four_hour(false);
            assert_eq!(super::date_time(1_794_614_400 + 15 * 3600 + 21 * 60), "2026年11月14日 午後3:21");
        });
    }

    #[test]
    fn package_count() {
        assert_eq!(super::count(1, "package", "packages"), "1 package");
    }
}
