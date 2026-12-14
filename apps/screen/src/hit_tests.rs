use super::*;
use commands::UiNode;

const NAME: &str = "Show the other 4";
const VIEW: Frame = Frame { x: 200, y: 100, width: 1100, height: 775 };

fn button(name: &str, y: f32) -> UiNode {
    UiNode { role: "Button".into(), name: Some(name.into()), x: 868., y, width: 100., height: 19., enabled: true, clickable: true, ..Default::default() }
}

fn page(nodes: Vec<UiNode>) -> ScreenTree {
    ScreenTree { window: 7, app_id: "example".into(), title: "Suggestions".into(), focused: true, content: VIEW, nodes, popups: vec![] }
}

fn query(quick: bool, flags: &[&str]) -> find::Query {
    let mut args = vec!["example".to_owned()];
    args.extend(flags.iter().map(|s| s.to_string()));
    if quick {
        args.push("--quick".into());
    }
    let (rest, _) = strip_quick_flag("click", &args);
    find::Query::from_args(&rest).unwrap().unwrap()
}

fn screen() -> screens::Screen {
    serde_json::from_value(json!({"name":"example", "wayland_display":"", "olo_socket":"", "pid":0, "width":1440,"height":900,"scale":1., "sound":false,"started":0})).unwrap()
}

