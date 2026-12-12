use std::{
    path::Path,
    sync::{atomic::AtomicBool, mpsc},
    time::Duration,
};

use olo_mail::{
    Account, Flags, Folder, Provider, Role, Session, Store, Summary, auth_of,
    imap::numbers_of,
    mime::{self, Person},
    standin,
    store::key_of,
    sync::{self, Job, Worker},
};

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

fn session(account: &Account) -> Session {
    Session::open(account, auth_of(account).unwrap()).unwrap()
}

fn oversized_headers() -> String {
    let mut head = String::new();
    for i in 0..20 {
        head.push_str(&format!(
            "Received: from relay-{i:02}.mail.example (relay-{i:02}.mail.example [192.0.2.{}])\r\n\tby mx.fastmail.example with ESMTPS id msg-{i:02}-{}\r\n\tfor <zoe@example.org>; Sat, 12 Dec 2026 03:55:{:02} +0000\r\n",
            (i % 200) + 1,
            "a".repeat(80),
            i % 60,
        ));
        head.push_str(&format!("ARC-Seal: i={}; a=rsa-sha256; t=1797047743; cv=none; d=fastmail.example; s=arc1;\r\n\tb={}\r\n", i + 1, "b".repeat(120)));
        head.push_str(&format!(
            "ARC-Message-Signature: i={}; a=rsa-sha256; c=relaxed/relaxed; d=fastmail.example; s=arc1;\r\n\th=date:from:to:subject:message-id; bh={}; b={}\r\n",
            i + 1,
            "c".repeat(44),
            "d".repeat(120),
        ));
        head.push_str(&format!(
            "DKIM-Signature: v=1; a=rsa-sha256; c=relaxed/relaxed; d=books.example.org; s=k1;\r\n\th=from:reply-to:subject:date:to:cc:message-id; bh={}; b={}\r\n",
            "e".repeat(44),
            "f".repeat(120),
        ));
    }
    assert!(head.len() > 16 * 1024, "header block must exceed 16 KiB: {}", head.len());
    head
}

fn bookstore_message() -> String {
    let mut raw = oversized_headers();
    raw.push_str(concat!(
        "Subject: =?utf-8?Q?December=20Newsletter?=\r\n",
        "From: \"Northside Books\" <news@books.example.org>\r\n",
        "Reply-To: =?utf-8?Q?Northside=20Books?= <news@books.example.org>\r\n",
        "To: <zoe@example.org>\r\n",
        "Cc: \"Reader\" <kim@example.org>\r\n",
        "Date: Sat, 12 Dec 2026 03:55:43 +0000\r\n",
        "Message-ID: <bookstore-dec@example.com>\r\n",
        "In-Reply-To: <bookstore-nov@example.com>\r\n",
        "References: <bookstore-oct@example.com> <bookstore-nov@example.com>\r\n",
        "MIME-Version: 1.0\r\n",
        "Content-Type: multipart/mixed; boundary=\"b1\"\r\n",
        "\r\n",
        "--b1\r\n",
        "Content-Type: text/plain; charset=\"utf-8\"\r\n",
        "\r\n",
        "Winter catalog is out.\r\n",
        "--b1\r\n",
        "Content-Type: application/pdf; name=\"catalog.pdf\"\r\n",
        "Content-Disposition: attachment; filename=\"catalog.pdf\"\r\n",
        "Content-Transfer-Encoding: base64\r\n",
        "\r\n",
        "JVBERi0xLjQK\r\n",
        "--b1--\r\n",
    ));
    raw
}

fn no_subject_message() -> String {
    let mut raw = oversized_headers();
    raw.push_str(concat!(
        "From: <nosubj@example.com>\r\n",
        "To: <zoe@example.org>\r\n",
        "Date: Sat, 12 Dec 2026 03:56:00 +0000\r\n",
        "Message-ID: <nosubj@example.com>\r\n",
        "Content-Type: text/plain; charset=\"utf-8\"\r\n",
        "\r\n",
        "Body without subject.\r\n",
    ));
    raw
}

