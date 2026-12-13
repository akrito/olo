//! Shared formatting, option tables, headlines, and confirmation copy for
//! DiskBackup (used by both the desktop app and Rex host backups).

use chrono::{Local, TimeZone};
use olo_kit::when::{calendar, clock_time, twenty_four_hour, with_time};
use olo_protocol::diskbackup::{Check, Doing, Keep, Progress, Settings, Stage, State, Target, Unfinished};

pub use olo_protocol::diskbackup::words::{count, size};

/// The five DiskBackup tabs, in order.
pub const TABS: [&str; 5] = ["Schedule", "Files", "Backups", "Speed & Resources", "Destination"];
/// Compact section labels for the segmented control inside Rex's Host ▸ Backups tab.
pub const COMPACT_TABS: [&str; 5] = ["Schedule", "Files", "Backups", "Speed", "Destination"];
pub const DESTINATION: usize = 4;

/// Schedule intervals offered: minutes and localized label.
pub const EVERY: &[(u32, &str)] =
    &[(15, "every 15 minutes"), (30, "every 30 minutes"), (60, "every hour"), (120, "every 2 hours"), (360, "every 6 hours"), (720, "every 12 hours"), (1440, "every day")];

/// Speed limits offered, KB/s (0: unlimited).
pub const SPEEDS: &[u64] = &[0, 256, 512, 1000, 2000, 5000, 10_000, 25_000];

/// Retention choices for hourly, daily, weekly, and monthly backups.
pub const HOURLY: &[(u32, &str)] = &[(0, "None"), (12, "12 hours"), (24, "24 hours"), (48, "48 hours"), (168, "A week")];
pub const DAILY: &[(u32, &str)] = &[(0, "None"), (7, "7 days"), (14, "14 days"), (30, "30 days"), (90, "90 days")];
pub const WEEKLY: &[(u32, &str)] = &[(0, "None"), (4, "4 weeks"), (8, "8 weeks"), (12, "12 weeks"), (26, "26 weeks"), (52, "52 weeks")];
pub const MONTHLY: &[(u32, &str)] = &[(0, "None"), (6, "6 months"), (12, "12 months"), (24, "24 months"), (60, "5 years"), (u32::MAX, "Forever")];

/// Whether the service is busy with an operation that can be stopped.
pub fn busy_with(st: &State) -> bool {
    matches!(st.doing, Doing::BackingUp | Doing::Pruning | Doing::Erasing | Doing::Validating | Doing::Deleting { .. })
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Parse comma/newline-separated exclude patterns from a text field.
pub fn patterns_of(text: &str) -> Vec<String> {
    text.split([',', '\n']).map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).collect()
}

/// Replace `home` prefix in `path` with `~`.
pub fn tilde(path: &str, home: &str) -> String {
    if home.is_empty() || home == "/" {
        return path.to_owned();
    }
    match path.strip_prefix(home) {
        Some("") => "~".into(),
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_owned(),
    }
}

/// "just now", "12 minutes ago", "3 hours ago", "yesterday at 14:05",
/// "on Tue at 14:05", "on 3 Nov": refreshed automatically via `olo_kit::ago`.
pub fn ago(t: i64) -> String {
    olo_kit::ago::ago_secs(t, move |age| ago_at(t, t + age.as_secs() as i64))
}

/// [`ago`] evaluated at `now`.
pub fn ago_at(t: i64, now: i64) -> String {
    let d = (now - t).max(0);
    match d {
        0..60 => olo_kit::words::tr("just now").into(),
        60..3600 => olo_kit::words::count((d / 60) as u64, "a minute ago", "{n} minutes ago"),
        3600..43_200 => olo_kit::words::count((d / 3600) as u64, "an hour ago", "{n} hours ago"),
        _ => {
            let Some(at) = Local.timestamp_opt(t, 0).single() else { return String::new() };
            let Some(then) = Local.timestamp_opt(now, 0).single() else { return String::new() };
            let days = (then.date_naive() - at.date_naive()).num_days();
            let time = || clock_time(at.time(), twenty_four_hour(), false);
            let day = calendar(at.date_naive());
            match days {
                0 => olo_kit::tr!("today at {}", time()),
                1 => olo_kit::tr!("yesterday at {}", time()),
                2..7 => olo_kit::tr!("on {} at {}", day.weekday_name(true), time()),
                _ => olo_kit::tr!("on {}", day.written(true, true)),
            }
        }
    }
}

