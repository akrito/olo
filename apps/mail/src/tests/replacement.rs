//! Two saves of one address, with the same Message-ID, mailbox and UID.
use super::*;

const A: &str = "first.invalid:993:Tls:kim:0000000000000001";
const B: &str = "second.invalid:993:Tls:kim:0000000000000002";
const WAIT_FOR_WINDOW: Duration = Duration::from_secs(60);

fn inbox(reach: &str) -> Arc<Book> {
    inbox_with_id(reach, "garden")
}

fn inbox_with_id(reach: &str, garden: &str) -> Arc<Book> {
    let account = Account { provider: Provider::Imap, address: "kim@example.invalid".into() };
    let folder = olo_mail::Folder { name: "INBOX".into(), validity: 1, role: Role::Inbox, ..Default::default() };
    let letters = ["garden", "shop"].map(|name| olo_mail::Summary {
        uid: if name == "garden" { 1 } else { 2 },
        id: format!("{}@example.invalid", if name == "garden" { garden } else { name }),
        subject: name.into(),
        ..Default::default()
    });
    let kept = olo_mail::store::Kept { account, folders: vec![(folder, letters.into())], reach: Some(reach.into()) };
    Arc::new(Book::new(vec![kept], &[], now()))
}

fn window(check: impl FnOnce(&mut Mail, &mut Cx<Mail>) + Send + 'static) {
    let _lint = olo_kit::lint::Lint::new();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::at(dir.path());
    let w = olo_kit::open_window(WindowOptions::new("Mail", 1180., 740.), move |cx| Mail::with_store(cx, store, Settings::default(), false));
    let (tx, rx) = std::sync::mpsc::channel();
    w.update(move |v, cx| {
        v.loading = false;
        v.book = inbox(A);
        v.accounts = vec![v.book.accounts[0].account.clone()];
        v.reaches.insert(v.accounts[0].id(), Some(A.into()));
        check(v, cx);
        tx.send(()).unwrap();
    });
    rx.recv_timeout(WAIT_FOR_WINDOW).expect("Mail checked the replacement");
    w.close();
}

#[test]
fn a_reload_cannot_keep_the_previous_body_or_quote() {
    window(|v, _| {
        let key = v.book.letters[0].key.clone();
        let old = Arc::new(reader::Read::of(b"Subject: Garden\r\n\r\nThe first garden".to_vec()));
        v.reading.keep(key.clone(), old);
        v.reading.compose_after = Some((key.clone(), composer::How::Reply));
        v.choice = list::Choice::one(Some(key.clone()));
        v.selected = Some(key.clone());
        v.install_book(inbox(B));
        assert!(!v.reading.bodies.contains_key(&key));
        assert!(v.reading.compose_after.is_none());
        assert!(v.selected.is_none());
        assert_eq!(v.reaches[&v.accounts[0].id()].as_deref(), Some(B));
    });
}

#[test]
fn only_the_same_inbox_inherits_unfinished_changes() {
    window(|v, _| {
        let key = v.book.letters[0].key.clone();
        let ops = vec![Op::Flags { letter: key.clone(), seen: Some(true), flagged: None }];
        v.pending.push(Pending { account: v.accounts[0].id(), reach: Some(A.into()), jobs: vec![1], ops });
        v.install_book(inbox(A));
        assert!(!v.book.letters[v.book.letter(&key).unwrap()].unread());
        v.install_book(inbox(B));
        assert!(v.book.letters[v.book.letter(&key).unwrap()].unread());
        assert!(v.pending.is_empty());
    });
}

#[test]
fn approval_checks_the_book_even_if_the_worker_still_matches() {
    window(|v, cx| {
        let card = assistant::Proposal {
            id: 1,
            thread: v.book.threads[0].key.clone(),
            origin: assistant::origin(&v.book, 0),
            kind: assistant::Kind::Snooze(now() + 3600),
            state: assistant::State::Waiting,
            about: String::new(),
            said: String::new(),
            retry: false,
            undo: None,
        };
        v.turns.push(assistant::Turn { proposals: vec![card], ..Default::default() });
        v.book = inbox(B);
        let (tx, rx) = std::sync::mpsc::channel();
        v.snooze_tx = Some(tx);
        v.approve(1, cx);
        assert!(rx.try_recv().is_err());
        assert!(v.snoozed.is_empty());
        assert!(matches!(&v.proposal(1).unwrap().state, assistant::State::Failed(_)));
        assert_eq!(v.jobs, 0);
    });
}

#[test]
fn show_keeps_its_account_on_click_relaunch_and_deferred_open() {
    window(|v, cx| {
        let letter = &v.book.letters[0];
        let key = letter.key.clone();
        let other = v.book.letters[1].key.clone();
        let (account, reach) = assistant::origin(&v.book, v.book.thread(&key).unwrap());
        let snooze = Snooze { account: account.clone(), reach: reach.clone(), ..Default::default() };
        let notes = [service::arrival(&account, reach.as_deref(), &key, &letter.s), service::reminder(&snooze, key.clone())];
        v.selected = Some(other.clone());
        v.choice = list::Choice::one(Some(other.clone()));
        for note in notes {
            let click = note.actions[0].0.strip_prefix("show:").unwrap();
            assert_eq!(to_show(&note.shows).as_deref(), Some(click));
            assert!(!click.contains("invalid") && !click.contains("kim"));
            v.book = Arc::default();
            v.reveal_notice(click, cx);
            let pending = v.reveal.take().unwrap();
            v.book = inbox(B);
            v.reaches.insert(account.clone(), Some(B.into()));
            for target in [&pending[..], click, key.as_str()] {
                v.reveal_notice(target, cx);
                assert_eq!(v.selected.as_ref(), Some(&other));
                assert!(v.book.letters[v.book.letter(&key).unwrap()].unread());
            }
            assert!(v.reveal.is_none());
        }
        let legacy = service::arrival(&account, None, &key, &v.book.letters[0].s);
        assert!(legacy.shows.is_empty() && legacy.actions.is_empty());
        let current = service::arrival(&account, Some(B), &key, &v.book.letters[0].s);
        v.reveal_notice(&to_show(&current.shows).unwrap(), cx);
        assert_eq!(v.selected.as_ref(), Some(&key));
    });
}

#[test]
fn a_repaired_message_id_cannot_follow_a_uid_to_another_server() {
    let old = inbox(A);
    let changed = inbox_with_id(B, "fixed");
    let key = old.letters.iter().find(|l| l.s.subject == "garden").unwrap().key.clone();
    assert!(changed.letter(&key).is_none());
    let mut reader = reader::Reading::default();
    assert!(reader.follow(&key, &old, &changed).is_none());
    assert!(reader.follow(&key, &old, &inbox_with_id(A, "fixed")).is_some());
}
