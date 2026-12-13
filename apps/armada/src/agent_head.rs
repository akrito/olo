//! The selected agent above its terminal. Agent Details keeps the facts a narrow tab leaves out.

use super::*;
use olo_kit::widgets::{MENU_MARK_ROOM, PaneSwitch, button_width};

fn label_width(s: &str, size: f32, weight: FontWeight) -> f32 {
    f32::from(style::text_width(s.to_owned(), size, style::ui_font(weight))).ceil() + 1.0
}

fn activity(agent: &AgentView) -> String {
    if let Some(hold) = &agent.account_hold {
        return account_hold_action(hold).to_owned();
    }
    match &agent.state {
        AgentState::WaitingApproval(b) if agent.cut_off.is_none() && b.tool.as_deref() != Some(olo_armada_proto::FOLDER_TRUST_TOOL) => return olo_kit::tr!("Needs approval").into(),
        AgentState::SlowResponseMenu { .. } => return olo_kit::tr!("Slow response").into(),
        AgentState::ContentFiltered { .. } => return olo_kit::tr!("Content filtered").into(),
        _ => {}
    }
    if let Some(said) = agent_attention(agent) {
        return said;
    }
    let mut letters = agent_state_word(agent).chars();
    letters.next().into_iter().flat_map(char::to_uppercase).chain(letters).collect()
}

fn warnings(agent: &AgentView, unlocked: bool) -> Vec<&'static str> {
    let mut words = Vec::new();
    if unlocked {
        words.push(olo_kit::words::tr("Terminal Unlocked"));
    }
    if agent.cli != CliKind::Command {
        if agent.full_permissions && !agent.lineage.read_only_fork {
            words.push(olo_kit::words::tr("Full Permissions"));
        }
        if agent.lineage.started_with.as_ref().is_some_and(|with| with.codex_unhooked.is_some()) {
            words.push(olo_kit::words::tr("Without Hooks"));
        }
    }
    words
}

fn startup(agent: &AgentView) -> Vec<String> {
    let mut lines = agent.lineage.started_with.as_ref().filter(|_| agent.cli != CliKind::Command).map(brings_said::head).unwrap_or_default();
    for line in &mut lines {
        if !line.ends_with(['.', '!', '?', '。', '！', '？', '।']) {
            line.push('.');
        }
    }
    lines
}

fn reported_model(agent: &AgentView) -> Option<&str> {
    agent
        .live_codex_footer()
        .map(|(m, _)| m.as_str())
        .or_else(|| agent.lineage.started_with.as_ref().and_then(|start| start.reported_model.as_deref()).filter(|s| !s.is_empty() && agent.has_pty && agent.state.is_live()))
}

impl ArmadaApp {
    fn facts(&self, agent: &AgentView) -> Vec<String> {
        let mut facts = Vec::new();
        if agent.cli == CliKind::Command {
            facts.push(projects::shown_path(&agent.cwd, self.host_home_ref()).to_string());
        } else {
            facts.push(reported_model(agent).map(str::to_owned).unwrap_or_else(|| olo_kit::tr!("entry model {}", agent.model.as_deref().unwrap_or(olo_kit::words::tr("default")))));
            facts.push(match agent.shown_effort() {
                Some(e) => olo_kit::tr!("{} effort", e.as_str()),
                None => olo_kit::words::tr("default effort").to_owned(),
            });
            facts.push(match agent.lineage.conversation_id.as_deref() {
                Some(id) => olo_kit::tr!("session {}", id.get(..8).unwrap_or(id)),
                None => olo_kit::words::tr("new session").to_owned(),
            });
            facts.push(olo_kit::tr!("{}% ctx", format!("{:.0}", agent.usage.context_pct)));
        }
        if agent.start_waits.is_none() && agent.has_pty && agent.state.is_live() {
            facts.push(olo_kit::tr!("{}% CPU", format!("{:.0}", agent.resources.cpu_pct)));
        }
        facts.extend(agent.owner_label.iter().cloned());
        facts
    }

