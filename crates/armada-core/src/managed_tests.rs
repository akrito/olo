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
    let status = olo_armada_proto::fds::command(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", &format!("pool::managed::tests::{name}")])
        .env_clear()
        .env("TMPDIR", root).env("MANAGED_TEST_ROOT", root)
        .env("HOME", root.join("home")).env("CODEX_HOME", root.join("home/codex")).env("CLAUDE_CONFIG_DIR", root.join("home/claude"))
        .env("OLO_ARMADA_STATE_DIR", root.join("state")).env("OLO_ARMADA_SOCK", root.join("daemon"))
        .env("XDG_RUNTIME_DIR", root.join("run")).env("PATH", "/bin")
        .env("OPENAI_API_KEY", "fictional").env("HTTPS_PROXY", format!("http://{}", proxy.local_addr().unwrap()))
        .status().unwrap();
    assert!(status.success());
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
        configure(cli, &root, &mut cfg, &mut store, &[skills::ARMADA]).unwrap();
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
            assert_eq!(configure(cli, &root, &mut changed, &mut store, &[]), Err(Override));
        }
        for flag in ["resume", "fork", "-prompt", "--resume", "-r", "--remote=other", "--profile=other", "--config=forced_chatgpt_workspace_id=other"] {
            let mut changed = config(&dir);
            changed.argv.push(flag.into());
            assert_eq!(configure(cli, &root, &mut changed, &mut store, &[]), Err(Override));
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
    let launch = Launch { selection, pool: &pool, home: &home, carried: &[] };
    let mut cfg = config(&dir);
    let mut store = Store::of(&home, "/studio", &cfg.env, &dir);
    let (tx, rx) = mpsc::channel();
    let (ids, pids) = mpsc::channel();
    ids.send(vec![]).unwrap();
    let session = launch.prepare_with(&mut cfg, &mut store, Cancel::new().unwrap(), move |s| tx.send(s).unwrap(), move || pids.recv_timeout(HANG_GUARD).map_err(|_| Uncertain)).unwrap();
    let next = || rx.recv_timeout(HANG_GUARD).expect("no writer event");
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
    let mut store = Store::of(&home, "/studio", &cfg.env, &dir);
    let launch = Launch { selection, pool: &pool, home: &home, carried: &[] };
    let session = launch.prepare_with(&mut cfg, &mut store, Cancel::new().unwrap(), |_| {}, || Ok(Vec::new())).unwrap();
    drop(session);
    peer.join().unwrap();
}