/// "in a minute", "in 48 minutes", "at 15:00", "tomorrow at 03:00".
pub fn until(t: i64) -> String {
    let d = t - now();
    match d {
        ..=60 => olo_kit::words::tr("in a minute").into(),
        61..3600 => olo_kit::words::count(((d + 59) / 60) as u64, "in a minute", "in {n} minutes"),
        _ => {
            let Some(at) = Local.timestamp_opt(t, 0).single() else { return String::new() };
            let time = clock_time(at.time(), twenty_four_hour(), false);
            if at.date_naive() == Local::now().date_naive() { olo_kit::tr!("at {}", time) } else { olo_kit::tr!("tomorrow at {}", time) }
        }
    }
}

/// "14:05", "Tue 14:05", or "7 Nov 14:05".
pub fn clock(t: i64) -> String {
    let Some(at) = Local.timestamp_opt(t, 0).single() else { return String::new() };
    let time = clock_time(at.time(), twenty_four_hour(), false);
    let day = calendar(at.date_naive());
    let today = Local::now().date_naive();
    if at.date_naive() == today {
        time
    } else if (today - at.date_naive()).num_days().abs() < 7 {
        format!("{} {time}", day.weekday_name(true))
    } else {
        with_time(&day.written(true, false), &time)
    }
}

/// "Today 14:05", "Yesterday 14:05", "Tue 14:05", "7 Nov 2026 14:05".
pub fn when(t: i64) -> String {
    let Some(at) = Local.timestamp_opt(t, 0).single() else { return String::new() };
    let time = clock_time(at.time(), twenty_four_hour(), false);
    let day = calendar(at.date_naive());
    let today = Local::now().date_naive();
    let days = (today - at.date_naive()).num_days();
    match days {
        0 => olo_kit::tr!("Today {}", time),
        1 => olo_kit::tr!("Yesterday {}", time),
        2..=6 => format!("{} {time}", day.weekday_name(true)),
        _ => with_time(&day.written(true, true), &time),
    }
}

/// "today at 14:05", "yesterday at 14:05", "on Tue at 14:05", "on 7 Nov 2026 at 14:05".
pub fn when_said(t: i64) -> String {
    let Some(at) = Local.timestamp_opt(t, 0).single() else { return String::new() };
    let day = calendar(at.date_naive());
    let time = clock_time(at.time(), twenty_four_hour(), false);
    match (Local::now().date_naive() - at.date_naive()).num_days() {
        0 => olo_kit::tr!("today at {}", time),
        1 => olo_kit::tr!("yesterday at {}", time),
        2..=6 => olo_kit::tr!("on {} at {}", day.weekday_name(true), time),
        _ => olo_kit::tr!("on {} at {}", day.written(true, true), time),
    }
}

/// "name (from 7 Nov 2026 14.05).ext" for Keep Both restores.
pub fn beside(name: &str, time: i64) -> String {
    let stamp = Local.timestamp_opt(time, 0).single().map(|t| t.format("%-d %b %Y %H.%M").to_string()).unwrap_or_default();
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem} (from {stamp}).{ext}"),
        _ => format!("{name} (from {stamp})"),
    }
}

/// File size formatting for Restore file tables (includes exact byte counts under 1 KB).
pub fn restore_size(b: u64) -> String {
    match b {
        0..1000 => format!("{b} bytes"),
        1000..1_000_000 => format!("{} KB", b.div_ceil(1000)),
        1_000_000..1_000_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        _ => format!("{:.2} GB", b as f64 / 1e9),
    }
}

