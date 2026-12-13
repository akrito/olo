//! A sign-in made for the pool alone, in the person's own browser: an
//! account's own grant at its provider, apart from the one its client
//! (Claude Code, Codex) has on any computer.
//!
//! A provider gives a sign-in one refresh token, spent as it is renewed:
//! two pools (or a pool and a client) holding one sign-in end it for each
//! other at the next renewal. So an account used in two places is signed
//! in in each (Ben, 2026-12-01: "i need to still be able to sign in to and
//! add accounts separate from the one signed in on the host/desktop. i
//! just need you to make it work reliably for both claude and codex").
//!
//! It is done here as the clients do it themselves, and with nothing of
//! theirs run: the provider's sign-in page opened in the browser
//! ([`Flow::url`], OAuth's authorization code with PKCE, each client's own
//! id, scopes and page: Claude Code 2.1.333's and Codex 0.172.0's, read
//! from what each hands the browser), the page coming back to a port on
//! this computer's loopback ([`Flow::finish`]), and its code exchanged for
//! the sign-in (`upstream::exchange`). What ran before it (the client's
//! own `login` in Terminal, in a home of its own, its file watched for)
//! had a Terminal, a launcher, a directory and a watch to go wrong, and
//! did (Ben: "sign in separately doesn't [work]").
//!
//! It runs where the browser is: in the window's own process, on the
//! desktop, for this computer's pool and for a Rex host's alike (the
//! sign-in it makes is then given to that pool: `Shared::take_sign_in`,
//! or `Ask::Take` over the host's socket).

