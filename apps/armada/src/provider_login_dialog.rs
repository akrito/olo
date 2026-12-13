//! Native BeOS dialog for signing in to or switching a remote host's direct
//! provider account (`agy` / Antigravity, `claude` / Claude Code, or `codex` / Codex).
//!
//! Flow:
//! 1. Starts an isolated sign-in session on the host via `olo-armadad` (never touches
//!    the existing working account unless sign-in completes).
//! 2. Displays the generated OAuth / device verification URL with **Open in Browser**
//!    and **Copy URL**, plus the one-time verification code when using device-auth (Codex).
//! 3. Accepts the pasted authorization code (Antigravity / Claude Code) or polls
//!    automatically until device approval completes (Codex).
//! 4. On completion, `olo-armadad` atomically installs the new credential (`0600`) and
//!    automatically restarts live agents for that provider with seamless verified resume!

use std::sync::Arc;
use std::time::Duration;

use olo_armada_proto::{AgyAuthStatus, AgyLoginSession, AgyLoginState, CliKind, Request, ResponseData};
use olo_kit::{
    Child, ClipboardItem, Cx, Element, IntoElement as _, ParentElement as _, Styled as _, View, WindowOptions, clipboard, div, metrics as m, open_window, px, style,
    widgets::{BBox, Button, Light, StringView, TextControl, TextField, TextFieldEvent, button_row, divider_for, inline_error, light},
};

use crate::transport::ArmadaConn;

pub type OnProviderSignedIn = Arc<dyn Fn(CliKind, AgyAuthStatus) + Send + Sync>;

pub struct ProviderLoginDialog {
    cli: CliKind,
    host_label: String,
    is_local: bool,
    conn: Arc<ArmadaConn>,
    current_status: AgyAuthStatus,
    session: Option<AgyLoginSession>,
    url_field: Child<TextField>,
    code_field: Child<TextField>,
    busy: bool,
    copied_hint: bool,
    copied_device_code: bool,
    error: Option<String>,
    on_complete: OnProviderSignedIn,
}

#[derive(Clone)]
pub enum ProviderLoginMsg {
    SessionUpdated(Result<AgyLoginSession, String>),
    OpenUrl,
    CopyUrl,
    CopyDeviceCode,
    SubmitCode,
    Restart,
    Cancel,
    CodeChanged,
}

fn provider_name(cli: CliKind) -> &'static str {
    match cli {
        CliKind::Claude => "Claude Code",
        CliKind::Codex => "Codex",
        CliKind::Antigravity => "Antigravity",
        CliKind::Pi => "Pi",
        CliKind::Command => "Command",
    }
}

impl ProviderLoginDialog {
    pub fn open_for_provider(cli: CliKind, host_label: String, is_local: bool, conn: Arc<ArmadaConn>, current_status: AgyAuthStatus, on_complete: OnProviderSignedIn) {
        let name = provider_name(cli);
        let title = if current_status.signed_in { olo_kit::tr!("Switch {} Account", name) } else { olo_kit::tr!("Sign In to {}", name) };
        // (Fixed: it follows what each stage shows down as well as up.)
        let opts = WindowOptions { fixed: true, ..WindowOptions::new(title, 550.0, 320.0).dialog().child() };
        open_window(opts, move |cx| Self::new(cli, host_label, is_local, conn, current_status, on_complete, cx));
    }

    fn new(cli: CliKind, host_label: String, is_local: bool, conn: Arc<ArmadaConn>, current_status: AgyAuthStatus, on_complete: OnProviderSignedIn, cx: &mut Cx<Self>) -> Self {
        let name = provider_name(cli);
        let url_field = cx.new_view(|_| TextField::new().name("Sign-In URL").hint(olo_kit::tr!("Waiting for {} sign-in URL from host…", name)));
        let code_field = cx.new_view(|_| TextField::new().name("Authorization Code").hint("Paste the authorization code returned by the browser…"));

        cx.subscribe(&code_field, |this, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(ProviderLoginMsg::CodeChanged, cx),
            TextFieldEvent::Entered => this.message(ProviderLoginMsg::SubmitCode, cx),
        });