/// Speed cap label ("No limit", "5 MB/s", "512 KB/s").
pub fn speed_label(kbs: u64) -> String {
    match kbs {
        0 => olo_kit::words::tr("No limit").into(),
        k if k >= 1000 && k % 1000 == 0 => format!("{} MB/s", k / 1000),
        k => format!("{k} KB/s"),
    }
}

/// Localized counted noun with grouped numerals ("312,004 files").
pub fn counted(n: u64, one: &'static str, other: &'static str) -> String {
    olo_kit::words::count(n, one, other).replacen(&n.to_string(), &count(n), 1)
}

fn minutes(n: i64) -> String {
    olo_kit::words::count(n.max(0) as u64, "a minute", "{n} minutes")
}

/// "under a second", "12 seconds", "4 minutes", "1 hour 5 minutes".
pub fn took(secs: f64) -> String {
    let s = secs.round() as i64;
    match s {
        ..1 => olo_kit::words::tr("under a second").into(),
        1..60 => olo_kit::words::count(s as u64, "1 second", "{n} seconds"),
        60..3600 => minutes((s + 30) / 60),
        _ => {
            let (h, m) = (s / 3600, (s % 3600 + 30) / 60);
            let h = olo_kit::words::count(h as u64, "1 hour", "{n} hours");
            if m == 0 { h } else { format!("{h} {}", minutes(m)) }
        }
    }
}

/// Plain-English retention summary.
pub fn keep_words(k: &Keep) -> String {
    let mut parts = Vec::new();
    let mut add = |n: u32, ever: &str, counted: String| {
        if n == u32::MAX {
            parts.push(ever.to_owned());
        } else if n > 0 {
            parts.push(counted);
        }
    };
    use olo_kit::words::count;
    add(k.hourly, olo_kit::words::tr("one an hour for ever"), count(u64::from(k.hourly), "one an hour for 1 hour", "one an hour for {n} hours"));
    add(k.daily, olo_kit::words::tr("one a day for ever"), count(u64::from(k.daily), "one a day for 1 day", "one a day for {n} days"));
    add(k.weekly, olo_kit::words::tr("one a week for ever"), count(u64::from(k.weekly), "one a week for 1 week", "one a week for {n} weeks"));
    add(k.monthly, olo_kit::words::tr("one a month for ever"), count(u64::from(k.monthly), "one a month for 1 month", "one a month for {n} months"));
    match parts.len() {
        0 => olo_kit::words::tr("Every backup from the last hour; older ones go.").into(),
        1 => olo_kit::tr!("Every backup from the last hour, then {}.", parts[0]),
        n => olo_kit::tr!("Every backup from the last hour, then {} and {}.", parts[..n - 1].join(", "), parts[n - 1]),
    }
}

/// Capitalize the first character of `t`.
pub fn capital(t: &str) -> String {
    let mut c = t.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// Folder path display name (`~` -> "Your home folder").
pub fn folder_name(p: &str) -> String {
    if p == "~" { olo_kit::words::tr("Your home folder").into() } else { p.to_owned() }
}

/// Plain-English description of an unfinished backup.
pub fn unfinished_words(u: &Unfinished) -> String {
    if u.files == 0 {
        olo_kit::tr!("Unfinished: {} sent before it stopped; the next backup goes on from there.", size(u.sent))
    } else {
        olo_kit::tr!("Unfinished: {} ({}) done and {} sent; the next backup goes on from there.", counted(u.files, "1 file", "{n} files"), size(u.bytes), size(u.sent))
    }
}

/// Validation status cell label.
pub fn check_cell(c: Option<&Check>) -> &'static str {
    match c {
        None => "—",
        Some(c) if c.error.is_some() => "Not checked",
        Some(c) if !c.problems.is_empty() => "✗ Damaged",
        Some(c) if c.full => "✓ Full",
        Some(_) => "✓ Fast",
    }
}

