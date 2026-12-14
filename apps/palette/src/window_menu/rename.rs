//! Rename the outer window, leaving the app's own tabs alone.

use olo_kit::{
    Child, Cx, Element, InteractiveElement as _, KeyDownEvent, ParentElement as _, Styled as _, View, WindowOptions, div, metrics as m, px,
    widgets::{Button, StringView, TextControl, TextField, TextFieldEvent, button_row, button_width, divider_for, text_field},
};
use olo_protocol::{Client, Reply, Request};

#[derive(Default, Clone)]
pub(super) struct Draft {
    pub name: String,
    pub emoji: Option<String>,
}

struct Rename {
    id: u64,
    // A window ID only belongs to the server that gave it to the menu.
    connection: Option<Client>,
    field: Child<TextField>,
    emoji: Option<String>,
    picking: bool,
    failed: bool,
}

#[derive(Clone)]
enum Msg {
    Choose,
    Picked(Option<String>),
    Clear,
    Save,
    Saved(bool),
    Cancel,
}

fn chooser_width() -> f32 {
    let marked = button_width("No Emoji", false).max(button_width("Change Emoji…", false)) + olo_kit::window_emoji::ADVANCE;
    marked.max(button_width("Choose Emoji…", false))
}

pub(super) fn open(connection: Client, id: u64, draft: Draft) {
    let divider = divider_for(&["Name", "Emoji"]);
    let buttons = 2. * chooser_width() + m::SPACING;
    let width = 414.0_f32.max(2. * m::WINDOW_INSET + divider + buttons);
    let options = WindowOptions { fixed: true, ..WindowOptions::new("Rename Window", width, 1.).dialog().fits_content() };
    olo_kit::open_window(options, move |cx| {
        let field = text_field(cx, |f| f.name("Name").max_len(200).with_text(draft.name));
        cx.subscribe(&field, |_: &mut Rename, e: &TextFieldEvent, cx| {
            if matches!(e, TextFieldEvent::Entered) {
                cx.send(Msg::Save);
            }
        });
        field.focus(cx);
        field.update(cx, |f, cx| f.select_all_text(cx));
        Rename { id, connection: Some(connection), field, emoji: draft.emoji, picking: false, failed: false }
    });
}

impl View for Rename {
    type Message = Msg;

    fn message(&mut self, message: Msg, cx: &mut Cx<Self>) {
        match message {
            Msg::Cancel => return cx.close_window(),
            Msg::Picked(choice) => {
                self.picking = false;
                if choice.is_some() {
                    self.emoji = choice;
                }
                self.field.focus(cx);
            }
            Msg::Saved(true) => return cx.close_window(),
            Msg::Saved(false) => self.failed = true,
            _ if self.picking || self.connection.is_none() => return,
            Msg::Choose => {
                self.picking = true;
                cx.work(olo_kit::window_emoji::pick, Msg::Picked);
            }
            Msg::Clear => self.emoji = None,
            Msg::Save => {
                let Some(mut c) = self.connection.take() else { return };
                let request = Request::RenameWindow { id: self.id, name: self.field.read(cx).text().to_owned(), emoji: self.emoji.clone() };
                self.field.update(cx, |f, cx| f.set_enabled(false, cx));
                cx.work(move || matches!(c.request(&request), Ok(Reply::Ok)), Msg::Saved);
            }
        }
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let divider = divider_for(&["Name", "Emoji"]);
        let edit = !self.picking && self.connection.is_some();
        let change = match &self.emoji {
            None => Button::new("Choose Emoji…"),
            Some(mark) => Button::new("Change Emoji…").window_emoji(mark.clone()).pushed(true),
        };
        let chooser = chooser_width();
        let none = Button::new("No Emoji").min_width(chooser).checked(self.emoji.is_none()).pushed(self.emoji.is_none());
        let width = button_width("Done", false).max(button_width("Cancel", false));
        let note = if self.failed { "Couldn’t rename this window." } else { "Leave the name empty to use the app’s title." };
        div()
            .p(px(m::WINDOW_INSET))
            .flex()
            .flex_col()
            .gap(px(m::STACK))
            .on_key_down(cx.listener(|_: &mut Self, e: &KeyDownEvent, cx| {
                if e.keystroke.key == "escape" {
                    cx.close_window();
                }
            }))
            .child(TextControl::new(cx, &self.field).label("Name").divider(divider))
            .child(div().flex().items_center()
                .child(div().w(px(divider)).child(StringView::new("Emoji").height(m::CONTROL_HEIGHT)))
                .child(div().flex().gap(px(m::SPACING))
                    .child(none.enabled(edit).on_click(cx.msg(Msg::Clear)))
                    .child(change.min_width(chooser).enabled(edit).on_click(cx.msg(Msg::Choose)))))
            .child(div().pl(px(divider)).child(StringView::new(note).wrap(true).dim(!self.failed)))
            .child(button_row().mt(px(m::SPACING))
                .child(Button::new("Cancel").min_width(width).on_click(cx.msg(Msg::Cancel)))
                .child(Button::new("Done").min_width(width).default(true).enabled(edit).on_click(cx.msg(Msg::Save))))
    }
}