fn small_message() -> &'static str {
    concat!(
        "Subject: Small note\r\n",
        "From: <small@example.com>\r\n",
        "To: <zoe@example.org>\r\n",
        "Date: Sat, 12 Dec 2026 03:57:00 +0000\r\n",
        "Message-ID: <small@example.com>\r\n",
        "\r\n",
        "Tiny.\r\n",
    )
}

fn truncated_summary(uid: u32, size: u32, flags: Flags) -> Summary {
    Summary { uid, id: String::new(), from: Person::default(), subject: String::new(), snippet: String::new(), flags, size, ..Summary::default() }
}

fn synced_oversized_headers(imap: &standin::Server, root: &Path) {
    let address = "sync@example.com";
    imap.account(address, false);
    let raw = bookstore_message();
    let uid = imap.put_of(address, "INBOX", standin::ago(3600), &raw, &[]);
    assert_eq!(uid, 1);

    let account = Account { provider: Provider::Fastmail, address: address.into() };
    let fid = account.id();
    let store = Store::at(root.join("sync"));
    let never = AtomicBool::new(false);

    let said_before = imap.said().len();
    let mut s = session(&account);
    sync::sync_in(&mut s, &account, &store, None, &never, &mut |_| {}).unwrap();
    s.close();

    let summaries = store.summaries(&fid, "INBOX");
    assert_eq!(summaries.len(), 1);
    let summary = &summaries[0];
    assert_eq!(summary.subject, "December Newsletter");
    assert_eq!(summary.from, Person::new("Northside Books", "news@books.example.org"));
    assert_eq!(summary.reply_to, [Person::new("Northside Books", "news@books.example.org")]);
    assert_eq!(summary.to, [Person::new("", "zoe@example.org")]);
    assert_eq!(summary.cc, [Person::new("Reader", "kim@example.org")]);
    assert_eq!(summary.date, mime::read(raw.as_bytes()).date.unwrap());
    assert_eq!(summary.id, "bookstore-dec@example.com");
    assert_eq!(summary.in_reply_to, "bookstore-nov@example.com");
    assert_eq!(summary.references, ["bookstore-oct@example.com", "bookstore-nov@example.com"]);
    assert!(summary.snippet.contains("Winter catalog is out."), "snippet was {:?}", summary.snippet);
    assert!(summary.attachments >= 1, "expected attachment count >= 1, got {}", summary.attachments);

    let fetches: Vec<String> = imap.said()[said_before..].iter().filter(|c| c.contains("FETCH")).cloned().collect();
    assert!(fetches.iter().any(|c| c.contains("BODY.PEEK[HEADER.FIELDS (") && c.contains("BODY.PEEK[TEXT]<0.")), "expected split HEADER.FIELDS and TEXT fetch, saw: {fetches:?}");
    assert!(fetches.iter().all(|c| !c.contains("BODY.PEEK[]<0.")), "unexpected raw prefix fetch: {fetches:?}");
}

