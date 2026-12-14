//! These tests run in a child because the host and its launchers share
//! one account directory for the life of each process.
use super::*;
use crate::{
    gateway::Shared,
    upstream::{self, Upstreams},
};
use std::sync::Arc;

#[path = "native_tests.rs"]
mod native_tests;

const HANG_GUARD: Duration = Duration::from_secs(75);

fn run_child(command: &mut std::process::Command, name: &str) {
    use std::io::{Read, Seek};

    // A long panic can fill a pipe while the parent waits for exit.
    let dir = command.get_current_dir().map(Path::to_owned).unwrap_or_else(crate::test_dir::root);
    let mut output = tempfile::tempfile_in(dir).unwrap();
    let mut child = command.stdout(output.try_clone().unwrap()).spawn().unwrap();
    let guard = std::time::Instant::now() + HANG_GUARD;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() >= guard {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{name} exceeded the 75 s hang guard");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    output.rewind().unwrap();
    let mut bytes = Vec::new();
    output.read_to_end(&mut bytes).unwrap();
    let log = String::from_utf8_lossy(&bytes);
    assert!(status.success() && log.contains("test result: ok. 1 passed;"), "{name} failed in the child: {log}");
}

fn isolated(name: &str, case: &str) {
    let home = crate::test_dir::new("ownership-");
    let root = home.path();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--ignored", "--exact", &format!("store::ownership_tests::{name}")])
        .env_clear()
        .current_dir(root)
        .env("POOL_TEST_CASE", case)
        .env("OLO_ARMADA_STATE_DIR", if case == "default" { PathBuf::new() } else { root.join("own") })
        .env("OLO_ARMADA_SOCK", if case == "socket" { root.join("named.sock") } else { PathBuf::new() })
        .env("HOME", root)
        .env("PATH", root.join("bin"))
        .env("TMPDIR", root)
        .env("CODEX_HOME", root.join("codex"))
        .env("CLAUDE_CONFIG_DIR", root.join("claude"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("OLO_POOL_KEYFILE", root.join("key"))
        .env("OLO_POOL_PORT", "0")
        .env("OLO_POOL_PROXY_PORT", "0")
        .env("OLO_POOL_NO_TUNNEL", "1");
    run_child(&mut command, name);
}

#[test]
fn a_sealed_ownership_file_alone_still_needs_the_original_key() {
    let dir = crate::test_dir::new("ownership-");
    let key = dir.path().join("key");
    write_private(&dir.path().join("pool.accounts"), &seal_as(b"OAPN", &[7; 32], b"{}")).unwrap();
    assert!(Store::open_keyed(dir.path().join("pool.vault"), Some(key.clone())).is_err());
    assert!(!key.exists());
}

fn fixture(case: &str) -> Store {
    assert_eq!(std::env::current_dir().unwrap(), std::env::temp_dir());
    assert_eq!(path(), std::env::temp_dir().join("config/olo/pool.vault"));
    let (store, _) = Store::open().unwrap();
    store.save(&Saved::default()).unwrap();
    let file = path().with_file_name("pool.accounts");
    if case != "default" {
        write_private(&crate::clients::manifest_path(), br#"{"accounts_required":true}"#).unwrap();
    }
    if !matches!(case, "default" | "missing") {
        let mut record = serde_json::json!({"mode":"account_pool","generation":2,"parked":["sam"]});
        match case {
            "pending" => record["pending"] = serde_json::json!({"id":"change","phase":"draining","target":"token_pool"}),
            "unknown" => record["mode"] = "later".into(),
            _ => {}
        }
        let program = match case {
            "unknown_program" => "later",
            "agy" => "agy",
            _ => "claude",
        };
        let doc = serde_json::json!({"programs":{(program):record}});
        let mut bytes = seal_as(b"OAPN", &store.key, &serde_json::to_vec(&doc).unwrap());
        if case == "damaged" {
            *bytes.last_mut().unwrap() ^= 1;
        }
        write_private(&file, &bytes).unwrap();
    }
    store
}

#[test]
#[ignore = "live: provider ownership in a private pool and loopback proxy"]
fn only_the_program_that_owns_the_sign_in_can_connect() {
    let Ok(case) = std::env::var("POOL_TEST_CASE") else {
        for case in ["default", "account", "pending", "unknown", "unknown_program", "missing", "damaged", "agy"] {
            isolated("only_the_program_that_owns_the_sign_in_can_connect", case);
        }
        return;
    };
    let store = fixture(&case);
    crate::ownership::start();
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        tokio::time::timeout(HANG_GUARD, check_connections(&case, store)).await.expect("provider test hung");
    });
}

async fn check_connections(case: &str, store: Store) {
    use crate::{
        authority::Authority,
        intercept,
        model::Credential,
        websignin::{Flow, Pages},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let up = Upstreams::fake(&base);
    let shared = Shared::new(Saved::default(), Some(store), up.clone(), || {});
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let credential = Credential { access: "fake".into(), refresh: Some("fake".into()), expires_at: None, account_id: None };
    let proxy = intercept::serve(shared.clone(), Arc::new(Authority::ephemeral()), 0, intercept::Who::Anyone).await.unwrap();
    let pages = Pages { claude: base.clone(), claude_manual_redirect: base.clone(), codex: base.clone(), codex_port: 0 };
    let all = matches!(case, "missing" | "damaged" | "unknown_program");
    let status = shared.hosted_status();
    let view = serde_json::to_value(shared.view(false)).unwrap();
    if case == "default" {
        assert!(status.get("account_pool").is_none() && view.get("account_pool").is_none());
        let remote = Shared::new(Saved::default(), None, up.clone(), || {});
        let mut seen = shared.view(false);
        remote.show(&seen);
        assert!(remote.check_sign_in(Provider::Claude).is_ok());
        seen.account_pool = Some(serde_json::from_value(serde_json::json!({"revision":1,"held":{"claude":"managed"}})).unwrap());
        remote.show(&seen);
        assert!(remote.check_sign_in(Provider::Claude).is_err_and(|why| why.contains("Claude Code")));
        assert!(remote.check_sign_in(Provider::Codex).is_ok());
    } else {
        assert_eq!(status["account_pool"]["revision"], 1);
        assert_eq!(status["account_pool"], view["account_pool"]);
        assert!(!status["account_pool"].to_string().contains("sam"));
    }
    let reason = match case {
        "missing" => Some(("missing", "Restore")),
        "damaged" => Some(("cannot read", "Restore")),
        "pending" => Some(("unfinished", "Resume")),
        "unknown" | "unknown_program" => Some(("does not recognize", "Install")),
        _ => None,
    };
    if let Some((why, repair)) = reason {
        let message = status["account_pool"]["problem"].as_str().unwrap();
        assert!(message.contains(why) && message.contains(repair) && message.contains("Claude Code"), "{case}");
        assert_eq!(message.contains("Codex"), all);
        assert_eq!(message.contains("Antigravity"), all);
    }
    for (p, host) in [(Provider::Claude, "api.anthropic.com"), (Provider::Codex, "chatgpt.com")] {
        let held = all || (p == Provider::Claude && !matches!(case, "default" | "agy"));
        let refresh = upstream::refresh(&client, &up, p, &credential, None);
        tokio::select! {
            result = refresh => assert!(held && matches!(result, Err(upstream::Failure::NotSent(_))), "{case} {p:?}"),
            accepted = listener.accept() => {
                let _connection = accepted.unwrap();
                assert!(!held, "{case} {p:?} opened a renewal connection");
            }
        }
        assert_eq!(crate::signin::spec(p, None, proxy.port(), &|_| None).is_err(), held);
        if held {
            let why = shared.check_sign_in(p).unwrap_err();
            let add = crate::host::answer(&shared, crate::host::Ask::Add { provider: p });
            assert_eq!(add["error"].as_str(), Some(why.as_str()));
            let account = Account::new("sam".into(), "sam".into(), p);
            assert!(crate::capture::capture(&account, &credential, &|_| {}).is_err_and(|e| e == why));
            assert!(crate::clients::point_on_start(p, proxy.port()).is_err());
            assert!(crate::websignin::ManualFlow::begin(p, None, &pages).is_err());
            assert!(crate::import::this_computer(p).found.is_err_and(|e| e.contains(p.client())));
            let refused = async {
                let built = crate::likeness::Built { host: host.into(), method: "GET".into(), target: "/".into(), headers: vec![], body: vec![], alpn: vec![] };
                assert!(matches!(crate::likeness::send(&built, &up).await, Err(crate::likeness::SendError::BeforeSend(e)) if e == why));
                let req = hyper::Request::new(http_body_util::Full::new(bytes::Bytes::new()));
                if p == Provider::Claude {
                    assert!(matches!(shared.exact().send("sam", crate::relay::ClientConn(1), &base, &[], req).await, Err(crate::relay::SendError::Other(e)) if e == why));
                } else {
                    assert!(matches!(crate::relay::upgrade(&base, &[], req).await, Err(crate::relay::SendError::Other(e)) if e == why));
                }
                let code = upstream::Code { code: "fake", verifier: "fake", state: "fake", redirect: &base };
                let credit = crate::model::ResetCredit::default();
                assert!(matches!(upstream::exchange(&client, &up, p, &code).await, Err(upstream::Failure::NotSent(_))));
                assert!(matches!(upstream::usage(&client, &up, p, &credential, None).await, Err(upstream::Failure::NotSent(_))));
                assert!(matches!(upstream::credits(&client, &up, p, &credential, None).await, Err(upstream::Failure::NotSent(_))));
                assert!(matches!(upstream::redeem(&client, &up, p, &credential, None, &credit, "fake", None).await, Err(upstream::Failure::NotSent(_))));
                if p == Provider::Claude {
                    assert!(matches!(upstream::claude_profile(&client, &up, &credential).await, Err(upstream::Failure::NotSent(_))));
                }
            };
            tokio::select! {
                () = refused => {}
                _ = listener.accept() => panic!("{case} {p:?} connected while held"),
            }
        }
        assert_eq!(Flow::begin(p, None, &pages).is_err(), held, "{case} {p:?} sign-in");
        let mut tcp = tokio::net::TcpStream::connect(proxy).await.unwrap();
        tcp.write_all(format!("CONNECT {host}:443 HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes()).await.unwrap();
        let mut status = [0; 12];
        tcp.read_exact(&mut status).await.unwrap();
        assert_eq!(&status, if held { b"HTTP/1.1 403" } else { b"HTTP/1.1 200" }, "{case} {p:?}");
    }
    if case == "agy" || all {
        let mut tcp = tokio::net::TcpStream::connect(proxy).await.unwrap();
        tcp.write_all(b"CONNECT cloudcode-pa.googleapis.com:443 HTTP/1.1\r\n\r\n").await.unwrap();
        let mut status = [0; 12];
        tcp.read_exact(&mut status).await.unwrap();
        assert_eq!(&status, b"HTTP/1.1 403");
        let refused = async {
            assert!(matches!(upstream::agy_profile(&client, &up, &credential, None).await, Err(upstream::Failure::NotSent(_))));
            let quota = upstream::agy_quota_summary(&client, &up, &credential, None).await;
            assert!(matches!(quota.windows, Err(upstream::Failure::NotSent(_))));
            assert!(matches!(quota.credits, Err(upstream::Failure::NotSent(_))));
        };
        tokio::select! {
            () = refused => {}
            _ = listener.accept() => panic!("{case} Antigravity connected while held"),
        }
    }
}

#[test]
#[ignore = "live: change during a stream and a sign-in renewal"]
fn a_change_waits_for_the_stream_and_the_renewed_sign_in() {
    if std::env::var_os("POOL_TEST_CASE").is_none() {
        isolated("a_change_waits_for_the_stream_and_the_renewed_sign_in", "default");
        return;
    }
    let store = fixture("default");
    crate::ownership::start();
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(async {
        tokio::time::timeout(HANG_GUARD, changing(store)).await.expect("ownership change hung");
    });
}

async fn changing(store: Store) {
    use crate::{
        gateway,
        model::{Credential, TEST_TIME},
        ownership::{Change, Mode},
    };
    use axum::{Router, body::Body, routing::post};
    use futures_util::{FutureExt, StreamExt, stream};
    use std::sync::atomic::Ordering::SeqCst;
    use tokio::sync::Notify;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = Upstreams::fake(&format!("http://{}", listener.local_addr().unwrap()));
    let stream_end = Arc::new(Notify::new());
    let refreshing = Arc::new(Notify::new());
    let refreshed = Arc::new(Notify::new());
    let (end, started, done) = (stream_end.clone(), refreshing.clone(), refreshed.clone());
    let fake = Router::new()
        .route(
            "/oauth",
            post(move || async move {
                started.notify_one();
                done.notified().await;
                axum::Json(serde_json::json!({"access_token":"fake renewed", "refresh_token":"fake next", "expires_in":3600}))
            }),
        )
        .fallback(move || async move {
            let head = stream::once(async { Ok::<_, std::io::Error>("first") });
            Body::from_stream(head.chain(stream::once(async move {
                end.notified().await;
                Ok("last")
            })))
        });
    tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });
    let p = Provider::Codex;
    let mut saved = Saved::default();
    TEST_TIME.store(1_900_000_000, SeqCst);
    saved.accounts.push(Account::new("sam".into(), "sam".into(), p));
    saved.credentials.insert("sam".into(), Credential { access: "fake".into(), refresh: Some("fake".into()), expires_at: Some(1_900_003_600), account_id: None });
    store.save(&saved).unwrap();
    let pool = Shared::new(saved, Some(store), up, || {});
    let gateway = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = gateway.local_addr().unwrap();
    let router = gateway::router(pool.clone(), addr.port());
    tokio::spawn(async move { axum::serve(gateway, router).await.unwrap() });
    let url = format!("http://{addr}/codex/v1/responses");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut reply = client.post(&url).body("{}").send().await.unwrap();
    assert!(reply.status().is_success(), "{}", reply.status());
    assert_eq!(reply.chunk().await.unwrap().unwrap(), "first");
    TEST_TIME.store(1_900_003_601, SeqCst);
    let renewing = pool.clone();
    let renewal = tokio::spawn(async move { renewing.renewed("sam", p).await });
    refreshing.notified().await;

    let change = Change { provider: p, generation: 0, target: Mode::AccountPool, id: "first".into() };
    pool.drain.begin();
    assert!(change.begin(&pool).is_err());
    pool.drain.end();
    let locked = lock_within(&path().with_extension("lock"), Duration::ZERO).unwrap();
    assert!(change.begin(&pool).is_err());
    drop(locked);
    let admission = std::fs::File::open(path().parent().unwrap()).unwrap();
    admission.lock_shared().unwrap();
    assert!(change.begin(&pool).is_err(), "an agent was still starting");
    drop(admission);
    assert!(!path().with_file_name("pool.accounts").exists());
    change.begin(&pool).unwrap();
    assert!(crate::clients::accounts_required().unwrap());
    use crate::host::{Ask, answer};
    for ask in [
        Ask::Enable { id: "sam".into(), on: false },
        Ask::Rename { id: "sam".into(), name: "ana".into() },
        Ask::Remove { id: "sam".into() },
        Ask::Client { provider: p, on: true },
        Ask::SignIn { id: "sam".into() },
        Ask::Add { provider: p },
    ] {
        let refused = answer(&pool, ask);
        assert!(refused["error"].as_str().is_some_and(|why| why.contains("unfinished")), "an old client changed a held account");
    }
    assert!(pool.snapshot().account("sam").is_some_and(|a| a.enabled && a.name == "sam"));
    assert_eq!(answer(&pool, Ask::View { running: false })["account_pool_revision"], 1);
    assert!(Change { id: "another".into(), ..change }.begin(&pool).is_err());
    assert!(change.drained().now_or_never().is_none());
    assert!(change.finish(&pool).is_err());
    assert_eq!(client.post(&url).body("{}").send().await.unwrap().status(), 403);
    refreshed.notify_one();
    assert!(renewal.await.unwrap().is_ok());
    assert!(change.drained().now_or_never().is_none(), "ownership changed during the stream");
    stream_end.notify_one();
    assert_eq!(reply.text().await.unwrap(), "last");
    change.drained().await;
    assert!(Change { id: "another".into(), ..change }.finish(&pool).is_err());
    let handover = std::fs::File::open(path().parent().unwrap()).unwrap();
    handover.lock_shared().unwrap();
    assert!(change.finish(&pool).is_err(), "ownership changed during a handover");
    drop(handover);
    change.finish(&pool).unwrap();
    assert!(change.begin(&pool).is_err(), "a stale generation opened another change");
    let (store, kept) = Store::open().unwrap();
    assert!(kept.credentials["sam"].refresh.as_deref() == Some("fake next"));
    let bytes = std::fs::read(path().with_file_name("pool.accounts")).unwrap();
    assert!(bytes.starts_with(b"OAPN\x01"));
    let doc: serde_json::Value = serde_json::from_slice(&store.read_ownership().unwrap().unwrap()).unwrap();
    let row = &doc["programs"]["codex"];
    assert_eq!(row["mode"], "account_pool");
    assert_eq!(row["generation"], 1);
    assert_eq!(row["parked"], serde_json::json!(["sam"]));
    assert!(!doc.to_string().contains("fake"));
}

#[test]
#[ignore = "live: client discovery during an ownership change"]
fn the_watcher_can_find_a_held_client_without_capturing_it() {
    use crate::{
        capture,
        model::Credential,
        ownership::{Change, Mode},
    };
    use std::os::unix::fs::{PermissionsExt, symlink};
    if std::env::var_os("POOL_TEST_CASE").is_none() {
        isolated("the_watcher_can_find_a_held_client_without_capturing_it", "default");
        return;
    }
    let store = fixture("default");
    crate::ownership::start();
    let root = std::env::temp_dir();
    let path = root.join("bin/claude");
    let version = root.join("versions/1.2.3");
    std::fs::create_dir(root.join("bin")).unwrap();
    write_private(&version, b"#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&version, std::fs::Permissions::from_mode(0o700)).unwrap();
    symlink(&version, &path).unwrap();
    let p = Provider::Claude;
    let before = capture::installed(p).unwrap();
    let pool = Shared::new(Saved::default(), Some(store), Upstreams::fake("http://127.0.0.1:0"), || {});
    let change = Change { provider: p, generation: 0, id: "first".into(), target: Mode::AccountPool };
    change.begin(&pool).unwrap();
    let held = capture::installed(p).expect("the watcher lost the installation during the change");
    assert_eq!(held.exe, path);
    assert_eq!(held.stamp, before.stamp);
    change.finish(&pool).unwrap();
    assert_eq!(capture::installed(p).unwrap().version, "1.2.3");
    let credential = Credential { access: "fake".into(), refresh: None, expires_at: None, account_id: None };
    let account = Account::new("sam".into(), "sam".into(), p);
    assert!(capture::capture(&account, &credential, &|_| {}).is_err_and(|e| e.contains("Account Pool")));
}

#[test]
#[ignore = "live: a raw CONNECT stays open across an ownership change"]
fn a_raw_tunnel_uses_the_clients_sign_in_and_does_not_hold_the_change() {
    use crate::{
        authority::Authority,
        intercept::{self, Who},
        ownership::{Change, Mode},
    };
    use futures_util::FutureExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    if std::env::var_os("POOL_TEST_CASE").is_none() {
        isolated("a_raw_tunnel_uses_the_clients_sign_in_and_does_not_hold_the_change", "default");
        return;
    }
    let store = fixture("default");
    crate::ownership::start();
    let exercise = async {
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = upstream.local_addr().unwrap();
        let pool = Shared::new(Saved::default(), Some(store), Upstreams::fake(&format!("http://{addr}")), || {});
        let proxy = intercept::serve(pool.clone(), Arc::new(Authority::ephemeral()), 0, Who::Loopback(addr.port())).await.unwrap();
        let connect = b"CONNECT auth.openai.com:443 HTTP/1.1\r\n\r\n";
        let mut client = tokio::net::TcpStream::connect(proxy).await.unwrap();
        client.write_all(connect).await.unwrap();
        let (mut server, _) = upstream.accept().await.unwrap();
        let ok = b"HTTP/1.1 200 Connection Established\r\n\r\n";
        let mut reply = vec![0; ok.len()];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply.as_slice(), ok);

        let change = Change { provider: Provider::Codex, generation: 0, id: "first".into(), target: Mode::AccountPool };
        change.begin(&pool).unwrap();
        assert!(change.drained().now_or_never().is_some(), "the raw tunnel still holds the ownership change");
        change.finish(&pool).unwrap();
        let mut next = tokio::net::TcpStream::connect(proxy).await.unwrap();
        next.write_all(connect).await.unwrap();
        let mut refused = [0; 12];
        next.read_exact(&mut refused).await.unwrap();
        assert_eq!(&refused, b"HTTP/1.1 403");
        client.write_all(b"a").await.unwrap();
        assert_eq!(server.read_u8().await.unwrap(), b'a');
        server.write_all(b"b").await.unwrap();
        assert_eq!(client.read_u8().await.unwrap(), b'b');
    };
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        tokio::time::timeout(HANG_GUARD, exercise).await.expect("raw tunnel test hung");
    });
}

#[test]
#[ignore = "live: an older ownership reader can still change a different program"]
fn another_program_can_change_without_losing_a_native_record() {
    use crate::ownership::{self, Change, Hold, Mode};
    use serde_json::json;
    if std::env::var_os("POOL_TEST_CASE").is_none() {
        isolated("another_program_can_change_without_losing_a_native_record", "default");
        return;
    }
    let store = fixture("default");
    let native = json!({
        "active": "0000000000000001",
        "records": {"0000000000000001": {
            "revision": 7, "operation": "save-sam",
            "auth": {
                "auth_method": "consumer", "id_token_email": "sam@example.invalid",
                "token": {"access_token": "fictional access", "refresh_token": "fictional refresh",
                          "token_type": "Bearer", "expiry": "2031-01-01T00:00:00Z", "expires_in": 3600}
            }
        }}
    });
    let doc = json!({"programs": {"agy": {"mode":"account_pool", "generation":1, "parked":[], "native":native}}});
    store.write_ownership(&serde_json::to_vec(&doc).unwrap()).unwrap();
    crate::clients::require_accounts(true).unwrap();
    ownership::start();
    let held = ownership::status().unwrap().held[&Provider::Antigravity];
    assert!(ownership::admit(Provider::Antigravity).is_err());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let pool = Shared::new(Saved::default(), Some(store), Upstreams::fake(&format!("http://{}", listener.local_addr().unwrap())), || {});
    let list = ownership::native::Account::roster(&pool, Provider::Antigravity).unwrap();
    assert!(list == json!({"managed":"ok","generation":1,"active":"0000000000000001",
        "accounts":[{"id":"0000000000000001","sign_in":7,"revision":7}]}));
    let change = Change { provider: Provider::Codex, generation: 0, id: "first".into(), target: Mode::AccountPool };
    change.begin(&pool).unwrap();
    change.finish(&pool).unwrap();
    let file = ownership_bytes();
    assert!(file["programs"]["agy"]["native"] == native);
    assert_eq!(file["programs"]["codex"]["mode"], "account_pool");
    assert_eq!(held, Hold::Managed);

    let back = Change { provider: Provider::Antigravity, generation: 1, id: "back".into(), target: Mode::Direct };
    back.begin(&pool).unwrap();
    back.finish(&pool).unwrap();
    assert!(ownership_bytes()["programs"]["agy"]["native"] == native, "returning to direct use lost a sign-in");
}

fn ownership_bytes() -> serde_json::Value {
    serde_json::from_slice(&super::ownership().unwrap().unwrap()).unwrap()
}
