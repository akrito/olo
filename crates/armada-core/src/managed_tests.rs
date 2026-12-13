use super::*;
use std::{os::unix::net::UnixListener, process::Stdio, time::Duration};

const HANG_GUARD: Duration = Duration::from_secs(75);

fn private(name: &str) -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("MANAGED_TEST_ROOT") {
        let root = PathBuf::from(root);
        assert_eq!(root, std::env::temp_dir());
        return Some(root);
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut child = olo_armada_proto::fds::command(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", &format!("pool::managed::tests::{name}")])
        .env_clear()
        .env("TMPDIR", root).env("MANAGED_TEST_ROOT", root)
        .env("HOME", root.join("home")).env("CODEX_HOME", root.join("home/codex")).env("CLAUDE_CONFIG_DIR", root.join("home/claude"))
        .env("OLO_ARMADA_STATE_DIR", root.join("state")).env("OLO_ARMADA_SOCK", root.join("daemon"))
        .env("XDG_RUNTIME_DIR", root.join("run")).env("PATH", "/bin")
        .env("OPENAI_API_KEY", "fictional").env("HTTPS_PROXY", format!("http://{}", proxy.local_addr().unwrap()))
        .stdout(Stdio::piped()).spawn().unwrap();
    let guard = std::time::Instant::now() + HANG_GUARD;
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= guard {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{name} exceeded the 75 s hang guard");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let result = child.wait_with_output().unwrap();
    let log = String::from_utf8_lossy(&result.stdout);
    assert!(result.status.success() && log.contains("1 passed"), "{name} did not pass in the child: {log}");
    None
}

fn config(dir: &Path) -> PtySpawnConfig {
    PtySpawnConfig {
        argv: vec!["/bin/sh".into(), "stand-in".into(), "--no-daemon".into()],
        cwd: dir.into(), cols: 80, rows: 24, env: [("HOME".to_owned(), dir.join("home").to_str().unwrap().to_owned()),
            ("OLO_ARMADA_SOCK".into(), dir.join("daemon").to_str().unwrap().to_owned()),
            ("PROJECT".into(), "Studio".into())].into(),
        env_strip: vec![], allow_token_pool: true, init: None, supervise: None,
        run: 1, personal: false, inherit: Inherit::Allowlisted, job: None, gate: None,
    }
}

#[test]
#[ignore = "live: three stand-in programs with private settings, skills and transcripts"]
fn each_program_uses_its_own_root_without_resuming() {
    let Some(dir) = private("each_program_uses_its_own_root_without_resuming") else { return };
    fs::write(dir.join("stand-in"), r#"set -eu
test "$PROJECT" = Studio
test "$OLO_ARMADA_SOCK" = "$PWD/daemon"
test -z "${HTTPS_PROXY:-}${OPENAI_API_KEY:-}"
case "$KIND" in
    claude) root=$CLAUDE_CONFIG_DIR ;;
    codex) root=$CODEX_HOME
        test "$1" = --no-daemon
        test "$2" = -c
        test "$3" = 'cli_auth_credentials_store="file"' ;;
    agy) root=$HOME
        test "$OLO_ARMADA_QUOTA_BUCKET" = studio
        test "$DBUS_SESSION_BUS_ADDRESS" = unix:path=/dev/null
        test -f "$root/.agents/skills/olo-agent-armada/SKILL.md" ;;
esac
test "$root" = "$PWD/$KIND"
if test "$KIND" != agy; then test -f "$root/skills/olo-agent-armada/SKILL.md"; fi
"#).unwrap();
    let home = dir.join("home");
    let old = Store::of(&home, "/studio", &Default::default(), &dir);
    for cli in super::super::PROGRAMS {
        let mut store = old.clone();
        let root = dir.join(cli.as_str());
        let mut cfg = config(&dir);
        cfg.env.insert("KIND".into(), cli.as_str().into());
        cfg.env.insert("OLO_ARMADA_QUOTA_BUCKET".into(), "other".into());
        configure(cli, &root, &mut cfg, &mut store, &[skills::ARMADA], Some("studio")).unwrap();
        if cli != CliKind::Antigravity {
            assert!(!cfg.env.contains_key("OLO_ARMADA_QUOTA_BUCKET"));
        }
        let child = olo_armada_pty::SpawnedPty::spawn(&cfg).unwrap();
        let mut status = 0;
        // SAFETY: this test owns the child and status is writable.
        assert_eq!(unsafe { libc::waitpid(child.pid, &mut status, 0) }, child.pid);
        assert_eq!(status, 0, "{cli:?} received the wrong environment or arguments");
        let record = match cli {
            CliKind::Claude => root.join("projects/-studio/sam.jsonl"),
            CliKind::Codex => root.join("sessions/rollout-sam.jsonl"),
            CliKind::Antigravity => root.join(".gemini/antigravity-cli/conversations/sam.db"),
            _ => unreachable!(),
        };
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        fs::write(&record, "fictional transcript").unwrap();
        let probe = |store| crate::harness::probe_conversation(cli, store, "/studio", "sam").transcript_path;
        assert_eq!(probe(&store), Some(record));
        assert_eq!(probe(&old), None);
        for key in ["CODEX_HOME", "CLAUDE_CONFIG_DIR", "HTTPS_PROXY", "ANTHROPIC_AUTH_TOKEN", "GOOGLE_APPLICATION_CREDENTIALS"] {
            let mut changed = config(&dir);
            changed.env.insert(key.into(), "fictional".into());
            assert_eq!(configure(cli, &root, &mut changed, &mut store, &[], None), Err(Override));
        }
        for flag in ["resume", "fork", "-prompt", "--resume", "-r", "--remote=other", "--profile=other", "--config=forced_chatgpt_workspace_id=other"] {
            let mut changed = config(&dir);
            changed.argv.push(flag.into());
            assert_eq!(configure(cli, &root, &mut changed, &mut store, &[], None), Err(Override));
        }
    }
}