fn sync_heals_legacy_truncated_summaries(imap: &standin::Server, root: &Path) {
    let address = "heal@example.com";
    imap.account(address, false);
    let bookstore = bookstore_message();
    let nosubj = no_subject_message();
    let small = small_message();
    assert!(small.len() < 1024);

    let uid1 = imap.put_of(address, "INBOX", standin::ago(60), &bookstore, &["\\Flagged"]);
    let uid2 = imap.put_of(address, "INBOX", standin::ago(60), &nosubj, &["\\Seen"]);
    let uid3 = imap.put_of(address, "INBOX", standin::ago(60), small, &["\\Seen"]);
    assert_eq!((uid1, uid2, uid3), (1, 2, 3));

    let account = Account { provider: Provider::Fastmail, address: address.into() };
    let fid = account.id();
    let store = Store::at(root.join("heal"));
    store.save_folders(&fid, &[Folder { name: "INBOX".into(), role: Role::Inbox, delimiter: Some('/'), validity: 1, uid_next: 4, exists: 3 }]).unwrap();
    let complete_small = Summary {
        uid: 3,
        id: "small@example.com".into(),
        from: Person::new("", "small@example.com"),
        to: vec![Person::new("", "zoe@example.org")],
        subject: "Small note".into(),
        snippet: "Tiny.".into(),
        flags: Flags { seen: true, ..Flags::default() },
        size: small.len() as u32,
        ..Summary::default()
    };
    store.save_summaries(&fid, "INBOX", &[truncated_summary(1, 69_616, Flags::default()), truncated_summary(2, 20_000, Flags { seen: true, ..Flags::default() }), complete_small]).unwrap();

    let never = AtomicBool::new(false);
    let mut s = session(&account);
    let said_first = imap.said().len();
    let synced = sync::sync_in(&mut s, &account, &store, None, &never, &mut |_| {}).unwrap();
    assert!(synced.changed, "healing legacy summaries must report changed");
    assert!(synced.new.is_empty(), "healing legacy summaries must not report new mail: {:?}", synced.new);

    let summaries = store.summaries(&fid, "INBOX");
    assert_eq!(summaries.len(), 3);
    let u1 = summaries.iter().find(|m| m.uid == 1).unwrap();
    assert_eq!(u1.subject, "December Newsletter");
    assert_eq!(u1.from.address, "news@books.example.org");
    assert_eq!(u1.id, "bookstore-dec@example.com");
    assert!(u1.snippet.contains("Winter catalog is out."), "UID 1 snippet was {:?}", u1.snippet);
    assert_eq!(u1.flags, Flags { flagged: true, ..Flags::default() });

    let u2 = summaries.iter().find(|m| m.uid == 2).unwrap();
    assert_eq!(u2.subject, "");
    assert_eq!(u2.from.address, "nosubj@example.com");
    assert_eq!(u2.id, "nosubj@example.com");
    assert!(u2.snippet.contains("Body without subject."), "UID 2 snippet was {:?}", u2.snippet);

    let u3 = summaries.iter().find(|m| m.uid == 3).unwrap();
    assert_eq!(u3.subject, "Small note");
    assert_eq!(u3.from.address, "small@example.com");

    let first_cmds = &imap.said()[said_first..];
    let header_fetches: Vec<&String> = first_cmds.iter().filter(|c| c.contains("HEADER.FIELDS")).collect();
    assert!(!header_fetches.is_empty(), "expected HEADER.FIELDS heal fetch, saw: {first_cmds:?}");
    for cmd in &header_fetches {
        let set = cmd.strip_prefix("UID FETCH ").and_then(|r| r.split_whitespace().next()).unwrap_or_else(|| panic!("expected UID FETCH set in {cmd}"));
        let uids = numbers_of(set, 100).unwrap_or_else(|| panic!("expected numeric UID set in {cmd}"));
        assert!(!uids.contains(&3), "complete small summary UID 3 must not be re-fetched: {cmd}");
    }

    let said_second = imap.said().len();
    let second = sync::sync_in(&mut s, &account, &store, None, &never, &mut |_| {}).unwrap();
    s.close();
    assert!(!second.changed && second.new.is_empty(), "second sync should be a no-op: {second:?}");
    let second_cmds = &imap.said()[said_second..];
    assert!(second_cmds.iter().all(|c| !c.contains("HEADER.FIELDS") && !c.contains("BODY.PEEK")), "second sync must not re-fetch already healed summaries: {second_cmds:?}");
}

