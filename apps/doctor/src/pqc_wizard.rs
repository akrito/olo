//! Interactive Post-Quantum Transition Wizard for Olo Doctor.
//!
//! Review the proposed system changes, replace keys and check the result.
//! Doctor keeps Undo for new SSH preferences. It never offers to reinstall
//! the invalid file that a repair replaced.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use olo_kit::words::of_said;
use olo_kit::{
    Child, ClickEvent, ClipboardItem, Cx, Element, ParentElement as _, ScrollHandle, Styled as _, View, WindowHandle, WindowOptions, canvas, clipboard, div, icons, metrics as m, px, style, theme,
    widgets::{Button, CheckBox, ScrollView, StringView, Tag, TextControl, TextField, button_row, text_field},
};
use zeroize::Zeroizing;

use crate::{
    checks::{Roots, Severity},
    fix::Step,
    helper::{self, FromHelper, Helper, ToHelper},
    pqc::{self, GeneratedSshKey, OsUpgrade, PqcAudit},
};

const TITLE: &str = "Post-Quantum Transition";
const WIDTH: f32 = 620.0;
const HEIGHT: f32 = 580.0;
const MIN_WIDTH: f32 = 440.0;
const MIN_HEIGHT: f32 = 360.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardStep {
    OsUpgrades,
    ManualItems,
    Summary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RunState {
    Running,
    Done,
    Failed(String),
}

pub enum Msg {
    Audited(PqcAudit),
    Helper(Option<FromHelper>),
    DemoDone(String),
    GoTo(WizardStep),
    ToggleUpgrade(String, bool),
    ApplySelected,
    GenerateSshKey,
    SshKeyReady(Result<GeneratedSshKey, String>),
    CopySshPub,
    GenerateWgPsk,
    CopyWgPsk,
    OpenDiskBackup,
    ClearCopied(u64),
    Close,
}

pub struct PqcWizard {
    step: WizardStep,
    audit: Option<PqcAudit>,
    scanning: bool,
    selected: BTreeSet<String>,
    outcomes: BTreeMap<String, RunState>,
    progress: BTreeMap<String, String>,
    helper: Option<Helper>,
    helper_ready: bool,
    queued: Vec<(u64, String, Vec<Step>)>,
    running: BTreeMap<u64, String>,
    next_run: u64,
    scroll: ScrollHandle,
    // Step 2: SSH key replacement form
    ssh_name: Child<TextField>,
    ssh_comment: Child<TextField>,
    ssh_pass: Child<TextField>,
    generating_ssh: bool,
    generated_ssh: Option<GeneratedSshKey>,
    ssh_error: Option<String>,
    // Step 2: WireGuard 256-bit PSK generator
    generated_psk: Option<Zeroizing<String>>,
    wg_error: Option<String>,
    // Copy confirmation toast counter
    copied_tag: Option<(&'static str, u64)>,
    copy_seq: u64,
    on_finished: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl PqcWizard {
    /// Open the Post-Quantum Transition Wizard window.
    pub fn open(on_finished: Option<Arc<dyn Fn() + Send + Sync>>) -> WindowHandle<PqcWizard> {
        olo_kit::open_window(WindowOptions::new(TITLE, WIDTH, HEIGHT).min_size(MIN_WIDTH, MIN_HEIGHT).keep_size(TITLE), move |cx| {
            let default_comment = default_ssh_comment();
            let ssh_name = text_field(cx, |f| f.name("New SSH key filename").with_text("id_ed25519_pqc").hint("id_ed25519_pqc"));
            let ssh_comment = text_field(cx, |f| f.name("SSH key comment").with_text(default_comment).hint("user@host"));
            let ssh_pass = text_field(cx, |f| f.name("Passphrase (optional)").password(true).hint("Optional passphrase"));
            let mut w = PqcWizard {
                step: WizardStep::OsUpgrades,
                audit: None,
                scanning: false,
                selected: BTreeSet::new(),
                outcomes: BTreeMap::new(),
                progress: BTreeMap::new(),
                helper: None,
                helper_ready: false,
                queued: Vec::new(),
                running: BTreeMap::new(),
                next_run: 0,
                scroll: ScrollHandle::new(),
                ssh_name,
                ssh_comment,
                ssh_pass,
                generating_ssh: false,
                generated_ssh: None,
                ssh_error: None,
                generated_psk: None,
                wg_error: None,
                copied_tag: None,
                copy_seq: 0,
                on_finished,
            };
            w.scan(cx);
            w
        })
    }

    fn scan(&mut self, cx: &mut Cx<Self>) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        let demo = crate::demo::on();
        cx.work(move || if demo { pqc::demo_audit() } else { pqc::audit(&Roots::real()) }, Msg::Audited);
        cx.invalidate();
    }

    fn audited(&mut self, audit: PqcAudit, cx: &mut Cx<Self>) {
        self.scanning = false;
        let first = self.audit.is_none();
        if first {
            for u in &audit.os_upgrades {
                if !matches!(u.severity, Severity::Suggestion) {
                    self.selected.insert(u.id.clone());
                }
            }
        } else {
            let valid: BTreeSet<&str> = audit.os_upgrades.iter().map(|u| u.id.as_str()).collect();
            self.selected.retain(|id| valid.contains(id.as_str()));
        }
        self.audit = Some(audit);
        cx.invalidate();
    }

    fn busy(&self) -> bool {
        !self.queued.is_empty() || !self.running.is_empty() || self.outcomes.values().any(|s| *s == RunState::Running)
    }

    fn apply_selected(&mut self, cx: &mut Cx<Self>) {
        let Some(audit) = &self.audit else { return };
        let chosen: Vec<OsUpgrade> = audit.os_upgrades.iter().filter(|u| self.selected.contains(&u.id) && self.outcomes.get(&u.id) != Some(&RunState::Running)).cloned().collect();
        if chosen.is_empty() {
            return;
        }
        let demo = crate::demo::on();
        for u in chosen {
            self.outcomes.insert(u.id.clone(), RunState::Running);
            if demo {
                let to = cx.messenger();
                let id = u.id.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(450));
                    to.send(Msg::DemoDone(id));
                });
            } else {
                self.as_root(u.id, u.fix.steps, cx);
            }
        }
        cx.invalidate();
    }

    fn as_root(&mut self, id: String, steps: Vec<Step>, cx: &mut Cx<Self>) {
        if self.helper.is_none() {
            let to = cx.messenger();
            match Helper::start(helper::way(), move |m| {
                to.send(Msg::Helper(m));
            }) {
                Ok(h) => {
                    self.helper = Some(h);
                    self.helper_ready = false;
                }
                Err(e) => {
                    self.outcomes.insert(id, RunState::Failed(format!("Administrator permission unavailable: {e}")));
                    return cx.invalidate();
                }
            }
        }
        self.next_run += 1;
        self.queued.push((self.next_run, id, steps));
        self.send_queued();
    }

    fn send_queued(&mut self) {
        if !self.helper_ready {
            return;
        }
        let Some(h) = &self.helper else { return };
        for (run, id, steps) in self.queued.drain(..) {
            h.send(&ToHelper::Run { id: run, steps });
            self.running.insert(run, id);
        }
    }

    fn heard(&mut self, m: Option<FromHelper>, cx: &mut Cx<Self>) {
        match m {
            Some(FromHelper::Ready) => {
                self.helper_ready = true;
                self.send_queued();
            }
            Some(FromHelper::Progress { id, text }) => {
                if let Some(fid) = self.running.get(&id) {
                    self.progress.insert(fid.clone(), text);
                }
            }
            Some(FromHelper::Done { id, results, undo, kept }) => {
                if let Some(fid) = self.running.remove(&id) {
                    self.progress.remove(&fid);
                    let outcome = match results.iter().find_map(|r| r.as_ref().err()) {
                        Some(e) => RunState::Failed(e.clone()),
                        None => RunState::Done,
                    };
                    if outcome == RunState::Done
                        && !crate::demo::on()
                        && let Some(u) = self.audit.as_ref().and_then(|a| a.os_upgrades.iter().find(|u| u.id == fid))
                    {
                        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                        let _ = crate::applied::add(crate::applied::Applied { id: fid.clone(), title: u.title.clone(), label: u.fix.label.clone(), at, root: u.fix.root, undo, kept });
                    }
                    self.outcomes.insert(fid, outcome);
                    if !self.busy() {
                        if let Some(cb) = &self.on_finished {
                            cb();
                        }
                        self.scan(cx);
                    }
                }
            }
            None => {
                let why = if self.helper_ready { "The administrator helper stopped." } else { "Administrator authentication was cancelled." };
                let left: Vec<String> = self.queued.drain(..).map(|(_, id, _)| id).chain(std::mem::take(&mut self.running).into_values()).collect();
                for id in left {
                    self.progress.remove(&id);
                    self.outcomes.insert(id, RunState::Failed(why.into()));
                }
                self.helper = None;
                self.helper_ready = false;
            }
        }
        cx.invalidate();
    }

    fn note_copied(&mut self, tag: &'static str, cx: &mut Cx<Self>) {
        self.copy_seq += 1;
        let seq = self.copy_seq;
        self.copied_tag = Some((tag, seq));
        cx.after(Duration::from_secs(3), Msg::ClearCopied(seq));
        cx.invalidate();
    }

    fn step_bar(&self) -> Element {
        let p = theme::palette();
        let steps = [(WizardStep::OsUpgrades, "1. OS Upgrades"), (WizardStep::ManualItems, "2. Keys & Tunnels"), (WizardStep::Summary, "3. Verification")];
        let mut bar = div().flex().flex_wrap().items_center().gap(px(m::SPACING));
        for (s, label) in steps {
            let active = self.step == s;
            let done = (self.step as u8) > (s as u8);
            let ink = style::card_ink(&p);
            let fg = if active {
                style::c(p.control_text)
            } else if done {
                style::c(p.hue_text(olo_theme::Hue::Green))
            } else {
                ink.dim
            };
            bar = bar.child(StringView::new(label).bold(active).color(fg));
        }
        bar
    }

    fn body_os_upgrades(&self, audit: &PqcAudit, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        let ink = style::card_ink(&p);
        let green = style::c(p.hue_text(olo_theme::Hue::Green));
        let mut col = div().flex().flex_col().gap(px(m::SECTION)).p(px(m::SPACING));

        // 1. Actionable OS-level upgrades first (above the fold, matching Step 1's title)
        let mut os_card = panel().gap(px(m::STACK));
        for item in &audit.ssh_manual {
            os_card = os_card.child(StringView::new(of_said(&item.name)).bold(true).wrap(true).color(ink.text)).child(StringView::new(of_said(&item.detail)).wrap(true).color(ink.dim));
        }
        if audit.os_upgrades.is_empty() && audit.ssh_manual.is_empty() {
            os_card = os_card.child(StringView::new("OS-Level Hardening").bold(true).color(ink.text)).child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(m::MARK_GAP))
                    .child(check_mark_box(green))
                    .child(StringView::new("All automatic OS-level post-quantum upgrades are already in place.").wrap(true).color(ink.text)),
            );
        } else if !audit.os_upgrades.is_empty() {
            os_card =
                os_card.child(StringView::new("Recommended OS-Level Upgrades").bold(true).color(ink.text)).child(StringView::new("Choose the system upgrades to apply now.").wrap(true).color(ink.dim));
            for u in &audit.os_upgrades {
                let id = u.id.clone();
                let checked = self.selected.contains(&u.id);
                let state = self.outcomes.get(&u.id);
                let running = state == Some(&RunState::Running);
                let tag_fill = p.hue(match u.severity {
                    Severity::Critical => olo_theme::Hue::Red,
                    Severity::Problem => olo_theme::Hue::Orange,
                    Severity::Advice => olo_theme::Hue::Blue,
                    Severity::Suggestion => olo_theme::Hue::Green,
                });
                let status_line: Option<Element> = match state {
                    Some(RunState::Running) => Some(div().child(StringView::new(of_said(self.progress.get(&u.id).map_or("Applying…", String::as_str))).wrap(true).color(ink.dim))),
                    Some(RunState::Done) => Some(div().flex().items_start().gap(px(m::MARK_GAP)).child(check_mark_box(green)).child(StringView::new("Applied.").color(ink.text))),
                    Some(RunState::Failed(e)) => Some(div().child(StringView::new(of_said(e)).wrap(true).color(style::c(p.failure)))),
                    None => None,
                };
                let cb = CheckBox::new(of_said(&u.title), checked)
                    .id(format!("pqc-choose-{}", u.id))
                    .mark_only()
                    .height(style::line_row(style::PLAIN_SIZE))
                    .enabled(!running)
                    .on_toggle(cx.listener(move |_, on: &bool, cx| cx.send(Msg::ToggleUpgrade(id.clone(), *on))));
                os_card = os_card.child(
                    div().flex().items_start().gap(px(m::MARK_GAP)).child(cb).child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .items_start()
                                    .gap(px(m::TIGHT))
                                    .child(Tag::new(u.severity.label()).fill(tag_fill).beside_paragraph(style::PLAIN_SIZE))
                                    .child(div().flex_1().min_w_0().child(StringView::new(of_said(&u.title)).bold(true).wrap(true).color(ink.text))),
                            )
                            .child(StringView::new(of_said(&u.summary)).wrap(true).color(ink.dim))
                            .children(status_line),
                    ),
                );
            }
        }
        col = col.child(os_card);

        // 2. Preview of user-input items waiting in Step 2
        if audit.has_manual_items() {
            let mut items = Vec::new();
            items.extend(audit.ssh_manual.iter().map(|item| of_said(&item.name)));
            if !audit.weak_ssh_keys.is_empty() {
                items.push(format!("{} weak local SSH key(s)", audit.weak_ssh_keys.len()));
            }
            if audit.user_ssh_kex_override.is_some() {
                items.push("~/.ssh/config classical-only KexAlgorithms override".into());
            }
            if !audit.weak_wireguard.is_empty() {
                items.push(format!("{} WireGuard tunnel(s) without a pre-shared key", audit.weak_wireguard.len()));
            }
            if !audit.weak_luks.is_empty() {
                items.push(format!("{} 128-bit LUKS disk volume(s)", audit.weak_luks.len()));
            }
            col = col.child(panel().gap(px(m::TIGHT)).child(StringView::new("Check in step 2").bold(true).color(ink.text)).child(StringView::new(items.join(", ")).wrap(true).color(ink.dim)));
        }

        // 3. Olo Built-in PQC status (already upgraded automatically)
        let mut olo_card = panel().gap(px(m::TIGHT)).child(StringView::new("Olo Built-In Post-Quantum Encryption (Active)").bold(true).color(ink.text));
        for layer in &audit.olo_protected {
            olo_card = olo_card.child(
                div().flex().items_start().gap(px(m::MARK_GAP)).child(check_mark_box(green)).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(StringView::new(of_said(&layer.name)).bold(true).wrap(true).color(ink.text))
                        .child(StringView::new(of_said(&layer.detail)).wrap(true).color(ink.dim)),
                ),
            );
        }
        col = col.child(olo_card);
        col
    }

    fn body_manual_items(&self, audit: &PqcAudit, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        let ink = style::card_ink(&p);
        let green = style::c(p.hue_text(olo_theme::Hue::Green));
        let mut col = div().flex().flex_col().gap(px(m::SECTION)).p(px(m::SPACING));

        if !audit.has_manual_items() && self.generated_ssh.is_none() && self.generated_psk.is_none() {
            col = col.child(
                panel()
                    .gap(px(m::TIGHT))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(m::MARK_GAP))
                            .child(check_mark_box(green))
                            .child(StringView::new("No manual key or tunnel migrations are required.").bold(true).wrap(true).color(ink.text)),
                    )
                    .child(StringView::new("No weak RSA/DSA SSH keys in ~/.ssh, WireGuard tunnels without pre-shared keys, or 128-bit LUKS volumes were found. You can still generate a fresh Ed25519 SSH key or 256-bit WireGuard pre-shared key below if you want one.").wrap(true).color(ink.dim)),
            );
        }

        for item in &audit.ssh_manual {
            col = col.child(
                panel().gap(px(m::TIGHT)).child(StringView::new(of_said(&item.name)).bold(true).wrap(true).color(ink.text)).child(StringView::new(of_said(&item.detail)).wrap(true).color(ink.dim)),
            );
        }

        // 1. SSH Key Replacement Card
        let mut ssh_card = panel().gap(px(m::TIGHT)).child(StringView::new("SSH Key Rotation").bold(true).color(ink.text));
        if audit.weak_ssh_keys.is_empty() {
            ssh_card = ssh_card.child(StringView::new("No weak DSA or RSA < 3072-bit keys were found in ~/.ssh.").wrap(true).color(ink.dim));
        } else {
            for k in &audit.weak_ssh_keys {
                ssh_card = ssh_card.child(StringView::new(format!("• {} — {} ({})", k.path, k.algorithm, k.reason)).wrap(true).color(ink.text));
            }
        }
        if let Some(line) = &audit.user_ssh_kex_override {
            ssh_card = ssh_card.child(StringView::new(format!("• ~/.ssh/config sets `{line}` — remove this line or prepend `mlkem768x25519-sha256`.")).wrap(true).color(style::c(p.failure)));
        }
        ssh_card = ssh_card
            .child(div().pt(px(m::TIGHT)).child(TextControl::new(cx, &self.ssh_name).label("Filename").divider(96.0)))
            .child(TextControl::new(cx, &self.ssh_comment).label("Comment").divider(96.0))
            .child(TextControl::new(cx, &self.ssh_pass).label("Passphrase").divider(96.0));
        if let Some(err) = &self.ssh_error {
            ssh_card = ssh_card.child(StringView::new(err).wrap(true).color(style::c(p.failure)));
        }
        let mut ssh_actions = div().flex().flex_wrap().items_center().gap(px(m::SPACING)).pt(px(m::TIGHT)).child(
            Button::new(if self.generating_ssh { "Generating…" } else { "Generate Ed25519 Key" })
                .id("pqc-gen-ssh")
                .enabled(!self.generating_ssh)
                .on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::GenerateSshKey))),
        );
        if self.generated_ssh.is_some() {
            let copied = self.copied_tag.is_some_and(|(t, _)| t == "ssh");
            ssh_actions =
                ssh_actions.child(Button::new(if copied { "Copied Public Key" } else { "Copy Public Key" }).id("pqc-copy-ssh").on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::CopySshPub))));
        }
        ssh_card = ssh_card.child(ssh_actions);
        if let Some(key) = &self.generated_ssh {
            ssh_card = ssh_card
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(m::MARK_GAP))
                        .pt(px(2.0))
                        .child(check_mark_box(green))
                        .child(div().flex_1().min_w_0().child(StringView::new(format!("Saved to {} ({})", key.private_path.display(), key.fingerprint)).wrap(true).color(ink.text))),
                )
                .child(code_box(&key.public_openssh))
                .child(StringView::new("Add this public key to GitHub and your remote servers, verify login, then retire the old weak key.").wrap(true).color(ink.dim));
        }
        col = col.child(ssh_card);

        // 2. WireGuard 256-bit Pre-Shared Key Card
        let mut wg_card = panel().gap(px(m::TIGHT)).child(StringView::new("WireGuard Quantum-Resistant Pre-Shared Keys").bold(true).color(ink.text));
        if audit.weak_wireguard.is_empty() {
            wg_card = wg_card.child(StringView::new("No WireGuard tunnels missing PresharedKey were detected.").wrap(true).color(ink.dim));
        } else {
            for w in &audit.weak_wireguard {
                wg_card = wg_card.child(
                    StringView::new(format!("• {} ({}) — {} peer(s) without a 256-bit PresharedKey. Add the same PresharedKey line under [Peer] on both ends.", w.name, w.path, w.peers_missing_psk))
                        .wrap(true)
                        .color(ink.text),
                );
            }
        }
        if let Some(err) = &self.wg_error {
            wg_card = wg_card.child(StringView::new(err).wrap(true).color(style::c(p.failure)));
        }
        let mut wg_actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(m::SPACING))
            .pt(px(m::TIGHT))
            .child(Button::new("Generate 256-Bit Pre-Shared Key").id("pqc-gen-wg").on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::GenerateWgPsk))));
        if self.generated_psk.is_some() {
            let copied = self.copied_tag.is_some_and(|(t, _)| t == "wg");
            wg_actions = wg_actions
                .child(Button::new(if copied { "Copied (Clears in 45 s)" } else { "Copy Secret PSK" }).id("pqc-copy-wg").on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::CopyWgPsk))));
        }
        wg_card = wg_card.child(wg_actions);
        if let Some(psk) = &self.generated_psk {
            wg_card = wg_card
                .child(code_box(&format!("PresharedKey = {}", psk.as_str())))
                .child(StringView::new("Paste this exact line into the [Peer] section on both this computer and the remote WireGuard peer.").wrap(true).color(ink.dim));
        }
        col = col.child(wg_card);

        // 3. LUKS Disk Encryption Card (shown when weak LUKS volumes exist)
        if !audit.weak_luks.is_empty() {
            let mut luks_card = panel().gap(px(m::TIGHT)).child(StringView::new("Disk Encryption (LUKS → AES-256-XTS)").bold(true).color(ink.text));
            for l in &audit.weak_luks {
                luks_card = luks_card.child(StringView::new(format!("• {} — {}", l.name, l.detail)).wrap(true).color(ink.text));
            }
            luks_card = luks_card
                .child(
                    StringView::new("Upgrading an encrypted disk from 128-bit to 256-bit AES-XTS (512-bit XTS key + Argon2id) must be done carefully after a verified backup:\n1. Back up with Olo DiskBackup first.\n2. Boot from a Fedora live USB and run:\n   sudo cryptsetup reencrypt --cipher aes-xts-plain64 --key-size 512 --pbkdf argon2id /dev/<partition>")
                        .wrap(true)
                        .color(ink.dim),
                )
                .child(
                    div().pt(px(m::TIGHT)).child(
                        Button::new("Open DiskBackup")
                            .id("pqc-open-backup")
                            .on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::OpenDiskBackup))),
                    ),
                );
            col = col.child(luks_card);
        }
        col
    }

    fn body_summary(&self, audit: &PqcAudit) -> Element {
        let p = theme::palette();
        let ink = style::card_ink(&p);
        let green = style::c(p.hue_text(olo_theme::Hue::Green));
        let amber = style::c(p.hue_text(olo_theme::Hue::Orange));
        let mut col = div().flex().flex_col().gap(px(m::SECTION)).p(px(m::SPACING));

        // Remaining items first so anything still needing attention surfaces immediately.
        if !audit.os_upgrades.is_empty() || audit.has_manual_items() {
            let mut rem = panel().gap(px(m::TIGHT)).child(StringView::new("Remaining Items").bold(true).color(amber));
            for u in &audit.os_upgrades {
                rem = rem.child(StringView::new(olo_kit::tr!("• {} (not applied)", of_said(&u.title))).wrap(true).color(ink.text));
            }
            for item in &audit.ssh_manual {
                rem = rem.child(StringView::new(of_said(&item.name)).bold(true).wrap(true).color(ink.text)).child(StringView::new(of_said(&item.detail)).wrap(true).color(ink.dim));
            }
            for k in &audit.weak_ssh_keys {
                rem = rem.child(StringView::new(format!("• {} ({}) — retire once replacement key is deployed", k.path, k.algorithm)).wrap(true).color(ink.text));
            }
            for w in &audit.weak_wireguard {
                rem = rem.child(StringView::new(format!("• WireGuard {} — add PresharedKey on both ends", w.name)).wrap(true).color(ink.text));
            }
            for l in &audit.weak_luks {
                rem = rem.child(StringView::new(format!("• LUKS {} ({}) — offline reencrypt after backup", l.name, l.detail)).wrap(true).color(ink.text));
            }
            col = col.child(rem);
        }

        let mut ok_card = panel().gap(px(m::TIGHT)).child(StringView::new("Protected Layers").bold(true).color(ink.text));
        for layer in audit.olo_protected.iter().chain(audit.os_protected.iter()) {
            ok_card = ok_card.child(
                div().flex().items_start().gap(px(m::MARK_GAP)).child(check_mark_box(green)).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(StringView::new(of_said(&layer.name)).bold(true).wrap(true).color(ink.text))
                        .child(StringView::new(of_said(&layer.detail)).wrap(true).color(ink.dim)),
                ),
            );
        }
        col = col.child(ok_card);

        let mut ext = panel().gap(px(m::TIGHT)).child(StringView::new("External Protocol Standards (Fixed by Third Parties)").bold(true).color(ink.text));
        for e in &audit.external_standards {
            ext = ext.child(div().flex().flex_col().gap(px(2.0)).child(StringView::new(&e.name).bold(true).wrap(true).color(ink.text)).child(StringView::new(&e.detail).wrap(true).color(ink.dim)));
        }
        col = col.child(ext);
        col
    }
}

