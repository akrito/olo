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