/// Validation status sentence using `home` to shorten affected file paths.
pub fn check_words(c: Option<&Check>, home: &str) -> String {
    let Some(c) = c else { return olo_kit::words::tr("Not checked yet: Validate reads it back and checks it’s whole.").into() };
    if let Some(e) = &c.error {
        return olo_kit::tr!("Couldn’t be checked {}: {}.", ago(c.time), olo_kit::words::of_said(e));
    }
    if !c.problems.is_empty() {
        let mut t = format!("Damaged (found {}): {}.", ago(c.time), c.problems.join("; "));
        if !c.files.is_empty() {
            let more = c.files_affected.saturating_sub(c.files.len() as u64);
            let named: Vec<String> = c.files.iter().map(|f| tilde(f, home)).collect();
            let named = named.join(", ");
            t.push_str(&format!(" {}", if more > 0 { olo_kit::tr!("Can’t come back as it was: {} and {} more.", named, more) } else { olo_kit::tr!("Can’t come back as it was: {}.", named) }));
        }
        t.push_str(&format!(" {}", olo_kit::words::tr("The next backup sends again what it can.")));
        return t;
    }
    if c.full {
        return olo_kit::tr!("Validated fully {}: all it needs ({}) read back, and whole.", ago(c.time), size(c.bytes_read));
    }
    let mut how = Vec::new();
    if c.by_checksum > 0 {
        how.push(olo_kit::words::count(c.by_checksum, "1 pack as sent, by its checksums", "{n} packs as sent, by their checksums"));
    }
    if c.sampled > 0 {
        how.push(olo_kit::tr!("{} read back", counted(c.sampled, "1 sample", "{n} samples")));
    }
    let how = if how.is_empty() { String::new() } else { format!(" ({})", how.join("; ")) };
    olo_kit::tr!("Validated {}: everything it needs is there{}. Validate Fully reads it all back.", ago(c.time), how)
}

