//! Client connections that span a change of pool state. Run the proxy in
//! a child so even a regression that chooses a raw tunnel cannot reach the
//! network. For an upgrade the child inherits the old pool's listener.
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

use std::{process::Command, sync::Arc, time::Duration};

use axum::{Router, body::Bytes, http::HeaderMap};
use http_body_util::{BodyExt, Full};
use olo_token_pool::{
    authority::Authority,
    gateway::Shared,
    intercept,
    model::{Account, Credential, Provider, now},
    store::Saved,
    upstream::Upstreams,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const HANG_GUARD: Duration = Duration::from_secs(60);

#[test]
#[ignore = "live: the Token Pool proxy on loopback"]
fn connect_before_the_accounts_open() {
    exercise("connect_before_the_accounts_open", Case::Start);
}

#[test]
#[ignore = "live: the Token Pool proxy in a successor process"]
fn connect_during_a_pool_handover() {
    exercise("connect_during_a_pool_handover", Case::Handover);
}

#[test]
#[ignore = "live: the Token Pool proxy on loopback"]
fn losing_the_last_usable_account_on_an_open_connection() {
    exercise("losing_the_last_usable_account_on_an_open_connection", Case::Disable);
}

#[test]
#[ignore = "live: the Token Pool proxy on loopback"]
fn a_provider_with_no_local_accounts_uses_the_clients_sign_in() {
    exercise("a_provider_with_no_local_accounts_uses_the_clients_sign_in", Case::NoLocal);
}

#[test]
#[ignore = "live: the Token Pool proxy on loopback"]
fn turning_the_pool_back_on_takes_the_next_request_on_a_direct_connection() {
    exercise("turning_the_pool_back_on_takes_the_next_request_on_a_direct_connection", Case::Off);
}

#[test]
#[ignore = "live: the Token Pool proxy on loopback"]
fn a_failed_open_answers_without_waiting_and_recovers_on_the_same_connection() {
    exercise("a_failed_open_answers_without_waiting_and_recovers_on_the_same_connection", Case::Failed);
}

#[test]
#[ignore = "live: the Token Pool proxy on loopback"]
fn an_unknown_peer_must_retry_before_sending_a_request() {
    exercise("an_unknown_peer_must_retry_before_sending_a_request", Case::Unknown);
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Start,
    Handover,
    Disable,
    Failed,
    Unknown,
    NoLocal,
    Off,
}

fn exercise(name: &str, case: Case) {
    if let Ok(port) = std::env::var("POOL_ROUTING_TEST_PORT") {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            tokio::time::timeout(HANG_GUARD, check(port.parse().unwrap(), case)).await.expect("proxy hung");
        });
        return;
    }
    let home = test_dir::new("route-");
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.env("HOME", home.path()).env("XDG_CONFIG_HOME", home.path()).env("OLO_POOL_PROXY_PORT", "0");
    child.args(["--exact", name, "--ignored", "--nocapture"]).env("OLO_POOL_NO_TUNNEL", "1");
    let old = olo_token_pool::drain::Drain::default();
    let mut port = 0;
    if case == Case::Handover {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        port = listener.local_addr().unwrap().port();
        old.keep(port, &listener);
        assert!(old.for_a_copy(&mut child));
        old.retire();
    }
    assert!(child.env("POOL_ROUTING_TEST_PORT", port.to_string()).status().unwrap().success());
}