impl View for PqcWizard {
    type Message = Msg;

    fn message(&mut self, msg: Msg, cx: &mut Cx<Self>) {
        match msg {
            Msg::Audited(a) => self.audited(a, cx),
            Msg::Helper(m) => self.heard(m, cx),
            Msg::DemoDone(id) => {
                self.outcomes.insert(id.clone(), RunState::Done);
                if let Some(a) = &mut self.audit {
                    if let Some(pos) = a.os_upgrades.iter().position(|u| u.id == id) {
                        let done = a.os_upgrades.remove(pos);
                        a.os_protected.push(pqc::ProtectedLayer { name: done.title, detail: done.summary });
                    }
                    self.selected.remove(&id);
                }
                cx.invalidate();
            }
            Msg::GoTo(step) => {
                self.step = step;
                self.scroll = ScrollHandle::new();
                if step == WizardStep::Summary && !crate::demo::on() {
                    self.scan(cx);
                }
                cx.invalidate();
            }
            Msg::ToggleUpgrade(id, on) => {
                if on {
                    self.selected.insert(id);
                } else {
                    self.selected.remove(&id);
                }
                cx.invalidate();
            }
            Msg::ApplySelected => self.apply_selected(cx),
            Msg::GenerateSshKey => {
                if self.generating_ssh {
                    return;
                }
                let name = self.ssh_name.read(cx).text().to_owned();
                let comment = self.ssh_comment.read(cx).text().to_owned();
                let pass = self.ssh_pass.read(cx).text().to_owned();
                self.generating_ssh = true;
                self.ssh_error = None;
                let demo = crate::demo::on();
                cx.work(
                    move || {
                        let dir =
                            if demo { PathBuf::from(format!("/var/tmp/olo-pqc-wizard-demo-{}", std::process::id())) } else { PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".ssh") };
                        pqc::generate_ed25519_ssh_key(&dir, &name, &comment, &pass)
                    },
                    Msg::SshKeyReady,
                );
                cx.invalidate();
            }
            Msg::SshKeyReady(res) => {
                self.generating_ssh = false;
                match res {
                    Ok(key) => {
                        self.generated_ssh = Some(key);
                        self.ssh_error = None;
                    }
                    Err(e) => self.ssh_error = Some(e),
                }
                cx.invalidate();
            }
            Msg::CopySshPub => {
                if let Some(key) = &self.generated_ssh {
                    clipboard::write(ClipboardItem::new_string(key.public_openssh.clone()));
                    self.note_copied("ssh", cx);
                }
            }
            Msg::GenerateWgPsk => match pqc::generate_wireguard_psk() {
                Ok(psk) => {
                    self.generated_psk = Some(psk);
                    self.wg_error = None;
                    cx.invalidate();
                }
                Err(e) => {
                    self.wg_error = Some(e);
                    cx.invalidate();
                }
            },
            Msg::CopyWgPsk => {
                if let Some(psk) = &self.generated_psk {
                    olo_kit::copy::secret(psk.as_str(), Duration::from_secs(45));
                    self.note_copied("wg", cx);
                }
            }
            Msg::OpenDiskBackup => {
                let argv: Vec<std::ffi::OsString> = [std::ffi::OsString::from("olo-diskbackup")].into_iter().collect();
                let _ = olo_xdg::open::spawn(&argv);
            }
            Msg::ClearCopied(seq) => {
                if self.copied_tag.is_some_and(|(_, s)| s == seq) {
                    self.copied_tag = None;
                    cx.invalidate();
                }
            }
            Msg::Close => {
                if let Some(cb) = &self.on_finished {
                    cb();
                }
                cx.close_window();
            }
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        let icon = canvas(|g, b| {
            icons::paint(g, style::snap_centred(g, b.center(), 32.0, 32.0), "doctor");
        })
        .paint_key(style::key("pqc-wizard-icon"))
        .size(px(32.0))
        .flex_shrink_0();

        let header = div()
            .flex()
            .items_center()
            .gap(px(m::SPACING))
            .child(icon)
            .child(div().flex_1().min_w_0().flex().flex_col().gap(px(2.0)).child(StringView::new("Post-Quantum Cryptography Transition").bold(true).wrap(true)).child(self.step_bar()));

        let content = match &self.audit {
            None => div().p(px(m::SPACING)).child(StringView::new("Auditing system cryptography…").dim(true)),
            Some(audit) => match self.step {
                WizardStep::OsUpgrades => self.body_os_upgrades(audit, cx),
                WizardStep::ManualItems => self.body_manual_items(audit, cx),
                WizardStep::Summary => self.body_summary(audit),
            },
        };

        let busy = self.busy();
        let pending_selected = self.audit.as_ref().map_or(0, |a| a.os_upgrades.iter().filter(|u| self.selected.contains(&u.id)).count());

        let footer = match self.step {
            WizardStep::OsUpgrades => {
                let mut right = button_row();
                if pending_selected > 0 {
                    right = right
                        .child(
                            Button::new(if busy { "Applying…" } else { "Apply Selected Upgrades" })
                                .id("pqc-apply")
                                .default(true)
                                .enabled(!busy)
                                .on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::ApplySelected))),
                        )
                        .child(Button::new("Next").id("pqc-next").enabled(!busy).on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::GoTo(WizardStep::ManualItems)))));
                } else {
                    right = right.child(
                        Button::new("Next")
                            .id("pqc-next")
                            .default(true)
                            .enabled(!busy && self.audit.is_some())
                            .on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::GoTo(WizardStep::ManualItems)))),
                    );
                }
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(m::SPACING))
                    .child(Button::new("Close").id("pqc-close").enabled(!busy).on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::Close))))
                    .child(right)
            }
            WizardStep::ManualItems => div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(m::SPACING))
                .child(Button::new("Back").id("pqc-back").on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::GoTo(WizardStep::OsUpgrades)))))
                .child(button_row().child(Button::new("Review Summary").id("pqc-next").default(true).on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::GoTo(WizardStep::Summary)))))),
            WizardStep::Summary => div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(m::SPACING))
                .child(Button::new("Back").id("pqc-back").on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::GoTo(WizardStep::ManualItems)))))
                .child(button_row().child(Button::new("Done").id("pqc-done").default(true).on_click(cx.listener(|_, _: &ClickEvent, cx| cx.send(Msg::Close))))),
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .p(px(m::WINDOW_INSET))
            .child(header)
            .child(div().flex_1().min_h_0().child(ScrollView::new(&self.scroll).background(style::card_paper(&p).0).child(content)))
            .child(footer)
    }
}