/// Header `(title, detail, is_bad)` for either the local desktop (`host == None`)
/// or a remote Rex host (`host == Some(name)`).
pub fn headline(st: &State, s: &Settings, home: &str, host: Option<&str>) -> (String, String, bool) {
    let to = olo_kit::tr!("To {}", s.target.describe());
    if st.pid == 0 {
        return match host {
            None => {
                (olo_kit::words::tr("DiskBackup isn’t running").into(), olo_kit::words::tr("Its service starts with your session: log out and in again, or ask Olo Doctor to start it.").into(), true)
            }
            Some(name) => (olo_kit::words::tr("Backup service isn’t running").into(), olo_kit::tr!("Start the backup service on {} to resume scheduled backups.", name), true),
        };
    }
    let progress = st.progress.clone().unwrap_or_default();
    let goes_on = match &st.doing {
        Doing::BackingUp => Some(olo_kit::words::tr("The backup goes on by itself once it’s back, from where it got to.")),
        Doing::Validating => Some(olo_kit::words::tr("Validating goes on by itself once it’s back, from where it got to.")),
        Doing::Pruning | Doing::Deleting { .. } => Some(olo_kit::words::tr("Tidying goes on by itself once it’s back, from where it got to.")),
        Doing::Erasing => Some(olo_kit::words::tr("Erasing goes on by itself once it’s back, from where it got to.")),
        _ => None,
    };
    if let Some(goes_on) = goes_on.filter(|_| progress.offline) {
        return (olo_kit::words::tr("Waiting for the network").into(), goes_on.into(), false);
    }
    match &st.doing {
        Doing::BackingUp => {
            let title = match progress.stage {
                Stage::Counting => olo_kit::words::tr("Counting what to back up"),
                Stage::Reading if progress.resuming => olo_kit::words::tr("Resuming the backup"),
                Stage::Reading => return reading_headline(&progress, s, home),
                Stage::Saving => olo_kit::words::tr("Finishing the backup"),
                Stage::Checking => return (olo_kit::words::tr("Checking the backup").into(), olo_kit::tr!("Everything it needs looked for, in {}.", s.target.describe()), false),
                Stage::Stopping => return (olo_kit::words::tr("Stopping the backup").into(), olo_kit::words::tr("Finishing what’s being sent, then keeping what’s done.").into(), false),
            };
            if progress.stage == Stage::Reading && !progress.current.is_empty() {
                return (title.into(), olo_kit::tr!("Now: {}", tilde(&progress.current, home)), false);
            }
            return (title.into(), format!("{to}."), false);
        }
        Doing::Pruning => return (olo_kit::words::tr("Tidying old backups").into(), olo_kit::tr!("Freeing the space only backups past keeping took, in {}.", s.target.describe()), false),
        Doing::Deleting { what } => {
            let one = what == "the unfinished backup" || what == "a backup";
            let title = if what == "the unfinished backup" {
                olo_kit::words::tr("Deleting the unfinished backup")
            } else if one {
                olo_kit::words::tr("Deleting a backup")
            } else {
                olo_kit::words::tr("Deleting backups")
            };
            let freed = if one {
                olo_kit::tr!("Then the space only it took is freed, in {}.", s.target.describe())
            } else {
                olo_kit::tr!("Then the space only they took is freed, in {}.", s.target.describe())
            };
            return (title.into(), freed, false);
        }
        Doing::Restoring => return (olo_kit::words::tr("Restoring").into(), to, false),
        Doing::Erasing => return (olo_kit::words::tr("Erasing every backup").into(), olo_kit::tr!("{}. The next backup starts afresh.", to), false),
        Doing::Validating => return (olo_kit::words::tr("Validating backups").into(), olo_kit::tr!("Every byte read back and checked, from {}.", s.target.describe()), false),
        Doing::Waiting { why } => {
            let last = st.last_ok.map_or(olo_kit::words::tr("No backup has finished yet").to_owned(), |t| olo_kit::tr!("The last backup was {}", ago(t)));
            let (title, detail) = match why.as_str() {
                "turned off" => (olo_kit::words::tr("Paused").to_owned(), olo_kit::tr!("Nothing is backed up or sent until you resume. {}. {}.", last, to)),
                w if w.starts_with("on battery") => (olo_kit::words::tr("Waiting for power").to_owned(), olo_kit::tr!("It backs up once the computer is plugged in. {}. {}.", last, to)),
                w if w.starts_with("no wired network") => {
                    (olo_kit::words::tr("Waiting for Ethernet").to_owned(), olo_kit::tr!("It backs up once the computer is connected by a cable. {}. {}.", last, to))
                }
                w if w.starts_with("no network") => (olo_kit::words::tr("Waiting for the network").to_owned(), olo_kit::tr!("It goes on once there’s one. {}. {}.", last, to)),
                w => {
                    let mut w = olo_kit::words::of_said(w);
                    if let Some(c) = w.chars().next() {
                        w.replace_range(..c.len_utf8(), &c.to_uppercase().to_string());
                    }
                    (olo_kit::words::tr("Waiting").to_owned(), format!("{w}. {to}."))
                }
            };
            return (title, detail, false);
        }
        Doing::Idle => {}
    }
    let next = match st.next {
        Some(n) if s.automatic => olo_kit::tr!("Next {}.", until(n)),
        _ => olo_kit::words::tr("Next when you click Back Up Now.").into(),
    };
    match (&st.last, st.last_ok) {
        (Some(l), _) if l.error.is_none() => (olo_kit::tr!("Backed up {}", ago(l.time)), format!("{to}. {next}"), now() - l.time > 3 * 24 * 3600),
        (Some(l), ok) if l.stopped() => {
            let whole = ok.map_or(olo_kit::words::tr("No backup has finished yet").to_owned(), |t| olo_kit::tr!("The last whole one was {}", ago(t)));
            (olo_kit::words::tr("Backup stopped").into(), olo_kit::tr!("You stopped it {}. {}. {}", ago(l.time), whole, next), ok.is_some_and(|t| now() - t > 3 * 24 * 3600))
        }
        (Some(l), ok) => {
            let whole = ok.map_or(olo_kit::words::tr("No backup has finished yet").to_owned(), |t| olo_kit::tr!("The last whole one was {}", ago(t)));
            let when = ago(l.time);
            let when = when.get(..1).map_or(when.clone(), |c| format!("{}{}", c.to_uppercase(), &when[1..]));
            (olo_kit::words::tr("Backup didn’t finish").into(), olo_kit::tr!("{}: {}. {}. {}", when, olo_kit::words::of_said(l.error.as_deref().unwrap_or_default()), whole, next), true)
        }
        (None, _) => (
            olo_kit::words::tr("Not backed up yet").into(),
            format!("{to}. {}", if s.automatic { olo_kit::words::tr("The first backup starts in a moment.") } else { olo_kit::words::tr("Click Back Up Now to make the first.") }),
            false,
        ),
    }
}

