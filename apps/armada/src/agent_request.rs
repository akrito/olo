//! The request belongs to one run. A window, a menu or a click may
//! outlive the question that put it on screen.

use super::*;
use agent_head::Run;
use olo_armada_proto::{ApprovalBox, ApprovalChoice};
use olo_kit::widgets::{button_width_of, TextView};

pub(super) struct Standing {
    run: Run,
    pub(super) request: ApprovalBox,
    focus: olo_kit::FocusHandle,
}

impl Standing {
    fn matches(&self, app: &ArmadaApp, a: &AgentView) -> bool {
        self.run.matches(app, a) && matches!(&a.state, AgentState::WaitingApproval(b) if b == &self.request)
    }

    // A hook reports the whole call. A screen reader must say
    // explicitly that it saw all of it. Older hosts cannot say that.
    fn complete(&self) -> bool {
        let b = &self.request;
        !b.unread && !b.choices.is_empty() && (b.shown_whole || b.words_from == "hook")
    }
}

impl ArmadaApp {
    pub(super) fn request_here(&self, which: &Arc<Standing>) -> bool {
        self.tab == MainTab::Agent && self.standing.as_ref().is_some_and(|q| Arc::ptr_eq(q, which))
            && self.current_agent_ref().is_some_and(|a| which.matches(self, a))
    }

    pub(super) fn focus_request(&mut self, cx: &mut Cx<Self>) {
        if let Some(q) = self.standing.as_ref().filter(|q| self.request_here(q)) {
            if q.complete() {
                self.request_focus = true;
                q.focus.focus(cx);
                cx.invalidate();
            } else {
                self.terminal.update(cx, |t, cx| t.take_keyboard(cx));
            }
        }
    }

    pub(super) fn retire_request(&mut self, cx: &mut Cx<Self>) {
        let Some(standing) = self.standing.as_ref() else { return };
        if self.tab == MainTab::Agent && self.current_agent_ref().is_some_and(|a| standing.matches(self, a)) {
            return;
        }
        let back = standing.focus.is_focused(cx);
        self.standing = None;
        self.request_focus = false;
        self.unread_call = None;
        if let Some(window) = self.review.take() {
            window.close();
        }
        if back && self.tab == MainTab::Agent {
            self.give_agent_keyboard(cx);
        }
    }

    pub(super) fn answer(&mut self, question: Arc<Standing>, index: usize, cx: &mut Cx<Self>) {
        if !self.request_here(&question) || !question.complete() {
            return;
        }
        let Some(choice) = question.request.choices.iter().find(|c| c.index == index) else { return };
        let said = olo_kit::tr!("Answered “{}”.", choice.label);
        let request = Request::Approve {
            tree_id: question.run.tree.clone(),
            handle: question.run.handle.clone(),
            approval_id: question.request.approval_id.clone(),
            choice_index: index,
            allow_mode_change: choice.changes_mode,
            reason: None,
        };
        if let Some(window) = self.review.take() {
            window.close();
        }
        self.request_focus = false;
        self.give_agent_keyboard(cx);
        self.run_daemon_action(request, said, cx);
    }
}

fn answers(b: &ApprovalBox) -> Vec<(&ApprovalChoice, String)> {
    let mut choices: Vec<_> = b.choices.iter().map(|ch| {
        let label = if b.tool.as_deref() == Some(olo_armada_proto::FOLDER_TRUST_TOOL) {
            trust_button_label(ch)
        } else {
            clean_approval_button_label(ch)
        };
        (ch, label)
    }).collect();
    choices.sort_by_key(|(ch, _)| (!ch.is_reject, ch.safe_once));
    choices
}

pub(super) struct Review {
    request: Arc<Standing>,
    answer: olo_kit::Messenger<Msg>,
    call: Child<TextView>,
}

