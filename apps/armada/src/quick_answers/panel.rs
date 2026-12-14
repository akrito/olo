//! A private offer belongs to one locked Agent tab. The terminal and
//! composer keep their size while the panel covers the bottom rows.
use super::{Action, Answers};
use crate::*;
use olo_armada_proto::quick::{MAX_WRITE_BYTES, Offer, Status};
use olo_kit::{
    ScrollHandle, WindowHandle,
    widgets::{RadioButton, ScrollView, button_width, button_width_of},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(crate) struct Panel {
    terminal: Option<Bounds<Pixels>>,
    folded: bool,
    pub(crate) review: Option<WindowHandle<Review>>,
    reported: Option<Status>,
    #[cfg(test)]
    pub(crate) separate_controls: bool,
}

#[derive(Clone)]
pub(crate) enum Command {
    Fold(Action, bool),
    Open(Action, bool),
    Submit(Action, Option<String>),
}

impl Panel {
    pub(super) fn retire(&mut self) {
        self.folded = false;
        self.reported = None;
        self.retire_review();
    }

    fn retire_review(&mut self) {
        if let Some(w) = self.review.take() {
            w.messenger().send(Edit::Retired);
        }
    }
}

fn cells(line: &str) -> usize {
    line.graphemes(true).map(UnicodeWidthStr::width).sum::<usize>() + line.matches(['\u{ff9e}', '\u{ff9f}']).count()
}

fn valid(line: &str, limit: Option<u16>) -> bool {
    !line.is_empty()
        && line.len() <= MAX_WRITE_BYTES
        && line.trim() == line
        && !line.contains(['\u{2028}', '\u{2029}'])
        && !line.contains(char::is_control)
        && limit.is_some_and(|n| cells(line) <= usize::from(n))
}

fn receipt(status: Status) -> &'static str {
    match status {
        Status::Sending => olo_kit::tr!("Sending…"),
        Status::Pending => olo_kit::tr!("Waiting for Codex to confirm. Don’t send again."),
        Status::Confirmed => olo_kit::tr!("Answer sent."),
        Status::Refused => olo_kit::tr!("Answer not sent. Check the question in the terminal."),
        Status::Uncertain => olo_kit::tr!("Answer unconfirmed. Check the terminal for a draft before typing."),
    }
}

impl ArmadaApp {
    pub(crate) fn quick_control(&mut self, cmd: Command, cx: &mut Cx<Self>) {
        self.say_where(cx);
        let state = &mut self.quick;
        let key = match &cmd {
            Command::Fold(k, _) | Command::Open(k, _) | Command::Submit(k, _) => k,
        };
        if state.action(key.row.unwrap_or(0)).as_ref() != Some(key) {
            return;
        }
        match cmd {
            Command::Fold(_, fold) => {
                state.layout += 1;
                state.panel.folded = fold;
                state.panel.retire_review();
            }
            Command::Open(action, write) => {
                let Some(offer) = state.offer.clone() else { return };
                if (write && offer.write_cells.is_none()) || olo_kit::raise(state.panel.review.as_ref()) {
                    return;
                }
                let Some(a) = &state.attachment else { return };
                let handle = a.run.handle.clone();
                let parent = cx.messenger();
                let options = WindowOptions { fixed: true, ..WindowOptions::new(olo_kit::tr!("Review Answer"), 560.0, 1.0).dialog().child() };
                state.panel.review = Some(open_window(options, move |cx| Review::new(action, parent, handle, offer, write, cx)));
            }
            Command::Submit(action, text) => {
                let Some(offer) = &state.offer else { return };
                if state.panel.review.is_none() || text.as_ref().is_some_and(|s| !valid(s, offer.write_cells)) {
                    return;
                }
                self.quick_send(action, text, cx);
            }
        }
        cx.invalidate();
    }

    pub(crate) fn quick_review_status(&mut self) {
        let s = &mut self.quick;
        if let Some(w) = &s.panel.review
            && let Some(sent) = &s.sent
            && s.panel.reported != Some(sent.status)
        {
            s.panel.reported = Some(sent.status);
            w.messenger().send(Edit::Result(sent.status));
        }
    }