    fn heading(&self, agent: &AgentView, room: f32, compact: bool, cx: &mut Cx<Self>) -> Element {
        let mut row = div().flex().flex_row().items_center().gap(px(m::TIGHT)).flex_1().min_w_0();
        if self.back_in_page() {
            row = row.child(ArrowButton::back("Show Agents").on_click(cx.msg(Msg::ShowSidebar)));
        }
        let program = program_badge(agent);
        let state = activity(agent);
        let p = theme::palette();
        let mut word = StringView::new(state.clone()).cut_words(true).height(HEAD_ROW);
        use crate::sidebar_filter::{AttentionSeverity, agent_attention_severity};
        let severity = if agent.account_hold.is_some() { AttentionSeverity::Error } else { agent_attention_severity(agent) };
        word = match severity {
            AttentionSeverity::Error => word.color(style::c(olo_theme::readable(p.failure, p.panel_background, 4.5))),
            AttentionSeverity::Warning => word.color(warning_ink_on(p.panel_background, &p)),
            AttentionSeverity::None => word,
        };
        let mut left = room - button_width("Actions", true) - MENU_MARK_ROOM - m::SPACING;
        let mut below = Vec::new();
        let mut beside = Vec::new();
        let state_w = label_width(&state, style::PLAIN_SIZE, FontWeight::NORMAL);
        for warning in warnings(agent, matches!(self.terminal.read(cx).lock(), Lock::Unlocked(_))) {
            let w = caution_width(warning) + m::TIGHT;
            if left >= w + 48.0 + state_w + m::TIGHT {
                beside.push(warning);
                left -= w;
            } else {
                below.push(warning);
            }
        }
        let name_w = label_width(&agent.handle, style::PLAIN_SIZE, FontWeight::BOLD);
        let prog_w = label_width(program, style::SMALL_SIZE, FontWeight::NORMAL) + m::TIGHT;
        let show_program = name_w + prog_w + state_w + m::TIGHT <= left;
        if show_program {
            left -= prog_w;
        }
        let name_w = name_w.min((left - state_w - m::TIGHT).max(48.0));
        row = row
            .child(status_mark_el(agent_state_mark(agent), theme::palette().panel_background))
            .child(div().w(px(name_w)).flex_shrink_0().child(StringView::new(agent.handle.clone()).bold(true).cut(true).height(HEAD_ROW)));
        if show_program {
            row = row.child(StringView::new(program).small(true).beside(style::PLAIN_SIZE).dim(true).height(HEAD_ROW));
        }
        row = row.child(div().w(px(state_w.min((left - name_w - m::TIGHT).max(0.0)))).child(word)).children(beside.into_iter().map(caution_state));
        let typing = compact.then(|| people::typing_here(self.people.typing(&agent.tree_id, &agent.handle))).flatten();
        let here = self.people.on_agent(&agent.tree_id, &agent.handle);
        let mut spare = left - name_w - state_w - m::TIGHT;
        if let Some(said) = typing {
            let w = label_width(&said, style::SMALL_SIZE, FontWeight::NORMAL) + m::TIGHT;
            if w <= spare {
                row = row.child(StringView::new(said).small(true).beside(style::PLAIN_SIZE).dim(true).height(HEAD_ROW));
                spare -= w;
            }
        }
        let head = olo_kit::person::MARK_HEAD;
        if !here.is_empty() && spare >= head + m::TIGHT {
            row = row.child(people_marks(here.to_vec(), head, style::Align::Right, None));
        }
        // (A start waiting for Codex is under way: its Stop withdraws it.)
        let is_running = (agent.has_pty || agent.start_waits.is_some()) && !matches!(agent.state, AgentState::Stopped | AgentState::Done | AgentState::Exited { .. });
        let actions = match &*self.term_lock.borrow() {
            lock @ (Lock::Locked(_) | Lock::Unlocked(_)) => lock.menu_item(Menu::new("Actions"), "agent.toggle_lock"),
            _ => Menu::new("Actions").item("Unlock Terminal…", "agent.toggle_lock").enabled(false),
        };
        let mut actions = self.elevation_menu(actions, Some(agent)).separator();
        if !is_running {
            actions = actions.item("Start", "agent.start");
        }
        let actions = actions.item("Stop", "agent.stop").enabled(is_running);
        let view = cx.view_ref();
        let actions = Button::new("Actions").id("agent-actions").menu().small().beside(style::PLAIN_SIZE).on_click(move |_: &olo_kit::ClickEvent, wcx| {
            let bounds = wcx.listener_bounds();
            olo_kit::menu::popup(wcx, actions.clone(), bounds, olo_kit::Corner::BottomLeft, move |command, wcx| view.send(wcx, Msg::RunCommand(command.to_owned())));
        });
        let title = div().flex().flex_row().items_center().gap(px(m::SPACING)).w_full().h(px(HEAD_ROW)).child(row).child(div().flex_shrink_0().child(actions));
        div().flex().flex_col().gap(px(m::TIGHT)).w_full().child(title).children(below.into_iter().map(caution_state)).into_element()
    }