impl ArmadaApp {
    pub(super) fn open_review(&mut self, which: Arc<Standing>, cx: &mut Cx<Self>) {
        if !self.request_here(&which) || !which.complete() || olo_kit::raise(self.review.as_ref()) {
            return;
        }
        self.request_focus = false;
        self.give_agent_keyboard(cx);
        let answer = cx.messenger();
        self.review = Some(open_window(WindowOptions::new(olo_kit::tr!("Review Request"), 700.0, 1.0).dialog().child(), move |cx| {
            let command = which.request.command.clone().unwrap_or_default();
            let call = olo_kit::widgets::text_view(cx, |t| t.panel_well(true).mono(true).auto_hide(true).clear_top(true).clear_foot(true).with_text(command, None));
            Review { request: which, answer, call }
        }));
    }
}

impl View for Review {
    type Message = Option<usize>;

    fn message(&mut self, answer: Self::Message, cx: &mut Cx<Self>) {
        if let Some(i) = answer {
            self.answer.send(Msg::ApproveChoice(self.request.clone(), i));
        }
        cx.close_window();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let b = &self.request.request;
        let title = olo_kit::tr!("{} asks: {}", self.request.run.handle, b.summary);
        let mut body = div().flex().flex_col().w_full().gap(px(m::SPACING)).p(px(m::WINDOW_INSET))
            .on_window_key_down(cx.listener(|_: &mut Self, e: &olo_kit::KeyDownEvent, cx| {
                if !e.keystroke.modifiers.modified() && e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.close_window();
                }
            }))
            .child(StringView::new(title).bold(true).wrap(true));
        if let Some(command) = b.command.as_deref().filter(|s| !s.is_empty()) {
            let lines = command.lines().count();
            let height = lines.clamp(3, 16) as f32 * TextView::line_height_at(style::MONO_SIZE) + 2.0 * TextView::MARGINS.1 + 4.0;
            body = body.child(div().w_full().h(px(height)).child(self.call.element()));
            if lines > 16 {
                body = body.child(StringView::new(olo_kit::words::count((lines - 16) as u64, "… and 1 more line", "… and {n} more lines")).small(true));
            }
        }
        let mut actions = button_row().flex_wrap();
        for (choice, label) in answers(b) {
            let label = if label.chars().any(char::is_control) || button_width_of(label.clone(), false) > 700.0 - 2.0 * m::WINDOW_INSET {
                let name = olo_kit::tr!("Choice {}", choice.index);
                body = body.child(StringView::new(format!("{name}: {label}")).wrap(true));
                name
            } else {
                label
            };
            actions = actions.child(Button::new(label).id(format!("review-{}", choice.index)).on_click(cx.msg(Some(choice.index))));
        }
        body.child(actions.child(Button::new("Cancel").default(true).on_click(cx.msg(None)))).into_element()
    }
}

