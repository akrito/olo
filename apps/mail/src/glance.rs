//! Mail's Deskbar widget (`olo_protocol::glance`; Ben, 2026-11-17: "both
//! the calendar and email should also integrate with deskbar and provide
//! widgets"). `olo-mail --glance`, started by Deskbar, no window:
//!
//! - **Unread Mail**: how many conversations are unread in the inboxes
//!   (every account's together, or one account's: its `account` option,
//!   which Preferences ▸ Deskbar lists), and the newest of them, each its
//!   time and who wrote what; its tip, a card of them all. A click opens
//!   Mail on the newest (IMAP includes the account revision in `--show`).
//!
//! Read from what's kept on this computer (nothing asked of a server: the
//! app and its service keep it in step): an entry now, and one wherever
//! a snooze ends within the day ahead (a conversation coming back to the
//! inbox), so it goes on with nothing run; made again as what's kept or
//! the accounts change, and every few hours.

use std::time::Duration;

use olo_mail::{
    book::{Book, Gathered, Place},
    store::{Snooze, Store},
};
use olo_protocol::glance::{Body, Entry, Glance, Line, Request, Timeline};

use crate::words;

/// How far ahead a timeline goes (seconds), and how often they're made
/// again with nothing changed.
const AHEAD: i64 = 24 * 3600;
const AGAIN: Duration = Duration::from_secs(6 * 3600);

/// Serve Deskbar's Mail widgets until it asks for none.
pub fn serve() -> std::process::ExitCode {
    let demo = crate::demo();
    // (The demo's: what its window keeps, followed as the person's is,
    // so the widget says what's done there; the demo's own mail until a
    // window has kept any. It read only that, and still said "5 unread"
    // after the message its click opened was read.)
    let store = if demo { Store::at(crate::demo_root()) } else { Store::open() };
    let followed = store.clone();
    let follow = move || {
        let mut paths = followed.watched(&crate::accounts());
        if !demo {
            paths.extend(olo_mail::watched());
        }
        paths
    };
    olo_kit::glance::serve_following("mail", follow, move |asked| {
        let now = crate::now();
        let (kept, snoozed) = mail_of(demo, store.load(&crate::accounts()), || store.snoozed(), now);
        let book = Book::new(kept, &snoozed, now);
        let h24 = olo_kit::when::twenty_four_hour();
        (asked.iter().map(|r| (r.widget, timeline(r, &book, &snoozed, now, h24))).collect(), Some(AGAIN))
    })
}

/// The mail the widget tells of: what's kept (`kept`, its snoozes);
/// in the demo, the demo's own until a window has kept any. The empty
/// demo has no account: nothing (it took that for "not kept yet" and
/// told of the demo's mail beside a window saying there's no account).
fn mail_of(demo: bool, kept: Vec<olo_mail::store::Kept>, snoozed: impl FnOnce() -> Vec<Snooze>, now: i64) -> (Vec<olo_mail::store::Kept>, Vec<Snooze>) {
    if demo && !kept.is_empty() && kept.iter().all(|k| k.folders.is_empty()) { (olo_mail::demo::kept(now), olo_mail::demo::snoozed(now)) } else { (kept, snoozed()) }
}

/// The widget asked for, from `now` on.
pub fn timeline(r: &Request, book: &Book, snoozed: &[Snooze], now: i64, h24: bool) -> Timeline {
    let kind = olo_protocol::glance::kind("mail", &r.kind);
    let count: usize = kind.map_or("5", |k| k.value(&r.options, "count")).parse().unwrap_or(5).clamp(1, 10);
    let account = r.options.get("account").filter(|a| !a.is_empty() && a.as_str() != "all").cloned();
    // Wherever what it says changes: now, at midnight (a row's "9:41 AM"
    // is "Wed" after it: kept till the next asking, six hours on, it said
    // yesterday's time as today's), and each snooze ending.
    let mut times: Vec<i64> = vec![now];
    times.extend(crate::words::next_midnight(now).filter(|t| *t <= now + AHEAD));
    times.extend(snoozed.iter().map(|s| s.until).filter(|t| *t > now && *t <= now + AHEAD));
    times.sort_unstable();
    times.dedup();
    let entries = times
        .into_iter()
        .map(|t| {
            let mut at = book.clone();
            at.now = t;
            at.snooze(snoozed);
            // (From the second it's so: rounded down to the minute, a
            // snooze ending at 12:34:50 was shown over at 12:34:00, and
            // two in a minute shared one entry: Astra's review.)
            Entry { from: t, glance: unread(&at, account.as_deref(), count, t, h24) }
        })
        .collect();
    Timeline { entries, made: now }
}

