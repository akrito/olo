//! An account on an IMAP server of its own, end to end on the stand-ins
//! (a list and a keyring of the test's own): listed with the others,
//! synced with its German mailbox names read into their roles, and what
//! it sends filed in Sent once, whether its server files a copy itself
//! or not (`SentCopy::Detect`); and one on this computer (Proton
//! Bridge) signed in to in plain text, and its refusals told apart by
//! kind. One test: the stand-ins are the
//! process's (`use_standins`).

use std::sync::atomic::AtomicBool;

use olo_mail::{
    Endpoint, ImapAccount, Role, Security, SentCopy, Servers, SmtpEndpoint, Store, Trouble, auth_of, servers,
    standin::{Server, Smtp},
    sync,
};

#[test]
fn an_imap_account() {
    let dir = std::path::PathBuf::from(format!("/var/tmp/olo-mail-imap-account-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: set before any other thread of the test runs.
    unsafe {
        std::env::set_var("OLO_MAIL_ACCOUNTS", dir.join("mail.json"));
        std::env::set_var("OLO_MAIL_SECRETS", dir.join("secrets"));
    }
    let address = "ada@lovelace.example";
    let imap = Server::start(Vec::new());
    imap.account(address, false);
    for (name, flags) in [("Gesendete Objekte", ""), ("Entw&APw-rfe", ""), ("Papierkorb", "")] {
        imap.mailbox_of(address, name, flags);
    }
    let smtp = Smtp::start_with(Some(imap.clone()));
    olo_mail::use_standins(imap.address(), smtp.address());

    let home = ImapAccount {
        name: "mailbox.org".into(),
        address: address.into(),
        servers: Servers {
            imap: Endpoint { host: "imap.mailbox.org".into(), port: 993, pinned: None },
            smtp: SmtpEndpoint { host: "smtp.mailbox.org".into(), port: 465, security: Security::Tls, pinned: None },
            username: address.into(),
            smtp_username: None,
            sent_copy: SentCopy::Detect,
        },
    };
    servers::keep_imap_account(home.clone()).unwrap();
    let account = home.account();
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
    // text, whatever its endpoints' port and security say, where any
    // other is spoken to over TLS.
    let split = |at: String| -> (String, u16) {
        let (h, p) = at.rsplit_once(':').unwrap();
        (h.to_owned(), p.parse().unwrap())
    };
    let (bridge_imap, bridge_smtp) = (split(imap.address()), split(smtp.address()));
    let bridge = Servers {
        imap: Endpoint { host: bridge_imap.0, port: bridge_imap.1, pinned: None },
        smtp: SmtpEndpoint { host: bridge_smtp.0, port: bridge_smtp.1, security: Security::StartTls, pinned: None },
        username: address.into(),
        smtp_username: None,
        sent_copy: SentCopy::ServerKeeps,
    };
    let signed_in = servers::try_servers(&bridge, "bridge-password");
    assert!(signed_in.is_ok(), "{signed_in:?}");

    // A refusal says what kind it is, which Preferences says in the
    // person's language and frames the field by: a wrong password is a
    // sign-in refused, with the server's own reply kept; a port where
    // nothing listens is a server that didn't answer.
    match servers::try_servers(&bridge, "wrong") {
        Err(servers::Refused::Imap(f)) => {
            assert_eq!(f.trouble, Trouble::SignIn, "{f:?}");
            assert!(f.said.starts_with("NO"), "the server's reply kept: {f:?}");
        }
        other => panic!("a wrong password taken: {other:?}"),
    }
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let nowhere = Servers { imap: Endpoint { host: "127.0.0.1".into(), port: closed, pinned: None }, ..bridge.clone() };
    match servers::try_servers(&nowhere, "bridge-password") {
        Err(servers::Refused::Imap(f)) => assert_eq!((f.trouble, f.host.as_str()), (Trouble::Unreachable, "127.0.0.1"), "{f:?}"),
        other => panic!("a port where nothing listens answered: {other:?}"),
    }

    servers::remove_imap_account(&account.id()).unwrap();
    assert!(olo_mail::accounts().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