    pub(crate) fn quick_reopen(&self, cx: &mut Cx<Self>) -> Option<Element> {
        let s = &self.quick;
        if !s.panel.folded {
            return None;
        }
        let key = s.action(0)?;
        Some(Button::new("Answer…").small().id(format!("show-question-{}-{}", key.generation, key.layout)).on_click(cx.msg(Msg::QuickPanel(Command::Fold(key, false)))).into_element().keeps_focus())
    }

    pub(crate) fn quick_terminal(&mut self, terminal: Element, agent: &AgentView, cx: &mut Cx<Self>) -> Element {
        #[cfg(test)]
        if self.quick.panel.separate_controls {
            return terminal.into_element();
        }
        let pending = self.unconfirmed_here();
        let status = self.quick.sent.as_ref().map(|s| s.status);
        let active = self.quick.offer.is_some() && self.quick_question().is_some();
        if !matches!(*self.term_lock.borrow(), Lock::Locked(_)) || (!active && status.is_none() && !pending) {
            return terminal.into_element();
        }
        let layer = terminal.id("question-terminal").on_bounds_changed(cx.listener(|app: &mut Self, b: &Bounds<Pixels>, cx| {
            if app.quick.panel.terminal != Some(*b) {
                app.quick.panel.terminal = Some(*b);
                cx.invalidate();
            }
        }));
        let s = &mut self.quick;
        let Some(bounds) = s.panel.terminal else { return layer.into_element() };
        let width = f32::from(bounds.size.width) - 2.0 * m::CARD_INSET - 2.0;
        let height = f32::from(bounds.size.height);
        let content = if active && s.worker.is_none() {
            if s.panel.folded {
                return layer.into_element();
            }
            s.buttons(&agent.handle, bounds, width, height, cx)
        } else {
            let said = receipt(status.unwrap_or(Status::Uncertain));
            Some(StringView::new(said).wrap(true).into_element())
        };
        let Some(content) = content else { return layer.into_element() };
        let p = theme::palette();
        let panel = olo_card_inner("agent-question", false, Some(WARNING_AMBER), Some(p.panel_text), m::TIGHT, content);
        layer.child(div().absolute().bottom(px(0.0)).left(px(0.0)).w_full().occlude().child(panel)).into_element()
    }
}

impl Answers {
    fn buttons(&mut self, handle: &str, bounds: Bounds<Pixels>, w: f32, h: f32, cx: &mut Cx<ArmadaApp>) -> Option<Element> {
        let offer = self.offer.as_ref()?;
        if offer.choices.is_empty() {
            return None;
        }
        let title = StringView::new(offer.title.clone()).bold(true);
        let write = offer.write_cells.is_some();
        let widths: Vec<_> = offer.choices.iter().map(|(_, label)| button_width_of(label.clone(), false)).collect();
        let gap = m::TIGHT;
        let bh = m::CONTROL_HEIGHT;
        let row = bh + gap;
        let full = widths.iter().sum::<f32>() + (widths.len() - 1) as f32 * gap;
        let later = button_width("Later", false);
        let extra = later + if write { gap + button_width("Write…", false) } else { 0.0 };
        let lines = title.lines_at(w);
        let title_h = (style::PLAIN_SIZE * style::LINE_HEIGHT).ceil() * lines as f32;
        let tall = gap * 2.0 + row + title_h + gap + m::LABEL_ROW + gap;
        let column = full + gap + extra > w;
        let rows = if column { widths.len() + 1 } else { 1 };
        let instruction = olo_kit::tr!("Choose an answer to send it now.");
        let direct = (2..=4).contains(&widths.len())
            && lines <= 2
            && widths.iter().all(|v| *v <= w.min(2.0 * m::BUTTON_MIN_WIDTH))
            && f32::from(style::text_width(instruction, style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL))).ceil() <= w
            && tall + rows as f32 * row <= h
            && w >= extra;
        let compact = !direct && title_h + row * 2.0 + 2.0 * gap > h;
        let x = bounds.left() + px(m::CARD_INSET + 2.0);
        let y = bounds.bottom() - px(bh + gap);
        let rect = |left, top, width| Bounds::new(point(left, top), size(px(width), px(bh)));