use std::{
    io::{Read as _, Write as _},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    os::fd::AsRawFd as _,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::{
    import::Found,
    model::{Credential, Provider, now},
    signin::Cancel,
    upstream::{self, Upstreams, jwt_claims, jwt_exp, url_encode},
};

/// What Claude Code asks of its sign-in page (2.1.333: every scope a
/// subscription's sign-in has there).
const CLAUDE_SCOPES: &str = "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload user:plugins user:privacy_consents:write org:desktop_config";
/// What Codex asks of its (0.172.0).
const CODEX_SCOPES: &str = "openid profile email offline_access api.connectors.read api.connectors.invoke";

/// The providers' sign-in pages, and the port Codex's comes back on (the
/// one its provider knows it by: no other is let through). Tests point
/// them at a fake, on a port of its own.
#[derive(Debug, Clone)]
pub struct Pages {
    pub claude: String,
    pub claude_manual_redirect: String,
    pub codex: String,
    pub codex_port: u16,
}

impl Default for Pages {
    fn default() -> Pages {
        Pages {
            claude: "https://claude.com/cai/oauth/authorize".into(),
            claude_manual_redirect: "https://platform.claude.com/oauth/code/callback".into(),
            codex: "https://auth.openai.com/oauth/authorize".into(),
            codex_port: 1455,
        }
    }
}

/// What the page says in the browser once it has come back, in the
/// person's language (the window's: this crate has no words of its own).
#[derive(Debug, Clone)]
pub struct Words {
    /// The page's title, and its heading when all went well.
    pub title: String,
    pub done: String,
    /// What to do then ("You can close this tab.").
    pub close: String,
    /// The heading when it didn't; why follows it.
    pub failed: String,
    /// A page of a sign-in begun before this one (its state isn't ours).
    pub earlier: String,
}

impl Default for Words {
    fn default() -> Words {
        Words {
            title: "Token Pool".into(),
            done: "Signed in".into(),
            close: "Token Pool has this sign-in now. You can close this tab.".into(),
            failed: "The sign-in wasn’t finished".into(),
            earlier: "This page is from a sign-in that is no longer waited for. Close it, and begin again in Token Pool.".into(),
        }
    }
}

/// Why a sign-in ended with none.
#[derive(Debug, Clone, PartialEq)]
pub enum Ended {
    /// Cancelled (Cancel Sign-In, another begun, the window closed):
    /// nothing to say.
    Cancelled,
    /// Why, for the person.
    Failed(String),
}

/// 32 random bytes as PKCE and a state want them: 43 characters of
/// base64url.
fn secret() -> String {
    URL_SAFE_NO_PAD.encode(crate::store::random::<32>())
}

/// A sign-in begun: its page's address, and the port it comes back on,
/// held from now (nothing else can take it meanwhile).
pub struct Flow {
    _work: std::sync::Arc<crate::ownership::Work>,
    provider: Provider,
    listener: TcpListener,
    url: String,
    verifier: String,
    state: String,
    redirect: String,
    /// The path the page comes back to.
    path: &'static str,
}

impl Flow {
    /// A sign-in of `p`'s begun, for the account of `hint` (an email, put
    /// in the page's field where the provider's page takes one: Claude's
    /// does, as `claude auth login --email`; Codex's client sends none).
    pub fn begin(p: Provider, hint: Option<&str>, pages: &Pages) -> Result<Flow, String> {
        let work = std::sync::Arc::new(crate::ownership::admit(p)?);
        let (verifier, state) = (secret(), secret());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let id = upstream::client_id(p);
        match p {
            Provider::Claude => {
                // (Any port: Claude's page comes back to whichever its
                // client names, on `localhost`.)
                let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| format!("Couldn’t wait for the sign-in on this computer: {e}"))?;
                let port = listener.local_addr().map_err(|e| e.to_string())?.port();
                let redirect = format!("http://localhost:{port}/callback");
                let mut url = format!(
                    "{}?code=true&client_id={id}&response_type=code&redirect_uri={}&scope={}&code_challenge={challenge}&code_challenge_method=S256&state={state}",
                    pages.claude,
                    url_encode(&redirect),
                    url_encode(CLAUDE_SCOPES)
                );
                if let Some(hint) = hint.map(str::trim).filter(|h| !h.is_empty()) {
                    url.push_str(&format!("&login_hint={}", url_encode(hint)));
                }
                Ok(Flow { _work: work, provider: p, listener, url, verifier, state, redirect, path: "/callback" })
            }
            Provider::Codex => {
                let listener = bind_codex(pages.codex_port)?;
                let port = listener.local_addr().map_err(|e| e.to_string())?.port();
                let redirect = format!("http://127.0.0.1:{port}/auth/callback");
                let url = format!(
                    "{}?response_type=code&client_id={id}&redirect_uri={}&code_challenge={challenge}&code_challenge_method=S256&state={state}&scope={}&id_token_add_organizations=true&codex_cli_simplified_flow=true&originator=codex_cli_rs",
                    pages.codex,
                    url_encode(&redirect),
                    url_encode(CODEX_SCOPES)
                );
                Ok(Flow { _work: work, provider: p, listener, url, verifier, state, redirect, path: "/auth/callback" })
            }
            Provider::Antigravity => Err(format!("The Token Pool doesn’t serve {}.", p.client())),
        }
    }

    /// The sign-in page's address, for the person's browser.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The page waited for until it comes back, `cancel` is asked or
    /// `until` passes, and its code exchanged: the sign-in, with what it
    /// says of its account. The port is let go as this ends, either way.
    /// Nothing wakes while it waits (one `poll` on the port and on
    /// `cancel`).
    pub fn finish(self, cancel: &Cancel, until: Instant, up: &Upstreams, words: &Words) -> Result<Found, Ended> {
        let p = self.provider;
        loop {
            let mut conn = self.accept(cancel, until)?;
            let Some(target) = read_target(&mut conn) else { continue };
            let (path, query) = target.split_once('?').unwrap_or((&target, ""));
            // (Codex's own client, started while this waits, asks the
            // port's holder to let it go, as it asks its own: a sign-in of
            // Codex's in Terminal then takes its place.)
            if p == Provider::Codex && path == "/cancel" {
                answer(&mut conn, 200, &page(words, false, &words.earlier, None));
                return Err(Ended::Failed(format!("Another sign-in to {} began on this computer, and took this one’s place.", p.client())));
            }
            if path != self.path {
                answer(&mut conn, 404, "");
                continue;
            }
            let asked = |name: &str| query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| url_decode(v));
            // (A page of a sign-in begun before, come back late: not this
            // one's, which is still waited for.)
            if asked("state").as_deref() != Some(self.state.as_str()) {
                answer(&mut conn, 400, &page(words, false, &words.earlier, None));
                continue;
            }
            if let Some(error) = asked("error") {
                let said = asked("error_description").filter(|d| !d.trim().is_empty()).map_or_else(|| error.clone(), |d| format!("{error}: {d}"));
                let why = if error == "access_denied" { format!("The sign-in to {} was declined in the browser.", p.client()) } else { format!("{}’s sign-in page said: {said}", p.client()) };
                answer(&mut conn, 200, &page(words, false, &words.failed, Some(&why)));
                return Err(Ended::Failed(why));
            }
            let Some(code) = asked("code").filter(|c| !c.is_empty()) else {
                answer(&mut conn, 400, &page(words, false, &words.failed, None));
                continue;
            };
            // (The page waits for this: what it says is what came of it.)
            let found = exchanged(p, up, &upstream::Code { code: &code, verifier: &self.verifier, redirect: &self.redirect, state: &self.state });
            match &found {
                Ok(_) => answer(&mut conn, 200, &page(words, true, &words.done, Some(&words.close))),
                Err(why) => answer(&mut conn, 200, &page(words, false, &words.failed, Some(why))),
            }
            return found.map_err(Ended::Failed);
        }
    }

    /// The next connection to the port, waited for with `cancel` and the
    /// clock.
    fn accept(&self, cancel: &Cancel, until: Instant) -> Result<TcpStream, Ended> {
        loop {
            if cancel.cancelled() {
                return Err(Ended::Cancelled);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Ended::Failed("The sign-in timed out: nothing came back from the browser.".to_owned()));
            }
            let mut fds = [libc::pollfd { fd: self.listener.as_raw_fd(), events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: cancel.wake_fd().unwrap_or(-1), events: libc::POLLIN, revents: 0 }];
            // (A negative descriptor is one poll leaves alone: a cancel
            // that can't wake it is looked at each second instead.)
            let wait = if fds[1].fd < 0 { left.min(Duration::from_secs(1)) } else { left };
            let ms = wait.as_millis().min(i32::MAX as u128) as i32;
            // SAFETY: two descriptors of our own, in an array of two.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms.max(1)) };
            if n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return Err(Ended::Failed(format!("Couldn’t wait for the sign-in: {}", std::io::Error::last_os_error())));
            }
            if n <= 0 || fds[0].revents & libc::POLLIN == 0 {
                continue;
            }
            match self.listener.accept() {
                Ok((conn, _)) => return Ok(conn),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted | std::io::ErrorKind::ConnectionAborted) => {}
                Err(e) => return Err(Ended::Failed(format!("Couldn’t wait for the sign-in: {e}"))),
            }
        }
    }
}