#[test]
fn clicks_land_inside_the_named_control_or_send_no_press() {
    let mut misses = Vec::new();
    for quick in [false, true] {
        let q = query(quick, &["--name", NAME]);
        for (case, first, expected) in [
            ("hidden", UiNode { offscreen: true, ..button(NAME, 756.) }, None),
            ("one point", UiNode { height: 1., ..button(NAME, 743.) }, Some(743.)),
            ("no whole point", UiNode { height: 0.5, ..button(NAME, 743.25) }, None),
            ("fraction", UiNode { height: 0.5, ..button(NAME, 742.75) }, Some(743.)),
            ("vertical strip", UiNode { width: 1., ..button(NAME, 714.) }, Some(724.)),
            ("no whole x", UiNode { x: 868.25, width: 0.5, ..button(NAME, 714.) }, None),
            ("partial", UiNode { height: 5., ..button(NAME, 739.) }, Some(742.)),
            ("full", button(NAME, 714.), Some(724.)),
            ("covered", UiNode { covered: Some("banner".into()), ..button(NAME, 714.) }, None),
            ("outside", button(NAME, 900.), None),
        ] {
            let t = page(vec![first, UiNode { height: 12., ..button("Show the other 40", 744.) }, button("Second suggestion", 756.)]);
            let first = find::pick(find::matches(std::slice::from_ref(&t), &q), q.index);
            let result = resolve(&screen(), &q, first, true, |_| Ok(vec![page(t.nodes.clone())]));
            let events = match result {
                Ok(f) => screens::click(f.center.0.into(), f.center.1.into(), screens::LEFT, 1),
                Err(_) => vec![],
            };
            let point = match events.as_slice() {
                [] => None,
                [SyntheticEvent::Move { x, y }, SyntheticEvent::Button { pressed: true, .. }, SyntheticEvent::Button { pressed: false, .. }] => Some((*x as f32, *y as f32)),
                _ => panic!("unexpected click"),
            };
            let hit = point.and_then(|(x, y)| t.nodes.iter().find(|n| !n.offscreen && x >= n.x && x < n.x + n.width && y >= n.y && y < n.y + n.height)).and_then(|n| n.name.as_deref());
            if point.map(|p| p.1) != expected || hit != expected.map(|_| NAME) {
                misses.push(format!("quick={quick} {case} sent {point:?} to {hit:?}, expected y={expected:?}"));
            }
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

#[test]
fn a_scroll_cannot_hand_the_click_to_another_control() {
    let mut misses = Vec::new();
    let q = query(false, &["--match", "Button:Show the other"]);
    let target = button(NAME, 714.);
    let first = find::matches(&[page(vec![target.clone()])], &q).remove(0);
    for (case, nodes) in [
        ("hidden", vec![UiNode { offscreen: true, ..target.clone() }]),
        ("gone", vec![]),
        ("covered", vec![UiNode { covered: Some("banner".into()), ..target.clone() }]),
        ("replaced", vec![button("Show the other 40", 714.)]),
        ("ambiguous", vec![target.clone(), button(NAME, 750.)]),
        ("overlaid", vec![target.clone(), target.clone()]),
    ] {
        let read = || Ok(vec![page(nodes.clone())]);
        if let Ok(f) = settled(&screen(), &q, first.clone(), read) {
            misses.push(format!("{case} would click {:?} at {:?}", f.name, f.center));
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

#[test]
fn hidden_controls_stay_searchable_but_are_marked() {
    let t = page(vec![UiNode { offscreen: true, ..button(NAME, 756.) }, button("Show the other 40", 744.)]);
    let q = query(false, &["--name", NAME]);
    let hits = find::matches(std::slice::from_ref(&t), &q);
    assert_eq!(hits.len(), 2);
    assert_eq!(json!(hits[0])["offscreen"], true);
    let visible = json!(hits[1]);
    for private in ["offscreen", "view", "ambiguous", "under_popup"] {
        assert!(visible.get(private).is_none());
    }
    assert!(outline(std::slice::from_ref(&t), &Filter::default()).contains("offscreen"));
    assert!(!Filter { visible_only: true, ..Default::default() }.keeps(&t.nodes[0], 1, VIEW, &[]));
}

#[test]
fn scroll_uses_the_new_position_only_after_the_requested_button_stops() {
    let q = query(false, &["--text", "Show the other"]);
    let out = button(NAME, 903.);
    let other = button("Show the other 40", 720.);
    let start = page(vec![out, other.clone()]);
    let first = find::pick(find::matches(&[start], &q), q.index).unwrap();
    let mut frames = [vec![other.clone(), button(NAME, 813.)], vec![button(NAME, 770.), other.clone()], vec![other.clone(), button(NAME, 770.)]].into_iter();
    let pressed = resolve(&screen(), &q, Some(first.clone()), true, |step| {
        let nodes = frames.next().expect("read after it stopped");
        assert_eq!(step.is_some(), frames.len() == 2);
        Ok(vec![page(nodes)])
    })
    .unwrap();
    assert_eq!(pressed.name.as_deref(), Some(NAME));
    assert_eq!(pressed.center, (918., 780.));
    assert_eq!(frames.len(), 0);

    let mut y = 820.;
    assert!(
        resolve(&screen(), &q, Some(first), true, |_| {
            y -= 1.;
            Ok(vec![page(vec![button(NAME, y)])])
        })
        .is_err(),
        "still moving"
    );
}

#[test]
fn an_index_selects_between_visible_duplicates_without_scrolling() {
    let q = query(true, &["--name", NAME, "--index", "1"]);
    let first = find::pick(find::matches(&[page(vec![button(NAME, 305.), button(NAME, 405.)])], &q), q.index);
    let pressed = resolve(&screen(), &q, first, true, |_| panic!("an immediate click does not scroll or wait")).unwrap();
    assert_eq!(pressed.center, (918., 415.));
}

#[test]
fn explicit_scroll_can_discover_the_exact_button() {
    let q = query(false, &["--name", NAME]);
    let target = UiNode { offscreen: true, ..button(NAME, 756.) };
    let first = find::pick(find::matches(&[page(vec![target])], &q), q.index);
    let result = resolve(&screen(), &q, first, false, |_| Ok(vec![page(vec![button("Show the other 40", 744.), button(NAME, 640.)])])).unwrap();
    assert_eq!(result.center, (918., 650.));
}

#[test]
fn a_menu_can_extend_outside_the_window_and_cover_a_button_inside() {
    let mut t = page(vec![button(NAME, 724.), UiNode { role: "MenuItem".into(), ..button("Open", 880.) }]);
    t.popups.push(Popup { first: 1, frame: Frame { x: 850, y: 710, width: 200, height: 190 } });
    let items = find::matches(&[t], &find::Query::default());
    assert!(!in_view(&screen(), &items[0]));
    assert!(in_view(&screen(), &items[1]));
}

#[test]
fn scrolling_cannot_choose_the_survivor_of_two_folded_buttons() {
    let q = query(false, &["--name", NAME]);
    let hidden = UiNode { id: 2, offscreen: true, ..button(NAME, 903.) };
    let hits = find::matches(&[page(vec![hidden.clone(), UiNode { id: 3, ..hidden }])], &q);
    assert_eq!(hits.len(), 1, "ordinary search folds repeats");
    let result = resolve(&screen(), &q, find::pick(hits, q.index), true, |_| Ok(vec![page(vec![UiNode { id: 3, ..button(NAME, 714.) }])]));
    assert!(result.is_err(), "the sibling inherited the press: {result:?}");
}

#[test]
fn a_menu_over_a_control_must_not_receive_the_wheel() {
    let q = query(false, &["--name", NAME]);
    let mut sent = Vec::new();
    for role in ["Button", "TextInput", "ComboBox"] {
        let control = UiNode { role: role.into(), ..button(NAME, 714.) };
        let mut t = page(vec![control.clone(), button("Open", 700.)]);
        t.popups.push(Popup { first: 1, frame: VIEW });
        let first = find::pick(find::matches(&[t], &q), 0);
        let mut wheels = 0;
        let result = resolve(&screen(), &q, first, true, |step| {
            wheels += usize::from(step.is_some());
            Ok(vec![page(vec![control.clone()])])
        });
        if wheels > 0 || result.is_ok() {
            sent.push((role, wheels, result.ok().map(|f| f.center)));
        }
    }
    assert!(sent.is_empty(), "unexpected wheels and presses: {sent:?}");
}

#[test]
fn only_a_control_without_an_area_can_invoke_its_command() {
    let q = query(true, &["--name", NAME]);
    let mut results = Vec::new();
    for (width, x) in [(0., 0.), (0.5, 868.25), (0.5, 867.75)] {
        let n = UiNode { x, width, command: Some("tab 43".into()), ..button(NAME, 714.) };
        let f = find::matches(&[page(vec![n])], &q).remove(0);
        let command = click_command(&f);
        let point = if command.is_none() { resolve(&screen(), &q, Some(f), true, |_| panic!("unexpected wheel")).ok().map(|hit| hit.center) } else { None };
        results.push((command, point));
    }
    assert_eq!(results, [(Some("tab 43".to_owned()), None), (None, None), (None, Some((868., 724.)))]);
}

#[test]
fn fields_and_dropdowns_still_scroll_out_from_under_a_page_header() {
    let q = query(false, &["--name", NAME]);
    for role in ["TextInput", "ComboBox"] {
        let field = UiNode { role: role.into(), ..button(NAME, 120.) };
        let covered = UiNode { covered: Some("sticky header".into()), ..field.clone() };
        let first = find::pick(find::matches(&[page(vec![covered])], &q), 0);
        let f = resolve(&screen(), &q, first, true, |_| Ok(vec![page(vec![UiNode { y: 240., ..field.clone() }])])).unwrap();
        assert_eq!(f.center, (918., 250.));
        let hidden = UiNode { offscreen: true, ..field };
        let first = find::pick(find::matches(&[page(vec![hidden])], &q), 0);
        assert!(resolve(&screen(), &q, first, true, |_| panic!("wheel on clipped field")).is_err());
    }
}