fn panel() -> Element {
    let paper = canvas(move |g, b| {
        style::card(g, b, &theme::palette(), false, false);
    })
    .paint_key(0)
    .absolute()
    .inset_0();
    div().relative().flex().flex_col().p(px(m::CARD_INSET)).child(paper)
}

fn code_box(text: &str) -> Element {
    let p = theme::palette();
    let (bg, border) = style::card_paper(&p);
    let ink = style::card_ink(&p);
    div().p(px(m::TIGHT)).rounded(px(3.0)).bg(style::c(bg)).border_1().border_color(style::c(border)).child(StringView::new(text.to_owned()).mono(true).wrap(true).color(ink.text))
}

fn check_mark_box(color: olo_kit::Hsla) -> Element {
    let middle = style::paragraph_caps_middle(style::PLAIN_SIZE);
    canvas(move |g, b| {
        let r = style::snap_centred(g, olo_kit::point(b.center().x, b.top() + px(middle)), 10.0, 8.0);
        style::check_mark(g, r, color);
    })
    .paint_key(style::key(("pqc-mark", color.h.to_bits(), color.s.to_bits(), color.l.to_bits())))
    .w(px(m::MARK_SIZE))
    .h(px(style::line_row(style::PLAIN_SIZE)))
    .flex_shrink_0()
}

fn default_ssh_comment() -> String {
    if crate::demo::on() {
        return "dana@example.invalid".into();
    }
    let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
    let host = std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| "olo".into());
    format!("{user}@{host}")
}