async fn check(port: u16, case: Case) {
    let opened = !matches!(case, Case::Start | Case::Handover);
    let seen = Arc::new(olo_sync::Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let fake = Router::new().fallback(move |h: HeaderMap| {
        recorded.lock().unwrap().push(h["authorization"].to_str().unwrap().to_owned());
        async { "{}" }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = Upstreams::fake(&format!("http://{}", listener.local_addr().unwrap()));
    tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });
    let mut saved = Saved::default();
    for (id, provider) in [("sam", Provider::Claude), ("ana", Provider::Codex)] {
        saved.accounts.push(Account::new(id.into(), id.into(), provider));
        saved.credentials.insert(id.into(), Credential { access: id.into(), refresh: None, expires_at: Some(now() + 3600), account_id: None });
    }
    if case == Case::NoLocal {
        // No Claude accounts. Codex has an account, but its sign-in
        // moved to the pool on another computer.
        saved.accounts.remove(0);
        saved.credentials.remove("sam");
        saved.accounts[0].kept_on = Some("work".into());
    }
    let shared = Shared::new(saved, None, up, || {});
    let ca = Arc::new(Authority::ephemeral());
    // A failed lookup on each provider's first connection. The retry
    // on the same listener identifies the client. Each case runs alone
    // in its own process.
    let who = if case == Case::Unknown {
        intercept::Who::Clients(|_, _| {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static ATTEMPT: AtomicUsize = AtomicUsize::new(0);
            let name = match ATTEMPT.fetch_add(1, Ordering::Relaxed) {
                1 => "claude",
                3 => "codex",
                _ => return None,
            };
            Some(olo_token_pool::peer::Program { pid: std::process::id(), exe: name.into(), args: vec![name.into()] })
        })
    } else {
        intercept::Who::Anyone
    };
    let proxy = intercept::serve(shared.clone(), ca.clone(), port, who).await.unwrap();
    if port != 0 {
        assert_eq!(proxy.port(), port);
    }
    for (id, host, path) in [("sam", "api.anthropic.com", "/v1/messages"), ("ana", "chatgpt.com", "/backend-api/codex/responses")] {
        {
            let mut p = shared.pool.lock().unwrap();
            p.loaded = opened;
            p.open_tries = 0;
            p.error = Some("Can’t listen on the gateway port.".into());
        }
        shared.set_off(case == Case::Off);
        let connect = async || {
            let mut tcp = tokio::net::TcpStream::connect(proxy).await.unwrap();
            tcp.write_all(format!("CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n\r\n").as_bytes()).await.unwrap();
            tcp
        };
        if case == Case::Unknown {
            let mut reply = String::new();
            connect().await.read_to_string(&mut reply).await.unwrap();
            assert!(reply.starts_with("HTTP/1.1 503") && reply.to_ascii_lowercase().contains("retry-after:"), "{reply}");
            assert!(seen.lock().unwrap().is_empty());
        }
        let mut tcp = connect().await;
        let mut reply = [0; 39];
        tcp.read_exact(&mut reply).await.unwrap();
        assert!(reply.starts_with(b"HTTP/1.1 200"), "CONNECT took the tunnel path: {}", String::from_utf8_lossy(&reply));
        let mut roots = rustls::RootCertStore::empty();
        use rustls::pki_types::pem::PemObject;
        roots.add(rustls::pki_types::CertificateDer::from_pem_slice(ca.cert_pem.as_bytes()).unwrap()).unwrap();
        let config = rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
        let tls = tokio_rustls::TlsConnector::from(Arc::new(config)).connect(host.try_into().unwrap(), tcp).await.unwrap();
        let (mut client, connection) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(tls)).await.unwrap();
        tokio::spawn(connection.with_upgrades());

        let request = |upgrade| {
            let mut r = hyper::Request::builder().uri(path).header("host", host).header("authorization", "Bearer direct");
            if upgrade {
                r = r.header("connection", "Upgrade").header("upgrade", "websocket").header("sec-websocket-version", "13").header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
            } else {
                r = r.method("POST");
            }
            r.body(Full::new(Bytes::from_static(b"{}"))).unwrap()
        };
        let waiting = async {
            while shared.drain.under_way().0 == 0 {
                tokio::task::yield_now().await;
            }
        };
        tokio::pin!(waiting);
        if case == Case::Failed {
            {
                let mut p = shared.pool.lock().unwrap();
                p.loaded = false;
                p.open_tries = 1;
                p.error = Some("The keyring is locked.".into());
            }
            // On this single-threaded runtime the other task sees
            // an outstanding request only if the proxy yields with it.
            let r = tokio::select! {
                r = client.send_request(request(false)) => r.unwrap(),
                _ = &mut waiting => panic!("the proxy waited again after a failed open"),
            };
            assert_eq!(r.status(), 503);
            assert_eq!(r.headers()["retry-after"], "2");
            let body = r.into_body().collect().await.unwrap().to_bytes();
            assert!(String::from_utf8_lossy(&body).contains("The keyring is locked."));
            assert!(seen.lock().unwrap().is_empty());
            shared.pool.lock().unwrap().loaded = true;
            shared.nudge();
        }
        // The proxy has the request before the store opens. Release it
        // only when the proxy counts the request as under way.
        let (r, ()) = tokio::join!(client.send_request(request(false)), async {
            if !opened {
                waiting.await;
                shared.pool.lock().unwrap().loaded = true;
                shared.nudge();
            }
        });
        let r = r.unwrap();
        assert_eq!(r.status(), 200, "{host}");
        r.into_body().collect().await.unwrap();
        if matches!(case, Case::NoLocal | Case::Off) {
            assert_eq!(std::mem::take(&mut *seen.lock().unwrap()), ["Bearer direct"]);
            // A second direct call must not add another Activity line.
            let r = client.send_request(request(false)).await.unwrap();
            assert_eq!(r.status(), 200);
            r.into_body().collect().await.unwrap();
            assert_eq!(std::mem::take(&mut *seen.lock().unwrap()), ["Bearer direct"]);
            let status = shared.hosted_status();
            let provider = if id == "sam" { "claude" } else { "codex" };
            let notices: Vec<_> = status["direct"].as_array().expect("direct sign-ins in Activity").iter().filter(|v| v["provider"] == provider).collect();
            assert_eq!(notices.len(), 1);
            let reason = if case == Case::Off { "off" } else if id == "sam" { "empty" } else { "elsewhere" };
            assert_eq!(notices[0]["reason"], reason);
            if reason == "elsewhere" {
                assert_eq!(notices[0]["keepers"], serde_json::json!(["work"]));
            }
            if case == Case::NoLocal {
                continue;
            }
            let provider = if id == "sam" { Provider::Claude } else { Provider::Codex };
            shared.set_paused(provider, true);
            shared.set_off(false);
            let r = client.send_request(request(false)).await.unwrap();
            assert_eq!(r.status(), 200);
            r.into_body().collect().await.unwrap();
            assert_eq!(std::mem::take(&mut *seen.lock().unwrap()), ["Bearer direct"]);
            let view = shared.view(false);
            let shown = serde_json::to_value(view).unwrap();
            let notices: Vec<_> = shown["direct"].as_array().unwrap().iter().filter(|v| v["provider"] == provider.key()).collect();
            assert_eq!(notices.len(), 2);
            assert_eq!(notices[1]["reason"], "paused");
            shared.set_paused(provider, false);
            let r = client.send_request(request(false)).await.unwrap();
            assert_eq!(r.status(), 200);
            r.into_body().collect().await.unwrap();
        }
        let pooled = format!("Bearer {id}");
        assert_eq!(std::mem::take(&mut *seen.lock().unwrap()), [pooled.as_str()]);
        if case == Case::Disable {
            shared.set_enabled(id, false).unwrap();
            let r = client.send_request(request(false)).await.unwrap();
            let status = r.status();
            let answer = r.into_body().collect().await.unwrap().to_bytes();
            assert!(seen.lock().unwrap().is_empty(), "disabled account sent the client's sign-in upstream");
            assert_eq!(status, 503);
            assert!(String::from_utf8_lossy(&answer).contains(if id == "sam" { "Claude Code" } else { "Codex" }));
            if id == "ana" {
                let r = client.send_request(request(true)).await.unwrap();
                assert_eq!(r.status(), 503);
                assert!(seen.lock().unwrap().is_empty());
                r.into_body().collect().await.unwrap();
            }
            shared.set_enabled(id, true).unwrap();
            let r = client.send_request(request(false)).await.unwrap();
            assert_eq!(r.status(), 200);
            r.into_body().collect().await.unwrap();
            assert_eq!(std::mem::take(&mut *seen.lock().unwrap()), [pooled]);
        }
    }
}