#[test]
#[ignore = "live: a private writer waits on its own stand-in and wakes on exit"]
fn a_personal_writer_can_finish_before_the_last_save() {
    let Some(dir) = private("a_personal_writer_can_finish_before_the_last_save") else { return };
    let home = dir.join("home");
    let selection = Selection { cli: CliKind::Codex, generation: 7, id: "0000000000000001", operation: "0000000000000002" };
    let addr = dir.join("pool");
    let listener = UnixListener::bind(&addr).unwrap();
    let pool = PoolAt::Named(addr);
    let root = selection.root(&pool, &home).unwrap();
    fs::create_dir_all(&root).unwrap();
    let config_file = root.join("config.toml");
    let original = "[tui]\nstatus_line = ['model']\n";
    fs::write(&config_file, original).unwrap();
    let path = root.join("auth.json");
    fs::write(&path, "start").unwrap();
    let (seen, observe) = mpsc::channel();
    let peer = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let mut line = String::new();
        BufReader::new(&socket).read_line(&mut line).unwrap();
        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["do"], "manage");
        assert_eq!(request["run"]["generation"], 7);
        assert!(!line.contains("auth.json") && !line.contains("home"));
        let mut replaced = false;
        let mut wrote = false;
        loop {
            writeln!(socket, r#"{{"managed":"ok"}}"#).unwrap();
            let mut command = [0];
            socket.read_exact(&mut command).unwrap();
            let observed = fs::read(&path).unwrap();
            if command[0] == b'F' {
                writeln!(socket, r#"{{"managed":"ok"}}"#).unwrap();
                return observed == b"last";
            }
            if !wrote && observed == b"written" {
                seen.send("write").unwrap();
                wrote = true;
            }
            if !replaced && observed == b"replaced" {
                seen.send("rename").unwrap();
                replaced = true;
            }
        }
    });
    let launch = Launch { selection, pool: &pool, home: &home, carried: &[], workspace: None, bucket: None };
    let mut cfg = config(&dir);
    cfg.init = Some(dir.join("oa"));
    let mut store = Store::of(&home, "/studio", &cfg.env, &dir);
    let (tx, rx) = mpsc::channel();
    let (ids, pids) = mpsc::channel();
    let mut active = olo_armada_proto::fds::command("/bin/sh").args(["-c", "echo ready; read line"])
        .env("CODEX_HOME", &root).stdout(Stdio::piped()).stdin(Stdio::piped()).spawn().unwrap();
    let mut ready = String::new();
    BufReader::new(active.stdout.take().unwrap()).read_line(&mut ready).unwrap();
    assert_eq!(ready, "ready\n");
    ids.send(vec![active.id() as i32]).unwrap();
    let release = ids.clone();
    let held = config_file.clone();
    let before = thread::spawn(move || {
        assert_eq!(rx.recv_timeout(HANG_GUARD).unwrap(), Waiting);
        let during = fs::read_to_string(held).unwrap();
        writeln!(active.stdin.take().unwrap(), "end").unwrap();
        assert!(active.wait().unwrap().success());
        release.send(vec![]).unwrap();
        (rx, during)
    });
    let install = |root: &Path, program: &Path| settings::edit(CliKind::Codex, root, Some(program));
    let session = launch.prepare_with(&mut cfg, &mut store, Cancel::new().unwrap(), move |s| tx.send(s).unwrap(), install, move || pids.recv_timeout(HANG_GUARD).map_err(|_| Uncertain)).unwrap();
    let (rx, during) = before.join().unwrap();
    assert!(fs::read_to_string(config_file).unwrap().contains("five-hour-limit"));
    let next = || rx.recv_timeout(HANG_GUARD).expect("no writer event");
    assert_eq!(next(), State::Reconciled);
    assert_eq!(next(), Saved);
    fs::write(root.join("auth.json"), "written").unwrap();
    assert_eq!(observe.recv_timeout(HANG_GUARD).unwrap(), "write");
    fs::write(dir.join("replacement"), "replaced").unwrap();
    fs::rename(dir.join("replacement"), root.join("auth.json")).unwrap();
    assert_eq!(observe.recv_timeout(HANG_GUARD).unwrap(), "rename");
    let terminal = |folder: &Path| olo_armada_proto::fds::command("/bin/sh").args(["-c", "read line && printf last > \"$CODEX_HOME/auth.json\""])
        .env("CODEX_HOME", folder).env("OTHER_CODEX_HOME", &root).stdin(Stdio::piped()).spawn().unwrap();
    let mut unrelated = terminal(&home);
    let mut writer = terminal(&root);
    ids.send(vec![unrelated.id() as i32, writer.id() as i32]).unwrap();
    let done = thread::spawn(move || session.finish());
    let waiting = loop {
        match rx.recv_timeout(HANG_GUARD) {
            Ok(Saved) => continue,
            event => break event.ok(),
        }
    };
    writeln!(writer.stdin.take().unwrap(), "end").unwrap();
    assert!(writer.wait().unwrap().success());
    let _ = ids.send(vec![unrelated.id() as i32]);
    let result = done.join().unwrap();
    assert!(unrelated.try_wait().unwrap().is_none());
    drop(unrelated.stdin.take());
    unrelated.wait().unwrap();
    assert!(peer.join().unwrap(), "the change ran before the writer finished");
    assert_eq!(during, original, "changed the settings of a live run");
    assert_eq!(waiting, Some(Waiting));
    assert_eq!(result, Ok(()));
}