/// What's unread at `now`: how many, and the newest `count`.
fn unread(book: &Book, account: Option<&str>, count: usize, now: i64, h24: bool) -> Glance {
    // (One account's: by its id, or its address where only one has it;
    // its inbox by its role, whatever the server calls it.)
    let place = match account {
        Some(a) => match book.account(a) {
            Some(i) => Place::Folder {
                account: book.accounts[i].account.id(),
                folder: book.accounts[i].role(olo_mail::Role::Inbox).map_or_else(|| "INBOX".to_owned(), |f| book.accounts[i].folders[f].name.clone()),
            },
            None => Place::Folder { account: a.to_owned(), folder: "INBOX".into() },
        },
        None => Place::All { of: Gathered::Inboxes },
    };
    let threads: Vec<usize> = book.list(&place).into_iter().filter(|&i| book.threads[i].unread > 0).collect();
    if threads.is_empty() {
        return Glance { icon: Some("mail".into()), plain: true, title: olo_kit::words::tr("No unread mail").into(), tip: olo_kit::words::tr("Mail: nothing unread.").into(), ..Glance::default() };
    }
    let (lines, said): (Vec<Line>, Vec<String>) = threads
        .iter()
        .take(count)
        .map(|&i| {
            let t = &book.threads[i];
            let newest = t.letters.iter().rev().map(|&l| &book.letters[l]).find(|l| l.unread()).unwrap_or(book.newest(t));
            let who = newest.s.from.shown();
            let label = words::short(newest.s.date, now, h24);
            // (Who wrote it, on the widget's row: "Charles Babbage: De…"
            // was all a row had room for: Opus's look. Its subject in the
            // tip, which Deskbar's card reads it from, "who: subject",
            // and says after who. Its mark Calendar's blue, as its own
            // are.)
            let said = if t.subject.is_empty() { who.to_owned() } else { format!("{who}: {}", t.subject.replace("; ", ", ")) };
            (Line { label: label.clone(), text: who.to_owned(), hue: Some(olo_theme::Hue::Blue), dim: false, ring: false }, format!("{label} {said}"))
        })
        .unzip();
    let title = olo_kit::words::count(threads.len() as u64, "1 unread", "{n} unread");
    // (The account by its address, as it's shown everywhere: its raw id,
    // "fastmail:ada@…", was the card's caption: Neon's review.)
    let named: Vec<olo_mail::Account> = book.accounts.iter().map(|m| m.account.clone()).collect();
    let detail = account.and_then(|a| book.account(a)).map(|i| crate::account_named(&named, &book.accounts[i].account)).unwrap_or_default();
    let first = &book.threads[threads[0]];
    let source = &book.accounts[first.account];
    let open = first.letters.iter().rev().map(|&l| &book.letters[l]).find(|l| l.unread()).map_or_else(|| first.key.clone(), |l| l.key.clone());
    // (How many in bold, "unread" after it, as Calendar's "Thu 19" leads
    // its line: Opus's look.)
    Glance {
        icon: Some("mail".into()),
        value: threads.len().to_string(),
        title: olo_kit::words::tr("unread").into(),
        detail,
        note: None,
        body: Some(Body::Lines { lines }),
        tip: olo_kit::tr!("Mail: {}: {}.", title, said.join("; ")),
        plain: true,
        open: crate::service::target(&source.account.id(), source.reach.as_deref(), &open).map(|target| vec!["--show".into(), target]).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The demo's unread, together and an account's; a snooze's end
    /// brings its conversation back (read: not counted); the newest is
    /// what a click opens.
    #[test]
    fn whats_unread() {
        // (Wednesday, November 18, 2026, 10:30 UTC.)
        let now = 1_794_997_800;
        let snoozed = olo_mail::demo::snoozed(now);
        let book = Book::new(olo_mail::demo::kept(now), &snoozed, now);
        let asked = |options: &[(&str, &str)]| Request { widget: 1, kind: "unread".into(), options: options.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), size: Default::default() };
        let t = timeline(&asked(&[]), &book, &snoozed, now, false);
        let mut changes = vec![now, crate::words::next_midnight(now).unwrap(), snoozed[0].until];
        changes.sort_unstable();
        changes.dedup();
        assert_eq!(t.entries.iter().map(|e| e.from).collect::<Vec<_>>(), changes, "now, at midnight, and when the invoice comes back");
        // (Each snooze's end to the second, two in one minute two entries:
        // rounded to the minute, one ending at :50 was shown over at :00,
        // and two in a minute shared one: Astra's and Neon's reviews.)
        let (a, b) = (Snooze { until: now + 110, ..snoozed[0].clone() }, Snooze { until: now + 115, ..snoozed[0].clone() });
        let froms: Vec<i64> = timeline(&asked(&[]), &book, &[a, b], now, false).entries.iter().map(|e| e.from).collect();
        assert!(froms.contains(&(now + 110)) && froms.contains(&(now + 115)), "{froms:?}");
        let g = &t.entries[0].glance;
        // (How many in bold, "unread" after it; each row who wrote it, its
        // subject in the tip, "who: subject", as Deskbar's card reads it.)
        assert_eq!((g.value.as_str(), g.title.as_str()), ("5", "unread"));
        let Some(Body::Lines { lines }) = &g.body else { panic!("no lines") };
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0].text, "Charles Babbage");
        assert!(g.tip.contains(&format!("{} Charles Babbage: Design review on Thursday", lines[0].label)), "{}", g.tip);
        assert_eq!(g.open, ["--show".to_owned(), olo_mail::store::key_of(olo_mail::demo::GMAIL_ID, "review-3@engine.example", "", 0, 0)]);
        let three = timeline(&asked(&[("count", "3")]), &book, &snoozed, now, false);
        let Some(Body::Lines { lines }) = &three.entries[0].glance.body else { panic!("no lines") };
        assert_eq!(lines.len(), 3);
        // One account's: by its id (or its address, where only one has it).
        for account in [olo_mail::demo::FASTMAIL_ID, olo_mail::demo::FASTMAIL] {
            let fastmail = timeline(&asked(&[("account", account)]), &book, &snoozed, now, false);
            assert_eq!(fastmail.entries[0].glance.value, "2");
            assert!(!fastmail.entries[0].glance.detail.contains(':'), "its address, never its raw id: {}", fastmail.entries[0].glance.detail);
        }
        // Nothing unread: said so.
        let none = Book::new(Vec::new(), &[], now);
        assert_eq!(timeline(&asked(&[]), &none, &[], now, false).entries[0].glance.title, "No unread mail");
        // The widget's mail: the empty demo's (no account) is none, not the
        // demo's; a demo window's not made yet, the demo's own; the
        // person's, what's kept.
        let (kept, _) = mail_of(true, Vec::new(), Vec::new, now);
        assert!(kept.is_empty(), "the empty demo tells of nothing");
        let empty = olo_mail::demo::accounts().into_iter().map(|account| olo_mail::store::Kept { account, folders: Vec::new(), reach: None }).collect::<Vec<_>>();
        let (kept, snoozes) = mail_of(true, empty.clone(), Vec::new, now);
        assert!(kept.iter().all(|k| !k.folders.is_empty()) && snoozes.len() == 1);
        assert_eq!(mail_of(false, empty.clone(), Vec::new, now).0, empty);
    }
}