fn whole_read_heals_summary_and_body_key(imap: &standin::Server, root: &Path) {
    let address = "whole@example.com";
    imap.account(address, false);
    let raw = bookstore_message();
    let uid = imap.put_of(address, "INBOX", standin::ago(3600), &raw, &[]);
    assert_eq!(uid, 1);

    let account = Account { provider: Provider::Fastmail, address: address.into() };
    let fid = account.id();
    let store = Store::at(root.join("whole"));
    store.save_folders(&fid, &[Folder { name: "INBOX".into(), role: Role::Inbox, delimiter: Some('/'), validity: 1, uid_next: 2, exists: 1 }]).unwrap();
    store.save_summaries(&fid, "INBOX", &[truncated_summary(1, 69_616, Flags::default())]).unwrap();

    let old_key = key_of(&fid, "", "INBOX", 1, 1);
    let mut s = session(&account);
    let got = sync::whole_in(&mut s, &account, &store, "INBOX", 1, 1, &old_key, false).unwrap();
    s.close();
    assert_eq!(got, raw.as_bytes());

    let summaries = store.summaries(&fid, "INBOX");
    assert_eq!(summaries.len(), 1);
    let repaired = &summaries[0];
    assert_eq!(repaired.subject, "December Newsletter");
    assert_eq!(repaired.from.address, "news@books.example.org");
    assert_eq!(repaired.id, "bookstore-dec@example.com");
    assert!(repaired.snippet.contains("Winter catalog is out."), "repaired snippet was {:?}", repaired.snippet);

    let canonical_key = key_of(&fid, "bookstore-dec@example.com", "INBOX", 1, 1);
    assert_eq!(store.body(&fid, &canonical_key).as_deref(), Some(raw.as_bytes()), "body must be stored under the repaired Message-ID key");
}

fn offline_worker_whole_heals_summary(imap: &standin::Server, root: &Path) {
    let address = "offline@example.com";
    imap.account(address, false);
    let raw = bookstore_message();

    let account = Account { provider: Provider::Fastmail, address: address.into() };
    let fid = account.id();
    let store = Store::at(root.join("offline"));
    store.save_folders(&fid, &[Folder { name: "INBOX".into(), role: Role::Inbox, delimiter: Some('/'), validity: 1, uid_next: 2, exists: 1 }]).unwrap();
    store.save_summaries(&fid, "INBOX", &[truncated_summary(1, 69_616, Flags::default())]).unwrap();

    let old_key = key_of(&fid, "", "INBOX", 1, 1);
    store.save_body(&fid, &old_key, raw.as_bytes()).unwrap();

    let logins_before = imap.logins().len();
    let worker = Worker::start(account.clone(), store.clone());
    let (tx, rx) = mpsc::channel();
    worker.ask(Job::Whole { folder: "INBOX".into(), validity: 1, uid: 1, key: old_key, fresh: false, reply: Box::new(move |r| drop(tx.send(r))) });
    const HANG_GUARD: Duration = Duration::from_secs(75);
    let got = rx.recv_timeout(HANG_GUARD).unwrap().unwrap();
    drop(worker);

    assert_eq!(got, raw.as_bytes());
    assert_eq!(imap.logins().len(), logins_before, "offline kept body must not sign in to IMAP");

    let summaries = store.summaries(&fid, "INBOX");
    assert_eq!(summaries.len(), 1);
    let repaired = &summaries[0];
    assert_eq!(repaired.subject, "December Newsletter");
    assert_eq!(repaired.from.address, "news@books.example.org");
    assert_eq!(repaired.id, "bookstore-dec@example.com");
    assert!(repaired.snippet.contains("Winter catalog is out."), "repaired snippet was {:?}", repaired.snippet);
}

#[test]
fn summary_headers_and_self_heal() {
    let folder = test_dir::new("mail-summary-");
    let dir = folder.path();

    let imap = standin::Server::start(Vec::new());
    let smtp = standin::Smtp::start_with(Some(imap.clone()));
    olo_mail::use_standins(imap.address(), smtp.address());

    synced_oversized_headers(&imap, dir);
    sync_heals_legacy_truncated_summaries(&imap, dir);
    whole_read_heals_summary_and_body_key(&imap, dir);
    offline_worker_whole_heals_summary(&imap, dir);
}

fn inbox(raw: &str) -> (Session, Account, Store, tempfile::TempDir) {
    let dir = test_dir::new("mail-inbox-");
    let account = Account { provider: Provider::Gmail, address: "kim@example.org".into() };
    let imap = standin::Server::start(Vec::new());
    imap.account(&account.address, true);
    imap.put_of(&account.address, "INBOX", standin::ago(60), raw, &[]);
    let s = Session::open_at(&olo_mail::Server::Plain(imap.address()), &account, olo_mail::Auth::Password(standin::PASSWORD.into())).unwrap();
    let store = Store::at(dir.path());
    store.save_folders(&account.id(), &[Folder { name: "INBOX".into(), role: Role::Inbox, validity: 1, uid_next: 2, exists: 1, ..Folder::default() }]).unwrap();
    (s, account, store, dir)
}