impl ArmadaApp {
    pub(super) fn show_request(&mut self, a: &AgentView, b: &ApprovalBox, page: f32, short: bool, single: bool, cx: &mut Cx<Self>) -> Element {
        let which = match &self.standing {
            Some(q) if q.matches(self, a) => q.clone(),
            _ => {
                self.retire_request(cx);
                let Some(run) = Run::new(self, a) else { return div().into_element() };
                let new = Arc::new(Standing { run, request: b.clone(), focus: olo_kit::FocusHandle::new() });
                self.standing = Some(new.clone());
                new
            }
        };
        if !which.complete() {
            return self.unread_box_card(a, which, page, short, single, cx);
        }
        let shell = matches!(b.tool.as_deref(), Some("Bash" | "bash")) || (b.tool.is_none() && a.cli == CliKind::Codex);
        let (mut title, conditions) = approval_words(&b.summary);
        let call = b.command.as_deref().unwrap_or_default();
        if b.tool.as_deref() == Some(olo_armada_proto::FOLDER_TRUST_TOOL) && !call.is_empty() {
            title = title.replace(call, "this folder");
        }
        let command = if shell && !call.is_empty() { format!("$ {call}") } else { call.to_owned() };
        let room = page - 2.0 * m::CARD_INSET - 2.0;
        let gap = m::TIGHT;
        let choices = answers(b);
        let counting = self.counting(a).filter(|(_, t)| t.approval_id == b.approval_id && !t.approval_id.is_empty());
        let timer = counting.map(|(left, told)| olo_kit::widgets::agent_marks::auto_answer_said(left, told.yes, single));
        let clock_w = timer.as_ref().filter(|_| single).map_or(0.0, |t| {
            f32::from(style::text_width(t.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL))).ceil() + m::SPACING
        });
        // Only measure single lines. Longer requests go straight to Review.
        let (fits, stacked) = if !conditions.is_empty() || title.is_empty() || b.summary.chars().any(char::is_control)
            || command.chars().any(char::is_control) || choices.iter().any(|(_, label)| label.chars().any(char::is_control))
        {
            (false, false)
        } else {
            let button_w = choices.iter().map(|(_, label)| button_width_of(label.clone(), true)).sum::<f32>()
                + m::SPACING * choices.len().saturating_sub(1) as f32;
            let text_w = f32::from(style::text_width(title.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::BOLD))).ceil()
                + f32::from(style::text_width(command.clone(), style::MONO_SIZE, style::mono_font(FontWeight::NORMAL))).ceil() + m::SPACING + 2.0;
            let stacked = text_w + button_w + m::SPACING + clock_w > room;
            (!stacked || (!short && text_w <= room && button_w <= room), stacked)
        };
        let mut row = div().flex().gap(px(gap)).track_focus(&which.focus);
        row = if single { row.flex_1().min_w_0() } else { row.w_full() };
        let armed = self.request_focus && which.focus.is_focused(cx) && self.page_default();
        row = row.on_focus_changed(cx.listener(|app: &mut Self, focus: &bool, cx| {
            if !*focus {
                app.request_focus = false;
                cx.invalidate();
            }
        }));
        let request = which.clone();
        row = row.on_key_down(cx.listener(move |app: &mut Self, e: &olo_kit::KeyDownEvent, cx| {
            if !e.keystroke.modifiers.modified() && app.request_focus && request.focus.is_focused(cx) && app.page_default() {
                match e.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        app.give_agent_keyboard(cx);
                    }
                    "enter" => {
                        cx.stop_propagation();
                        if !fits {
                            app.open_review(request.clone(), cx);
                        } else if let Some(yes) = request.request.choices.iter().find(|ch| ch.safe_once && !ch.is_reject && !ch.changes_mode) {
                            app.answer(request.clone(), yes.index, cx);
                        }
                    }
                    _ => {}
                }
            }
        }));
        let content = if fits {
            let mut text = div().flex().flex_row().items_center().gap(px(m::SPACING))
                .child(StringView::new(title).bold(true).height(HEAD_ROW));
            if !command.is_empty() {
                text = text.child(StringView::new(command).mono(true).beside(style::PLAIN_SIZE).height(HEAD_ROW));
            }
            let mut actions = div().flex().flex_row().gap(px(m::SPACING)).flex_shrink_0();
            for (choice, label) in choices {
                let button = Button::new(label).small().beside(style::PLAIN_SIZE).id(format!("approve-{}", choice.index))
                    .tip(olo_kit::tr!("Shortcut: choice {} ({})", choice.index, choice.label))
                    .on_click(cx.msg(Msg::ApproveChoice(which.clone(), choice.index)));
                actions = actions.child(button);
            }
            if stacked {
                row.flex_col().child(text).child(actions.justify_end())
            } else {
                row.flex_row().items_center().justify_between().child(text).child(actions)
            }
        } else {
            row.flex_row().items_center().child(div().flex_1().min_w_0().child(StringView::new(title).bold(true).cut_words(true).height(HEAD_ROW)))
                .child(Button::new("Review Request…").small().beside(style::PLAIN_SIZE).on_click(cx.msg(Msg::ReviewRequest(which))))
        };
        let edge = if armed { theme::palette().keyboard_navigation } else { WARNING_AMBER };
        let mut strip = div().flex().gap(px(m::TIGHT)).w_full();
        strip = if single { strip.flex_row().items_center() } else { strip.flex_col() };
        strip = strip.child(content);
        if let Some(said) = timer {
            strip = strip.child(StringView::new(said).small(true).beside(style::PLAIN_SIZE).height(HEAD_ROW));
        }
        olo_card_alert_compact("approval-box-card", None, Some(edge), strip)
    }
}
