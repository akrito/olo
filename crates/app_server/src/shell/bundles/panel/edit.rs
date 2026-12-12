//! Edit the public label in the heading. The draft stays in the frame
//! until Return. Neither the menu process nor a client sees the keys.

use super::*;
use smithay::input::keyboard::Keysym;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Edit {
    text: String,
    anchor: usize,
    caret: usize,
    dragging: bool,
}

impl Edit {
    pub fn selected(text: String) -> Self {
        Self { anchor: 0, caret: text.len(), text, dragging: false }
    }

    fn range(&self) -> std::ops::Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }

    fn key(&mut self, key: Keysym, shift: bool) -> Option<Response> {
        let mut range = self.range();
        let left = self.text[..self.caret].char_indices().next_back().map_or(0, |(i, _)| i);
        let right = self.text[self.caret..].chars().next().map_or(self.caret, |c| self.caret + c.len_utf8());
        let mut insert = None;
        match key {
            Keysym::Escape => return None,
            Keysym::Return | Keysym::KP_Enter => return Some(Response::Rename(self.text.clone())),
            Keysym::Home => self.caret = 0,
            Keysym::End => self.caret = self.text.len(),
            Keysym::Left => self.caret = if !shift && !range.is_empty() { range.start } else { left },
            Keysym::Right => self.caret = if !shift && !range.is_empty() { range.end } else { right },
            _ => {
                match key {
                    Keysym::BackSpace if range.is_empty() => range.start = left,
                    Keysym::Delete if range.is_empty() => range.end = right,
                    Keysym::Delete | Keysym::BackSpace => {}
                    _ => {
                        let Some(ch) = key.key_char().filter(|c| !c.is_control()) else { return Some(Response::None) };
                        const NAME_LIMIT: usize = 100;
                        if self.text[..range.start].chars().count() + self.text[range.end..].chars().count() >= NAME_LIMIT {
                            return Some(Response::None);
                        }
                        insert = Some(ch);
                    }
                }
                self.caret = range.start;
                self.text.replace_range(range, "");
                if let Some(ch) = insert {
                    self.text.insert(self.caret, ch);
                    self.caret += ch.len_utf8();
                }
                self.anchor = self.caret;
            }
        }
        if !shift {
            self.anchor = self.caret;
        }
        Some(Response::Redraw)
    }

    // Scroll just far enough to keep the caret inside the field. Measure
    // clicks from the same origin, including on a fractional display.
    fn field(&self, layout: &Layout) -> (Area, f32, i32) {
        let font = PLAIN_SIZE * layout.scale as f32;
        let inset = (metrics::CELL_INSET as f64 * layout.scale).round() as i32;
        let field = layout.heading.inset(inset, 0);
        let offset = (width(&self.text[..self.caret], font, false) + lines(layout.scale).0 - field.w).max(0);
        (field, font, offset)
    }

    fn point(&mut self, layout: &Layout, x: i32) {
        let (field, font, offset) = self.field(layout);
        self.caret = text::hit_line(&self.text, font, (x - field.x + offset) as f32);
    }

    pub fn input(&mut self, layout: &Layout, input: Input) -> Option<Response> {
        match input {
            Input::Key(key, shift) => return self.key(key, shift),
            Input::Down(x, y) | Input::RangeDown(x, y) => {
                if !layout.heading.contains((x, y)) {
                    return None;
                }
                self.point(layout, x);
                if matches!(input, Input::Down(..)) {
                    self.anchor = self.caret;
                }
                self.dragging = true;
            }
            Input::Motion(x, _) if self.dragging => self.point(layout, x),
            Input::Up(..) | Input::Cancel => self.dragging = false,
            _ => return Some(Response::None),
        }
        Some(Response::Redraw)
    }

    pub fn paint(&self, layout: &Layout, image: &mut Pixmap, p: &Palette) {
        let (field, font, offset) = self.field(layout);
        let (line, _) = lines(layout.scale);
        layout.heading.paint(image, p.document_background);
        layout.heading.well(image, line, p.sunken_well(), Some(p.keyboard_navigation));
        let h = field.h - 6 * line;
        if field.w <= 0 || h <= 0 {
            return;
        }
        let Some(mut words) = Pixmap::new(field.w as u32, h as u32) else { return };
        let x = |i| width(&self.text[..i], font, false) - offset;
        let range = self.range();
        let y = text::top_for_centre(h as f32 / 2., font, false);
        text::draw(&mut words, &self.text, -offset as f32, y, font, false, p.document_text);
        if range.is_empty() {
            fill(&mut words, x(self.caret), 0, line, h, p.document_text);
        } else {
            let left = x(range.start).max(0);
            let right = x(range.end).min(field.w);
            if right > left {
                fill(&mut words, left, 0, right - left, h, p.list_selected_background);
                text::draw(&mut words, &self.text[range.clone()], x(range.start) as f32, y, font, false, p.list_selected_item_text);
            }
        }
        image.draw_pixmap(field.x, field.y + 3 * line, words.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    }
}
