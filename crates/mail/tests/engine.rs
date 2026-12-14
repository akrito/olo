//! Mail's engine end to end, on the stand-ins with the demo's two
//! accounts (no network, no account of anyone's): both synced and read as
//! the app reads them; a message come since, kept once and told of once;
//! read, starred and unstarred (and so in every Gmail label), archived
//! and taken back, to the trash and back by its id, Gmail's trash taking
//! a message from its labels; a change refused where its mailbox was
//! renumbered; mail that came while a move put a newer UID in what's
//! kept, still seen; read whole (and kept, so the server isn't asked
//! twice, nor signed in to); sent (and in Gmail's Sent Mail as Gmail
//! keeps it, appended to Fastmail's); a draft appended and replaced; the
//! server searched, in one mailbox too; a conversation snoozed; and an
//! account watched, told at once of what comes (IDLE). One test: the
//! stand-ins are the process's (`use_standins`).

use std::{
    sync::{Arc, Mutex, atomic::AtomicBool, mpsc},
    time::{Duration, Instant},
};

use olo_mail::{
    Account, Session, auth_of,
    book::{Book, Gathered, Place},
    compose::{self, Outgoing},
    demo,
    mime::Person,
    store::{Role, Snooze, Store, key_of},
    sync::{self, Act, Job, Live, Told, Worker},
};

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

fn book(store: &Store, snoozed: &[Snooze]) -> Book {
    Book::new(store.load(&demo::accounts()), snoozed, now())
}

fn session(a: &Account) -> Session {
    Session::open(a, auth_of(a).unwrap()).unwrap()
}