        let mut dlg =
            Self { cli, host_label, is_local, conn, current_status, session: None, url_field, code_field, busy: true, copied_hint: false, copied_device_code: false, error: None, on_complete };
        dlg.start_session(cx);
        dlg
    }

    fn start_session(&mut self, cx: &mut Cx<Self>) {
        self.busy = true;
        self.error = None;
        self.copied_hint = false;
        self.copied_device_code = false;
        let cli = self.cli;

        let conn = self.conn.clone();
        let messenger = cx.messenger();
        olo_kit::app_kit::pool::run(move || {
            let res = (|| -> Result<AgyLoginSession, String> {
                let mut sess = match conn.call(Request::ProviderLoginStart { cli })? {
                    ResponseData::AgyLoginSession(s) => s,
                    _ => return Err(olo_kit::tr!("Unexpected reply starting {} sign-in.", provider_name(cli))),
                };
                for _ in 0..45 {
                    if sess.auth_url.is_some() || matches!(sess.state, AgyLoginState::Completed | AgyLoginState::Failed | AgyLoginState::Cancelled) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                    if let Ok(ResponseData::AgyLoginSession(next)) = conn.call(Request::AgyLoginPoll { login_id: sess.login_id.clone() }) {
                        sess = next;
                    }
                }
                Ok(sess)
            })();
            messenger.send(ProviderLoginMsg::SessionUpdated(res));
        })
        .detach();
    }

    fn start_device_completion_poll(&self, login_id: String, cx: &mut Cx<Self>) {
        let conn = self.conn.clone();
        let messenger = cx.messenger();
        olo_kit::app_kit::pool::run(move || {
            for _ in 0..240 {
                std::thread::sleep(Duration::from_secs(1));
                if let Ok(ResponseData::AgyLoginSession(next)) = conn.call(Request::AgyLoginPoll { login_id: login_id.clone() }) {
                    let done = matches!(next.state, AgyLoginState::Completed | AgyLoginState::Failed | AgyLoginState::Cancelled);
                    messenger.send(ProviderLoginMsg::SessionUpdated(Ok(next)));
                    if done {
                        break;
                    }
                } else {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply_session(&mut self, sess: AgyLoginSession, cx: &mut Cx<Self>) {
        self.busy = matches!(sess.state, AgyLoginState::Starting | AgyLoginState::Exchanging);
        if let Some(ref url) = sess.auth_url {
            let shown = middle_ellipsize(url, 60);
            if self.url_field.read(cx).text() != shown {
                self.url_field.update(cx, |f, cx| f.set_text(shown, cx));
            }
        }
        let had_device_code = self.session.as_ref().and_then(|s| s.device_code.as_ref()).is_some();
        if let Some(ref err) = sess.error {
            self.error = Some(err.clone());
        } else if sess.state == AgyLoginState::AwaitingCode && sess.auth_url.is_some() {
            self.error = None;
            if sess.device_code.is_some() && !had_device_code {
                self.start_device_completion_poll(sess.login_id.clone(), cx);
            } else if sess.device_code.is_none() {
                self.code_field.focus(cx);
            }
        }

        if sess.state == AgyLoginState::Completed {
            let status = AgyAuthStatus {
                cli_available: true,
                signed_in: true,
                email: sess.email.clone(),
                auth_method: Some("oauth".into()),
                expires_at: None,
                detail: Some(olo_kit::tr!("Direct host sign-in ({})", provider_name(self.cli))),
            };
            let cli = self.cli;
            self.session = Some(sess);
            (self.on_complete)(cli, status);
            cx.close_window();
            return;
        }

        self.session = Some(sess);
        cx.invalidate();
    }

    fn submit_code(&mut self, cx: &mut Cx<Self>) {
        let is_device = self.session.as_ref().and_then(|s| s.device_code.as_ref()).is_some();
        let code = self.code_field.read(cx).text().trim().to_owned();
        if !is_device && code.is_empty() {
            self.error = Some(olo_kit::words::tr("Paste the authorization code from your browser before continuing.").into());
            cx.invalidate();
            return;
        }
        let Some(login_id) = self.session.as_ref().map(|s| s.login_id.clone()) else {
            self.error = Some(olo_kit::words::tr("Sign-in session is not ready yet.").into());
            cx.invalidate();
            return;
        };

        self.busy = true;
        self.error = None;
        cx.invalidate();

        let conn = self.conn.clone();
        let messenger = cx.messenger();
        olo_kit::app_kit::pool::run(move || {
            let res = (|| -> Result<AgyLoginSession, String> {
                let mut sess = match conn.call(Request::AgyLoginSubmitCode { login_id: login_id.clone(), code })? {
                    ResponseData::AgyLoginSession(s) => s,
                    _ => return Err(olo_kit::words::tr("Unexpected reply submitting authorization code.").into()),
                };
                for _ in 0..60 {
                    if matches!(sess.state, AgyLoginState::Completed | AgyLoginState::Failed | AgyLoginState::Cancelled) || sess.error.is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                    if let Ok(ResponseData::AgyLoginSession(next)) = conn.call(Request::AgyLoginPoll { login_id: login_id.clone() }) {
                        sess = next;
                    }
                }
                Ok(sess)
            })();
            messenger.send(ProviderLoginMsg::SessionUpdated(res));
        })
        .detach();
    }

    fn cancel_and_close(&mut self, cx: &mut Cx<Self>) {
        let conn = self.conn.clone();
        if let Some(sess) = &self.session
            && !matches!(sess.state, AgyLoginState::Completed | AgyLoginState::Cancelled)
        {
            let id = sess.login_id.clone();
            olo_kit::app_kit::pool::run(move || {
                let _ = conn.call(Request::AgyLoginCancel { login_id: id });
            })
            .detach();
        }
        cx.close_window();
    }
}

impl View for ProviderLoginDialog {
    type Message = ProviderLoginMsg;

    fn message(&mut self, message: ProviderLoginMsg, cx: &mut Cx<Self>) {
        match message {
            ProviderLoginMsg::SessionUpdated(Ok(sess)) => self.apply_session(sess, cx),
            ProviderLoginMsg::SessionUpdated(Err(e)) => {
                self.busy = false;
                self.error = Some(e);
                cx.invalidate();
            }
            ProviderLoginMsg::OpenUrl => {
                if let Some(url) = self.session.as_ref().and_then(|s| s.auth_url.clone()) {
                    open_url_in_browser(url);
                }
            }
            ProviderLoginMsg::CopyUrl => {
                if let Some(url) = self.session.as_ref().and_then(|s| s.auth_url.clone()) {
                    clipboard::write(ClipboardItem::new_string(url));
                    self.copied_hint = true;
                    cx.invalidate();
                }
            }
            ProviderLoginMsg::CopyDeviceCode => {
                if let Some(code) = self.session.as_ref().and_then(|s| s.device_code.clone()) {
                    clipboard::write(ClipboardItem::new_string(code));
                    self.copied_device_code = true;
                    cx.invalidate();
                }
            }
            ProviderLoginMsg::SubmitCode => self.submit_code(cx),
            ProviderLoginMsg::Restart => self.start_session(cx),
            ProviderLoginMsg::Cancel => self.cancel_and_close(cx),
            ProviderLoginMsg::CodeChanged => {
                if self.error.is_some() {
                    self.error = None;
                }
                cx.invalidate();
            }
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let name = provider_name(self.cli);
        let div_x = divider_for(&["Sign-In URL:", "Auth Code:"]);
        let has_url = self.session.as_ref().and_then(|s| s.auth_url.as_ref()).is_some();
        let device_code = self.session.as_ref().and_then(|s| s.device_code.clone());
        let code_ready = has_url && !self.busy && (device_code.is_some() || !self.code_field.read(cx).text().trim().is_empty());

        let current_line =
            if self.current_status.signed_in { olo_kit::tr!("Current host account: {}", self.current_status.email.as_deref().unwrap_or(olo_kit::words::tr("Signed in"))) } else { olo_kit::words::tr("Current host account: Not signed in").into() };

        let status_header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(m::TIGHT))
            .w_full()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(m::TIGHT))
                    .child(light(if self.current_status.signed_in { Light::On } else { Light::Off }))
                    .child(StringView::new(current_line).bold(true).height(m::LABEL_ROW)),
            )
            .child(StringView::new("Direct · auto-resumes agents").small(true).dim(true).height(m::LABEL_ROW));

        // (This host, or one by its name: each its own sentence.)
        let directly = if self.is_local {
            olo_kit::tr!("Signs in directly on this host without touching your active account until complete. Running {} agents restart when idle and resume their conversations.", name)
        } else {
            olo_kit::tr!("Signs in directly on host {} without touching your active account until complete. Running {} agents restart when idle and resume their conversations.", self.host_label, name)
        };
        let account_box = BBox::new(olo_kit::tr!("Host {} Account", name)).child(status_header).child(
            StringView::new(directly)
                .size(style::SMALL_SIZE)
                .dim(true)
                .wrap(true),
        );

        let url_actions = div()
            .pl(px(div_x))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::TIGHT))
            .child(Button::new("Open in Browser").enabled(has_url).on_click(cx.msg(ProviderLoginMsg::OpenUrl)))
            .child(Button::new(if self.copied_hint { "Copied!" } else { "Copy URL" }).enabled(has_url).on_click(cx.msg(ProviderLoginMsg::CopyUrl)))
            .child(Button::new("New Sign-In Link").enabled(!self.busy).on_click(cx.msg(ProviderLoginMsg::Restart)));

        let step1_box = BBox::new(olo_kit::tr!("1. Authenticate with {}", name)).child(TextControl::new(cx, &self.url_field).label("Sign-In URL:").divider(div_x)).child(url_actions);

        let step2_status = self.session.as_ref().and_then(|s| s.detail.clone()).unwrap_or_else(|| {
            if self.is_local { olo_kit::tr!("Requesting {} sign-in URL from this host…", name) } else { olo_kit::tr!("Requesting {} sign-in URL from host {}…", name, self.host_label) }
        });

        let step2_box = if let Some(dc) = device_code {
            BBox::new("2. Enter Device Code in Browser")
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(m::SPACING))
                        .w_full()
                        .child(StringView::new(dc).mono(true).bold(true).size(16.0).height(24.0))
                        .child(Button::new(if self.copied_device_code { "Copied!" } else { "Copy Code" }).on_click(cx.msg(ProviderLoginMsg::CopyDeviceCode))),
                )
                .child(StringView::new(step2_status).size(style::SMALL_SIZE).dim(true).wrap(true))
        } else {
            BBox::new("2. Paste Authorization Code")
                .child(StringView::new(step2_status).size(style::SMALL_SIZE).dim(true).wrap(true))
                .child(TextControl::new(cx, &self.code_field).label("Auth Code:").divider(div_x))
        };

        let mut col = div().w_full().flex().flex_col().gap(px(m::SECTION)).p(px(m::WINDOW_INSET)).child(account_box).child(step1_box).child(step2_box);

        if let Some(err) = &self.error {
            col = col.child(inline_error(err.clone()));
        }

        let submit_label = if self.busy && has_url { "Completing…" } else { "Complete Sign-In" };
        let buttons = button_row()
            .child(Button::new("Cancel").on_click(cx.msg(ProviderLoginMsg::Cancel)))
            .child(Button::new(submit_label).default(true).enabled(code_ready).on_click(cx.msg(ProviderLoginMsg::SubmitCode)));

        let title = if self.current_status.signed_in { olo_kit::tr!("Switch {} Account", provider_name(self.cli)) } else { olo_kit::tr!("Sign In to {}", provider_name(self.cli)) };
        crate::dialog_csd_wrap(&title, "agy-login-border", col.child(buttons).into_element(), cx)
    }
}

fn middle_ellipsize(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars || max_chars < 16 {
        return s.to_owned();
    }
    let head = (max_chars * 3) / 5;
    let tail = max_chars.saturating_sub(head + 1);
    let prefix: String = chars[..head].iter().collect();
    let suffix: String = chars[chars.len() - tail..].iter().collect();
    format!("{prefix}…{suffix}")
}

pub(crate) fn open_url_in_browser(url: String) {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return;
    }
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("/usr/bin/open").arg(&url).spawn();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = olo_xdg::open::open(&olo_xdg::open::Target::Url(url));
        }
    });
}