#[test]
fn search_repairs_the_subject_without_undoing_a_star() {
    let (mut s, account, store, _dir) = inbox(&bookstore_message());
    let flags = Flags { seen: true, flagged: true, ..Flags::default() };
    store.save_summaries(&account.id(), "INBOX", &[truncated_summary(1, 30_000, flags)]).unwrap();
    let found = sync::search_in(&mut s, &account, &store, "ALL", 1, &[]).unwrap();
    let kept = &store.summaries(&account.id(), "INBOX")[0];
    assert_eq!(kept.subject, "December Newsletter");
    assert_eq!(kept.flags, flags);
    assert_eq!(&found[0].2, kept);
}

#[test]
fn a_long_field_does_not_cost_the_folder_its_other_messages() {
    let raw = format!(
        "From: Sam <sam@example.org>\r\nSubject: Forwarded\r\nTo: jo@example.org,\r\n{}Message-ID: <late@example.org>\r\n\r\nBody.",
        "\tzoe@example.org,\r\n".repeat(15_000)
    );
    for ignores_count in [false, true] {
        let dir = test_dir::new("mail-budget-");
        let store = Store::at(dir.path());
        let account = Account { provider: Provider::Gmail, address: "jo@example.org".into() };
        let id = account.id();
        let imap = standin::Server::start(Vec::new());
        imap.account(&account.address, true);
        if ignores_count {
            imap.without_partial_fetch();
        }
        for message in ["Subject: First\r\n\r\nOne", &raw, "Subject: Last\r\n\r\nThree"] {
            imap.put_of(&account.address, "INBOX", standin::ago(60), message, &[]);
        }
        let mut s = Session::open_at(&olo_mail::Server::Plain(imap.address()), &account, olo_mail::Auth::Password(standin::PASSWORD.into())).unwrap();
        let sync = |s: &mut Session| sync::sync_in(s, &account, &store, None, &AtomicBool::new(false), &mut |_| {}).unwrap();
        sync(&mut s);
        let rows = store.summaries(&id, "INBOX");
        assert_eq!(rows.iter().map(|r| r.subject.as_str()).collect::<Vec<_>>(), ["First", "Forwarded", "Last"]);
        let row = &rows[1];
        assert_eq!(row.from.address, "sam@example.org");
        assert!(row.to.is_empty(), "the list must not show half a To field");
        assert!(row.id.is_empty() && row.snippet.is_empty());
        assert!(row.gm_id.is_some() && row.thread.is_some());
        let said = imap.said().len();
        assert!(!sync(&mut s).changed);
        assert!(!imap.said()[said..].iter().any(|line| line.contains("BODY.PEEK")));
        let key = key_of(&id, "", "INBOX", 1, 2);
        sync::whole_in(&mut s, &account, &store, "INBOX", 1, 2, &key, false).unwrap();
        let repaired = &store.summaries(&id, "INBOX")[1];
        assert_eq!(repaired.id, "late@example.org");
        assert_eq!(repaired.snippet, "Body.");
    }
}

#[test]
fn a_full_preview_does_not_imply_an_attachment() {
    use olo_mail::imap::{Fetched, SUMMARY_BYTES};
    let head = "Content-Type: multipart/mixed; boundary=x\r\n\r\n";
    let text = "--x\r\nContent-Type: text/plain\r\n\r\n";
    let end = "\r\n--x--\r\n";
    let body = format!("{text}{}{end}", "a".repeat(SUMMARY_BYTES - text.len() - end.len()));
    let raw = format!("{head}{body}");
    let (mut s, _, _store, _dir) = inbox(&raw);
    s.open_box("INBOX", true).unwrap();
    assert_eq!(sync::summary_of(&s.summaries("1").unwrap()[0]).attachments, 0);
    let whole = Fetched { body: Some(raw.as_bytes().to_vec()), size: Some(raw.len() as u32), ..Fetched::default() };
    assert_eq!(sync::summary_of(&whole).attachments, 0);
    let later = format!("{head}{text}{}\r\n--x\r\nContent-Type: application/pdf\r\n\r\nmore{end}", "a".repeat(SUMMARY_BYTES));
    let (mut s, _, _store, _dir) = inbox(&later);
    s.open_box("INBOX", true).unwrap();
    assert_eq!(sync::summary_of(&s.newest(1, 1).unwrap()[0]).attachments, 1);
}

