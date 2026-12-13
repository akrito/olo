//! Agent elevation actions and the admin key choice.
use crate::config::{HostEntry, SshAuth};
use olo_armada_proto::{AgentView, DaemonStatus};
use olo_kit::widgets::{Button, MenuField, TextControl, TextField};
use olo_kit::{Child, Cx, Element, IntoElement as _, Menu, ParentElement as _, Styled as _, View, WindowOptions, div, open_window, px};
use std::time::Duration;

const MINUTE_MS: u64 = 60_000;

#[derive(Clone, Copy)]
pub(crate) struct Payload {
    pub helper: &'static [u8],
    pub helper_sha256: &'static str,
    pub plugin: &'static [u8],
    pub plugin_sha256: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/elevation_payload.rs"));

#[derive(Clone, Debug)]
pub(crate) struct Target {
    pub host: String,
    pub tree: String,
    pub handle: String,
    pub minutes: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct Credentials {
    pub admin: String,
    pub auth: SshAuth,
}

impl Credentials {
    pub(crate) fn from_host(host: &HostEntry) -> Option<Self> {
        Some(Self {
            admin: host.admin_address.clone()?,
            auth: match host.effective_ssh_auth() {
                auth @ (SshAuth::Agent { .. } | SshAuth::OpRef { .. }) => auth,
                _ => SshAuth::Agent { key_fingerprint: None },
            },
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Failure {
    Admin(String),
    Host(String),
}

pub(crate) fn reason(status: Option<&DaemonStatus>, agent: Option<&AgentView>, host: Option<&HostEntry>) -> Option<&'static str> {
    if host.is_some_and(|host| host.setup_mode.as_deref() == Some("login_user")) || status.is_none_or(|status| !status.system_elevation) {
        return Some("Set up a dedicated Armada host to use elevation.");
    }
    if PAYLOAD.is_none() {
        return Some("This build doesn’t carry Armada’s elevation files. Use a release.");
    }
    if status.and_then(|status| status.arch.as_deref()) != Some(std::env::consts::ARCH) {
        return Some("Use an Armada release for this host’s architecture.");
    }
    if agent.is_none_or(|agent| !agent.has_pty || !agent.state.is_live() || agent.lineage.read_only_fork) {
        return Some("Start the agent before elevating it.");
    }
    None
}

pub(crate) fn menu(mut menu: Menu, reason: Option<&'static str>, active: bool) -> Menu {
    if let Some(reason) = reason {
        menu = menu.item("Elevate", "agent.elevation_unavailable").enabled(false).note(reason);
    } else {
        let mut durations = Menu::new("Elevate");
        for (title, _, minutes) in olo_kit::timed_approval::LENGTHS {
            durations = durations.item(title, format!("agent.elevate.{minutes}"));
        }
        menu = menu.submenu(durations);
    }
    if active {
        menu = menu.item("End Elevation", "agent.elevation_end");
    }
    menu
}

fn remaining_ms(until: i64, now_ms: i64) -> u64 {
    until.saturating_mul(1_000).saturating_sub(now_ms).max(0) as u64
}

pub(crate) fn next_redraw(until: i64, now_ms: i64) -> Option<Duration> {
    let left = remaining_ms(until, now_ms).checked_sub(1)?;
    Some(Duration::from_millis(left % MINUTE_MS + 1))
}

pub(crate) fn active(a: &AgentView, now_ms: i64) -> Option<&olo_armada_proto::ElevationView> {
    a.elevation.as_ref().filter(|e| !a.lineage.read_only_fork && remaining_ms(e.until_epoch_secs, now_ms) > 0)
}

pub(crate) fn banner(until: i64, now_ms: i64) -> String {
    olo_kit::tr!("{} min left", remaining_ms(until, now_ms).div_ceil(MINUTE_MS))
}

pub(crate) fn select_admin(host: HostEntry, chosen: impl Fn(Credentials) + Send + Sync + 'static) {
    let title = if host.is_this_computer() { olo_kit::tr!("Admin SSH Key for This Computer").to_owned() } else { olo_kit::tr!("Admin SSH Key for {}", host.shown_label()) };
    let existing = Credentials::from_host(&host);
    let admin = existing.as_ref().map(|auth| auth.admin.clone()).unwrap_or_default();
    let reference = existing.as_ref().and_then(|auth| match &auth.auth {
        SshAuth::OpRef { reference } => Some(reference.clone()),
        _ => None,
    });
    let first = usize::from(reference.is_some());
    let chosen = std::sync::Arc::new(chosen);
    open_window(WindowOptions::new(title, 460.0, 1.0).fits_content().dialog(), move |cx| {
        let address = cx.new_view(|_| TextField::new().name("SSH Address").hint("user-with-sudo@host:22").with_text(admin.clone()));
        let reference = cx.new_view(|_| TextField::new().name("Password Item:").hint("op://Vault/Item").with_text(reference.clone().unwrap_or_default()));
        for field in [&address, &reference] {
            cx.subscribe(field, |this: &mut AdminPicker, event: &olo_kit::widgets::TextFieldEvent, cx| match event {
                olo_kit::widgets::TextFieldEvent::Entered => this.message(Pick::Continue, cx),
                _ => this.message(Pick::FieldsChanged, cx),
            });
        }
        AdminPicker { address, reference, source: first, chosen: chosen.clone() }
    });
}

struct AdminPicker {
    address: Child<TextField>,
    reference: Child<TextField>,
    source: usize,
    chosen: std::sync::Arc<dyn Fn(Credentials) + Send + Sync>,
}

#[derive(Clone)]
enum Pick {
    Source(usize),
    Continue,
    Cancel,
    FieldsChanged,
}

impl View for AdminPicker {
    type Message = Pick;

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let labels = crate::host_wizard::elevation_auth_labels();
        let input = TextControl::new(cx, &self.address).label("SSH Address:").divider(125.0);
        let menu = MenuField::new("elevation-key-source", labels, self.source).label("SSH Key:").divider(125.0).on_change(cx.msg_with(|i: &usize| Pick::Source(*i)));
        let password = (self.source == 1).then(|| TextControl::new(cx, &self.reference).label("Password Item:").divider(125.0));
        let ready = !self.address.read(cx).text().trim().is_empty() && (self.source == 0 || self.reference.read(cx).text().trim().starts_with("op://"));
        div()
            .flex()
            .flex_col()
            .w_full()
            .p(px(olo_kit::metrics::WINDOW_INSET))
            .gap(px(olo_kit::metrics::SPACING))
            .child(input)
            .child(menu)
            .children(password)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(olo_kit::metrics::SPACING))
                    .child(Button::new("Cancel").on_click(cx.msg(Pick::Cancel)))
                    .child(Button::new("Continue").enabled(ready).default(true).on_click(cx.msg(Pick::Continue))),
            )
            .into_element()
    }

