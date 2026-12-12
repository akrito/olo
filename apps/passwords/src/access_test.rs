//! Each case runs Passwords in its own process. Only the child's private
//! display peer and its disposable local store answer it.
use super::*;
use crate::lock::LockMsg;
use olo_keychain::{CliQuery, read_reply};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    process::{Command, Stdio},
    sync::mpsc,
};

const CASE: &str = "OLO_PASSWORDS_CASE";
const GUARD: Duration = Duration::from_secs(75);

#[test]
#[ignore = "live: Passwords requests on a private olo-bus"]
fn passwords_questions_and_lock() {
    if let Ok(case) = std::env::var(CASE) {
        std::thread::spawn(|| {
            std::thread::sleep(GUARD);
            eprintln!("hang guard waiting for the Passwords test child");
            std::process::exit(2);
        });
        run_case(&case);
        return;
    }
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../target")));
    let mut failures = Vec::new();
    for case in ["late", "store", "cancel", "relock", "close", "reference", "cancel-write", "screen", "edit"] {
        eprintln!("case {case}");
        let dir = test_dir::TestDir::new("pw");
        let address = format!("unix:path={}/bus", dir.display());
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .env_clear()
            .env(CASE, case)
            .env("HOME", &*dir)
            .env("TMPDIR", &*dir)
            .env("XDG_RUNTIME_DIR", &*dir)
            .env("XDG_CONFIG_HOME", &*dir)
            .env("OLO_HEADLESS", "1")
            .env("OLO_SOCKET", dir.join("display"))
            .env("OLO_PASSWORDS_KEYFILE", dir.join("key"))
            .env("OLO_1PASSWORD_SOCKET", dir.join("absent"))
            .env("DBUS_SESSION_BUS_ADDRESS", &address)
            .env("DBUS_SYSTEM_BUS_ADDRESS", format!("unix:path={}/absent", dir.display()))
            .args(["--ignored", "--exact", std::thread::current().name().unwrap(), "--nocapture"]);
        let restore = dir.join("restore");
        let saved = serde_json::json!({"window":case == "close","source":"All","selected":null,"search":""});
        std::fs::write(&restore, saved.to_string()).unwrap();
        child.env("OLO_RESTORE", restore);
        let mut bus = Command::new(target.join("debug/olo-bus"))
            .env_clear()
            .env("HOME", &*dir)
            .env("XDG_RUNTIME_DIR", &*dir)
            .args([&address, "--ready", "--with-parent"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pipe = bus.stdout.take().unwrap();
        let (ready, wait) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = ready.send(BufReader::new(pipe).lines().next());
        });
        let result = match wait.recv_timeout(GUARD) {
            Ok(Some(Ok(line))) if line == "ready" => child.status(),
            _ => Err(std::io::Error::other("private olo-bus did not start")),
        };
        let _ = bus.kill();
        bus.wait().unwrap();
        if !result.unwrap().success() {
            failures.push(case);
        }
    }
    assert!(failures.is_empty(), "failed cases {failures:?}");
}

fn display() {
    use olo_protocol::{PowerStatus, Reply, Request};
    let listener = UnixListener::bind(olo_protocol::socket_path().unwrap()).unwrap();
    std::thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut reader = BufReader::new(socket);
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                    let reply = match serde_json::from_str(&line).unwrap() {
                        Request::GetSettings => Reply::Settings { settings: Default::default() },
                        Request::PowerStatus => Reply::Power { status: PowerStatus::default() },
                        _ => Reply::Ok,
                    };
                    if writeln!(reader.get_mut(), "{}", serde_json::to_string(&reply).unwrap()).is_err() {
                        break;
                    }
                    line.clear();
                }
            });
        }
    });
}

fn request(request: Request) -> (Incoming, UnixStream) {
    Incoming::local(request, "sam".into(), std::process::id() as i32).unwrap()
}

fn search() -> Response {
    let (ask, socket) = request(Request::Search { query: "sample".into() });
    let proxy = APP.wait().lock().unwrap().proxy.clone();
    proxy.send(ask);
    read_reply(&socket).unwrap()
}

