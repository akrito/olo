use super::*;
use crate::ownership::{Change, Mode, managed::{Run, Writer}};
use std::{fs, io::{ErrorKind, Write}, os::unix::{fs::{MetadataExt, PermissionsExt, symlink}, net::{UnixListener, UnixStream}}};

fn run(account: Target<'_>) -> Run {
    Run { provider: account.provider, generation: account.generation, id: account.id.into(), operation: "0123456789abcdef".into() }
}

fn replace(path: &Path, auth: &Value) {
    write_private(path, &serde_json::to_vec(auth).unwrap()).unwrap();
}

#[test]
#[ignore = "live: a writer interrupted before and after an isolated pool save"]
fn a_restart_recovers_the_last_rotation_without_replaying_it() {
    if std::env::var_os("POOL_TEST_CASE").is_none() {
        return isolated("native_tests::writer_tests::a_restart_recovers_the_last_rotation_without_replaying_it", "default");
    }
    let pool = pool();
    SAM.save(&pool, "sam", None, codex(), None).unwrap();
    let writer = Writer::open(&pool, run(SAM)).unwrap();
    let change = Change { provider: SAM.provider, generation: 3, id: "back".into(), target: Mode::TokenPool };
    let root = writer.path();
    let auth = root.join("auth.json");
    let receipt = root.join(".revision");
    let first = fs::read(&receipt).unwrap();
    assert_eq!(fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&auth).unwrap().mode() & 0o777, 0o600);
    assert!(matches!(Writer::open(&pool, run(SAM)), Err(Failure::Busy)));
    assert!(change.begin(&pool).is_err());
    let mut renewed = codex();
    renewed["tokens"]["refresh_token"] = "fictional renewal".into();
    replace(&auth, &renewed);
    drop(writer);
    assert!(change.begin(&pool).is_err(), "an interrupted writer lost its hold");
    let writer = Writer::open(&pool, run(SAM)).unwrap();
    assert!(SAM.read(&pool).unwrap().auth == renewed);
    drop(writer);
    // The store was saved, but the receipt rename did not reach disk.
    write_private(&receipt, &first).unwrap();
    let writer = Writer::open(&pool, run(SAM)).unwrap();
    assert_eq!(SAM.read(&pool).unwrap().revision, 2);
    write_private(&receipt, &first).unwrap();
    replace(&auth, &codex());
    assert_eq!(writer.finish(&pool), Err(Failure::Stale));
    assert!(SAM.read(&pool).unwrap().auth == renewed);
    replace(&auth, &renewed);
    writer.finish(&pool).unwrap();
    drop(writer);
    change.begin(&pool).unwrap();
}