#[test]
#[ignore = "live: losing the daemon session leaves recovery to the next daemon"]
fn disconnect_is_not_a_successful_final_save() {
    let Some(dir) = private("disconnect_is_not_a_successful_final_save") else { return };
    let home = dir.join("home");
    let socket = dir.join("pool");
    let listener = UnixListener::bind(&socket).unwrap();
    let pool = PoolAt::Named(socket);
    let selection = Selection { cli: CliKind::Claude, generation: 1, id: "0000000000000001", operation: "0000000000000002" };
    fs::create_dir_all(selection.root(&pool, &home).unwrap()).unwrap();
    let peer = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(HANG_GUARD)).unwrap();
        BufReader::new(&socket).read_line(&mut String::new()).unwrap();
        loop {
            writeln!(socket, r#"{{"managed":"ok"}}"#).unwrap();
            let mut command = [0];
            if socket.read(&mut command).unwrap() == 0 {
                break;
            }
            assert_ne!(command, [b'F'], "a lost session released a writer");
        }
    });
    let mut cfg = config(&dir);
    cfg.init = Some(dir.join("oa"));
    let mut store = Store::of(&home, "/studio", &cfg.env, &dir);
    let launch = Launch { selection, pool: &pool, home: &home, carried: &[], workspace: None, bucket: None };
    let install = |root: &Path, program: &Path| settings::edit(CliKind::Claude, root, Some(program));
    let session = launch.prepare_with(&mut cfg, &mut store, Cancel::new().unwrap(), |_| {}, install, || Ok(Vec::new())).unwrap();
    drop(session);
    peer.join().unwrap();
}

