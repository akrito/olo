//! The frame remembers window IDs and what the person typed. It never
//! needs a copy of a title to interpret a click or a keystroke.

use super::{Hit, Layout, Panel, Row};
use smithay::input::keyboard::Keysym;

#[derive(Default)]
pub struct Navigation {
    edit: Option<super::edit::Edit>,
    filter: String,
    checked: Vec<u64>,
    anchor: Option<u64>,
    // Keep checks made before Shift so reversing direction restores them.
    before_range: Option<Vec<u64>>,
    focus: Option<Hit>,
    current: Option<u64>,
    first: usize,
    press: Option<(Hit, bool)>,
    drag: Option<Drag>,
    wheel: f64,
}

struct Drag {
    start: i32,
    first: usize,
    travel: i32,
    last: usize,
}

pub enum Input {
    Down(i32, i32),
    RangeDown(i32, i32),
    Motion(i32, i32),
    Up(i32, i32),
    /// Positive towards the end. A touchpad can send part of a row.
    Wheel(f64),
    Key(Keysym, bool),
    Cancel,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Response {
    None,
    Redraw,
    Rename(String),
    Show(Vec<u64>),
    All,
    Escape,
    Menu,
}

impl Navigation {
    pub fn rename(&mut self, name: String) {
        self.cancel();
        self.edit = Some(super::edit::Edit::selected(name));
    }

    pub fn editing(&self) -> bool {
        self.edit.is_some()
    }

    pub fn end_edit(&mut self) {
        self.edit = None;
    }

    /// Call with the current permitted rows, in display order. A title
    /// change can remove the focused row from the filtered list.
    pub fn view(&mut self, name: String, mixed: bool, mut rows: Vec<Row>, size: (i32, i32), scale: f64) -> (Panel, Layout) {
        let total = rows.len();
        if !self.filter.is_empty() {
            let needle = self.filter.to_lowercase();
            rows.retain(|r| r.name.to_lowercase().contains(&needle) || r.app.to_lowercase().contains(&needle));
        }
        let present = |id| rows.iter().any(|r| r.id == id);
        self.checked.retain(|&id| present(id));
        if self.anchor.is_some_and(|id| !present(id)) {
            self.anchor = None;
            self.before_range = None;
        } else if let Some(prior) = &mut self.before_range {
            prior.retain(|&id| present(id));
        }
        self.current = self.current.filter(|&id| present(id)).or_else(|| rows.get(self.first).or(rows.last()).map(|r| r.id));
        if self.focus.is_none() || matches!(self.focus, Some(Hit::Row(_))) {
            self.focus = self.current.map(Hit::Row).or(Some(Hit::Filter));
        }
        let mut panel = Panel { name, edit: self.edit.clone(), mixed, rows, total, filter: self.filter.clone(), checked: self.checked.clone(), focus: self.focus, first: self.first };
        let mut layout = panel.layout(size.0, size.1, scale);
        // Resizing can take the focused row off the bottom of the list.
        if let Some(Hit::Row(id)) = self.focus
            && !layout.rows.iter().any(|r| r.0 == id)
            && let Some(at) = panel.rows.iter().position(|r| r.id == id)
        {
            panel.first = layout.first.clamp((at + 1).saturating_sub(layout.capacity), at);
            layout = panel.layout(size.0, size.1, scale);
        }
        self.first = layout.first;
        panel.first = self.first;
        if let Some(hit @ (Hit::All | Hit::Clear | Hit::Selected | Hit::Show)) = self.focus
            && !layout.buttons.iter().any(|b| b.0 == hit)
        {
            self.focus = self.current.map(Hit::Row).or(Some(Hit::Filter));
            panel.focus = self.focus;
        }
        (panel, layout)
    }