/// Codex's port on loopback, held. One holding it (a sign-in of Codex's
/// own left waiting in a Terminal, or one of the pool's in another
/// window) is asked to let it go, as Codex's client asks (`/cancel`),
/// and the port tried again for a moment.
fn bind_codex(port: u16) -> Result<TcpListener, String> {
    let bind = || TcpListener::bind((Ipv4Addr::LOCALHOST, port));
    let first = match bind() {
        Ok(l) => return Ok(l),
        Err(e) => e,
    };
    if first.kind() != std::io::ErrorKind::AddrInUse {
        return Err(format!("Couldn’t wait for the sign-in on this computer: {first}"));
    }
    if let Ok(mut conn) = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_millis(500)) {
        let _ = conn.set_write_timeout(Some(Duration::from_millis(500)));
        let _ = conn.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = conn.write_all(format!("GET /cancel HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").as_bytes());
        let _ = conn.read(&mut [0u8; 64]);
    }
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(150));
        if let Ok(l) = bind() {
            return Ok(l);
        }
    }
    Err(format!(
        "Codex’s sign-in comes back on port {port} of this computer, and another program has it. Close that program (a Codex sign-in left waiting in a terminal, most often), then sign in again."
    ))
}

/// The target of the request on `conn` ("/callback?code=…"), if it is a
/// GET whose head comes within a few seconds and 16 KiB (a browser's
/// spare connection sends nothing: let go).
fn read_target(conn: &mut TcpStream) -> Option<String> {
    let _ = conn.set_nonblocking(false);
    let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = conn.set_write_timeout(Some(Duration::from_secs(5)));
    let mut head = Vec::new();
    let mut buf = [0u8; 2048];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        match conn.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
        if head.len() > 16 << 10 {
            return None;
        }
    }
    let head = String::from_utf8_lossy(&head);
    let mut line = head.lines().next()?.split(' ');
    match (line.next()?, line.next()?) {
        ("GET", target) => Some(target.to_owned()),
        _ => {
            answer(conn, 405, "");
            None
        }
    }
}