    pub(super) fn agent_head(&self, agent: &AgentView, width: f32, compact: bool, cx: &mut Cx<Self>) -> Element {
        let under_name = 8.0 + m::TIGHT + if self.back_in_page() { m::CONTROL_HEIGHT + m::TIGHT } else { 0.0 };
        // When the tab panel folds away, only the workspace padding remains.
        let inset = if self.tabs_folded { m::WINDOW_INSET - m::SPACING } else { 0.0 };
        let room = width - under_name - inset;
        let head = div().flex().flex_col().gap(px(m::TIGHT)).w_full().pr(px(inset)).child(self.heading(agent, room, compact, cx));
        if compact {
            return head.into_element();
        }
        let mut facts = Vec::new();
        let gap = label_width(" · ", style::SMALL_SIZE, FontWeight::NORMAL);
        let mut left = room;
        for fact in self.facts(agent) {
            let w = label_width(&fact, style::SMALL_SIZE, FontWeight::NORMAL);
            if w <= left {
                left -= w + gap;
                facts.push(fact);
            }
        }
        let mut under = div().flex().flex_col().w_full().gap(px(m::TIGHT)).pl(px(under_name));
        if !facts.is_empty() {
            under = under.child(StringView::new(facts.join(" · ")).small(true).dim(true).height(m::LABEL_ROW));
        }
        let sources = startup(agent);
        if !sources.is_empty() {
            let key = self.agent_key(&agent.tree_id, &agent.handle);
            let open = self.startup_shown.as_ref() == Some(&key);
            under = under.child(PaneSwitch::new("Startup settings", open).on_toggle(cx.msg_with(move |on: &bool| Msg::StartupShown(on.then(|| key.clone())))));
            if open {
                under = under.child(StringView::new(sources.join(" ")).small(true).dim(true).lines(3));
            }
        }
        if let Some(said) = agent.keep_going_rested.filter(|_| agent.keep_going && agent.cli != CliKind::Command) {
            under = under.child(StringView::new(advanced::rested_said(&agent.handle, said)).small(true).cut_words(true).height(m::LABEL_ROW));
        }
        let boxes_w =
            ["Auto Approve", "Keep It Going", "Full Permissions"].map(olo_kit::widgets::check_box_width).iter().sum::<f32>() + olo_kit::widgets::button_width("Advanced…", true) + 4.0 * m::SPACING;
        let line3: Option<Element> = if agent.cli == CliKind::Command || agent.lineage.read_only_fork || room < boxes_w {
            None
        } else {
            Some(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(m::SPACING))
                    .w_full()
                    .h(px(m::CONTROL_HEIGHT))
                    .child(
                        CheckBox::new("Auto Approve", agent.auto_approve)
                            .height(m::CONTROL_HEIGHT)
                            .enabled(agent.cli.auto_approve_answers())
                            .tip(launch_lead_dialog::auto_approve_tip(agent.cli, agent.full_permissions))
                            .on_toggle(cx.msg_with(|v: &bool| Msg::ToggleAgentAutoApprove(*v))),
                    )
                    .child(
                        CheckBox::new("Keep It Going", agent.keep_going)
                            .height(m::CONTROL_HEIGHT)
                            .tip("Nudge the agent to continue working whenever its turn ends while unfinished.")
                            .on_toggle(cx.msg_with(|v: &bool| Msg::ToggleAgentKeepGoing(*v))),
                    )
                    .child(
                        CheckBox::new("Full Permissions", agent.full_permissions)
                            .height(m::CONTROL_HEIGHT)
                            .tip("Skip all harness approval prompts. Restarts gracefully when idle and resumes.")
                            .on_toggle(cx.msg_with(|v: &bool| Msg::ToggleAgentFullPermissions(*v))),
                    )
                    // (Its own settings, in a window of their own: Agent ▸ Advanced… too.)
                    .child(div().flex_1())
                    .child(Button::new("Advanced…").small().beside(style::PLAIN_SIZE).on_click(cx.msg(Msg::OpenAdvanced)))
                    .into_element(),
            )
        };