#[test]
fn mail_end_to_end() {
    let dir = std::path::PathBuf::from(format!("/var/tmp/olo-mail-engine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let started = now();
    let d = demo::start(started);
    let store = Store::at(dir.join("store"));
    let (gmail, fastmail) = (demo::accounts()[0].clone(), demo::accounts()[1].clone());
    let (gid, fid) = (gmail.id(), fastmail.id());
    let never = AtomicBool::new(false);
    let validity = |id: &str, name: &str| store.folders(id).iter().find(|f| f.name == name).map_or(0, |f| f.validity);

    // Both synced: what the app shows, as the demo's own counts say.
    for a in demo::accounts() {
        let mut steps = 0;
        let got = sync::sync(&a, &store, &never, &mut |_| steps += 1).unwrap();
        assert!(got.changed && got.new.is_empty(), "a first sync tells of nothing");
        assert!(steps >= 6, "each mailbox looked at: {steps}");
    }
    let b = book(&store, &demo::snoozed(started));
    let inboxes = Place::All { of: Gathered::Inboxes };
    assert_eq!((b.list(&inboxes).len(), b.unread(&inboxes)), (8, 5));
    assert_eq!(b.list(&Place::All { of: Gathered::Archive }).len(), 3);
    assert!(store.folders(&gid).iter().all(|f| f.role != Role::Virtual), "Gmail's Starred is a view, never kept");
    assert!(store.summaries(&gid, "INBOX").iter().all(|m| m.thread.is_some() && m.gm_id.is_some()), "Gmail's own ids read (X-GM-EXT-1)");

    // Nothing new: nothing changed, nothing told.
    let again = sync::sync(&gmail, &store, &never, &mut |_| {}).unwrap();
    assert!(!again.changed && again.new.is_empty(), "{again:?}");

    // One comes: kept, told of once.
    let raw = "From: Grace Hopper <grace@harbor.example>\r\nTo: ada@example.com\r\nSubject: The fog lifted\r\nMessage-ID: <fog@harbor.example>\r\nDate: Wed, 18 Nov 2026 10:00:00 +0000\r\n\r\nIt's clear now: come down to the water.\r\n";
    d.imap.put_of(demo::GMAIL, "INBOX", now() as u64, raw, &[]);
    let got = sync::sync(&gmail, &store, &never, &mut |_| {}).unwrap();
    assert_eq!(got.new.len(), 1);
    let (key, s) = &got.new[0];
    assert_eq!((key.as_str(), s.subject.as_str(), s.snippet.as_str()), (key_of(&gid, "fog@harbor.example", "", 0, 0).as_str(), "The fog lifted", "It's clear now: come down to the water."));
    assert!(sync::sync(&gmail, &store, &never, &mut |_| {}).unwrap().new.is_empty(), "told once");
    let b = book(&store, &[]);
    assert_eq!(b.unread(&inboxes), 6, "the fog's is the sixth");

    // Read and starred: on the server, and kept.
    let fog = b.letter(key).unwrap();
    let uid = b.letters[fog].copies.iter().find(|c| b.accounts[0].folders[c.folder].role == Role::Inbox).unwrap().uid;
    let mut s = session(&gmail);
    let inbox_v = validity(&gid, "INBOX");
    sync::act_in(&mut s, &gmail, &store, &Act::Flag { folder: "INBOX".into(), validity: inbox_v, uids: vec![uid], flag: "\\Seen".into(), on: true }).unwrap();
    sync::act_in(&mut s, &gmail, &store, &Act::Flag { folder: "INBOX".into(), validity: inbox_v, uids: vec![uid], flag: "\\Flagged".into(), on: true }).unwrap();
    let on_server = d.imap.messages_of(demo::GMAIL, "INBOX").into_iter().find(|m| m.uid == uid).unwrap();
    assert!(on_server.flags.iter().any(|f| f == "\\Seen") && on_server.flags.iter().any(|f| f == "\\Flagged"));
    let all_mail = d.imap.messages_of(demo::GMAIL, "[Gmail]/All Mail").into_iter().find(|m| m.raw.contains("fog@harbor.example")).unwrap();
    assert!(all_mail.flags.iter().any(|f| f == "\\Seen"), "Gmail's flags are the message's, in every label");
    let b = book(&store, &[]);
    let t = &b.threads[b.thread(key).unwrap()];
    assert!(t.flagged && t.unread == 0);
    // Unstarred: in what's kept of every label too (All Mail's copy kept
    // starred brought the star straight back).
    sync::act_in(&mut s, &gmail, &store, &Act::Flag { folder: "INBOX".into(), validity: inbox_v, uids: vec![uid], flag: "\\Flagged".into(), on: false }).unwrap();
    let b = book(&store, &[]);
    assert!(!b.threads[b.thread(key).unwrap()].flagged, "unstarred stays so");
    assert!(store.summaries(&gid, "[Gmail]/All Mail").iter().filter(|m| m.id == "fog@harbor.example").all(|m| !m.flags.flagged));

    // A mailbox renumbered on its server since it was read: a change by
    // the old UIDs is refused, nothing done, what's kept of it let go of.
    let wrong = Act::Flag { folder: "INBOX".into(), validity: inbox_v + 1, uids: vec![uid], flag: "\\Flagged".into(), on: true };
    assert_eq!(sync::act_in(&mut s, &gmail, &store, &wrong).unwrap_err(), sync::RENUMBERED);
    assert!(!d.imap.messages_of(demo::GMAIL, "INBOX").into_iter().find(|m| m.uid == uid).unwrap().flags.iter().any(|f| f == "\\Flagged"));
    sync::sync(&gmail, &store, &never, &mut |_| {}).unwrap();
    assert_eq!(validity(&gid, "INBOX"), inbox_v, "read afresh");

    // Archived: gone from the inbox, in All Mail (where it was: its UID
    // there, from COPYUID); and taken back.
    let done = sync::act_in(&mut s, &gmail, &store, &Act::Move { from: "INBOX".into(), validity: inbox_v, uids: vec![uid], to: "[Gmail]/All Mail".into(), copy: false }).unwrap();
    assert_eq!(done.moved.len(), 1);
    assert_eq!(done.moved[0].1, all_mail.uid, "Gmail's archive leaves it where All Mail has it");
    assert_eq!(done.validity, validity(&gid, "[Gmail]/All Mail"), "where it went, and its numbering");
    let b = book(&store, &[]);
    let t = &b.threads[b.thread(key).unwrap()];
    assert!(!b.shows(t, &inboxes) && b.shows(t, &Place::All { of: Gathered::Archive }));
    // (Meanwhile, mail comes; then the archive's taken back, a newer UID
    // than that mail's put in what's kept of the inbox. The next sync
    // still sees what came: it asks from where the last one left off.)
    let raw = "From: Grace Hopper <grace@harbor.example>\r\nTo: ada@example.com\r\nSubject: Meanwhile\r\nMessage-ID: <meanwhile@harbor.example>\r\n\r\nThis came while you were away.\r\n";
    d.imap.put_of(demo::GMAIL, "INBOX", now() as u64, raw, &[]);
    sync::act_in(&mut s, &gmail, &store, &Act::Move { from: "[Gmail]/All Mail".into(), validity: done.validity, uids: vec![done.moved[0].1], to: "INBOX".into(), copy: true }).unwrap();
    assert!(d.imap.messages_of(demo::GMAIL, "INBOX").iter().any(|m| m.raw.contains("fog@harbor.example")), "back in the inbox");
    let b = book(&store, &[]);
    assert!(b.shows(&b.threads[b.thread(key).unwrap()], &inboxes));
    sync::sync(&gmail, &store, &never, &mut |_| {}).unwrap();
    assert!(store.summaries(&gid, "INBOX").iter().any(|m| m.id == "meanwhile@harbor.example"), "what came meanwhile isn't skipped");

    // Gmail's trash takes a message from its labels: from what's kept of
    // each too (it came back from Travel's copy).
    let booking = d.imap.messages_of(demo::GMAIL, "[Gmail]/All Mail").into_iter().find(|m| m.raw.contains("booking-77@northern-air.example")).unwrap();
    assert!(store.summaries(&gid, "Travel").iter().any(|m| m.id == "booking-77@northern-air.example"));
    let all_v = validity(&gid, "[Gmail]/All Mail");
    sync::act_in(&mut s, &gmail, &store, &Act::Move { from: "[Gmail]/All Mail".into(), validity: all_v, uids: vec![booking.uid], to: "[Gmail]/Trash".into(), copy: false }).unwrap();
    assert!(!store.summaries(&gid, "Travel").iter().any(|m| m.id == "booking-77@northern-air.example"), "gone from its label too");
    let b = book(&store, &[]);
    let bk = &b.threads[b.thread(&key_of(&gid, "booking-77@northern-air.example", "", 0, 0)).unwrap()];
    assert!(b.shows(bk, &Place::All { of: Gathered::Trash }) && !b.shows(bk, &Place::Folder { account: gid.clone(), folder: "Travel".into() }));
    s.close();

    // To Fastmail's trash, and back by its id (as an undo whose UID the
    // server didn't say would).
    let mut f = session(&fastmail);
    let planting = d.imap.messages_of(demo::FASTMAIL, "INBOX").into_iter().find(|m| m.raw.contains("Planting on Saturday")).unwrap();
    sync::act_in(&mut f, &fastmail, &store, &Act::Move { from: "INBOX".into(), validity: validity(&fid, "INBOX"), uids: vec![planting.uid], to: "Trash".into(), copy: false }).unwrap();
    assert!(d.imap.messages_of(demo::FASTMAIL, "Trash").iter().any(|m| m.raw.contains("planting@garden.example")));
    let b = book(&store, &[]);
    assert_eq!(b.list(&Place::All { of: Gathered::Trash }).len(), 3);
    sync::act_in(&mut f, &fastmail, &store, &Act::MoveIds { from: "Trash".into(), ids: vec!["planting@garden.example".into()], to: "INBOX".into(), copy: false }).unwrap();
    assert!(d.imap.messages_of(demo::FASTMAIL, "INBOX").iter().any(|m| m.raw.contains("planting@garden.example")));
    assert!(!d.imap.messages_of(demo::FASTMAIL, "Trash").iter().any(|m| m.raw.contains("planting@garden.example")));
    // (Nothing asked to be deleted for good: nothing is, nothing said.)
    let said = d.imap.said().len();
    sync::act_in(&mut f, &fastmail, &store, &Act::Delete { folder: "Trash".into(), validity: validity(&fid, "Trash"), uids: vec![] }).unwrap();
    assert!(!d.imap.said()[said..].iter().any(|c| c.contains("EXPUNGE")), "no EXPUNGE for nothing");

    // Read whole: its attachment there; kept, so the server isn't asked
    // again.
    let exercises = d.imap.messages_of(demo::FASTMAIL, "INBOX").into_iter().find(|m| m.raw.contains("set-12@logic.example")).unwrap();
    let k = key_of(&fid, "set-12@logic.example", "", 0, 0);
    let raw = sync::whole_in(&mut f, &fastmail, &store, "INBOX", validity(&fid, "INBOX"), exercises.uid, &k, false).unwrap();
    let m = olo_mail::mime::read(&raw);
    assert_eq!(m.attachments.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Exercises 12.pdf"]);
    assert_eq!(store.body(&fid, &k).as_deref(), Some(&raw[..]));
    let fetches = d.imap.said().iter().filter(|c| c.contains("BODY.PEEK[]") && !c.contains("<0.")).count();
    sync::whole_in(&mut f, &fastmail, &store, "INBOX", validity(&fid, "INBOX"), exercises.uid, &k, false).unwrap();
    assert_eq!(d.imap.said().iter().filter(|c| c.contains("BODY.PEEK[]") && !c.contains("<0.")).count(), fetches, "kept: not asked again");
    // Unread still: reading whole marks nothing.
    assert!(!d.imap.messages_of(demo::FASTMAIL, "INBOX").into_iter().find(|m| m.uid == exercises.uid).unwrap().flags.iter().any(|f| f == "\\Seen"));
    // A body kept is read with no connection at all (a worker asked for
    // it signs in to nothing: offline, it still opens).
    let logins = d.imap.logins().len();
    let worker = Worker::start(fastmail.clone(), store.clone(), None);
    let (tx, rx) = mpsc::channel();
    worker.ask(Job::Whole { folder: "INBOX".into(), validity: validity(&fid, "INBOX"), uid: exercises.uid, key: k.clone(), fresh: false, reply: Box::new(move |r| drop(tx.send(r))) });
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap(), raw);
    assert_eq!(d.imap.logins().len(), logins, "no sign-in for what's kept");
    // Asked fresh (a draft saved again keeps its key): what's kept isn't
    // what's read, nor kept after.
    store.save_body(&fid, &k, b"Subject: older words\r\n\r\nOld.\r\n").unwrap();
    let (tx, rx) = mpsc::channel();
    worker.ask(Job::Whole { folder: "INBOX".into(), validity: validity(&fid, "INBOX"), uid: exercises.uid, key: k.clone(), fresh: true, reply: Box::new(move |r| drop(tx.send(r))) });
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap(), raw, "the server's words, not what was kept");
    assert_eq!(store.body(&fid, &k).as_deref(), Some(&raw[..]));
    drop(worker);

    // Sent, with an attachment: Gmail keeps its own copy in Sent Mail.
    let reply = Outgoing {
        from: Person::new("Ada Lovelace", demo::GMAIL),
        to: vec![Person::new("Charles Babbage", "charles@engine.example")],
        subject: compose::reply_subject("Design review on Thursday"),
        text: "Here are the diagrams.".into(),
        in_reply_to: "review-3@engine.example".into(),
        references: vec!["review-1@engine.example".into(), "review-2@example.com".into(), "review-3@engine.example".into()],
        attachments: vec![compose::Attached { name: "Diagrams.pdf".into(), kind: String::new(), bytes: demo::document("Diagrams", &["The mill", "The store"]) }],
        id: compose::new_id(demo::GMAIL),
        date: now(),
        ..Outgoing::default()
    };
    let bytes = compose::message(&reply);
    olo_mail::smtp::send(&gmail, &auth_of(&gmail).unwrap(), demo::GMAIL, &reply.recipients(), &bytes).unwrap();
    assert_eq!(d.smtp.sent().last().unwrap().to, ["charles@engine.example"]);
    sync::sync(&gmail, &store, &never, &mut |_| {}).unwrap();
    let b = book(&store, &[]);
    let review = &b.threads[b.thread(&key_of(&gid, "review-1@engine.example", "", 0, 0)).unwrap()];
    assert_eq!(review.letters.len(), 4, "the reply sent joins its conversation");
    assert!(b.in_role(review, Role::Sent));
    // Fastmail's isn't kept by its server: appended to Sent.
    let mut fs = session(&fastmail);
    let note = compose::message(&Outgoing {
        from: Person::new("", demo::FASTMAIL),
        to: vec![Person::new("", "augustus@logic.example")],
        subject: "Set 12".into(),
        text: "Thank you.".into(),
        id: compose::new_id(demo::FASTMAIL),
        date: now(),
        ..Outgoing::default()
    });
    assert!(!fastmail.provider.keeps_sent());
    let put = sync::append_in(&mut fs, &fastmail, &store, Role::Sent, &note, &["\\Seen"], None).unwrap();
    assert!(put.is_some() && store.summaries(&fid, "Sent").iter().any(|m| m.subject == "Set 12"));

    // A draft appended, then replaced by the next save (its body as kept
    // let go of: the new copy has its Message-ID).
    let draft = |text: &str| {
        compose::message(&Outgoing { from: Person::new("", demo::FASTMAIL), subject: "Unfinished".into(), text: text.into(), id: "draft-1@example.org".into(), date: now(), ..Outgoing::default() })
    };
    let first = sync::append_in(&mut fs, &fastmail, &store, Role::Drafts, &draft("Dear"), &["\\Draft", "\\Seen"], None).unwrap().unwrap();
    assert_eq!((first.account.as_str(), first.folder.as_str(), first.key.as_str()), (fid.as_str(), "Drafts", key_of(&fid, "draft-1@example.org", "", 0, 0).as_str()));
    store.save_body(&fid, &first.key, &draft("Dear")).unwrap();
    let replacing = sync::Replacing { folder: first.folder.clone(), uid: first.uid, validity: first.validity, key: first.key.clone(), reach: None };
    let second = sync::append_in(&mut fs, &fastmail, &store, Role::Drafts, &draft("Dear Augustus,"), &["\\Draft", "\\Seen"], Some(&replacing)).unwrap().unwrap();
    let drafts = d.imap.messages_of(demo::FASTMAIL, "Drafts");
    assert_eq!(drafts.iter().map(|m| m.uid).collect::<Vec<_>>(), [second.uid], "the old copy gone");
    assert!(drafts[0].raw.contains("Dear Augustus,"));
    assert_eq!(store.body(&fid, &first.key), None, "the old words aren't shown for the new");
    // (Replacing by a UID of another numbering: the new copy put, the
    // old left, never another draft taken in its place.)
    let stale = sync::Replacing { folder: second.folder.clone(), uid: second.uid, validity: second.validity + 1, key: second.key.clone(), reach: None };
    sync::append_in(&mut fs, &fastmail, &store, Role::Drafts, &draft("Dear Augustus, thank you."), &["\\Draft", "\\Seen"], Some(&stale)).unwrap();
    assert!(d.imap.messages_of(demo::FASTMAIL, "Drafts").iter().any(|m| m.uid == second.uid), "not taken: its numbering wasn't sure");
    // (Put on a server the account has since been moved from: the same
    // mailbox, numbering and UID here are another draft's, left.)
    let elsewhere = sync::Replacing { folder: second.folder.clone(), uid: second.uid, validity: second.validity, key: second.key.clone(), reach: Some("imap.before.example:993:Tls:ada".into()) };
    sync::append_in(&mut fs, &fastmail, &store, Role::Drafts, &draft("Dear Augustus, thank you!"), &["\\Draft", "\\Seen"], Some(&elsewhere)).unwrap();
    assert!(d.imap.messages_of(demo::FASTMAIL, "Drafts").iter().any(|m| m.uid == second.uid), "another server's draft taken by its numbers");
    // (The old copy taken from its own mailbox: Drafts is another one now
    // (Receipts, here), and a message of that UID there isn't touched.)
    let saved_folders = store.folders(&fid);
    let mut moved_on = saved_folders.clone();
    for f in &mut moved_on {
        f.role = if f.name == "Receipts" {
            Role::Drafts
        } else if f.role == Role::Drafts {
            Role::Other
        } else {
            f.role
        };
    }
    store.save_folders(&fid, &moved_on).unwrap();
    // (Receipts filled until it has a message of the old draft's UID.)
    let old = d.imap.messages_of(demo::FASTMAIL, "Drafts").iter().map(|m| m.uid).max().unwrap();
    while !d.imap.messages_of(demo::FASTMAIL, "Receipts").iter().any(|m| m.uid == old) {
        assert!(d.imap.messages_of(demo::FASTMAIL, "Receipts").iter().all(|m| m.uid < old), "Receipts is numbered past the draft");
        fs.append("Receipts", &[], b"Subject: filler\r\n\r\nx\r\n").unwrap();
    }
    let own = sync::Replacing { folder: "Drafts".into(), uid: old, validity: validity(&fid, "Drafts"), key: String::new(), reach: None };
    sync::append_in(&mut fs, &fastmail, &store, Role::Drafts, &draft("Moved on."), &["\\Draft", "\\Seen"], Some(&own)).unwrap();
    assert!(d.imap.messages_of(demo::FASTMAIL, "Receipts").iter().any(|m| m.uid == old), "Receipts' message of that UID left");
    assert!(!d.imap.messages_of(demo::FASTMAIL, "Drafts").iter().any(|m| m.uid == old), "the old copy taken from its own mailbox");
    store.save_folders(&fid, &saved_folders).unwrap();

    // The server searched: what it found kept beside what was synced; in
    // one mailbox, only there.
    let found = sync::search_in(&mut fs, &fastmail, &store, &olo_mail::book::Query::parse("convergence").imap(), 20, &[]).unwrap();
    assert_eq!(found.iter().map(|(_, _, m)| m.subject.as_str()).collect::<Vec<_>>(), ["Exercises for next week"]);
    let receipts = sync::search_in(&mut fs, &fastmail, &store, "ALL", 20, &["Receipts".to_owned()]).unwrap();
    assert!(!receipts.is_empty() && receipts.iter().all(|(folder, v, _)| folder == "Receipts" && *v != 0));
    fs.close();
    f.close();

    // Snoozed: out of the inbox until its time.
    let snooze = Snooze { account: fid.clone(), ids: vec!["set-12@logic.example".into()], until: now() + 3600, at: now(), subject: "Exercises".into(), reach: None };
    store.save_snoozed(std::slice::from_ref(&snooze)).unwrap();
    let b = book(&store, &store.snoozed());
    let ex = &b.threads[b.thread(&k).unwrap()];
    assert!(ex.snoozed.is_some() && !b.shows(ex, &inboxes) && b.shows(ex, &Place::All { of: Gathered::Snoozed }));

    // Watched: what comes is told at once (IDLE), kept. (Waited for:
    // the watch idling on the inbox, as the stand-in heard it.)
    let told: Arc<Mutex<Vec<Told>>> = Arc::default();
    let t = told.clone();
    let idles = d.imap.said().iter().filter(|c| c.ends_with("IDLE")).count();
    let live = Live::start(fastmail.clone(), store.clone(), None, move |e| t.lock().unwrap().push(e));
    let deadline = Instant::now() + Duration::from_secs(20);
    while d.imap.said().iter().filter(|c| c.ends_with("IDLE")).count() == idles {
        assert!(Instant::now() < deadline, "the watch never idled: {:?}", told.lock().unwrap());
        std::thread::sleep(Duration::from_millis(20));
    }
    d.imap.put_of(
        demo::FASTMAIL,
        "INBOX",
        now() as u64,
        "From: Augustus De Morgan <augustus@logic.example>\r\nTo: ada@example.org\r\nSubject: One more\r\nMessage-ID: <more@logic.example>\r\n\r\nA fifth, if you like.\r\n",
        &[],
    );
    let came = Instant::now();
    while !told.lock().unwrap().iter().any(|e| matches!(e, Told::Synced(s) if s.new.iter().any(|(_, m)| m.subject == "One more"))) {
        assert!(came.elapsed() < Duration::from_secs(10), "told of what came: {:?}", told.lock().unwrap());
        std::thread::sleep(Duration::from_millis(20));
    }
    live.stop();
    assert!(store.summaries(&fid, "INBOX").iter().any(|m| m.subject == "One more"));

    // A move by Message-ID out of a mailbox renumbered here meanwhile
    // (another pass read it in another numbering): made on the server,
    // but what's kept of either end isn't touched by it, nor a row of the
    // old numbering put where the message went (Astra's and Neon's
    // reviews).
    let mut folders = store.folders(&fid);
    for f in folders.iter_mut().filter(|f| f.name == "INBOX") {
        f.validity += 1000;
    }
    store.save_folders(&fid, &folders).unwrap();
    let (inbox_was, archive_was) = (store.summaries(&fid, "INBOX"), store.summaries(&fid, "Archive"));
    let mut s = session(&fastmail);
    sync::act_in(&mut s, &fastmail, &store, &Act::MoveIds { from: "INBOX".into(), ids: vec!["more@logic.example".into()], to: "Archive".into(), copy: false }).unwrap();
    s.close();
    assert!(d.imap.messages_of(demo::FASTMAIL, "Archive").iter().any(|m| m.raw.contains("<more@logic.example>")), "moved on the server");
    assert_eq!((store.summaries(&fid, "INBOX"), store.summaries(&fid, "Archive")), (inbox_was, archive_was), "what's kept of a renumbered source left to the next sync");

    // A server with no UIDPLUS: Delete for Good refused before anything is
    // changed there (flagged deleted first, another program's EXPUNGE took
    // more than was asked: Astra's review), the message as it was.
    d.imap.without_uidplus();
    let gone = d.imap.put_of(demo::FASTMAIL, "Trash", now() as u64, "From: Ed <ed@example.com>\r\nTo: ada@example.org\r\nSubject: Old\r\nMessage-ID: <old-1@example.com>\r\n\r\nGone soon.\r\n", &[]);
    let mut s = session(&fastmail);
    let refused = sync::act_in(&mut s, &fastmail, &store, &Act::Delete { folder: "Trash".into(), validity: validity(&fid, "Trash"), uids: vec![gone] });
    s.close();
    assert!(refused.as_ref().is_err_and(|e| e.contains("nothing was changed")), "{refused:?}");
    let trash = d.imap.messages_of(demo::FASTMAIL, "Trash");
    assert!(trash.iter().any(|m| m.uid == gone && !m.flags.iter().any(|f| f.eq_ignore_ascii_case("\\Deleted"))), "still there, not flagged deleted: {trash:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