#[test]
#[ignore = "live: an incomplete Claude pair and unsafe paths in a private folder"]
fn a_partial_or_linked_sign_in_holds_the_change() {
    if std::env::var_os("POOL_TEST_CASE").is_none() {
        return isolated("native_tests::writer_tests::a_partial_or_linked_sign_in_holds_the_change", "default");
    }
    let pool = pool();
    let (mut creds, profile) = claude();
    ANA.save(&pool, "ana", None, creds.clone(), Some(profile.clone())).unwrap();
    let writer = Writer::open(&pool, run(ANA)).unwrap();
    let auth = writer.path().join(".credentials.json");
    let meta = writer.path().join(".claude.json");
    let personal = std::env::temp_dir().join("personal");
    replace(&personal, &creds);
    creds["claudeAiOauth"]["refreshToken"] = "fictional rotation".into();
    replace(&auth, &creds);
    fs::remove_file(&meta).unwrap();
    assert_eq!(writer.finish(&pool), Err(Failure::Invalid));
    let mut mixed = profile.clone();
    mixed["oauthAccount"]["organizationUuid"] = "other".into();
    replace(&meta, &mixed);
    assert_eq!(writer.finish(&pool), Err(Failure::Invalid));
    replace(&meta, &profile);
    fs::remove_file(&auth).unwrap();
    symlink(&personal, &auth).unwrap();
    assert_eq!(writer.finish(&pool), Err(Failure::Invalid));
    fs::remove_file(&auth).unwrap();
    fs::hard_link(&personal, &auth).unwrap();
    assert_eq!(writer.finish(&pool), Err(Failure::Invalid));
    replace(&auth, &creds);
    fs::set_permissions(&auth, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(writer.finish(&pool), Err(Failure::Invalid));
    assert_eq!(ANA.read(&pool).unwrap().revision, 1);
    assert!(fs::read(&personal).unwrap() == serde_json::to_vec(&claude().0).unwrap());
    replace(&auth, &creds);
    writer.finish(&pool).unwrap();
    assert!(ANA.read(&pool).unwrap().auth == creds);
}

#[test]
#[ignore = "live: a busy pool store and transient or permanent final save failures"]
fn a_final_save_has_one_retry_and_keeps_the_only_good_files() {
    if std::env::var_os("POOL_TEST_CASE").is_none() {
        return isolated("native_tests::writer_tests::a_final_save_has_one_retry_and_keeps_the_only_good_files", "default");
    }
    let pool = pool();
    KIM.save(&pool, "kim", None, agy(), None).unwrap();
    let writer = Writer::open(&pool, run(KIM)).unwrap();
    let auth = writer.path().join(".gemini/antigravity-cli/antigravity-oauth-token");
    let mut next = agy();
    next["token"]["refresh_token"] = "fictional next".into();
    replace(&auth, &next);
    let folder = fs::File::open(olo_xdg::config_dir()).unwrap();
    folder.lock_shared().unwrap();
    assert_eq!(writer.finish(&pool), Err(Failure::Busy));
    drop(folder);
    let held = lock_at(&path().with_extension("lock")).unwrap();
    assert_eq!(writer.finish(&pool), Err(Failure::Busy));
    drop(held);
    let fail = |errors| crate::store::tests::WRITE_ERRORS.with(|v| *v.borrow_mut() = errors);
    fail(vec![ErrorKind::PermissionDenied]);
    assert_eq!(writer.finish(&pool), Err(Failure::Store));
    fail(vec![ErrorKind::Interrupted; 2]);
    assert_eq!(writer.finish(&pool), Err(Failure::Temporary));
    assert!(fs::read(&auth).unwrap() == serde_json::to_vec(&next).unwrap());
    assert_eq!(KIM.read(&pool).unwrap().revision, 1);
    fail(vec![ErrorKind::Interrupted]);
    writer.finish(&pool).unwrap();
    assert!(KIM.read(&pool).unwrap().auth == next);
}

#[test]
#[ignore = "live: only the local daemon can start a managed writer over its private socket"]
fn a_forwarded_request_cannot_install_a_sign_in() {
    let name = "native_tests::writer_tests::a_forwarded_request_cannot_install_a_sign_in";
    let Ok(case) = std::env::var("POOL_TEST_CASE") else {
        for case in ["default", "state", "socket"] {
            isolated(name, case);
        }
        return;
    };
    let root = std::env::temp_dir();
    let addr = root.join("pool.sock");
    let request = json!({"do":"manage","run":run(SAM)});
    let send = |request: &Value| {
        let mut socket = UnixStream::connect(&addr).unwrap();
        writeln!(socket, "{request}").unwrap();
        let line = crate::host::read_said(&socket, HANG_GUARD).unwrap();
        assert!(!line.contains("fictional") && !line.contains("example.invalid"));
        (serde_json::from_str::<Value>(&line).unwrap()["managed"] == "ok", socket)
    };
    if case == "forward" {
        assert!(!send(&request).0, "a forwarding client acquired a writer");
        return;
    }
    let pool = pool();
    SAM.save(&pool, "sam", None, codex(), None).unwrap();
    let daemon = root.join(match case.as_str() {
        "socket" => "named.sock",
        "state" => "own/armadad.sock",
        _ => ".local/state/olo-armada/armadad.sock",
    });
    fs::create_dir_all(daemon.parent().unwrap()).unwrap();
    let _listener = UnixListener::bind(&daemon).unwrap();
    crate::host::serve_at(pool, addr.clone()).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", &format!("store::ownership_tests::{name}")])
        .env("POOL_TEST_CASE", "forward").status().unwrap();
    assert!(status.success());
    let mut extra = request.clone();
    extra["run"]["path"] = "personal".into();
    assert!(!send(&extra).0);
    extra["run"] = request["run"].clone();
    extra["run"]["id"] = "../personal".into();
    assert!(!send(&extra).0);
    assert!(!olo_xdg::config_dir().join("managed").exists());
    let (ok, mut socket) = send(&request);
    assert!(ok);
    socket.write_all(b"F").unwrap();
    assert_eq!(crate::host::read_said(&socket, HANG_GUARD).unwrap(), r#"{"managed":"ok"}"#);
}

#[test]
#[ignore = "live: add and replace through the host's private daemon socket"]
fn adding_or_replacing_does_not_move_a_running_conversation() {
    use std::io::Read;
    if std::env::var_os("POOL_TEST_CASE").is_none() {
        return isolated("native_tests::writer_tests::adding_or_replacing_does_not_move_a_running_conversation", "socket");
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let pool = pool_with_listener(&listener);
    let addr = std::env::temp_dir().join("pool.sock");
    let _daemon = UnixListener::bind(std::env::var_os("OLO_ARMADA_SOCK").unwrap()).unwrap();
    crate::host::serve_at(pool.clone(), addr.clone()).unwrap();
    let send = |request: Value| {
        let mut s = UnixStream::connect(&addr).unwrap();
        s.set_read_timeout(Some(HANG_GUARD)).unwrap();
        writeln!(s, "{request}").unwrap();
        s
    };
    let step = |s: &mut UnixStream, command: &[u8], answer: u8| {
        s.write_all(command).unwrap();
        let mut response = [0];
        s.read_exact(&mut response).unwrap();
        assert_eq!(response, [answer]);
    };
    let end = |mut s: UnixStream| {
        s.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(s.read(&mut [0]).unwrap(), 0);
    };
    let folder = olo_xdg::config_dir().join("managed/agy");
    let token = ".gemini/antigravity-cli/antigravity-oauth-token";
    let stage = |id: &str| folder.join(format!(".login-{id}"));
    let start = |id: &str| send(json!({"do":"login","provider":"agy","operation":id}));
    let login = |id: &str, auth: &Value| {
        let mut s = start(id);
        step(&mut s, b"", b'O');
        let path = stage(id).join(token);
        assert!(!path.exists());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for dir in [path.parent().unwrap(), path.parent().unwrap().parent().unwrap()] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        replace(&path, auth);
        s
    };
    let changing = fs::File::open(olo_xdg::config_dir()).unwrap();
    changing.try_lock().unwrap();
    let mut blocked = start(KIM.id);
    step(&mut blocked, b"", b'N');
    end(blocked);
    drop(changing);
    // A directory where the receipt belongs makes the rename fail.
    // Disconnect before Retry and inspect the home before the next open.
    let failed = "0000000000000010";
    let mut saving = login(failed, &agy());
    let receipt = folder.join(".pending-login");
    fs::create_dir(&receipt).unwrap();
    step(&mut saving, b"C", b'R');
    end(saving);
    let after_failure = stage(failed).exists();
    fs::remove_dir(&receipt).unwrap();
    let mut first = login(KIM.id, &agy());
    assert!(KIM.active(&pool).is_err());
    step(&mut first, b"C", b'A');
    // Drop the connection without acknowledging the save.
    end(first);
    // A crash can leave a second home with no receipt. Clean up only
    // that home, even when the next open needs a pending sign-in.
    let orphan = stage("0000000000000011");
    fs::create_dir_all(orphan.join(token).parent().unwrap()).unwrap();
    replace(&orphan.join(token), &agy());
    let mut lost = start("000000000000000e");
    step(&mut lost, b"", b'R');
    assert_eq!((after_failure, orphan.exists(), stage(KIM.id).join(token).exists()), (false, false, true),
        "folders after a failed receipt write, a crash and a pending save");
    step(&mut lost, b"R", b'A');
    lost.write_all(b"D").unwrap();
    end(lost);
    assert_eq!(KIM.active(&pool).unwrap().revision, 1);
    assert!(KIM.active(&pool).unwrap().auth == agy());
    let mut duplicate = login("0000000000000004", &agy());
    step(&mut duplicate, b"C", b'=');
    end(duplicate);
    let mut run_socket = send(json!({"do":"manage","run":run(KIM)}));
    let saved = |s: &UnixStream| assert_eq!(crate::host::read_said(s, HANG_GUARD).unwrap(), r#"{"managed":"ok"}"#);
    saved(&run_socket);
    let active = folder.join(format!("3-{}", KIM.id));
    let transcript = active.join("kim.txt");
    fs::write(&transcript, "Kim is still working").unwrap();
    let mut rotated = agy();
    rotated["token"]["refresh_token"] = "fictional rotation".into();
    replace(&active.join(token), &rotated);
    let mut live = login("0000000000000005", &agy());
    assert!(KIM.active(&pool).unwrap().auth == rotated);
    step(&mut live, b"C", b'B');
    end(live);
    let standby = Target { id: "0000000000000006", ..KIM };
    let mut ana = agy();
    ana["id_token_email"] = "ana@example.invalid".into();
    ana["token"]["refresh_token"] = "fictional spare".into();
    let mut add = login(standby.id, &ana);
    let held = lock_at(&path().with_extension("lock")).unwrap();
    step(&mut add, b"C", b'R');
    end(add);
    drop(held);
    assert!(standby.read(&pool).is_err());
    assert!(stage(standby.id).join(token).exists());
    let mut retry = start("0000000000000007");
    step(&mut retry, b"", b'R');
    step(&mut retry, b"R", b'A');
    retry.write_all(b"D").unwrap();
    end(retry);
    assert!(!stage(standby.id).exists());
    assert!(standby.active(&pool).is_err());
    assert_eq!(standby.read(&pool).unwrap().revision, 1);
    ana["token"]["refresh_token"] = "fictional replacement".into();
    let mut decline = login("0000000000000008", &ana);
    step(&mut decline, b"C", b'?');
    decline.write_all(b"X").unwrap();
    end(decline);
    let previous = standby.read(&pool).unwrap();
    assert_eq!(previous.revision, 1);
    let mut stale = login("0000000000000009", &ana);
    step(&mut stale, b"C", b'?');
    standby.save(&pool, "another save", Some(&previous), previous.auth.clone(), None).unwrap();
    step(&mut stale, b"Y", b'N');
    end(stale);
    assert!(standby.read(&pool).unwrap().auth == previous.auth);
    let mut changed = login("000000000000000c", &ana);
    step(&mut changed, b"C", b'?');
    replace(&stage("000000000000000c").join(token), &agy());
    step(&mut changed, b"Y", b'N');
    end(changed);
    assert!(standby.read(&pool).unwrap().auth == previous.auth);
    let mut confirm = login("000000000000000a", &ana);
    step(&mut confirm, b"C", b'?');
    step(&mut confirm, b"Y", b'A');
    confirm.write_all(b"D").unwrap();
    end(confirm);
    assert!(standby.read(&pool).unwrap().auth == ana);
    assert_eq!(standby.read(&pool).unwrap().revision, 3);
    assert!(KIM.active(&pool).unwrap().auth == rotated);
    assert_eq!(fs::read_to_string(transcript).unwrap(), "Kim is still working");
    run_socket.write_all(b"F").unwrap();
    saved(&run_socket);
    end(run_socket);
    let mut incomplete = start("000000000000000b");
    step(&mut incomplete, b"", b'O');
    step(&mut incomplete, b"C", b'N');
    end(incomplete);
    assert!(!stage("000000000000000b").exists());
    let operation = "000000000000000d";
    let mut claude_login = send(json!({"do":"login","provider":"claude","operation":operation}));
    step(&mut claude_login, b"", b'O');
    let claude_home = olo_xdg::config_dir().join("managed/claude").join(format!(".login-{operation}")).join(".claude");
    let (auth, mut info) = claude();
    info["oauthAccount"]["organizationUuid"] = "another".into();
    replace(&claude_home.join(".credentials.json"), &auth);
    replace(&claude_home.join(".claude.json"), &info);
    step(&mut claude_login, b"C", b'N');
    end(claude_login);
    assert!(Target { id: operation, ..ANA }.read(&pool).is_err());
    let mut codex_login = send(json!({"do":"login","provider":"codex","operation":operation}));
    step(&mut codex_login, b"", b'O');
    let codex_home = olo_xdg::config_dir().join("managed/codex").join(format!(".login-{operation}")).join(".codex");
    replace(&codex_home.join("auth.json"), &codex());
    step(&mut codex_login, b"C", b'A');
    codex_login.write_all(b"D").unwrap();
    end(codex_login);
    assert!(Target { id: operation, ..SAM }.active(&pool).unwrap().auth == codex());
    listener.set_nonblocking(true).unwrap();
    assert!(matches!(listener.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock));
}