        let mut frames = Vec::new();
        let mut at = x;
        if direct {
            for (i, width) in widths.iter().enumerate() {
                let top = if column { y - px(row * (widths.len() - i) as f32) } else { y };
                frames.push(rect(at, top, *width));
                if !column {
                    at += px(*width + gap);
                }
            }
        } else {
            frames.push(rect(x, y, button_width("Answer…", false)));
        }
        let next = rect(x, frames[0].top() - px(row), button_width("Next", false));
        let write_rect = (direct && write).then(|| rect(x + px(w - extra), y, button_width("Write…", false)));
        let layout = self.layout;
        let fits = self.place_buttons(cx.viewport_size(), &frames, write_rect, next);
        if layout != self.layout {
            self.panel.retire_review();
        }
        if !fits {
            return None;
        }
        let offer = self.offer.as_ref()?;
        let mut body = div().flex().flex_col().items_start().gap(px(gap)).w_full();
        if let Some(action) = self.next() {
            let first = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(m::SPACING))
                .w_full()
                .child(action.button(olo_kit::tr!("Next").to_owned(), cx.messenger()).keeps_focus())
                .child(div().flex_1().min_w_0().child(StringView::new(olo_kit::tr!("{} asks a question", handle)).bold(true).cut_words(true).height(bh)));
            // Each line occupies the row that will replace it. No active
            // answer can land in the row where the person presses Next.
            body = body.child(first).child(StringView::new(offer.title.clone()).cut_words(true).height(bh));
            if direct && column {
                for (_, label) in &offer.choices {
                    body = body.child(StringView::new(label.clone()).dim(true).height(bh));
                }
            }
            return Some(body.into_element());
        }
        let key = self.action(0)?;
        let local = |label: &'static str, cmd: Command| {
            Button::new(label).id(format!("question-{}-{}-{}", key.generation, key.layout, label)).on_click(cx.msg(Msg::QuickPanel(cmd))).into_element().keeps_focus()
        };
        if !compact {
            let caption = olo_kit::tr!("{} asks a question", handle);
            body = body.child(StringView::new(caption).small(true).dim(true).height(bh).cut(true)).child(title.wrap(true));
        }
        let mut controls = div().flex().flex_row().gap(px(gap)).w_full().items_center();
        if direct {
            body = body.child(StringView::new(instruction).small(true).dim(true).height(m::LABEL_ROW));
            for (index, (_, label)) in offer.choices.iter().enumerate() {
                let button = self.action(index)?.button(label.clone(), cx.messenger()).keeps_focus();
                if column {
                    body = body.child(button);
                } else {
                    controls = controls.child(button);
                }
            }
        } else {
            controls = controls.child(local("Answer…", Command::Open(key.clone(), false)));
        }
        controls = controls.child(div().flex_1());
        if direct && write {
            controls = controls.child(local("Write…", Command::Open(key.clone(), true)));
        }
        Some(body.child(controls.child(local("Later", Command::Fold(key.clone(), true)))).into_element())
    }
}

#[derive(Clone)]
pub(crate) enum Edit {
    Pick(usize),
    Write,
    Check,
    Back,
    Cancel,
    Keep,
    Copy,
    Discard,
    Submit,
    Result(Status),
    Retired,
}

pub(crate) struct Review {
    key: Action,
    parent: olo_kit::Messenger<Msg>,
    handle: String,
    offer: Offer,
    pub(crate) field: Child<TextField>,
    scroll: ScrollHandle,
    choice: Option<usize>,
    writing: bool,
    checking: bool,
    discarding: bool,
    retired: bool,
    sent: Option<Status>,
}

impl Review {
    fn new(key: Action, parent: olo_kit::Messenger<Msg>, handle: String, offer: Offer, writing: bool, cx: &mut Cx<Self>) -> Self {
        let field = cx.new_view(|_| TextField::new().name("Your answer").keeps_enter());
        cx.subscribe(&field, |_: &mut Self, _: &TextFieldEvent, cx| cx.invalidate());
        if writing {
            field.focus(cx);
        }
        Self { key, parent, handle, offer, field, scroll: ScrollHandle::new(), choice: None, writing, checking: false, discarding: false, retired: false, sent: None }
    }

