//! An account on an IMAP server of its own, end to end on the stand-ins
//! (a list and a keyring of the test's own): listed with the others,
//! synced with its German mailbox names read into their roles, and what
//! it sends filed in Sent once, whether its server files a copy itself
//! or not (`SentCopy::Detect`); one on this computer (Proton Bridge)
//! signed in to in plain text only where that was chosen, and its
//! refusals told apart by kind; and a list that can't be read never
//! saved over. One test: the stand-ins and the files are the process's
//! (`use_standins`, `use_files`).

use std::sync::atomic::AtomicBool;

use olo_mail::{
    Endpoint, ImapAccount, Role, Security, SentCopy, Servers, SmtpEndpoint, Store, Trouble, auth_of, servers,
    standin::{Server, Smtp},
    sync,
};

#[test]
fn an_imap_account() {
    let scratch = tempfile::Builder::new().prefix("olo-mail-imap-account-").tempdir_in(std::env::temp_dir()).unwrap();
    let dir = scratch.path().to_path_buf();
    olo_mail::use_files(dir.join("mail.json"), dir.join("secrets"));
    let address = "ada@lovelace.example";
    let imap = Server::start(Vec::new());
    imap.account(address, false);
    for (name, flags) in [("Gesendete Objekte", ""), ("Entw&APw-rfe", ""), ("Papierkorb", "")] {
        imap.mailbox_of(address, name, flags);
    }
    let smtp = Smtp::start_with(Some(imap.clone()));

    let home = ImapAccount {
        name: "mailbox.org".into(),
        address: address.into(),
        servers: Servers {
            imap: Endpoint { host: "imap.mailbox.org".into(), port: 993, security: Security::Tls, pinned: None },
            smtp: SmtpEndpoint { host: "smtp.mailbox.org".into(), port: 465, security: Security::Tls, pinned: None },
            username: address.into(),
            smtp_username: None,
            sent_copy: SentCopy::Detect,
        },
        secret: None,
        revision: None,
    };
    servers::keep_imap_account(home.clone()).unwrap();
    let account = home.account();

    // Each saved version's password under a name of its own: a reader
    // holding the last version's password is refused the next version's
    // servers, and the last password is let go of once the new one is
    // listed.
    let id = account.id();
    let edited = |a: &ImapAccount| a.revision.clone();
    let saved = || servers::imap_account_of(&account).unwrap();
    let r0 = edited(&saved());
    servers::save_imap_account(Some(servers::Edited { id: &id, revision: r0.as_deref() }), home.clone(), Some("first password")).unwrap();
    let first = saved().secret.unwrap();
    assert_eq!(olo_mail::password(&first).as_deref(), Some("first password"));
    let held = olo_mail::Auth::Saved(first.clone(), "first password".into());
    assert!(servers::servers_for(&account, &held).is_ok());
    let moved = ImapAccount { servers: Servers { imap: Endpoint { host: "imap.elsewhere.example".into(), ..home.servers.imap.clone() }, ..home.servers.clone() }, ..home.clone() };
    let r1 = edited(&saved());
    // (An edit begun from the save before: refused, nothing written.)
    assert!(matches!(servers::save_imap_account(Some(servers::Edited { id: &id, revision: r0.as_deref() }), moved.clone(), Some("x")), Err(servers::Saving::Stale)));
    assert!(matches!(servers::remove_imap_account(servers::Edited { id: &id, revision: r0.as_deref() }), Err(servers::Saving::Stale)), "a removal asked of the save before");
    servers::save_imap_account(Some(servers::Edited { id: &id, revision: r1.as_deref() }), moved, Some("second password")).unwrap();
    let second = saved().secret.unwrap();
    assert_ne!(first, second);
    assert!(servers::servers_for(&account, &held).is_err(), "the last version's password sent to the new server");
    assert_eq!((olo_mail::password(&first), olo_mail::password(&second).as_deref()), (None, Some("second password")));
    // (Another account of the same address: refused, nothing written.)
    let before = std::fs::read(servers::path()).unwrap();
    let twin = ImapAccount { name: "Twin".into(), ..home.clone() };
    assert!(matches!(servers::save_imap_account(None, twin, Some("twin")), Err(servers::Saving::Taken(_))));
    assert_eq!(std::fs::read(servers::path()).unwrap(), before);
    // (The saved password kept, no password typed, for other servers than
    // it was kept for: refused, so it never follows the account there.)
    let r2 = edited(&saved());
    assert!(matches!(servers::save_imap_account(Some(servers::Edited { id: &id, revision: r2.as_deref() }), home.clone(), None), Err(servers::Saving::Again)));
    assert_eq!(std::fs::read(servers::path()).unwrap(), before);
    // (Saved again with the same servers: another version all the same,
    // so a worker of the last one does nothing more.)
    let was = servers::reach(&account).unwrap();
    servers::save_imap_account(Some(servers::Edited { id: &id, revision: r2.as_deref() }), saved(), Some("second password")).unwrap();
    assert_ne!(servers::reach(&account).unwrap(), was);
    let late = olo_mail::sync::Worker::start(account.clone(), Store::at(dir.join("late")), Some(was));
    let (tx, rx) = std::sync::mpsc::channel();
    late.ask(olo_mail::sync::Job::Sync {
        reply: Box::new(move |r| {
            let _ = tx.send(r.is_err());
        }),
    });
    assert!(rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap(), "a worker of the version before still asked");
    drop(late);
    olo_mail::use_standins(imap.address(), smtp.address());
    assert_eq!(olo_mail::accounts(), std::slice::from_ref(&account), "listed with the others");
    assert_eq!(servers::name_of(&account), "mailbox.org");

    // Synced: its mailboxes as a person reads them, each in its role.
    let store = Store::at(dir.join("store"));
    sync::sync(&account, &store, &AtomicBool::new(false), &mut |_| {}).unwrap();
    let roles: Vec<(String, Role)> = store.folders(&account.id()).into_iter().map(|f| (f.name, f.role)).collect();
    for want in [("Entwürfe", Role::Drafts), ("Gesendete Objekte", Role::Sent), ("Papierkorb", Role::Trash)] {
        assert!(roles.contains(&(want.0.to_owned(), want.1)), "{roles:?}");
    }

    // Sent, and filed in Sent once: by Mail where the server doesn't, not
    // again where it does.
    let auth = auth_of(&account).unwrap();
    let send = |subject: &str| {
        let raw = format!("From: {address}\r\nTo: {address}\r\nSubject: {subject}\r\nMessage-ID: <{subject}@lovelace.example>\r\n\r\nHello\r\n");
        olo_mail::smtp::send(&account, &auth, address, &["bob@example.com".into()], raw.as_bytes()).unwrap();
        let mut s = olo_mail::Session::open(&account, &auth).unwrap();
        sync::append_in(&mut s, &account, &store, Role::Sent, raw.as_bytes(), &["\\Seen"], None).unwrap();
        s.close();
    };
    send("first");
    assert_eq!(imap.messages_of(address, "Gesendete Objekte").len(), 1, "filed by Mail");
    smtp.files_sent();
    send("second");
    assert_eq!(imap.messages_of(address, "Gesendete Objekte").len(), 2, "filed once, by the server");

    // A server on this computer (Proton Bridge): signed in to in plain
    // text where the person chose it ("None, on this computer only"),
    // never because of the server's name: set to TLS, the same server
    // isn't spoken to in plain text, and plain text to any other host is
    // refused before anything is sent.
    let split = |at: String| -> (String, u16) {
        let (h, p) = at.rsplit_once(':').unwrap();
        (h.to_owned(), p.parse().unwrap())
    };
    let (bridge_imap, bridge_smtp) = (split(imap.address()), split(smtp.address()));
    let bridge = Servers {
        imap: Endpoint { host: bridge_imap.0, port: bridge_imap.1, security: Security::Plain, pinned: None },
        smtp: SmtpEndpoint { host: bridge_smtp.0, port: bridge_smtp.1, security: Security::Plain, pinned: None },
        username: address.into(),
        smtp_username: None,
        sent_copy: SentCopy::ServerKeeps,
    };
    let go = AtomicBool::new(false);
    let signed_in = servers::try_servers(&bridge, "bridge-password", &go);
    assert!(signed_in.is_ok(), "{signed_in:?}");
    let tls_here = Servers { imap: Endpoint { security: Security::Tls, ..bridge.imap.clone() }, ..bridge.clone() };
    match servers::try_servers(&tls_here, "bridge-password", &go) {
        Err(servers::Refused::Imap(f)) => assert_eq!(f.trouble, Trouble::Tls, "{f:?}"),
        other => panic!("TLS asked for, and plain text spoken: {other:?}"),
    }
    let plain_away = Servers { imap: Endpoint { host: "imap.mailbox.org".into(), port: 143, security: Security::Plain, pinned: None }, ..bridge.clone() };
    match servers::try_servers(&plain_away, "bridge-password", &go) {
        Err(servers::Refused::Imap(f)) => assert_eq!(f.trouble, Trouble::PlainElsewhere, "{f:?}"),
        other => panic!("plain text to another computer: {other:?}"),
    }

    // A refusal says what kind it is, which Preferences says in the
    // person's language and frames the field by: a wrong password is a
    // sign-in refused, with only the code of the server's reply kept (its
    // words may echo what was sent); a port where nothing listens is a
    // server that didn't answer.
    match servers::try_servers(&bridge, "wrong", &go) {
        Err(servers::Refused::Imap(f)) => {
            assert_eq!((f.trouble, f.said.as_str()), (Trouble::SignIn, "AUTHENTICATIONFAILED"), "{f:?}");
            assert!(!f.why.contains("Invalid credentials"), "the server's words kept: {f:?}");
        }
        other => panic!("a wrong password taken: {other:?}"),
    }
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let nowhere = Servers { imap: Endpoint { host: "127.0.0.1".into(), port: closed, security: Security::Tls, pinned: None }, ..bridge.clone() };
    match servers::try_servers(&nowhere, "bridge-password", &go) {
        Err(servers::Refused::Imap(f)) => assert_eq!((f.trouble, f.host.as_str()), (Trouble::Unreachable, "127.0.0.1"), "{f:?}"),
        other => panic!("a port where nothing listens answered: {other:?}"),
    }

    // A list that can't be read is never saved over: what changes it
    // says so, and the file is left as it was.
    let list = servers::path();
    let good = std::fs::read(&list).unwrap();
    std::fs::write(&list, b"{ not a list").unwrap();
    assert!(servers::keep_imap_account(home.clone()).is_err());
    assert!(servers::remove_imap_account(servers::Edited { id: &id, revision: None }).is_err());
    assert_eq!(std::fs::read(&list).unwrap(), b"{ not a list");
    std::fs::write(&list, good).unwrap();

    let last = edited(&saved());
    servers::remove_imap_account(servers::Edited { id: &id, revision: last.as_deref() }).unwrap();
    assert!(olo_mail::accounts().is_empty());
}