    fn message(&mut self, msg: Pick, cx: &mut Cx<Self>) {
        match msg {
            Pick::Source(index) => {
                self.source = index;
                cx.invalidate();
            }
            Pick::Cancel => cx.close_window(),
            Pick::FieldsChanged => cx.invalidate(),
            Pick::Continue => {
                let admin = self.address.read(cx).text().trim().to_owned();
                let reference = self.reference.read(cx).text().trim().to_owned();
                if !admin.is_empty() && (self.source == 0 || reference.starts_with("op://")) {
                    let auth = if self.source == 0 { SshAuth::Agent { key_fingerprint: None } } else { SshAuth::OpRef { reference } };
                    (self.chosen)(Credentials { admin, auth });
                    cx.close_window();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use olo_kit::menu::MenuItem;

    #[test]
    fn elevation_menu_uses_the_shared_lengths_and_offers_end_only_during_a_grant() {
        let menu = super::menu(Menu::new("Actions"), None, true);
        let MenuItem::Submenu(durations) = &menu.items[0] else { panic!("no Elevate submenu") };
        let names: Vec<_> = durations
            .items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action(action) if action.enabled => Some(action.english.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(names, ["For 5 Minutes", "For 15 Minutes", "For 1 Hour", "For 4 Hours", "For a Day"]);
        assert!(matches!(&menu.items[1], MenuItem::Action(action) if action.enabled && action.english.as_ref() == "End Elevation"));
        let disabled = super::menu(Menu::new("Actions"), Some("Set up a dedicated Armada host to use elevation."), false);
        assert!(matches!(&disabled.items[..], [MenuItem::Action(action), MenuItem::Action(note)]
            if !action.enabled && !action.informational && action.english.as_ref() == "Elevate"
                && note.informational && note.english.as_ref() == "Set up a dedicated Armada host to use elevation."));
    }

    #[test]
    fn banner_rounds_the_remaining_time_up_at_a_fake_deadline() {
        assert!(banner(900, 839_999).contains("2 min left"));
        assert!(banner(900, 840_000).contains("1 min left"));
        let a: super::AgentView = serde_json::from_value(serde_json::json!({
            "agent_id": "sam", "handle": "sam", "tree_id": "amber", "cli": "claude",
            "cwd": "Amber", "state": { "kind": "idle" }, "updated_at": 0,
            "elevation": { "generation": 4, "until_epoch_secs": 900 }
        })).unwrap();
        assert!(super::active(&a, 899_999).is_some());
        assert!(super::active(&a, 900_000).is_none());
    }

    #[test]
    fn next_elevation_redraw_follows_the_deadline_minute_boundaries() {
        assert_eq!(next_redraw(900, 815_750), Some(Duration::from_millis(24_250)));
        assert_eq!(next_redraw(900, 839_999), Some(Duration::from_millis(1)));
        assert_eq!(next_redraw(900, 840_000), Some(Duration::from_secs(60)));
        assert_eq!(next_redraw(900, 899_999), Some(Duration::from_millis(1)));
        assert_eq!(next_redraw(900, 900_000), None);
        assert_eq!(next_redraw(900, 900_001), None);
    }
}