pub fn reading_headline(p: &Progress, s: &Settings, home: &str) -> (String, String, bool) {
    let title = match s.paths.as_slice() {
        [p] if p == "~" => olo_kit::words::tr("Backing up your home folder").to_owned(),
        [p] => olo_kit::tr!("Backing up {}", p),
        ps => olo_kit::words::count(ps.len() as u64, "Backing up 1 folder", "Backing up {n} folders"),
    };
    if p.current.is_empty() {
        return (title, olo_kit::tr!("To {}.", s.target.describe()), false);
    }
    (title, olo_kit::tr!("Now: {}", tilde(&p.current, home)), false)
}

pub fn delete_confirm_message(ids_len: usize, unfinished: bool, sent: u64) -> String {
    let n = ids_len + usize::from(unfinished);
    match (ids_len, unfinished) {
        (0, true) => olo_kit::tr!("Delete the unfinished backup? What it sent ({}) is freed, and the next backup reads and sends again what it had done. It can’t be undone.", size(sent)),
        (1, false) => olo_kit::words::tr("Delete this backup? The space only it took is freed; files other backups hold too stay in those. It can’t be undone.").to_owned(),
        (_, false) => olo_kit::tr!("Delete these {} backups? The space only they took is freed; files other backups hold too stay in those. It can’t be undone.", n),
        (_, true) => olo_kit::tr!(
            "Delete these {} backups, the unfinished one too? The space only they took is freed (what the unfinished one sent, {}); files other backups hold too stay in those. It can’t be undone.",
            n,
            size(sent)
        ),
    }
}

pub fn validate_full_confirm_message(ids_len: usize, size_bytes: Option<u64>, target: &Target) -> String {
    let what = olo_kit::words::count(ids_len as u64, "this backup needs", "these {n} backups need");
    let most = size_bytes.map(|b| format!(" (up to {})", size(b))).unwrap_or_default();
    olo_kit::tr!(
        "Validate fully? Every byte {}{} is read back from {} and checked, as a restore would: it can take a while, at the download limit. The usual Validate compares checksums and reads only a sample back.",
        what,
        most,
        target.describe()
    )
}

pub fn erase_all_confirm_message(target: &Target, automatic: bool) -> String {
    let at = target.describe();
    let then = if automatic { "A fresh backup starts right after, copying everything again." } else { "The next backup (when you click Back Up Now) copies everything again." };
    olo_kit::tr!("Erase every backup in {}? Every version of every file kept there goes (another computer’s backups there too), and the space is freed. {} It can’t be undone.", at, then)
}

pub fn disconnect_confirm_message(account: &str, host: Option<&str>) -> String {
    match host {
        None => olo_kit::tr!(
            "Disconnect Google Drive ({})? DiskBackup stops backing up there, and forgets its sign-in on this computer. The backups in your Drive stay as they are: connect again to go on from them, or to restore from them.",
            account
        ),
        Some(name) => olo_kit::tr!(
            "Disconnect {} from Google Drive ({})? Backups stop and its sign-in is forgotten on {}. The backups in your Drive stay as they are: connect again to go on from them, or to restore from them.",
            name,
            account,
            name
        ),
    }
}

#[test]
fn local_dates_snapshot_age_changes_at_twelve_hours() {
    crate::test_language::in_language("ja", || {
        let at = 1_794_614_400 + 15 * 3600 + 21 * 60;
        olo_kit::clock::set_twenty_four_hour(false);
        assert_eq!(ago_at(at, at + 43_200), "昨日の午後3:21");
        olo_kit::clock::set_twenty_four_hour(true);
        assert_eq!(ago_at(at, at + 43_200), "昨日の15:21");
    });
}