        if facts.is_empty() && sources.is_empty() && line3.is_none() && agent.keep_going_rested.is_none() {
            return head.into_element();
        }
        under = under.children(line3);
        head.child(under).into_element()
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Details {
    name: String,
    facts: Vec<(&'static str, String)>,
    warnings: Vec<&'static str>,
    startup: Vec<String>,
}

impl ArmadaApp {
    fn details(&self, agent: &AgentView) -> Details {
        let mut facts = Vec::new();
        if agent.cli != CliKind::Command {
            facts.push(match reported_model(agent) {
                Some(model) => (olo_kit::words::tr("Model"), model.to_owned()),
                None => (olo_kit::words::tr("Entry model"), agent.model.clone().unwrap_or_else(|| olo_kit::words::tr("Default").to_owned())),
            });
            facts.push((olo_kit::words::tr("Effort"), agent.shown_effort().map_or_else(|| olo_kit::words::tr("Default").to_owned(), |e| e.as_str().to_owned())));
            facts.push((olo_kit::words::tr("Session"), agent.lineage.conversation_id.clone().unwrap_or_else(|| olo_kit::words::tr("New Session").to_owned())));
            facts.push((olo_kit::words::tr("Context"), format!("{:.0}%", agent.usage.context_pct)));
        }
        if let Some(wait) = &agent.start_waits {
            facts.push((olo_kit::words::tr("Waiting"), wait.why.clone()));
        } else if agent.has_pty && agent.state.is_live() {
            facts.push((olo_kit::words::tr("CPU"), format!("{:.0}%", agent.resources.cpu_pct)));
        }
        if let Some(owner) = &agent.owner_label {
            facts.push((olo_kit::words::tr("Owner"), owner.clone()));
        }
        facts.push((olo_kit::words::tr("Folder"), agent.cwd.clone()));
        let viewers = self.people.on_agent(&agent.tree_id, &agent.handle);
        if !viewers.is_empty() {
            facts.push((olo_kit::words::tr("Viewing"), viewers.iter().map(|p| p.name.as_ref()).collect::<Vec<&str>>().join(", ")));
        }
        if let Some(typing) = people::typing_here(self.people.typing(&agent.tree_id, &agent.handle)) {
            facts.push((olo_kit::words::tr("Typing"), typing));
        }
        if let Some(hold) = &agent.account_hold {
            facts.push((olo_kit::words::tr("Problem"), account_hold_line(hold)));
        }
        Details {
            name: format!("{} · {} · {}", agent.handle, program_badge(agent), activity(agent)),
            facts,
            warnings: warnings(agent, matches!(*self.term_lock.borrow(), Lock::Unlocked(_))),
            startup: startup(agent),
        }
    }

    pub(super) fn open_details(&mut self) {
        let Some(agent) = self.current_agent() else { return };
        if olo_kit::raise(self.details_window.as_ref().map(|(window, _)| window)) {
            return;
        }
        let data = self.details(&agent);
        let first = data.clone();
        let options = WindowOptions::new(olo_kit::tr!("Agent Details"), 520.0, 1.0).dialog().child();
        self.details_window = Some((open_window(options, move |_| first), data));
    }

    pub(super) fn refresh_details(&mut self) {
        let Some((window, last)) = self.details_window.take() else { return };
        if !window.is_open() {
            return;
        }
        let Some(agent) = self.current_agent().filter(|_| !self.is_disconnected()) else {
            window.close();
            return;
        };
        let data = self.details(&agent);
        if data != last {
            let _ = window.messenger().send(Some(data.clone()));
        }
        self.details_window = Some((window, data));
    }
}

impl View for Details {
    type Message = Option<Self>;

    fn message(&mut self, newer: Option<Self>, cx: &mut Cx<Self>) {
        if let Some(details) = newer {
            *self = details;
            cx.invalidate();
        } else {
            cx.close_window();
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let close = cx.msg::<olo_kit::KeyDownEvent>(None);
        let width = self.facts.iter().map(|(label, _)| label_width(label, style::PLAIN_SIZE, FontWeight::NORMAL)).fold(0.0, f32::max);
        let rows = self.facts.iter().map(|(label, value)| {
            div()
                .flex()
                .flex_row()
                .w_full()
                .gap(px(m::SPACING))
                .child(div().flex().flex_row().justify_end().w(px(width)).flex_shrink_0().child(StringView::new(SharedString::from(*label)).dim(true).line(style::PLAIN_SIZE * style::LINE_HEIGHT)))
                .child(div().flex_1().min_w_0().child(StringView::new(value.clone()).wrap(true)))
                .into_element()
        });
        let mut body = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(m::SPACING))
            .p(px(m::WINDOW_INSET))
            .on_window_key_down(move |event: &olo_kit::KeyDownEvent, wcx: &mut olo_kit::WindowCx| {
                if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                    wcx.stop_propagation();
                    close(event, wcx);
                }
            })
            .child(StringView::new(self.name.clone()).bold(true).wrap(true))
            .children(self.warnings.iter().copied().map(caution_state))
            .child(div().flex().flex_col().gap(px(m::TIGHT)).w_full().children(rows));
        if !self.startup.is_empty() {
            body = body.child(StringView::new("Startup settings").bold(true).height(m::LABEL_ROW)).children(self.startup.iter().map(|s| StringView::new(s.clone()).wrap(true).into_element()));
        }
        body.child(button_row().child(Button::new("Close").default(true).on_click(cx.msg(None)))).into_element()
    }
}