#[test]
fn an_old_prefix_without_a_reported_size_is_repaired_only_once() {
    use olo_mail::imap::SUMMARY_BYTES;
    let (mut s, account, store, _dir) = inbox(&no_subject_message());
    let id = account.id();
    let old: Summary = serde_json::from_value(serde_json::json!({
        "uid":1, "subject":"partial", "size":SUMMARY_BYTES
    })).unwrap();
    store.save_summaries(&id, "INBOX", &[old]).unwrap();
    for first in [true, false] {
        let result = sync::sync_in(&mut s, &account, &store, None, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert!(result.new.is_empty());
        assert_eq!(result.changed, first);
        let kept = &store.summaries(&id, "INBOX")[0];
        assert_eq!(kept.id, "nosubj@example.com");
        assert!(kept.subject.is_empty() && !kept.needs_heal());
    }
}

#[test]
fn offline_after_search_or_sync_finds_both_bodies_with_a_shared_id() {
    use olo_mail::book::Book;
    let raw = bookstore_message();
    for search in [true, false] {
        let (mut s, account, store, _dir) = inbox(&raw);
        let id = account.id();
        let mut folders = store.folders(&id);
        folders.push(Folder { name: "Copies".into(), validity: 2, ..Folder::default() });
        store.save_folders(&id, &folders).unwrap();
        let other = Summary { uid: 3, id: "bookstore-dec@example.com".into(), gm_id: Some(123), ..Summary::default() };
        let plain = key_of(&id, &other.id, "Copies", 2, 3);
        store.save_summaries(&id, "Copies", &[other]).unwrap();
        store.save_body(&id, &plain, b"Other copy").unwrap();
        let mut stale = truncated_summary(1, raw.len() as u32, Flags::default());
        if search {
            stale.id = "bookstore-dec@exam".into();
        }
        let old = key_of(&id, &stale.id, "INBOX", 1, 1);
        store.save_body(&id, &old, raw.as_bytes()).unwrap();
        store.save_summaries(&id, "INBOX", &[stale]).unwrap();
        if search {
            sync::search_in(&mut s, &account, &store, "ALL", 1, &["INBOX".into()]).unwrap();
        } else {
            let got = sync::sync_in(&mut s, &account, &store, Some(&[Role::Inbox]), &AtomicBool::new(false), &mut |_| {}).unwrap();
            assert!(got.new.is_empty());
        }
        s.close();
        let book = Book::new(store.load(&[account]), &[], 0);
        assert_eq!(book.letters.len(), 2);
        for letter in book.letters {
            assert_eq!(letter.s.id, "bookstore-dec@example.com");
            let bytes = store.body(&id, &letter.key).expect("body still available offline under its new key");
            if letter.s.gm_id == Some(123) {
                assert_eq!(bytes, b"Other copy");
            } else {
                assert_eq!(bytes, raw.as_bytes());
            }
        }
    }
}

#[test]
fn a_whole_read_started_before_sync_finishes_under_the_repaired_key() {
    let raw = bookstore_message();
    let (mut s, account, store, _dir) = inbox(&raw);
    let id = account.id();
    let stale = truncated_summary(1, raw.len() as u32, Flags::default());
    store.save_summaries(&id, "INBOX", &[stale]).unwrap();
    let old = key_of(&id, "", "INBOX", 1, 1);
    sync::sync_in(&mut s, &account, &store, None, &AtomicBool::new(false), &mut |_| {}).unwrap();
    sync::whole_in(&mut s, &account, &store, "INBOX", 1, 1, &old, false).unwrap();
    let new = key_of(&id, "bookstore-dec@example.com", "INBOX", 1, 1);
    assert_eq!(store.body(&id, &new).as_deref(), Some(raw.as_bytes()));
}