    fn ready(&self, cx: &Cx<Self>) -> bool {
        if self.writing { valid(self.field.read(cx).text(), self.offer.write_cells) } else { self.choice.is_some() }
    }

    fn can_copy(&self, cx: &Cx<Self>) -> bool {
        !self.discarding && (self.retired || (self.writing && self.sent.is_some())) && !self.field.read(cx).text().is_empty()
    }

    fn discard(&mut self, cx: &mut Cx<Self>) -> bool {
        if !self.field.read(cx).text().is_empty() && self.sent != Some(Status::Confirmed) {
            self.discarding = true;
            cx.invalidate();
            return false;
        }
        true
    }
}

impl View for Review {
    type Message = Edit;

    fn close_requested(&mut self, cx: &mut Cx<Self>) -> bool {
        self.discard(cx)
    }

    fn message(&mut self, msg: Edit, cx: &mut Cx<Self>) {
        match msg {
            Edit::Result(status) => {
                self.sent = Some(status);
                if status == Status::Confirmed {
                    cx.close_window();
                }
            }
            Edit::Retired => {
                self.retired = true;
                if matches!(self.sent, Some(Status::Pending | Status::Sending)) {
                    self.sent = Some(Status::Uncertain);
                }
                if self.field.read(cx).text().is_empty() {
                    cx.close_window();
                }
            }
            Edit::Keep => self.discarding = false,
            Edit::Copy if self.can_copy(cx) => {
                olo_kit::clipboard::write(olo_kit::ClipboardItem::new_string(self.field.read(cx).text().to_owned()));
            }
            Edit::Discard if self.discarding => cx.close_window(),
            Edit::Cancel => {
                if self.discarding {
                    self.discarding = false;
                } else if self.discard(cx) {
                    cx.close_window();
                }
            }
            _ if self.retired || self.sent.is_some() || self.discarding => return,
            Edit::Pick(i) if !self.checking => {
                self.choice = Some(i);
                self.writing = false;
            }
            Edit::Write if !self.checking && self.offer.write_cells.is_some() => {
                self.writing = true;
                self.field.focus(cx);
            }
            Edit::Check if self.ready(cx) => {
                self.checking = true;
                self.scroll = ScrollHandle::new();
            }
            Edit::Back => {
                self.checking = false;
                self.scroll = ScrollHandle::new();
            }
            Edit::Submit if self.checking && self.ready(cx) => {
                let mut key = self.key.clone();
                let text = if self.writing {
                    Some(self.field.read(cx).text().to_owned())
                } else {
                    key.row = self.choice;
                    None
                };
                self.sent = Some(Status::Sending);
                self.parent.send(Msg::QuickPanel(Command::Submit(key, text)));
            }
            _ => return,
        }
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let locked = self.retired || self.sent.is_some();
        let title = olo_kit::tr!("{} asks a question", self.handle);
        let mut body = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(m::STACK))
            .p(px(m::WINDOW_INSET))
            .on_window_key_down(cx.listener(|this: &mut Self, event: &olo_kit::KeyDownEvent, cx| {
                let k = &event.keystroke;
                if k.modifiers.modified() {
                    return;
                }
                if k.key == "escape" {
                    cx.stop_propagation();
                    if !event.is_held {
                        this.message(Edit::Cancel, cx);
                    }
                } else if !this.checking && !this.writing && !this.discarding && !this.retired && this.sent.is_none() && matches!(k.key.as_str(), "up" | "down" | "left" | "right") {
                    cx.stop_propagation();
                    let n = this.offer.choices.len();
                    let i = if matches!(k.key.as_str(), "up" | "left") { this.choice.map_or(n - 1, |i| (i + n - 1) % n) } else { this.choice.map_or(0, |i| (i + 1) % n) };
                    this.message(Edit::Pick(i), cx);
                }
            }))
            .child(StringView::new(title).bold(true).wrap(true));
        let width = f32::from(cx.viewport_size().width) - 2.0 * (m::WINDOW_INSET + m::STACK) - m::CONTROL_HEIGHT;
        let line = (style::PLAIN_SIZE * style::LINE_HEIGHT).ceil();
        let question = StringView::new(self.offer.title.clone()).bold(true);
        // Leave room for both edges of the scroll view's sunken frame.
        let mut height = m::TIGHT + 2.0 * m::STACK + line * question.lines_at(width) as f32;
        let mut content = div().flex().flex_col().w_full().p(px(m::STACK)).gap(px(m::STACK)).child(question.wrap(true));
        if self.checking || self.retired {
            let answer = if self.writing || self.retired { self.field.read(cx).text().to_owned() } else { self.offer.choices[self.choice.unwrap()].1.clone() };
            let text = StringView::new(answer);
            height += m::STACK + line * text.lines_at(width) as f32;
            content = content.child(text.wrap(true));
        } else if !self.writing {
            for (i, (_, label)) in self.offer.choices.iter().enumerate() {
                let radio = RadioButton::new(olo_kit::tr!("Choice {}", i + 1), self.choice == Some(i)).id(format!("option-{i}")).on_select(cx.msg(Edit::Pick(i)));
                height += m::STACK + m::MARK_ROW + line * StringView::new(label.clone()).lines_at(width - RadioButton::LABEL_INSET) as f32;
                content = content.child(radio.description(label.clone()));
            }
        }
        body = body.child(div().w_full().h(px(height.min(15.0 * m::CONTROL_HEIGHT))).child(ScrollView::new(&self.scroll).auto_hide(true).child(content)));
        let mut actions = button_row();
        if self.discarding {
            body = body.child(StringView::new("Discard your written answer?").wrap(true));
            let keep = if locked { Button::new("Keep Open") } else { Button::new("Keep Editing") };
            actions = actions.child(keep.on_click(cx.msg(Edit::Keep))).child(Button::new("Discard").on_click(cx.msg(Edit::Discard)));
        } else if locked {
            let said = self.sent.map(receipt).unwrap_or(olo_kit::tr!("The question changed. This draft cannot be sent."));
            body = body.child(StringView::new(said).wrap(true));
            if self.can_copy(cx) {
                actions = actions.child(Button::new("Copy Text").on_click(cx.msg(Edit::Copy)));
            }
            actions = actions.child(Button::new("Close").on_click(cx.msg(Edit::Cancel)));
        } else {
            actions = actions.child(Button::new("Cancel").on_click(cx.msg(Edit::Cancel)));
            if self.checking {
                let send = Button::new("Send Answer")
                    .id("submit-answer")
                    .on_click(cx.listener(|this: &mut Self, event: &olo_kit::ClickEvent, cx| {
                        if event.click_count() == 1 {
                            this.message(Edit::Submit, cx);
                        }
                    }))
                    .into_element()
                    .capture_key_down(cx.listener(|this: &mut Self, event: &olo_kit::KeyDownEvent, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            if !event.is_held && !event.keystroke.modifiers.modified() {
                                this.message(Edit::Submit, cx);
                            }
                        }
                    }));
                actions = actions.child(send).child(Button::new("Back").on_click(cx.msg(Edit::Back)));
            } else {
                if self.writing {
                    let text = self.field.read(cx).text();
                    let limit = self.offer.write_cells.unwrap();
                    let usage = olo_kit::tr!("{} of {} cells, {} of {} bytes", cells(text), limit, text.len(), MAX_WRITE_BYTES);
                    let bad = !text.is_empty() && !self.ready(cx);
                    body = body.child(TextControl::new(cx, &self.field).error(bad)).child(StringView::new(usage).small(true).wrap(true));
                    if bad {
                        body = body.child(StringView::new("Use one line within both limits, without spaces at either end.").wrap(true));
                    }
                } else if self.offer.write_cells.is_some() {
                    actions = actions.child(Button::new("Write…").on_click(cx.msg(Edit::Write)));
                }
                actions = actions.child(Button::new("Review").enabled(self.ready(cx)).on_click(cx.msg(Edit::Check)));
            }
        }
        body.child(actions.flex_wrap()).into_element()
    }
}
