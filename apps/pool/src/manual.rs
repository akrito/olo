//! Sign In with Link…: the dialog for adding or re-signing an account
//! without opening a browser automatically (Ben, 2026-12-02: "in token pool
//! (rex and desktop) for adding an account can you add an option to add that
//! doesn't open the browser but instead provides the url and then lets me
//! enter the auth token/code").
//!
//! Shared by both this computer's Token Pool (`olo-pool`) and Olo Rex
//! Client's window of a host's pool: `ManualFlow` generates the OAuth PKCE
//! sign-in URL without launching a browser or binding a local port, and once
//! the person pastes back the authorization code (including Claude's
//! `code#state`) or redirected callback URL, exchanges it on a background
//! thread and hands the resulting [`Found`] to the caller's pool.

use std::{sync::Arc, time::Duration};

use olo_kit::{
    Child, ClickEvent, ClipboardItem, CursorStyle, Cx, Element, FocusHandle, InteractiveElement as _, IntoElement as _, KeyDownEvent, ParentElement as _, Styled as _, View, WindowHandle,
    WindowOptions, canvas, clipboard, div, metrics as m, px, style, theme,
    widgets::{AlertFrame, Button, StringView, TextControl, TextField, TextFieldEvent, alert_title, button_row, button_width, text_field},
};
use olo_token_pool::{
    gateway::Shared,
    import::Found,
    model::Provider,
    upstream::Upstreams,
    websignin::{ManualFlow, Pages},
};

const WIDTH: f32 = 520.0;

#[derive(Clone)]
pub enum ManualMsg {
    CheckOwnership,
    CopyLink,
    CopyReset(u64),
    Submit,
    Exchanged(Result<Found, String>),
    CodeChanged,
    Cancel,
}

pub struct ManualSignInSheet {
    pool: Option<Arc<Shared>>,
    flow: Arc<ManualFlow>,
    host: Option<String>,
    target_name: Option<String>,
    demo: bool,
    code_field: Child<TextField>,
    exchanging: bool,
    copied: u64,
    failed: Option<String>,
    on_done: Arc<dyn Fn(Found) + Send + Sync>,
    focus: FocusHandle,
}

impl ManualSignInSheet {
    /// Open the manual sign-in dialog for `provider` (for `host`'s pool, or
    /// this computer's when `None`; for an existing account `target_name` +
    /// optional email `hint`, or a new account when `None`). Calls `on_done`
    /// with the exchanged [`Found`] on success and closes itself.
    pub fn open(
        pool: Arc<Shared>,
        provider: Provider,
        host: Option<String>,
        target_name: Option<String>,
        hint: Option<String>,
        demo: bool,
        on_done: Arc<dyn Fn(Found) + Send + Sync>,
    ) -> Result<WindowHandle<ManualSignInSheet>, String> {
        pool.check_sign_in(provider).map_err(|e| olo_kit::words::of_said(&e))?;
        let flow = Arc::new(ManualFlow::begin(provider, hint.as_deref(), &Pages::default())?);
        Ok(Self::open_flow(flow, host, target_name, demo, None, on_done, Some(pool)))
    }

    fn open_flow(
        flow: Arc<ManualFlow>,
        host: Option<String>,
        target_name: Option<String>,
        demo: bool,
        initial_error: Option<String>,
        on_done: Arc<dyn Fn(Found) + Send + Sync>,
        pool: Option<Arc<Shared>>,
    ) -> WindowHandle<ManualSignInSheet> {
        let provider = flow.provider();
        let title = match &target_name {
            Some(name) => olo_kit::tr!("Sign In Again — {}", name).to_string(),
            None => olo_kit::tr!("Sign In to {} with Link", provider.client()).to_string(),
        };
        olo_kit::open_window(WindowOptions::new(title, WIDTH, 260.0).dialog().child(), move |cx| {
            let placeholder = match provider {
                Provider::Claude => olo_kit::words::tr("Paste code (code#state) or callback URL"),
                Provider::Codex => olo_kit::words::tr("Paste callback URL (http://127.0.0.1:1455/…) or code"),
                Provider::Antigravity => olo_kit::words::tr("Paste authorization code or callback URL"),
            };
            let code_field = text_field(cx, |f| f.name("Authorization code").hint(placeholder));
            cx.subscribe(&code_field, |_, e: &TextFieldEvent, cx| match e {
                TextFieldEvent::Entered => cx.send(ManualMsg::Submit),
                TextFieldEvent::Changed | TextFieldEvent::Typed(_) => cx.send(ManualMsg::CodeChanged),
            });
            let focus = FocusHandle::new();
            focus.focus(cx);
            ManualSignInSheet { pool, flow, host, target_name, demo, code_field, exchanging: false, copied: 0, failed: initial_error, on_done, focus }
        })
    }

