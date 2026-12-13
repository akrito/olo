use super::*;
use olo_armada_proto::{Principal, account_login::{Kind, Open, HEADER, VERSION}, presence::PresenceVia};
use std::{io::{BufRead, BufReader, Read, Write}, os::unix::net::{UnixListener, UnixStream}, sync::mpsc};
use serde_json::{Value, json};
const HANG_GUARD: Duration = Duration::from_secs(75);

fn connect(eng: &Arc<ArmadaEngine>, open: &Open, who: Principal, people: bool, key: Option<&[u8]>) -> UnixStream {
    let (mut app, daemon) = UnixStream::pair().unwrap();
    app.set_read_timeout(Some(HANG_GUARD)).unwrap();
    writeln!(app, "{HEADER} {}", serde_json::to_string(open).unwrap()).unwrap();
    if let Some(key) = key {
        Kind::Attach.send(&mut app, key).unwrap();
    } else {
        Kind::Start.send(&mut app, &[]).unwrap();
    }
    let eng = eng.clone();
    std::thread::spawn(move || crate::endpoints::serve_rpc(&eng, daemon, who, people));
    app
}

fn expect(app: &mut UnixStream, expected: Kind) -> zeroize::Zeroizing<Vec<u8>> {
    let (kind, bytes) = Kind::read(app).unwrap();
    assert_eq!(kind, expected);
    bytes
}

fn refused(mut app: UnixStream) {
    let mut byte = [0];
    match app.read(&mut byte) {
        Ok(0) => {}
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
        _ => panic!("The private stream answered an unauthorized caller"),
    }
}

#[test]
#[ignore = "live: a private sign-in with a stand-in program and a private pool socket"]
fn only_the_person_can_return_to_the_terminal_and_replacement_waits() {
    let Some(root) = isolated_pool("login_tests::only_the_person_can_return_to_the_terminal_and_replacement_waits", &["private"]) else { return };
    let (state, home, run) = (root.join("state"), root.join("home"), root.join("run"));
    std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(&run).unwrap();
    let socket = root.join("pool.sock");
    let temp = crate::temp::AccountTemp::find(&home, &state, None);
    std::fs::write(root.join("pool-clients.json"), r#"{"accounts_required":true}"#).unwrap();
    let eng = ArmadaEngine::open_with(state.clone(), root.join("daemon.sock"), home.clone(), "sam".into(), run.clone(), run.join("olo-armada"), temp, crate::pool::PoolAt::Named(socket.clone())).unwrap();
    project(&eng, "site");
    let host = UnixListener::bind(socket).unwrap();
    let (capture, captured) = mpsc::channel();
    let stage = root.join("managed");
    std::thread::spawn(move || {
        let mut watches = Vec::new();
        for mut stream in host.incoming().flatten() {
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).is_err() { continue }
            let request: Value = serde_json::from_str(&line).unwrap();
            if request["do"] == "login" {
                let operation = request["operation"].as_str().unwrap();
                let path = stage.join(request["provider"].as_str().unwrap()).join(format!(".login-{operation}"));
                assert!(!path.exists());
                std::fs::create_dir_all(path.join("tmp")).unwrap();
                stream.write_all(b"O").unwrap();
                let capture = capture.clone();
                std::thread::spawn(move || {
                    let mut cmd = [0];
                    if stream.read_exact(&mut cmd).is_ok() {
                        if cmd[0] == b'X' {
                            capture.send(0).unwrap();
                        } else {
                            let command = cmd[0];
                            if request["provider"] == "claude" {
                                for (outcome, expected) in [(b'R', b'R'), (b'?', b'Y')] {
                                    stream.write_all(&[outcome]).unwrap();
                                    stream.read_exact(&mut cmd).unwrap();
                                    assert_eq!(cmd[0], expected);
                                }
                            }
                            stream.write_all(b"A").unwrap();
                            stream.read_exact(&mut cmd).unwrap();
                            assert_eq!(cmd, *b"D");
                            capture.send(command).unwrap();
                        }
                    } else {
                        capture.send(0).unwrap();
                    }
                });
            } else {
                let _ = writeln!(stream, "{}", json!({"version":3,"account_pool_revision":1,"account_pool":{"revision":1,"held":{"claude":"managed","codex":"managed","agy":"managed"}}}));
                if request["do"] == "watch" { watches.push(stream); }
            }
        }
    });
    let fake = write_fake_script(&root, "stand-in", r#"#!/bin/sh
set -eu
test "$PWD" = "$HOME"
test -z "${HTTPS_PROXY:-}${OLO_ARMADA_SOCK:-}${OPENAI_API_KEY:-}"
test "$DBUS_SESSION_BUS_ADDRESS" = unix:path=/dev/null
case "$*" in
    '-c cli_auth_credentials_store="file" login --device-auth') test "$CODEX_HOME" = "$HOME/.codex";;
    'auth login') test "$CLAUDE_CONFIG_DIR" = "$HOME/.claude";;
    '') test -z "${CLAUDE_CONFIG_DIR:-}${CODEX_HOME:-}";;
    *) exit 2;;