    pub fn input(&mut self, panel: &Panel, layout: &Layout, input: Input) -> Response {
        if let Some(edit) = &mut self.edit {
            if let Some(response) = edit.input(layout, input) {
                return response;
            }
            self.end_edit();
            return Response::Redraw;
        }
        let last = panel.rows.len().saturating_sub(layout.capacity);
        match input {
            Input::Down(x, y) | Input::RangeDown(x, y) => {
                self.drag = None;
                let hit = layout.hit((x, y));
                self.press = hit.map(|h| (h, matches!(input, Input::RangeDown(..))));
                if hit == Some(Hit::Scroll) {
                    let track = layout.track;
                    let thumb = layout.thumb;
                    if thumb.contains((x, y)) {
                        self.drag = Some(Drag { start: y, first: layout.first, travel: track.h - thumb.h, last });
                    } else {
                        let step = if track.contains((x, y)) { layout.capacity } else { 1 };
                        let by = if y < thumb.y { -(step as isize) } else { step as isize };
                        return self.scroll(panel, layout, self.first.saturating_add_signed(by).min(last));
                    }
                }
                Response::None
            }
            Input::Motion(_, y) => self.drag_to(panel, layout, y, last),
            Input::Up(x, y) => {
                if self.drag.is_some() {
                    let answer = self.drag_to(panel, layout, y, last);
                    self.cancel();
                    return answer;
                }
                let Some((hit, shift)) = self.press.take().filter(|&(h, _)| layout.hit((x, y)) == Some(h)) else { return Response::None };
                if shift && let Hit::Row(id) | Hit::Check(id) = hit {
                    return self.extend(&panel.rows, id);
                }
                self.choose(hit)
            }
            Input::Wheel(rows) => {
                if self.drag.is_some() || !rows.is_finite() {
                    return Response::None;
                }
                self.wheel += rows;
                let by = self.wheel.trunc() as isize;
                self.wheel = self.wheel.fract();
                self.scroll(panel, layout, self.first.saturating_add_signed(by).min(last))
            }
            Input::Cancel => {
                self.cancel();
                Response::None
            }
            Input::Key(key, shift) => {
                if key == Keysym::Escape && (self.press.is_some() || self.drag.is_some()) {
                    self.cancel();
                    return Response::None;
                }
                self.key(panel, layout, key, shift)
            }
        }
    }

    fn cancel(&mut self) {
        self.press = None;
        self.drag = None;
        self.wheel = 0.;
    }

    fn drag_to(&mut self, panel: &Panel, layout: &Layout, y: i32, last: usize) -> Response {
        let Some(d) = &self.drag else { return Response::None };
        if d.travel <= 0 || last != d.last {
            self.cancel();
            return Response::None;
        }
        // Measure every motion from the press. Rounding the difference
        // between successive events loses a slow drag one pixel at a time.
        let by = ((y as f64 - d.start as f64) * last as f64 / d.travel as f64).round() as isize;
        self.scroll(panel, layout, d.first.saturating_add_signed(by).min(last))
    }

    fn scroll(&mut self, panel: &Panel, layout: &Layout, first: usize) -> Response {
        if first == self.first {
            return Response::None;
        }
        let forward = first > self.first;
        self.first = first;
        // Enter must never uncover a row that the wheel scrolled out of sight.
        let shown = &panel.rows[first..(first + layout.capacity).min(panel.rows.len())];
        if !shown.iter().any(|r| Some(r.id) == self.current) {
            let nearest = if forward { shown.first() } else { shown.last() };
            self.current = nearest.map(|r| r.id);
            if matches!(self.focus, Some(Hit::Row(_))) {
                self.focus = self.current.map(Hit::Row);
            }
        }
        Response::Redraw
    }

    fn extend(&mut self, rows: &[Row], id: u64) -> Response {
        let anchor = self.anchor.or(self.current).unwrap_or(id);
        let Some(from) = rows.iter().position(|r| r.id == anchor) else { return Response::None };
        let Some(to) = rows.iter().position(|r| r.id == id) else { return Response::None };
        self.anchor = Some(anchor);
        let prior = self.before_range.get_or_insert_with(|| self.checked.clone());
        self.checked.clone_from(prior);
        // Walk towards the new end. Show Selected focuses the last
        // checked window that is still here, even in a reversed range.
        let range = &rows[from.min(to)..=from.max(to)];
        self.checked.retain(|&old| !range.iter().any(|r| r.id == old));
        if from <= to {
            self.checked.extend(range.iter().map(|r| r.id));
        } else {
            self.checked.extend(range.iter().rev().map(|r| r.id));
        }
        self.current = Some(id);
        self.focus = Some(Hit::Row(id));
        Response::Redraw
    }