    fn submit(&mut self, cx: &mut Cx<Self>) {
        if self.exchanging {
            return;
        }
        let input = self.code_field.read(cx).text().trim().to_owned();
        if input.is_empty() {
            self.failed = Some(olo_kit::words::tr("Paste the authorization code or callback URL first.").to_string());
            return;
        }
        if self.demo {
            self.failed = Some(olo_kit::words::tr("This is a preview with sample accounts: sign-in is disabled in demo mode.").to_string());
            return;
        }
        // Validate syntax up front so a bad paste gives instant feedback without a network round-trip.
        if let Err(why) = self.flow.parse_code(&input) {
            self.failed = Some(why);
            return;
        }
        self.exchanging = true;
        self.failed = None;
        self.code_field.update(cx, |f, cx| f.set_enabled(false, cx));
        let flow = self.flow.clone();
        let pool = self.pool.clone();
        let tx = cx.messenger();
        let _ = std::thread::Builder::new().name("pool-manual-sign-in".into()).spawn(move || {
            let res = pool.as_ref().map_or(Ok(()), |pool| pool.check_sign_in(flow.provider())).and_then(|()| flow.exchange(&input, &Upstreams::from_env()));
            tx.send(ManualMsg::Exchanged(res));
        });
    }
}

impl View for ManualSignInSheet {
    type Message = ManualMsg;