#[test]
#[ignore = "live: managed settings only, in a private home"]
fn status_first_preserves_settings_across_upgrade_and_undo() {
    let Some(dir) = private("status_first_preserves_settings_across_upgrade_and_undo") else { return };
    let root = dir.join("managed");
    let agy = root.join(".gemini/antigravity-cli");
    fs::create_dir_all(&agy).unwrap();
    let daemon = dir.join("Sam's daemon");
    let install = |cli| settings::edit(cli, &root, Some(&daemon)).unwrap();
    let file = root.join("config.toml");
    install(CliKind::Codex);
    assert!(!file.exists());
    let old = "# studio\n[tui]\nstatus_line = ['model','weekly-limit','git-branch','weekly-limit'] # sam\n";
    fs::write(&file, old).unwrap();
    install(CliKind::Codex);
    let read = || fs::read_to_string(&file).unwrap();
    let items = || read().parse::<toml::Table>().unwrap()["tui"]["status_line"].clone();
    let value = |list: &[&str]| toml::Value::try_from(list).unwrap();
    assert_eq!(items(), value(&["five-hour-limit", "weekly-limit", "model", "git-branch"]));
    assert!(read().starts_with("# studio\n") && read().ends_with("# sam\n"));
    let inode = fs::metadata(&file).unwrap().ino();
    install(CliKind::Codex);
    assert_eq!(fs::metadata(&file).unwrap().ino(), inode);
    settings::edit(CliKind::Codex, &root, None).unwrap();
    assert_eq!(items(), value(&["model", "weekly-limit", "git-branch", "weekly-limit"]));

    for (cli, folder) in [(CliKind::Claude, &root), (CliKind::Antigravity, &agy)] {
        let path = folder.join("settings.json");
        let mut original = json!({"statusLine":{"command":"studio","padding":2}, "other":"sam"});
        if cli == CliKind::Antigravity {
            original["statusLine"]["type"] = json!("kept");
            original["usageIndicators"] = json!(["quota","context","reset"]);
            original["trustedWorkspaces"] = json!(["/studio"]);
        }
        fs::write(&path, original.to_string()).unwrap();
        let read = || serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap();
        install(cli);
        use crate::engine::status::{Trusted, approved};
        let (stream, _other) = UnixStream::pair().unwrap();
        let peer = crate::engine::status::daemon(&stream).unwrap();
        let consent = Trusted::new(&root, "studio");
        assert_eq!(approved(&peer, cli, &root, &consent.0).as_deref(), Some("studio"));
        assert!(approved(&peer, cli, &root, &Trusted::new(&root, "ana").0).is_none());
        assert!(approved(&peer, cli, &root, &Trusted::new(&dir, "studio").0).is_none());
        let first = read();
        let line = &first["statusLine"];
        assert_eq!(line["padding"], 2);
        assert_eq!(line["type"], if cli == CliKind::Claude { "command" } else { "kept" });
        assert!(line["command"].as_str().unwrap().contains("hook quota-v1"));
        if cli == CliKind::Antigravity {
            assert_eq!(first["usageIndicators"], json!(["context"]));
            assert_eq!(first["trustedWorkspaces"], original["trustedWorkspaces"]);
        }
        settings::edit(cli, &root, Some(&dir.join("new"))).unwrap();
        let mut updated = read();
        assert_ne!(updated["statusLine"]["command"], line["command"]);
        updated["other"] = json!("ana");
        fs::write(&path, updated.to_string()).unwrap();
        settings::edit(cli, &root, None).unwrap();
        original["other"] = json!("ana");
        assert_eq!(read(), original);
        install(cli);
        let mut edited = read();
        edited["statusLine"]["command"] = json!("kim");
        fs::write(&path, edited.to_string()).unwrap();
        assert_eq!(settings::edit(cli, &root, Some(&daemon)), Err(State::SettingsChanged));
        settings::edit(cli, &root, None).unwrap();
        assert_eq!(read()["statusLine"]["command"], "kim");
    }
}