    fn choose(&mut self, hit: Hit) -> Response {
        match hit {
            Hit::All => return Response::All,
            Hit::Selected => return Response::Show(self.checked.clone()),
            Hit::Show => return Response::Menu,
            Hit::Clear => {
                self.filter.clear();
                self.edited();
            }
            Hit::Filter => self.focus = Some(Hit::Filter),
            Hit::Check(id) => {
                self.anchor = Some(id);
                self.before_range = None;
                if self.checked.contains(&id) {
                    self.checked.retain(|&other| id != other);
                } else {
                    self.checked.push(id);
                }
                self.current = Some(id);
                self.focus = Some(Hit::Row(id));
            }
            Hit::Row(id) => return Response::Show(vec![id]),
            Hit::Scroll => return Response::None,
        }
        Response::Redraw
    }

    fn clear_checks(&mut self) {
        self.checked.clear();
        self.anchor = None;
        self.before_range = None;
    }

    fn edited(&mut self) {
        self.first = 0;
        self.current = None;
        self.focus = Some(Hit::Filter);
        self.clear_checks();
        self.cancel();
    }

    fn key(&mut self, panel: &Panel, layout: &Layout, key: Keysym, shift: bool) -> Response {
        let rows = &panel.rows;
        let index = self.current.and_then(|id| rows.iter().position(|r| r.id == id)).unwrap_or(0);
        let end = rows.len().saturating_sub(1);
        let row = match key {
            Keysym::Home => 0,
            Keysym::End => end,
            Keysym::Up => index.saturating_sub(1),
            Keysym::Down if self.focus == Some(Hit::Filter) => index,
            Keysym::Down => (index + 1).min(end),
            Keysym::Page_Up => index.saturating_sub(layout.capacity),
            Keysym::Page_Down => (index + layout.capacity).min(end),
            Keysym::Tab | Keysym::ISO_Left_Tab => {
                let mut stops = vec![Hit::Filter];
                stops.extend(self.current.map(Hit::Row));
                stops.extend(layout.buttons.iter().map(|b| b.0));
                let i = stops.iter().position(|&h| Some(h) == self.focus);
                let next = if shift || key == Keysym::ISO_Left_Tab { i.unwrap_or(0) + stops.len() - 1 } else { i.map_or(0, |i| i + 1) };
                self.focus = Some(stops[next % stops.len()]);
                if !matches!(self.focus, Some(Hit::Row(_))) {
                    return Response::Redraw;
                }
                index
            }
            Keysym::Escape => {
                if !self.filter.is_empty() {
                    return self.choose(Hit::Clear);
                }
                if self.checked.is_empty() {
                    return Response::Escape;
                }
                self.clear_checks();
                return Response::Redraw;
            }
            Keysym::Return | Keysym::KP_Enter => {
                if let Some(hit @ (Hit::Clear | Hit::All | Hit::Selected | Hit::Show)) = self.focus {
                    return self.choose(hit);
                }
                if !self.checked.is_empty() {
                    return Response::Show(self.checked.clone());
                }
                return self.current.map_or(Response::None, |id| Response::Show(vec![id]));
            }
            Keysym::space if self.focus != Some(Hit::Filter) => {
                if let Some(hit @ (Hit::Clear | Hit::All | Hit::Selected | Hit::Show)) = self.focus {
                    return self.choose(hit);
                }
                let Some(id) = self.current else { return Response::None };
                return if shift { self.extend(rows, id) } else { self.choose(Hit::Check(id)) };
            }
            Keysym::BackSpace if !self.filter.is_empty() => {
                self.filter.pop();
                self.edited();
                return Response::Redraw;
            }
            _ => {
                let Some(ch) = key.key_char().filter(|ch| !ch.is_control()) else { return Response::None };
                self.filter.push(ch);
                self.edited();
                return Response::Redraw;
            }
        };
        let Some(chosen) = rows.get(row) else { return Response::None };
        self.first = layout.first.clamp((row + 1).saturating_sub(layout.capacity), row);
        if shift && !matches!(key, Keysym::Tab | Keysym::ISO_Left_Tab) {
            return self.extend(rows, chosen.id);
        }
        self.anchor = Some(chosen.id);
        self.before_range = None;
        self.current = Some(chosen.id);
        self.focus = Some(Hit::Row(chosen.id));
        Response::Redraw
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::bundles::panel::Area;

    fn rows() -> Vec<Row> {
        (1..=50).map(|id| Row { id, mark: Default::default(), app_id: "olo.terminal".into(), app: "Terminal".into(), name: format!("Amber {id}") }).collect()
    }

    fn view(nav: &mut Navigation, w: i32, s: f64) -> (Panel, Layout) {
        nav.view("Terminal 1".into(), false, rows(), ((w as f64 * s).round() as i32, (310. * s).round() as i32), s)
    }

    fn centre(a: Area) -> (i32, i32) {
        (a.x + a.w / 2, a.y + a.h / 2)
    }

    #[test]
    fn the_track_pages_the_arrows_step_and_dragging_to_the_end_reaches_the_last_window() {
        for s in [1., 1.25, 1.5, 1.75, 2.] {
            let mut nav = Navigation::default();
            let (p, l) = view(&mut nav, 530, s);
            let (x, y) = centre(l.columns);
            assert_eq!(nav.input(&p, &l, Input::Down(x, y)), Response::None);
            assert_eq!(nav.input(&p, &l, Input::Up(x, y)), Response::None);
            let (x, y) = centre(l.scroll);
            let down = l.scroll.bottom() - 1;
            nav.input(&p, &l, Input::Down(x, down));
            nav.input(&p, &l, Input::Up(x, down));
            let (p, l) = view(&mut nav, 530, s);
            assert_eq!(l.rows[0].0, 2);
            nav.input(&p, &l, Input::Down(x, y));
            nav.input(&p, &l, Input::Up(x, y));
            let (p, l) = view(&mut nav, 530, s);
            assert_eq!(l.rows[0].0, 2 + l.capacity as u64);
            let up = l.scroll.y;
            nav.input(&p, &l, Input::Down(x, up));
            nav.input(&p, &l, Input::Up(x, up));
            let (p, l) = view(&mut nav, 530, s);
            assert_eq!(l.rows[0].0, 1 + l.capacity as u64);
            let (x, y) = centre(l.thumb);
            nav.input(&p, &l, Input::Down(x, y));
            for to in y..down {
                nav.input(&p, &l, Input::Motion(x, to));
            }
            let (p, l) = view(&mut nav, 530, s);
            assert_eq!(l.rows.last().unwrap().0, 50);
            assert_eq!(l.thumb.bottom(), l.track.bottom());
            assert_eq!(nav.input(&p, &l, Input::Up(x, down)), Response::None);
            let (x, y) = centre(l.rows.last().unwrap().1);
            nav.input(&p, &l, Input::Down(x, y));
            assert_eq!(nav.input(&p, &l, Input::Up(x, y)), Response::Show(vec![50]));
        }
    }

    #[test]
    fn without_room_for_a_bar_the_wheel_and_keys_still_reach_every_row() {
        let mut nav = Navigation::default();
        let (p, l) = view(&mut nav, 80, 1.5);
        assert_eq!(l.scroll.w, 0);
        nav.input(&p, &l, Input::Wheel(0.5));
        nav.input(&p, &l, Input::Wheel(0.5));
        let (p, l) = view(&mut nav, 80, 1.5);
        assert_eq!(l.rows[0].0, 2);
        assert_eq!(nav.input(&p, &l, Input::Key(Keysym::Return, false)), Response::Show(vec![2]));
        nav.input(&p, &l, Input::Key(Keysym::End, false));
        for id in (1..=50).rev() {
            let (p, l) = view(&mut nav, 80, 1.5);
            assert!(l.rows.iter().any(|row| row.0 == id));
            assert_eq!(nav.input(&p, &l, Input::Key(Keysym::Return, false)), Response::Show(vec![id]));
            nav.input(&p, &l, Input::Key(Keysym::Up, false));
        }
    }

    #[test]
    fn shift_extends_and_shrinks_checks_without_moving_them_to_a_neighbour() {
        let mut nav = Navigation::default();
        let mut key = |key, shift| {
            let (p, l) = view(&mut nav, 530, 1.);
            nav.input(&p, &l, Input::Key(key, shift))
        };
        key(Keysym::space, false);
        key(Keysym::Down, false);
        key(Keysym::Down, false);
        key(Keysym::Down, true);
        key(Keysym::Down, true);
        key(Keysym::Up, true);
        assert_eq!(key(Keysym::Return, false), Response::Show(vec![1, 3, 4]));

        // Going back past the anchor leaves the low end last for focus.
        key(Keysym::Up, true);
        key(Keysym::Up, true);
        assert_eq!(key(Keysym::Return, false), Response::Show(vec![1, 3, 2]));

        // Window 3 closes while the range is checked. Its former position
        // must not become a new anchor.
        let survivors = || rows().into_iter().filter(|r| r.id != 3).collect();
        let (p, l) = nav.view("Terminal 1".into(), false, survivors(), (530, 310), 1.);
        assert_eq!(nav.input(&p, &l, Input::Key(Keysym::Return, false)), Response::Show(vec![1, 2]));
        let (x, y) = centre(l.rows[3].1);
        nav.input(&p, &l, Input::RangeDown(x, y));
        assert_eq!(nav.input(&p, &l, Input::Up(x, y)), Response::Redraw);
        let (p, l) = nav.view("Terminal 1".into(), false, survivors(), (530, 310), 1.);
        assert_eq!(nav.input(&p, &l, Input::Key(Keysym::Return, false)), Response::Show(vec![1, 2, 4, 5]));
        nav.input(&p, &l, Input::Key(Keysym::_9, false));
        let (p, l) = view(&mut nav, 530, 1.);
        assert!(p.checked.is_empty());
        nav.input(&p, &l, Input::Key(Keysym::End, true));
        assert_eq!(nav.input(&p, &l, Input::Key(Keysym::Return, false)), Response::Show(vec![9, 19, 29, 39, 49]));
    }

    #[test]
    fn closing_a_row_under_a_press_never_opens_its_neighbour_and_filtering_clears_checks() {
        let mut nav = Navigation::default();
        let (p, l) = view(&mut nav, 530, 1.);
        let (x, y) = centre(l.rows[0].1);
        nav.input(&p, &l, Input::Down(x, y));
        let (p, l) = nav.view("Terminal 1".into(), false, rows()[1..].to_vec(), (530, 310), 1.);
        assert_eq!(nav.input(&p, &l, Input::Up(x, y)), Response::None);
        let (x, y) = centre(l.rows[0].2);
        nav.input(&p, &l, Input::Down(x, y));
        nav.input(&p, &l, Input::Up(x, y));
        assert_eq!(nav.input(&p, &l, Input::Key(Keysym::Return, false)), Response::Show(vec![2]));
        nav.input(&p, &l, Input::Key(Keysym::_9, false));
        let (p, l) = view(&mut nav, 530, 1.);
        assert_eq!(p.total, 50);
        assert_eq!(p.rows.len(), 5);
        assert!(p.checked.is_empty());
        assert_eq!(nav.input(&p, &l, Input::Key(Keysym::Return, false)), Response::Show(vec![9]));
        assert_eq!(nav.input(&p, &l, Input::Key(Keysym::Escape, false)), Response::Redraw);
        assert_eq!(view(&mut nav, 530, 1.).0.rows.len(), 50);
        assert_eq!(nav.input(&p, &l, Input::Key(Keysym::Escape, false)), Response::Escape);
    }
}