    fn message(&mut self, message: ManualMsg, cx: &mut Cx<Self>) {
        if self.pool.as_ref().is_some_and(|pool| pool.check_sign_in(self.flow.provider()).is_err()) {
            return cx.close_window();
        }
        match message {
            ManualMsg::CheckOwnership => return,
            ManualMsg::CopyLink => {
                clipboard::write(ClipboardItem::new_string(self.flow.url().to_owned()));
                self.copied = self.copied.wrapping_add(1).max(1);
                let token = self.copied;
                cx.after(Duration::from_millis(2500), ManualMsg::CopyReset(token));
                self.code_field.focus(cx);
            }
            ManualMsg::CopyReset(token) => {
                if self.copied == token {
                    self.copied = 0;
                }
            }
            ManualMsg::CodeChanged => {
                if self.failed.is_some() {
                    self.failed = None;
                }
            }
            ManualMsg::Submit => self.submit(cx),
            ManualMsg::Exchanged(Ok(found)) => {
                (self.on_done)(found);
                return cx.close_window();
            }
            ManualMsg::Exchanged(Err(why)) => {
                self.exchanging = false;
                self.failed = Some(why);
                self.code_field.update(cx, |f, cx| f.set_enabled(true, cx));
                self.code_field.focus(cx);
            }
            ManualMsg::Cancel => return cx.close_window(),
        }
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        let sec = style::secondary_text(&p);
        let provider = self.flow.provider();
        let client = provider.client();
        let has_code = !self.code_field.read(cx).text().trim().is_empty();
        let exchanging = self.exchanging;
        let copied = self.copied > 0;
        let small = |text: String| StringView::new(text).size(style::SMALL_SIZE).wrap(true);
        let gap = |h: f32| div().h(px(h)).flex_shrink_0();

        let heading = match (&self.target_name, &self.host) {
            (Some(name), Some(host)) => olo_kit::tr!("Sign in to {} on {}", name, host).to_string(),
            (Some(name), None) => olo_kit::tr!("Sign in to {}", name).to_string(),
            (None, Some(host)) => olo_kit::tr!("Sign in to {} on {}", client, host).to_string(),
            (None, None) => olo_kit::tr!("Sign in to {}", client).to_string(),
        };
        let step1 = olo_kit::words::tr("1. Copy this link and open it in any browser (for example, a private window or another profile) to sign in:").to_string();
        let step2 = match provider {
            Provider::Claude => olo_kit::words::tr("2. After signing in, paste the authentication code shown on the page below:").to_string(),
            Provider::Codex => {
                olo_kit::words::tr("2. After signing in, your browser redirects to a local address (the page won’t load). Paste that full URL from the address bar — or its code — below:").to_string()
            }
            Provider::Antigravity => olo_kit::words::tr("2. After signing in, paste the authorization code or callback URL below:").to_string(),
        };

        // Read-only sunken URL well matching TextField's chrome, clickable to copy.
        let bg = p.document_background;
        let url_bg = canvas(move |g, b| {
            let pal = theme::palette();
            style::fill_rect(g, b, style::c(bg));
            style::sunken(g, b, &pal, false);
        })
        .paint_key(style::key((bg, p.shadow, p.panel_background)))
        .absolute()
        .inset_0();
        let url_box = div()
            .id("manual-url-box")
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(m::CONTROL_HEIGHT))
            .cursor(CursorStyle::PointingHand)
            .on_click(cx.msg::<ClickEvent>(ManualMsg::CopyLink))
            .child(url_bg)
            .child(
                div()
                    .relative()
                    .size_full()
                    .px(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(StringView::new(self.flow.url().to_owned()).mono(true).size(style::SMALL_SIZE).beside(style::PLAIN_SIZE).cut(true).height(m::CONTROL_HEIGHT)),
            );

        let copy_w = button_width("Copy Link", false).max(button_width("Copied", false));
        let copy_btn = Button::new(if copied { "Copied" } else { "Copy Link" }).id("manual-copy-link").min_width(copy_w).enabled(!exchanging).on_click(cx.msg::<ClickEvent>(ManualMsg::CopyLink));

        let url_row = div().w_full().flex().flex_row().items_center().gap(px(m::SPACING)).child(url_box).child(copy_btn);

        let where_note = match &self.host {
            Some(host) => olo_kit::tr!("This sign-in is {}’s Token Pool’s own and won’t disturb your other sessions.", host).to_string(),
            None => olo_kit::words::tr("This sign-in is Token Pool’s own and won’t disturb your other sessions.").to_string(),
        };

        let mut frame = AlertFrame::new("token-pool")
            .child(alert_title(heading))
            .child(gap(m::TIGHT))
            .child(small(step1))
            .child(gap(m::TIGHT))
            .child(url_row)
            .child(gap(m::SPACING))
            .child(small(step2))
            .child(gap(m::TIGHT))
            .child(TextControl::new(cx, &self.code_field))
            .child(gap(m::TIGHT))
            .child(small(where_note).color(sec));

        if let Some(why) = &self.failed {
            frame = frame.child(gap(m::SPACING)).child(small(why.clone()).color(style::c(p.failure)));
        }

        let sign_in_w = button_width("Sign In", true).max(button_width("Signing In…", true));
        let buttons = button_row().child(Button::new("Cancel").id("manual-cancel").enabled(!exchanging).on_click(cx.msg::<ClickEvent>(ManualMsg::Cancel))).child(
            Button::new(if exchanging { "Signing In…" } else { "Sign In" })
                .id("manual-sign-in")
                .default(true)
                .min_width(sign_in_w)
                .enabled(!exchanging && has_code)
                .on_click(cx.msg::<ClickEvent>(ManualMsg::Submit)),
        );

        frame.child(gap(m::WINDOW_INSET)).child(buttons).into_element().track_focus(&self.focus).on_key_down(cx.listener(|v: &mut ManualSignInSheet, e: &KeyDownEvent, cx| {
            if e.keystroke.key == "escape" && !v.exchanging {
                cx.stop_propagation();
                cx.close_window();
            }
        }))
    }
}

/// Open the manual sign-in dialog in demo mode (`OLO_POOL_DEMO_MANUAL=claude|codex|error`)
/// for visual review and layout linting.
pub fn demo(mode: &str) -> Option<WindowHandle<ManualSignInSheet>> {
    let (provider, err) = match mode {
        "claude" => (Provider::Claude, None),
        "codex" => (Provider::Codex, None),
        "error" => (Provider::Claude, Some("That code is from a different sign-in link. Copy the link above and sign in from it.".to_owned())),
        _ => return None,
    };
    let host = crate::aggregate::demo_host();
    let flow = Arc::new(ManualFlow::begin(provider, Some("alex@work.example"), &Pages::default()).ok()?);
    Some(ManualSignInSheet::open_flow(flow, host, None, true, err, Arc::new(|_| {}), None))
}
