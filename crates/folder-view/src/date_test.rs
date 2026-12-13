//! Count the cells the kit actually paints, including after a settings change.

use std::{cell::RefCell, sync::mpsc, time::Duration};

use olo_kit::{
    Cx, Element, IntoElement, View, WindowOptions, clock,
    widgets::list::{Column, ColumnListView, ListModel},
    words,
};

struct List {
    file: crate::fs::Entry,
    model: ListModel,
    painted: RefCell<Vec<String>>,
}

impl View for List {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        ColumnListView::new(cx, "files", &self.model, vec![Column::new("Modified", 240.0)], 1, |list: &List, cell, g| {
            let date = list.file.modified_text();
            list.painted.borrow_mut().push(date.to_string());
            cell.text(g, date);
        })
        .row_key(|list, _| crate::folder::dated_row_key(&list.file))
        .into_element()
    }
}

#[test]
fn local_files_unchanged_row_redraws_once_per_clock_or_language_change() {
    crate::test_language::in_language("en", || {
        let _headless = olo_kit::lint::Lint::new();
        let dir = crate::test_dir::new("modified-");
        let path = dir.path().join("Amber.txt");
        let at = std::time::UNIX_EPOCH + Duration::from_secs(1_794_614_400 + 15 * 3600 + 21 * 60);
        std::fs::File::create(&path).unwrap().set_modified(at).unwrap();
        let file = crate::fs::entry(&path).unwrap();
        words::set("en");
        clock::set_twenty_four_hour(false);
        let window = olo_kit::open_window(WindowOptions::new("Files", 300.0, 160.0), move |_| List { file, model: ListModel::new(false), painted: RefCell::default() });
        let frame = |language, h24| {
            window.update(move |_, cx| {
                words::set(language);
                clock::set_twenty_four_hour(h24);
                cx.invalidate();
            });
            let (tx, rx) = mpsc::channel();
            window.with(move |cx| {
                assert!(cx.flush_now());
                let _ = tx.send(());
            });
            rx.recv_timeout(Duration::from_secs(20)).expect("file list flush hang guard");
        };
        // Start counting after the window has painted in English.
        frame("en", false);
        window.update(|list, _| list.painted.borrow_mut().clear());
        for (language, h24) in [("de", false), ("de", true), ("ja", true), ("ja", false)] {
            frame(language, h24);
            frame(language, h24);
        }
        let (tx, rx) = mpsc::channel();
        window.update(move |list, _| tx.send(list.painted.take()).unwrap());
        let painted = rx.recv_timeout(Duration::from_secs(20)).expect("file list paint hang guard");
        window.close();
        assert_eq!(painted, ["14. Nov. 2026, 3:21 PM", "14. Nov. 2026, 15:21", "2026年11月14日 15:21", "2026年11月14日 午後3:21"]);
    });
}