esac
printf 'fictional-display\n'
read -r reply
test "$reply" = fictional-input
printf 'finished\n'
"#);
    let mut user = person("ana").user.unwrap();
    // SAFETY: getuid has no preconditions.
    user.auth_level = AuthLevel::LocalPeer { uid: unsafe { libc::getuid() } };
    let (tx, rx) = mpsc::sync_channel(128);
    let conn = eng.people.join(user.clone(), PresenceVia::Local, None, false, false, tx, None);
    eng.ports_join(conn, user.handle.clone(), olo_armada_proto::ports::Support { version: 1, ..Default::default() }, PresenceVia::Local);
    let ticket = loop {
        if let ServerPush::Ports { ticket, .. } = rx.recv_timeout(HANG_GUARD).unwrap() { break ticket }
    };
    for (i, cli) in [CliKind::Codex, CliKind::Claude, CliKind::Antigravity, CliKind::Codex, CliKind::Claude].into_iter().enumerate() {
        eng.agy_auth.override_cli(cli, fake.clone());
        let mut open = Open { program: cli, version: VERSION, user: user.clone(), ticket: ticket.clone() };
        refused(connect(&eng, &open, Principal::Operator, false, None));
        refused(connect(&eng, &open, Principal::Agent { agent_id: "sam".into(), spawn: 1 }, true, None));
        open.version = 0;
        refused(connect(&eng, &open, Principal::Operator, true, None));
        open.version = VERSION;
        open.user.handle = "kim".into();
        refused(connect(&eng, &open, Principal::Operator, true, None));
        open.user = user.clone();
        open.user.auth_level = AuthLevel::ClaimedHandle { handle: "ana".into(), email: String::new() };
        refused(connect(&eng, &open, Principal::Operator, true, None));
        open.user = user.clone();
        let mut app = connect(&eng, &open, Principal::Operator, true, None);
        let key = expect(&mut app, Kind::Key);
        assert!(expect(&mut app, Kind::Output).starts_with(b"fictional-display"));
        assert!(eng.replace_after_login(true).is_none());
        let (wake, woken) = mpsc::channel();
        for reading in 0..2 {
            let notify = wake.clone();
            eng.after_private_login(cli, move || notify.send(reading).unwrap());
        }
        assert!(woken.try_recv().is_err());
        refused(connect(&eng, &open, Principal::Operator, true, Some(&key)));
        drop(app);
        until("the first app detached", HANG_GUARD.as_secs(), &|| eng.sign_ins.detached(cli));
        refused(connect(&eng, &open, Principal::Operator, true, Some(&[0;32])));
        refused(connect(&eng, &open, Principal::Agent { agent_id: "sam".into(), spawn: 2 }, false, Some(&key)));
        open.user.handle = "kim".into();
        refused(connect(&eng, &open, Principal::Operator, true, Some(&key)));
        open.user = user.clone();
        let mut app = connect(&eng, &open, Principal::Operator, true, Some(&key));
        assert!(expect(&mut app, Kind::Key) == key);
        assert!(expect(&mut app, Kind::Output).starts_with(b"fictional-display"));
        Kind::Size.send(&mut app, &[0,80,0,24]).unwrap();
        assert!(eng.ptys.all().is_empty());
        assert!(eng.ptys.prepare_all_handoffs(&root.join("handoff")).is_empty());
        assert!(captured.try_recv().is_err());
        if i < 2 {
            Kind::Input.send(&mut app, b"fictional-input\n").unwrap();
            if i == 0 { Kind::Close.send(&mut app, &[]).unwrap(); }
            loop {
                let (kind, _) = Kind::read(&mut app).unwrap();
                if kind == Kind::Exited { break }
                assert_eq!(kind, Kind::Output);
            }
            if i == 1 {
                assert!(captured.try_recv().is_err());
                Kind::Close.send(&mut app, &[]).unwrap();
                expect(&mut app, Kind::SaveFailed);
                Kind::Close.send(&mut app, &[]).unwrap();
                Kind::Retry.send(&mut app, &[]).unwrap();
                expect(&mut app, Kind::Standby);
                assert!(woken.try_recv().is_err());
                Kind::Confirm.send(&mut app, &[]).unwrap();
            }
            expect(&mut app, Kind::Added);
            assert_eq!(captured.recv_timeout(HANG_GUARD).unwrap(), b'C');
        } else {
            match i {
                2 => eng.stop_private_login(cli),
                3 => eng.sign_ins.expire(cli),
                _ => Kind::Cancel.send(&mut app, &[]).unwrap(),
            }
            expect(&mut app, Kind::NoAccount);
            assert_eq!(captured.recv_timeout(HANG_GUARD).unwrap(), 0);
        }
        assert_eq!(woken.recv_timeout(HANG_GUARD).unwrap(), 1);
        assert!(woken.try_recv().is_err());
        until("deferred replacement went ahead", HANG_GUARD.as_secs(), &|| eng.replace_after_login(false).is_some());
        refused(connect(&eng, &open, Principal::Operator, true, Some(&key)));
    }
    let safe = |bytes: &[u8]| {
        for marker in [b"fictional-display".as_slice(), b"fictional-input"] {
            assert!(!bytes.windows(marker.len()).any(|w| w == marker), "private sign-in escaped");
        }
    };
    for push in rx.try_iter() { safe(&serde_json::to_vec(&push).unwrap()); }
    for req in [Request::DaemonStatus, Request::ActivityList { tree_id:"site".into(), kinds:vec![], archived:false, before_seq:None, limit:0, news_after:None, sort:None, skip:0 }] {
        let reply = ask(&eng, &person("ana"), req);
        assert!(reply.ok);
        safe(&serde_json::to_vec(&reply).unwrap());
    }
    let mut dirs = vec![state];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let ty = entry.file_type().unwrap();
            if ty.is_dir() { dirs.push(entry.path()); }
            if ty.is_file() { safe(&std::fs::read(entry.path()).unwrap()); }
        }
    }
}