#[test]
#[ignore = "live: unsafe files and overrides in a private home"]
fn a_settings_override_cannot_replace_the_status_helper() {
    let Some(dir) = private("a_settings_override_cannot_replace_the_status_helper") else { return };
    let root = dir.join("managed");
    fs::create_dir(&root).unwrap();
    let path = root.join("settings.json");
    let other = dir.join("other");
    fs::write(&other, "{}").unwrap();
    let edit = || settings::edit(CliKind::Claude, &root, Some(&dir.join("oa")));
    std::os::unix::fs::symlink(&other, &path).unwrap();
    assert!(edit().is_err());
    fs::remove_file(&path).unwrap();
    fs::hard_link(&other, &path).unwrap();
    assert!(edit().is_err());
    assert_eq!(fs::read_to_string(other).unwrap(), "{}");
    let args = |raw: &[&str]| raw.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    for flags in [&["claude","--settings","project"][..], &["claude",r#"--settings={"statusLine":{"command":"kim"}}"#],
                  &["claude","--settings={}","--settings={}"]] {
        assert!(settings::check(CliKind::Claude, &args(flags), None).is_err());
    }
    assert!(settings::check(CliKind::Codex, &args(&["codex","-c",r#""tui".status_line=[]"#]), None).is_err());
    let (flags, _, _) = crate::engine::hooks::claude_flags_with_hooks(&[], "fictional", true);
    let mut argv = args(&["claude"]);
    argv.extend(flags);
    settings::check(CliKind::Claude, &argv, None).unwrap();
    let argv = args(&["agy","--settings","workspace"]);
    assert!(settings::check(CliKind::Antigravity, &argv, None).is_err());
    settings::check(CliKind::Antigravity, &argv, Some(Path::new("workspace"))).unwrap();
}

#[test]
#[ignore = "live: retry a failed settings write in a private home"]
fn a_failed_write_keeps_the_original_until_recovery() {
    let Some(dir) = private("a_failed_write_keeps_the_original_until_recovery") else { return };
    let root = dir.join("managed");
    fs::create_dir(&root).unwrap();
    let file = root.join("settings.json");
    let edit = || settings::edit(CliKind::Claude, &root, Some(&dir.join("oa")));
    let large = json!({"other":"x".repeat((256 << 10)-32)}).to_string();
    fs::write(&file, &large).unwrap();
    assert!(edit().is_err());
    assert!(fs::read_to_string(&file).unwrap() == large);
    // A person edited the affected key after the receipt, before a retry.
    fs::write(&file, r#"{"statusLine":{"command":"ana"}}"#).unwrap();
    assert_eq!(edit(), Err(State::SettingsChanged));
    fs::write(&file, r#"{"other":"sam"}"#).unwrap();
    edit().unwrap();
    settings::edit(CliKind::Claude, &root, None).unwrap();
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&fs::read(file).unwrap()).unwrap(), json!({"other":"sam"}));
}

use crate::engine::check::{Checks, Failure, Target, Trigger};

fn target() -> Target {
    Target {
        program: CliKind::Antigravity, version: "1.5.30".into(), generation: 3, account: "0000000000000006".into(), sign_in: 1, buckets: vec!["studio".into()],
    }
}

fn check_program(dir: &Path, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = dir.join("agy");
    let start = r#"#!/usr/bin/python3 -I
import os, sys, socket
from pathlib import Path
assert sys.argv[1:] == ["usage", "--json"]
assert os.getcwd() == os.environ["HOME"]
assert os.environ["TMPDIR"] == os.getcwd() + "/tmp"
assert os.environ["DBUS_SESSION_BUS_ADDRESS"] == "unix:path=/dev/null"
assert not {"OLO_ARMADA_SOCK", "OPENAI_API_KEY", "HTTPS_PROXY", "CLAUDE_CONFIG_DIR", "CODEX_HOME"} & os.environ.keys()
"#;
    fs::write(&bin, format!("{start}{script}\n")).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    bin
}

fn check_host(dir: &Path, attempts: usize, held: bool) -> thread::JoinHandle<()> {
    let listener = UnixListener::bind(dir.join("pool.sock")).unwrap();
    let home = dir.join("managed/agy/.check-3-0000000000000006");
    thread::spawn(move || {
        for _ in 0..attempts {
            let (mut s, _) = listener.accept().unwrap();
            s.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let mut line = String::new();
            BufReader::new(&s).read_line(&mut line).unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["do"], "check");
            assert_eq!(request["run"]["id"], "0000000000000006");
            assert_eq!(request["run"].as_object().unwrap().len(), 4);
            fs::create_dir_all(home.join("tmp")).unwrap();
            let reply = |s: &mut UnixStream, state| writeln!(s, "{}", json!({"managed":state})).unwrap();
            let command = |s: &mut UnixStream, expected| {
                let mut byte = [0];
                s.read_exact(&mut byte).unwrap();
                assert_eq!(byte, [expected]);
            };
            reply(&mut s, "ok");
            command(&mut s, b'S');
            let pid = || fs::read_to_string(home.join("renewed")).unwrap().parse::<i32>().unwrap();
            if held {
                assert!(process(pid()).is_ok(), "the private program ended before its save");
            }
            reply(&mut s, "busy");
            command(&mut s, b'S');
            reply(&mut s, "ok");
            command(&mut s, b'F');
            if held {
                assert_eq!(process(pid()).unwrap_err().raw_os_error(), Some(libc::ESRCH));
            }
            fs::remove_dir_all(&home).unwrap();
            reply(&mut s, "ok");
        }
    })
}

#[test]
#[ignore = "live: an on-demand check against a private pool and an invented usage service"]
fn only_the_requested_program_reports_native_usage() {
    let Some(dir) = private("only_the_requested_program_reports_native_usage") else { return };
    let mock = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    mock.set_nonblocking(true).unwrap();
    let bin = check_program(&dir, &format!(r#"
s = socket.create_connection(("127.0.0.1", {}))
s.sendall(b"sam")
print('{{"groups":[{{"name":"fictional private line","buckets":[{{"id":"studio","remaining_fraction":0.04}}]}}]}}')
"#, mock.local_addr().unwrap().port()));
    let socket = dir.join("pool.sock");
    let pool = PoolAt::Named(socket.clone());
    let stop = Cancel::new().unwrap();
    let run = |t: &Target| t.run(&pool, &dir, &bin, &stop, &|| Ok(Vec::new()), &|_, _| Duration::ZERO);
    let mut t = target();
    assert!(matches!(run(&t), Err(Failure::Unavailable)));
    assert!(!dir.join("managed").exists());
    assert!(!dir.join("pool.accounts").exists());
    assert!(mock.accept().is_err());
    fs::write(dir.join("pool.accounts"), b"fixture").unwrap();
    for program in [CliKind::Codex, CliKind::Claude, CliKind::Pi] {
        assert!(matches!(run(&Target { program, ..t.clone() }), Err(Failure::Unavailable)));
    }
    for version in ["", "1.5.21", "1.5.27", "unknown"] {
        assert!(matches!(run(&Target { version: version.into(), ..t.clone() }), Err(Failure::Unavailable)));
    }
    let checks = Checks::default();
    assert!(checks.request(t.clone(), Trigger::UnknownCandidate));
    assert!(checks.take().is_some());
    assert!(!checks.request(t.clone(), Trigger::Disagreement));
    assert!(checks.take().is_none());
    let old = UnixListener::bind(&socket).unwrap();
    let host = thread::spawn(move || {
        for response in ["busy", "recover", "unsupported"] {
            let (mut s, _) = old.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&s).read_line(&mut line).unwrap();
            assert!(line.contains("\"check\""));
            writeln!(s, "{}", json!({"managed":response})).unwrap();
            if response == "recover" {
                let mut command = [0];
                s.read_exact(&mut command).unwrap();
                assert_eq!(command, [b'F']);
                writeln!(s, "{}", json!({"managed":"ok"})).unwrap();
            }
        }
    });
    assert!(matches!(run(&t), Err(Failure::Writer(State::Busy))));
    checks.done(true);
    assert!(checks.take().is_some());
    assert!(matches!(run(&t), Err(Failure::Writer(State::Retry))));
    checks.done(false);
    host.join().unwrap();
    fs::remove_file(socket).unwrap();
    assert!(mock.accept().is_err());
    let host = check_host(&dir, 4, false);
    let db = crate::Db::open(dir.join("quota")).unwrap();
    let observe = |t: &Target, reading: crate::engine::check::Reading| {
        reading.record(t, &db, crate::db::quota::Clock { since: 0, now: i64::MAX }, false).unwrap()
    };
    for trigger in [Trigger::Missing, Trigger::StaleBoundary, Trigger::Reset] {
        assert!(checks.request(t.clone(), trigger));
        let reading = run(&checks.take().unwrap()).unwrap();
        checks.done(false);
        match trigger {
            Trigger::Missing => t.generation += 1,
            Trigger::StaleBoundary => t.sign_in += 1,
            _ => t.buckets.push("team".into()),
        }
        assert!(observe(&t, reading).is_none(), "a late reading survived the change");
        t = target();
    }
    let result = observe(&t, run(&t).unwrap()).unwrap();
    assert_eq!(result.action, crate::db::quota::Action::Pause);
    assert_eq!(result.lowest.unwrap().remaining, 4.);
    host.join().unwrap();
    for _ in 0..4 {
        let (mut client, _) = mock.accept().unwrap();
        let mut marker = [0; 3];
        client.read_exact(&mut marker).unwrap();
        assert_eq!(marker, *b"sam");
    }
    assert!(mock.accept().is_err());
    drop(db);
    for entry in fs::read_dir(&dir).unwrap().flatten() {
        if entry.file_name().as_encoded_bytes().starts_with(b"quota") && entry.path().is_file() {
            assert!(!String::from_utf8_lossy(&fs::read(entry.path()).unwrap()).contains("fictional private line"));
        }
    }
}

#[test]
#[ignore = "live: injected deadline, cancellation and oversized output from a private program"]
fn a_check_saves_before_stop_and_only_timeout_retries() {
    let Some(dir) = private("a_check_saves_before_stop_and_only_timeout_retries") else { return };
    fs::write(dir.join("pool.accounts"), b"fixture").unwrap();
    let pool = PoolAt::Named(dir.join("pool.sock"));
    let host = check_host(&dir, 4, true);
    for reason in [Failure::Timeout, Failure::Writer(State::Cancelled), Failure::Unknown] {
        let count = if reason == Failure::Unknown { 1_048_577 } else { 1 };
        let bin = check_program(&dir, &format!(r#"
Path("renewed").write_text(str(os.getpid()))
print("x" * {count}, flush=True)
sys.stdin.readline()
"#));
        let stop = Cancel::new().unwrap();
        let elapsed = |_: std::time::Instant, n| {
            if n > 0 {
                if reason == Failure::Timeout { return Duration::from_secs(30) }
                if reason == Failure::Writer(State::Cancelled) { stop.cancel() }
            }
            Duration::ZERO
        };
        let result = target().run(&pool, &dir, &bin, &stop, &|| Ok(Vec::new()), &elapsed);
        assert_eq!(result.err(), Some(reason));
    }
    host.join().unwrap();
}
