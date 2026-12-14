//! Two independent servers can assign the same UID to different mail.
//! The account files and local servers belong to this test process.

use olo_mail::{
    Endpoint, ImapAccount, Security, SentCopy, Servers, SmtpEndpoint, Store, servers,
    standin::{PASSWORD, Server, Smtp},
    sync::{self, Act, Job, Worker},
};
use std::sync::{atomic::AtomicBool, mpsc};
use std::time::Duration;

const ADDRESS: &str = "kim@example.invalid";
const WAIT_FOR_WORKER: Duration = Duration::from_secs(60);

fn mailbox(text: &str) -> (Server, Smtp, ImapAccount) {
    let imap = Server::start(Vec::new());
    imap.account(ADDRESS, false);
    let raw = format!("From: Sam <sam@example.invalid>\r\nTo: {ADDRESS}\r\nSubject: {text}\r\nMessage-ID: <garden@example.invalid>\r\n\r\n{text}\r\n");
    assert_eq!(imap.put_of(ADDRESS, "INBOX", 1_794_997_800, &raw, &[]), 1);
    let smtp = Smtp::start();
    let port = |at: String| at.parse::<std::net::SocketAddr>().unwrap().port();
    let saved = ImapAccount {
        address: ADDRESS.into(),
        name: text.into(),
        servers: Servers {
            imap: Endpoint { host: "127.0.0.1".into(), port: port(imap.address()), security: Security::Plain, pinned: None },
            smtp: SmtpEndpoint { host: "127.0.0.1".into(), port: port(smtp.address()), security: Security::Plain, pinned: None },
            username: ADDRESS.into(),
            smtp_username: None,
            sent_copy: SentCopy::Detect,
        },
        secret: None,
        revision: None,
    };
    (imap, smtp, saved)
}

#[test]
fn an_old_worker_cannot_read_or_change_the_replacement_inbox() {
    let scratch = tempfile::tempdir().unwrap();
    olo_mail::use_files(scratch.path().join("mail.json"), scratch.path().join("secrets"));
    let store = Store::at(scratch.path().join("store"));
    let (a, a_sent, first) = mailbox("Peas");
    let (b, b_sent, second) = mailbox("Roses");
    let account = first.account();
    let id = account.id();
    let key = olo_mail::store::key_of(&id, "garden@example.invalid", "", 0, 0);
    let sync = || {
        sync::sync(&account, &store, &AtomicBool::new(false), &mut |_| {}).unwrap();
        let inbox = store.folders(&id).into_iter().find(|f| f.role == olo_mail::Role::Inbox).unwrap();
        assert_eq!(inbox.validity, 1);
        Worker::start(account.clone(), store.clone(), servers::reach(&account))
    };
    let read = |worker: &Worker| {
        let (tx, rx) = mpsc::channel();
        worker.ask(Job::Whole {
            folder: "INBOX".into(),
            validity: 1,
            uid: 1,
            key: key.clone(),
            fresh: false,
            reply: Box::new(move |r| tx.send(r).unwrap()),
        });
        rx.recv_timeout(WAIT_FOR_WORKER).unwrap()
    };
    let mark = |worker: &Worker| {
        let (tx, rx) = mpsc::channel();
        worker.ask(Job::Act {
            act: Act::Flag { folder: "INBOX".into(), validity: 1, uids: vec![1], flag: "\\Seen".into(), on: true },
            reply: Box::new(move |r| tx.send(r).unwrap()),
        });
        rx.recv_timeout(WAIT_FOR_WORKER).unwrap()
    };
    servers::save_imap_account(None, first, Some(PASSWORD)).unwrap();
    let old = sync();
    assert!(read(&old).unwrap().ends_with(b"Peas\r\n"));
    let previous = servers::reach(&account);
    assert!(servers::still_reaches(&id, previous.as_deref()));
    let revision = servers::imap_account_of(&account).unwrap().revision;
    let before = servers::Edited { id: &id, revision: revision.as_deref() };
    servers::save_imap_account(Some(before), second, Some(PASSWORD)).unwrap();
    assert!(store.load(std::slice::from_ref(&account))[0].folders.is_empty());
    assert!(!servers::still_reaches(&id, previous.as_deref()));
    assert!(servers::still_reaches(&id, servers::reach(&account).as_deref()));
    let current = sync();
    assert!(read(&current).unwrap().ends_with(b"Roses\r\n"));
    let commands = b.said();
    assert!(read(&old).is_err());
    assert!(mark(&old).is_err());
    assert_eq!(b.said(), commands);
    assert!(a.messages_of(ADDRESS, "INBOX")[0].flags.is_empty());
    assert!(b.messages_of(ADDRESS, "INBOX")[0].flags.is_empty());
    mark(&current).unwrap();
    assert!(b.messages_of(ADDRESS, "INBOX")[0].flags.iter().any(|f| f == "\\Seen"));
    assert!(a_sent.sent().is_empty() && b_sent.sent().is_empty());
}