fn run_case(case: &str) {
    assert_eq!(std::env::var("OLO_HEADLESS").as_deref(), Ok("1"));
    let home = std::env::temp_dir();
    for (key, path) in [("HOME", home.clone()), ("XDG_RUNTIME_DIR", home.clone()), ("OLO_SOCKET", home.join("display")), ("OLO_PASSWORDS_KEYFILE", home.join("key"))] {
        assert_eq!(std::env::var_os(key).unwrap(), path);
    }
    assert!(!olo_system::env::readers_here());
    display();
    std::fs::create_dir_all(olo_kit::config_dir()).unwrap();
    std::fs::write(settings_path(), r#"{"local_only":true}"#).unwrap();
    std::thread::spawn(main);
    assert!(matches!(search(), Response::Locked), "a configured store must start locked");
    // Hold replies at the app's message queue until the test delivers them.
    let (tx, rx) = mpsc::channel();
    let mut a = app();
    a.proxy = Proxy::new(move |msg| {
        let _ = tx.send(msg);
    });
    let answer = |a: &mut Passwords| loop {
        let msg = rx.recv().unwrap();
        if msg.is::<Approval>() {
            a.message(msg);
            break;
        }
    };
    if case == "late" {
        let result = a.lock.checked(LockMsg::Face(olo_system::face::Look::Match));
        a.message(Box::new(ScreenLocked(true)));
        a.message(Box::new(ScreenLocked(false)));
        a.message(Box::new(result));
        assert!(a.lock.locked, "an old check unlocked Passwords");
        return;
    }
    let (loaded, pause) = mpsc::sync_channel(0);
    let (resume, go) = mpsc::channel();
    let go = Mutex::new(go);
    a.store = Store::new(Proxy::new(move |msg| {
        let reply = msg.downcast::<FromStore>().unwrap();
        let last = matches!(reply.reply, Reply::Loaded);
        if loaded.send(reply).is_ok() && last {
            let _ = go.lock().unwrap().recv();
        }
    }));
    let result = a.lock.checked(LockMsg::Face(olo_system::face::Look::Match));
    a.message(Box::new(result));
    while a.loading {
        a.message(pause.recv().unwrap());
    }
    assert_eq!(a.conn, Conn::Ready);
    let session = cli::session_of(std::process::id() as i32).unwrap();
    if case == "store" {
        a.grants.allow(session);
        let (ask, socket) = request(Request::Cli { query: CliQuery::Vaults });
        a.keychain(ask);
        a.do_lock();
        resume.send(()).unwrap();
        assert!(!matches!(read_reply(&socket), Some(Response::Cli { .. })), "a queued read returned after lock");
        return;
    }
    resume.send(()).unwrap();
    let signin = || request(Request::Cli { query: CliQuery::Signin });
    if matches!(case, "screen" | "edit") {
        let pending = (case == "edit").then(|| {
            let mut editor = Editor::new_item(ItemCategory::Login, 0, None);
            editor.title = "sample draft".into();
            a.editor = Some(editor);
            a.grants.allow(cli::Session::of_olo());
            let (ask, socket) = signin();
            a.keychain(ask);
            answer(&mut a);
            assert!(a.allow_shown.contains_key(&session));
            socket
        });
        a.message(Box::new(ScreenLocked(true)));
        if let Some(socket) = pending {
            assert!(!a.grants.check(cli::Session::of_olo()), "an unsaved edit kept a grant alive");
            assert!(a.allow_shown.is_empty() && read_reply(&socket).is_none());
            assert!(a.unlocked);
        } else {
            assert!(a.lock.locked);
        }
        let (ask, socket) = signin();
        a.keychain(ask);
        assert!(a.waiting.is_empty() && a.cli_waiting.is_empty() && a.asking.is_empty(), "a request waited behind the locked screen");
        assert!(matches!(read_reply(&socket), Some(Response::Locked)));
        a.message(Box::new(ScreenLocked(false)));
        if case == "edit" {
            assert_eq!(a.editor.as_ref().unwrap().title, "sample draft");
        } else {
            assert!(a.main.is_none());
            let (ask, _socket) = signin();
            a.keychain(ask);
            answer(&mut a);
            assert!(a.main.is_some(), "the next caller got no unlock question");
            let result = a.lock.checked(LockMsg::Face(olo_system::face::Look::Match));
            a.message(Box::new(result));
            while a.loading {
                a.message(pause.recv().unwrap());
            }
            answer(&mut a);
            assert!(a.allow_shown.contains_key(&session), "the next sign-in got no Allow question");
        }
        return;
    }
    if case == "reference" {
        let (ask, socket) = request(Request::Reference { reference: "op://Personal/sample/password".into(), purpose: "sample".into() });
        a.keychain(ask);
        let key = a.reference_waiting[0].0.clone();
        drop(socket);
        a.answer_reference(&key, Grant::Always);
        assert!(a.allowed.is_empty(), "an abandoned question allowed the program permanently");
        return;
    }
    if case == "cancel-write" {
        let change = olo_keychain::ItemChange { category: Some("Login".into()), title: Some("sample".into()), ..Default::default() };
        let (ask, socket) = request(Request::Cli { query: CliQuery::Create { vault: None, change, dry_run: false } });
        a.keychain(ask);
        let question = *a.writing_shown.get(&session).expect("no question for a write");
        drop(socket);
        a.answer_write(question, session, WriteAnswer::Terminal);
        assert!(!a.grants.check_writes(session), "an abandoned write granted access");
        return;
    }
    let (ask, socket) = signin();
    a.keychain(ask);
    answer(&mut a);
    let shown = a.allow_shown.get(&session).expect("no Allow question");
    let question = shown.question;
    if case == "close" {
        assert!(a.agent && a.main.is_some());
        assert!(a.close_requested());
        a.answer_cli(session, question, true, None);
        assert!(!a.grants.check(session), "a closed question granted access");
        assert!(read_reply(&socket).is_none());
        assert!(a.main.is_none() && !a.leaving);
        let (ask, client) = request(Request::SshKeys);
        a.keychain(ask);
        assert!(matches!(read_reply(&client), Some(Response::SshKeys { .. })), "closing the window stopped SSH");
        return;
    }
    if case == "relock" {
        a.do_lock();
        a.answer_cli(session, question, true, None);
        assert!(!a.grants.check(session), "a late Allow restored a grant");
        assert!(read_reply(&socket).is_none());
        return;
    }
    drop(socket);
    let (ask, second) = signin();
    a.keychain(ask);
    a.answer_cli(session, question, true, None);
    assert!(!a.grants.check(session), "an abandoned question granted access to a new caller");
    answer(&mut a);
    a.message(Box::new(allow::Allowed { session, question, how: "a look" }));
    let next = a.allow_shown.get(&session).expect("the new question must stay open").window.clone();
    drop(a);
    next.messenger().send(olo_kit::widgets::alert::AlertMessage::Choose(1));
    assert!(matches!(read_reply(&second), Some(Response::Cli { .. })));
}