/// `status` and `body` (a page) answered on `conn`, which is then closed.
fn answer(conn: &mut TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Method Not Allowed",
    };
    let head = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len());
    let _ = conn.write_all(head.as_bytes()).and_then(|()| conn.write_all(body.as_bytes())).and_then(|()| conn.flush());
    let _ = conn.shutdown(Shutdown::Both);
}

/// A query value as it was before it was written into an address.
fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() && hex(b[i + 1]).is_some() && hex(b[i + 2]).is_some() => {
                out.push(hex(b[i + 1]).unwrap_or(0) * 16 + hex(b[i + 2]).unwrap_or(0));
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Text as it stands in a page.
fn escaped(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The page the browser is left on: what came of the sign-in (`heading`,
/// and `more` under it), in the light or the dark the browser is in.
fn page(words: &Words, ok: bool, heading: &str, more: Option<&str>) -> String {
    let mark = if ok { "#2E7D32" } else { "#C62828" };
    let more = more.map(|m| format!("<p>{}</p>", escaped(m))).unwrap_or_default();
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{title}</title><style>\
         :root{{color-scheme:light dark}}body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;font:15px/1.45 system-ui,sans-serif;background:#DCE3EC;color:#1B1F24}}\
         main{{max-width:30em;margin:24px;padding:22px 26px;background:#F4F6F9;border:1px solid #9AA7B6;border-left:6px solid {mark}}}h1{{font-size:18px;margin:0 0 6px}}p{{margin:0}}small{{display:block;margin-top:14px;opacity:.65}}\
         @media (prefers-color-scheme:dark){{body{{background:#1B2026;color:#E6EAEF}}main{{background:#262D35;border-color:#4A5563;border-left-color:{mark}}}}}\
         </style></head><body><main><h1>{heading}</h1>{more}<small>{title}</small></main></body></html>",
        title = escaped(&words.title),
        heading = escaped(heading),
    )
}

/// The page's code exchanged, and what the answer says of its account:
/// the sign-in found, as one read from a client's file is.
fn exchanged(p: Provider, up: &Upstreams, code: &upstream::Code<'_>) -> Result<Found, String> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("Couldn’t finish the sign-in: {e}"))?;
    olo_pqc::tls::install_default();
    let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(20)).build().map_err(|e| format!("Couldn’t finish the sign-in: {e}"))?;
    runtime.block_on(async {
        let d = upstream::exchange(&client, up, p, code).await.map_err(|e| e.to_string())?;
        let text = |v: &Value| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let access = text(&d["access_token"]).ok_or_else(|| format!("{}’s sign-in came back with no token.", p.client()))?;
        let refresh = text(&d["refresh_token"]);
        if refresh.is_none() {
            // (One the pool couldn't renew would be signed out within
            // hours, with nothing to say why.)
            return Err(format!("{}’s sign-in came back with nothing to renew it by.", p.client()));
        }
        match p {
            Provider::Claude => {
                let credential = Credential { access, refresh, expires_at: d["expires_in"].as_i64().map(|s| now() + s), account_id: None };
                // What kind of subscription it is, and who it is where the
                // answer didn't say, from its profile (as Claude Code
                // reads it after signing in). A profile that can't be
                // read leaves the sign-in good: the plan is words alone.
                let profile = upstream::claude_profile(&client, up, &credential).await.unwrap_or(Value::Null);
                let plan = match profile["organization"]["organization_type"].as_str() {
                    Some("claude_max") => Some("max"),
                    Some("claude_pro") => Some("pro"),
                    Some("claude_team") => Some("team"),
                    Some("claude_enterprise") => Some("enterprise"),
                    _ => None,
                };
                Ok(Found {
                    provider: p,
                    credential,
                    email: text(&d["account"]["email_address"]).or_else(|| text(&profile["account"]["email"])),
                    plan: plan.map(str::to_owned),
                    org: text(&d["organization"]["uuid"]).or_else(|| text(&profile["organization"]["uuid"])),
                })
            }
            Provider::Codex => {
                let claims = d["id_token"].as_str().and_then(jwt_claims).unwrap_or(Value::Null);
                let auth = &claims["https://api.openai.com/auth"];
                let expires_at = jwt_exp(&access).or_else(|| d["expires_in"].as_i64().map(|s| now() + s));
                Ok(Found {
                    provider: p,
                    credential: Credential { access, refresh, expires_at, account_id: text(&auth["chatgpt_account_id"]) },
                    email: text(&claims["email"]),
                    plan: text(&auth["chatgpt_plan_type"]),
                    org: None,
                })
            }
            Provider::Antigravity => Err(format!("The Token Pool doesn’t serve {}.", p.client())),
        }
    })
}

/// A sign-in begun without opening a browser or binding a local port:
/// the person copies [`ManualFlow::url`], signs in wherever they like
/// (another browser profile, a private window, or another device), and
/// pastes back either the authorization code (including Claude's
/// `code#state` form) or the redirected callback URL.
#[derive(Debug, Clone)]
pub struct ManualFlow {
    _work: std::sync::Arc<crate::ownership::Work>,
    provider: Provider,
    url: String,
    verifier: String,
    state: String,
    redirect: String,
}

impl ManualFlow {
    /// Start a manual sign-in flow for `p` without binding any local port.
    /// Claude uses Anthropic's official manual callback page (which displays
    /// `code#state` to copy); Codex uses its registered loopback callback URI
    /// (the person copies the redirected URL from the browser's address bar
    /// or just its `code` parameter).
    pub fn begin(p: Provider, hint: Option<&str>, pages: &Pages) -> Result<ManualFlow, String> {
        let work = std::sync::Arc::new(crate::ownership::admit(p)?);
        let (verifier, state) = (secret(), secret());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let id = upstream::client_id(p);
        match p {
            Provider::Claude => {
                let redirect = pages.claude_manual_redirect.clone();
                let mut url = format!(
                    "{}?code=true&client_id={id}&response_type=code&redirect_uri={}&scope={}&code_challenge={challenge}&code_challenge_method=S256&state={state}",
                    pages.claude,
                    url_encode(&redirect),
                    url_encode(CLAUDE_SCOPES)
                );
                if let Some(hint) = hint.map(str::trim).filter(|h| !h.is_empty()) {
                    url.push_str(&format!("&login_hint={}", url_encode(hint)));
                }
                Ok(ManualFlow { _work: work, provider: p, url, verifier, state, redirect })
            }
            Provider::Codex => {
                let redirect = format!("http://127.0.0.1:{}/auth/callback", pages.codex_port);
                let url = format!(
                    "{}?response_type=code&client_id={id}&redirect_uri={}&code_challenge={challenge}&code_challenge_method=S256&state={state}&scope={}&id_token_add_organizations=true&codex_cli_simplified_flow=true&originator=codex_cli_rs",
                    pages.codex,
                    url_encode(&redirect),
                    url_encode(CODEX_SCOPES)
                );
                Ok(ManualFlow { _work: work, provider: p, url, verifier, state, redirect })
            }
            Provider::Antigravity => Err(format!("The Token Pool doesn’t serve {}.", p.client())),
        }
    }

    pub fn provider(&self) -> Provider {
        self.provider
    }

    /// The sign-in page's address for the person to open in any browser.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Extract and validate the authorization code from what the person pasted:
    /// - A full callback URL (`https://…/callback?code=…&state=…` or `http://127.0.0.1:1455/auth/callback?…`)
    /// - A bare query string (`code=…&state=…`)
    /// - Claude's `code#state` copy format
    /// - A raw authorization code
    pub fn parse_code(&self, input: &str) -> Result<String, String> {
        let raw = input.trim().trim_matches(|c| matches!(c, '<' | '>' | '"' | '\'')).trim();
        if raw.is_empty() {
            return Err("Paste the authorization code or callback URL first.".into());
        }
        let looks_like_url = raw.contains("://") || raw.starts_with('/') || raw.starts_with('?') || raw.starts_with("code=") || raw.starts_with("error=");
        if looks_like_url {
            let query = raw.split_once('?').map_or(raw, |(_, q)| q);
            let query = query.split_once('#').map_or(query, |(q, _)| q);
            let asked = |name: &str| query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| url_decode(v));
            if let Some(error) = asked("error").filter(|e| !e.trim().is_empty()) {
                let said = asked("error_description").filter(|d| !d.trim().is_empty()).map_or_else(|| error.clone(), |d| format!("{error}: {d}"));
                return Err(if error == "access_denied" {
                    format!("The sign-in to {} was declined in the browser.", self.provider.client())
                } else {
                    format!("{}’s sign-in page said: {said}", self.provider.client())
                });
            }
            if let Some(got_state) = asked("state").filter(|s| !s.trim().is_empty())
                && got_state != self.state
            {
                return Err("That callback URL is from a different sign-in link. Copy the link above and sign in from it.".into());
            }
            if let Some(code) = asked("code").map(|c| c.trim().to_owned()).filter(|c| !c.is_empty()) {
                return Ok(code);
            }
            return Err("Couldn’t find an authorization code in that URL. Paste the full callback address from your browser, or the code itself.".into());
        }
        if let Some((code_part, state_part)) = raw.split_once('#') {
            let code = code_part.trim();
            let got_state = state_part.trim();
            if !got_state.is_empty() && got_state != self.state {
                return Err("That code is from a different sign-in link. Copy the link above and sign in from it.".into());
            }
            if code.is_empty() {
                return Err("That doesn’t contain an authorization code before ‘#’.".into());
            }
            if code.chars().any(char::is_whitespace) {
                return Err("That doesn’t look like an authorization code or callback URL.".into());
            }
            return Ok(code.to_owned());
        }
        if raw.chars().any(char::is_whitespace) {
            return Err("That doesn’t look like an authorization code or callback URL.".into());
        }
        Ok(raw.to_owned())
    }

    /// Exchange the pasted code or callback URL for the provider's sign-in.
    /// Borrows `&self` so a mistyped paste or transient network error leaves
    /// the flow intact for immediate retry.
    pub fn exchange(&self, input: &str, up: &Upstreams) -> Result<Found, String> {
        let code = self.parse_code(input)?;
        exchanged(self.provider, up, &upstream::Code { code: &code, verifier: &self.verifier, redirect: &self.redirect, state: &self.state })
    }
}

/// A sign-in of `p`'s made in the person's browser, whole: begun, its page
/// handed to `open` (the browser; what it says couldn't be opened ends
/// it), waited for and exchanged. Blocks until it ends: a worker's.
pub fn sign_in(p: Provider, hint: Option<&str>, cancel: &Cancel, until: Instant, words: &Words, open: impl FnOnce(&str) -> Result<(), String>) -> Result<Found, Ended> {
    sign_in_at(p, hint, cancel, until, words, &Pages::default(), &Upstreams::from_env(), open)
}

/// [`sign_in`], at the pages and providers given.
#[allow(clippy::too_many_arguments)]
pub fn sign_in_at(
    p: Provider,
    hint: Option<&str>,
    cancel: &Cancel,
    until: Instant,
    words: &Words,
    pages: &Pages,
    up: &Upstreams,
    open: impl FnOnce(&str) -> Result<(), String>,
) -> Result<Found, Ended> {
    let flow = Flow::begin(p, hint, pages).map_err(Ended::Failed)?;
    if cancel.cancelled() {
        return Err(Ended::Cancelled);
    }
    open(flow.url()).map_err(|e| Ended::Failed(format!("The sign-in page couldn’t be opened in your browser: {e}")))?;
    flow.finish(cancel, until, up, words)
}
