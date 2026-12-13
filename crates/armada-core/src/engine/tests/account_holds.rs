use super::*;
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::os::unix::net::UnixListener;

#[test]
#[ignore = "live: ownership holds through the daemon with a private pool socket"]
fn ownership_holds_reach_status_activity_and_each_agent() {
    let Some(root) = isolated_pool("account_holds::ownership_holds_reach_status_activity_and_each_agent", &["holds"]) else { return };
    let (state, home, run) = (root.join("state"), root.join("home"), root.join("run"));
    std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(&run).unwrap();
    let socket = root.join("pool.sock");
    let temp = crate::temp::AccountTemp::find(&home, &state, None);
    std::fs::write(root.join("pool-clients.json"), r#"{"accounts_required":true}"#).unwrap();
    let eng = ArmadaEngine::open_with(state, root.join("daemon.sock"), home.clone(), "sam".into(), run.clone(), run.join("olo-armada"), temp, crate::pool::PoolAt::Named(socket.clone())).unwrap();
    let ana = person("ana");
    let made = ask(&eng, &ana, Request::ProjectCreate { name: "Site".into(), root_cwd: home.to_string_lossy().into_owned(), make_folder: false });
    assert!(made.ok, "{:?}", made.error);
    let activity = || {
        let list = Request::ActivityList { tree_id: "site".into(), kinds: vec![], archived: false, before_seq: None, limit: 0, news_after: None, sort: None, skip: 0 };
        let Some(ResponseData::Activity(page)) = ask(&eng, &ana, list).data else { panic!("no Activity") };
        page.items
    };
    let fake = write_fake_script(&root, "stand-in", "#!/bin/sh\nexit 1\n");
    let programs = [CliKind::Claude, CliKind::Codex, CliKind::Antigravity, CliKind::Pi];
    for cli in programs {
        eng.agy_auth.override_cli(cli, fake.clone());
        let manifest = AgentManifest::minimal("site", cli.as_str(), cli, root.to_string_lossy());
        assert!(ask(&eng, &ana, Request::AgentUpsert { manifest, start_now: false }).ok);
    }
    let status = || match ask(&eng, &ana, Request::DaemonStatus).data {
        Some(ResponseData::DaemonStatus(status)) => status.account_holds,
        _ => panic!("no daemon status"),
    };
    let offline = status()[0].line();
    assert!(offline.contains("Restart the pool host"));
    assert_eq!(activity().iter().filter(|i| i.line == offline).count(), 1, "a new project missed an existing hold");
    let host = UnixListener::bind(&socket).unwrap();
    let answer = Arc::new(Mutex::new(json!({})));
    let shown = answer.clone();
    let restored = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fixed = restored.clone();
    std::thread::spawn(move || {
        let mut watches = Vec::new();
        let mut pending = true;
        for mut stream in host.incoming().flatten() {
            let mut line = String::new();
            if std::io::BufReader::new(&stream).read_line(&mut line).is_err() {
                continue;
            }
            let request: Value = serde_json::from_str(&line).unwrap();
            if request["do"] == "manage" {
                use std::io::Read;
                assert_eq!(request["run"]["id"], "0000000000000001");
                if pending {
                    writeln!(stream, "{}", json!({"managed":"conflict","recover":true,"id":"0000000000000006","generation":3})).unwrap();
                    let mut command = [0];
                    stream.set_read_timeout(Some(std::time::Duration::from_secs(75))).unwrap();
                    if stream.read_exact(&mut command).is_err() { continue }
                    assert_eq!(command, [b'F']);
                    pending = !fixed.load(std::sync::atomic::Ordering::Acquire);
                }
                let result = if pending {
                    json!({"managed":"conflict","repair":"auth","id":"0000000000000006","generation":3})
                } else { json!({"managed":"ok"}) };
                writeln!(stream, "{result}").unwrap();
                continue;
            }
            assert_ne!(request["do"], "check");
            let _ = writeln!(stream, "{}", shown.lock().unwrap());
            if request["do"] == "watch" {
                watches.push(stream);
            }
        }
    });
    let row = |held: Value| json!({"version":3, "account_pool_revision":1, "account_pool":{"revision":1, "held":held}});
    let mut unreadable = row(json!({"claude":"unreadable"}));
    unreadable["error"] = json!("vault unreadable");
    let view = |cli: CliKind| eng.view_of(&eng.db.get_agent("site", cli.as_str()).unwrap());
    let notices = || events_of(&eng, EventKind::DaemonNotice).into_iter().filter(|e| e.payload.get("account_hold").is_some()).count();
    for (reply, why, repair, all) in [
        (json!({"version":3}), "cannot report", "Update", true),
        (json!({"version":3, "account_pool_revision":1, "account_pool":{"revision":2}}), "cannot report", "Update", true),
        (row(json!({"claude":"missing","codex":"missing","agy":"missing"})), "missing", "Restore", true),
        (unreadable, "cannot read", "Restore", false),
        (row(json!({"another":"managed"})), "does not recognize", "Install", true),
        (row(json!({"claude":"other"})), "does not recognize", "Install", false),
        (row(json!({"claude":"unfinished"})), "unfinished", "Resume", false),
        (row(json!({"claude":"managed"})), "cannot launch", "Update", false),
    ] {
        *answer.lock().unwrap() = reply;
        let holds = status();
        let line = holds[0].line();
        assert!(line.contains(why) && line.contains(repair) && line.contains("Claude Code"), "{line}");
        assert_eq!(line.contains("Codex"), all);
        assert_eq!(line.contains("Antigravity"), all);
        let count = notices();
        for cli in programs {
            let held = cli == CliKind::Claude || (all && cli != CliKind::Pi);
            assert_eq!(view(cli).account_hold.as_ref(), held.then_some(&holds[0]), "{cli:?} {line}");
        }
        for action in [
            Request::AgentStart { tree_id: "site".into(), handle: "claude".into() },
            Request::ProviderLoginStart { cli: CliKind::Claude },
            Request::ProviderSetPoolEnabled { cli: CliKind::Claude, enabled: true },
        ] {
            let refusal = ask(&eng, &ana, action);
            assert_eq!(refusal.error.as_deref(), Some(line.as_str()), "{:?}", refusal.error);
        }
        assert!(eng.ptys.get("site", "claude").is_none());
        assert_eq!(notices(), count, "duplicate holds");
        assert!(activity().iter().any(|i| i.line == line && i.wording.is_some()), "missing Activity row for {line}");
    }
    // The pool groups managed programs. Only the one whose keys changed
    // needs repair, even across repeated reads of the pool's answer.
    *answer.lock().unwrap() = row(json!({"claude":"managed","codex":"managed","agy":"managed"}));
    let daemon = root.join("oa");
    for (cli, file, changed, advice) in [
        (CliKind::Codex, "config.toml", "[tui]\nstatus_line = ['model']\n", "Restore the previous tui.status_line list with five-hour-limit and weekly-limit first."),
        (CliKind::Claude, "settings.json", r#"{"statusLine":{"command":"studio"}}"#, "Restore statusLine.type and statusLine.command to the values Armada set."),
        (CliKind::Antigravity, ".gemini/antigravity-cli/settings.json", r#"{"usageIndicators":["quota"]}"#, "Restore statusLine.command and usageIndicators to the values Armada set."),
    ] {
        let dir = root.join("managed").join(cli.as_str());
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, changed).unwrap();
        let install = || eng.install_status(cli, &dir, &daemon);
        install().unwrap();
        let installed = std::fs::read(&path).unwrap();
        std::fs::write(&path, changed).unwrap();
        let expected = format!("{} cannot start. Armada’s settings in {file} changed. {advice}", cli.display_name());
        for _ in 0..2 {
            assert!(install().is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), changed);
            let holds = status();
            let hold = holds.iter().find(|h| h.programs.contains(&cli)).unwrap();
            assert_eq!(hold.line(), expected);
            assert_eq!(view(cli).account_hold.as_ref(), Some(hold));
            assert!(holds.iter().any(|h| h.programs.len() == 2 && h.reason == olo_armada_proto::AccountReason::Managed));
            assert_eq!(activity().iter().filter(|i| i.line == expected && i.wording.is_some()).count(), 1);
        }
        std::fs::write(&path, installed).unwrap();
        install().unwrap();
        assert_eq!(status()[0].programs.len(), 3);
        assert_eq!(view(cli).account_hold.unwrap().reason, olo_armada_proto::AccountReason::Managed);
    }
    // The active run must report the standby whose interrupted check
    // blocks it. Asking for status again must not repeat the notice.
    let agy = CliKind::Antigravity;
    let open = || {
        let selection = crate::pool::managed::Selection { cli: agy, generation: 3, id: "0000000000000001", operation: "abcdef0123456789" };
        selection.open(&eng.pool, &home, &crate::pool::managed::Cancel::new().unwrap(), &|| Ok(vec![]), &|s| eng.writer_outcome(agy, s))
    };
    for _ in 0..2 {
        assert!(open().is_err());
        let holds = status();
        let hold = holds.iter().find(|h| h.programs.contains(&agy)).unwrap();
        let line = hold.line();
        assert!(line.contains("Antigravity") && line.contains("0000000000000006") && line.contains("antigravity-oauth-token.before-check"), "{line}");
        assert_eq!(view(agy).account_hold.as_ref(), Some(hold));
        assert_eq!(activity().iter().filter(|i| i.line == line && i.wording.is_some()).count(), 1);
    }
    restored.store(true, std::sync::atomic::Ordering::Release);
    drop(open().unwrap());
    assert_eq!(status()[0].programs.len(), 3);
    // An old sign-in can be waiting at its prompt, or its program
    // can finish by itself while the notification is still on the way.
    let agy = CliKind::Antigravity;
    let waiting = write_fake_script(&root, "waiting", "#!/bin/sh\necho https://sam.invalid/sign-in\nexec /bin/cat\n");
    eng.agy_auth.override_cli(agy, waiting);
    let original = home.join(".gemini/antigravity-cli/antigravity-oauth-token");
    std::fs::create_dir_all(original.parent().unwrap()).unwrap();
    std::fs::write(&original, "sam").unwrap();
    for submit in [false, true] {
        *answer.lock().unwrap() = row(json!({"claude":"managed"}));
        let login = eng.agy_auth.start_login_for(agy).unwrap();
        let id = &login.login_id;
        const HANG_GUARD_SECS: u64 = 75;
        let state = || eng.agy_auth.poll_login(id).unwrap().state;
        until("the stand-in asked for a code", HANG_GUARD_SECS, &|| state() == AgyLoginState::AwaitingCode);
        *answer.lock().unwrap() = row(json!({"agy":"unfinished"}));
        if submit {
            assert!(eng.agy_auth.submit_code(id, "fake").is_err());
        } else {
            let staging = root.join(format!("state/provider-signin-agy-{id}")).join(".gemini/antigravity-cli");
            std::fs::create_dir_all(&staging).unwrap();
            std::fs::write(staging.join("antigravity-oauth-token"), r#"{"token":{"access_token":"fake"}}"#).unwrap();
        }
        until("the old sign-in ended", HANG_GUARD_SECS, &|| matches!(state(), AgyLoginState::Cancelled | AgyLoginState::Failed | AgyLoginState::Completed));
        assert!(std::fs::read_to_string(&original).unwrap() == "sam", "a late sign-in replaced the host account");
        assert_ne!(state(), AgyLoginState::Completed);
    }
    *answer.lock().unwrap() = json!({"version":3, "account_pool_revision":1});
    std::fs::write(root.join("pool-clients.json"), "{}").unwrap();
    assert!(status().is_empty());
    assert!(view(CliKind::Claude).account_hold.is_none());
}

#[test]
#[ignore = "live: a stop wakes a managed start without stopping the personal writer"]
fn stop_wakes_a_managed_start() {
    use crate::pool::managed::{State, wait_for_writers};
    use std::{process::Stdio, sync::mpsc};
    const HANG_GUARD: Duration = Duration::from_secs(75);
    let Some(root) = isolated_pool("account_holds::stop_wakes_a_managed_start", &["stop"]) else { return };
    let (eng, _dir) = test_engine();
    let person = person("ana");
    let manifest = AgentManifest::minimal("t", "sam", CliKind::Codex, root.to_string_lossy());
    assert!(ask(&eng, &person, Request::AgentUpsert { manifest, start_now: false }).ok);
    let mut terminal = olo_armada_proto::fds::command("/bin/sh").args(["-c", "read line"])
        .env("CODEX_HOME", &root).stdin(Stdio::piped()).spawn().unwrap();
    let pid = terminal.id() as i32;
    let (tx, rx) = mpsc::channel();
    let start = eng.clone();
    let worker = std::thread::spawn(move || {
        let held = start.hold_run("t", "sam", RunWork::Start);
        let stop = held.writer_cancel().unwrap();
        let result = wait_for_writers(&root, CliKind::Codex, &stop, &|| Ok(vec![pid]), &|s| tx.send(s).unwrap());
        tx.send(result.err().unwrap_or(State::Saved)).unwrap();
    });
    assert_eq!(rx.recv_timeout(HANG_GUARD).unwrap(), State::Waiting);
    assert!(ask(&eng, &person, Request::DaemonStatus).ok);
    let stop = std::thread::spawn(move || ask(&eng, &person, Request::AgentStop { tree_id: "t".into(), handle: "sam".into(), tree_subtree: false }));
    let result = rx.recv_timeout(HANG_GUARD);
    let alive = terminal.try_wait().unwrap().is_none();
    drop(terminal.stdin.take());
    terminal.wait().unwrap();
    worker.join().unwrap();
    assert!(stop.join().unwrap().ok);
    assert!(alive);
    assert_eq!(result.unwrap(), State::Cancelled);
}
