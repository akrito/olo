//! Drive the same display changes as a lid event, using only test outputs.
use super::{Rig, Touch, Window, isolated, test_touch_device};
use crate::{desktop::display_key, state::AnvilState, test_panels::TestBackend};
use olo_protocol::{Request, Tile};

#[test]
fn the_lid_and_the_brightness_slider_keep_separate_choices() {
    isolated("input_handler::touch_input_tests::lid_tests::the_lid_and_the_brightness_slider_keep_separate_choices", || {
        let mut rig = Rig::start();
        rig.state.displays_changed();
        rig.state.set_brightness(0.0);
        assert_eq!(rig.state.backend_data.off, ["DSI-1".to_owned()].into());
        rig.state.lid_changed(true);
        assert_eq!(rig.state.space.outputs().count(), 2);
        assert_eq!(rig.state.backend_data.off.len(), 2);

        let outside = rig.attach("DP-1");
        assert_eq!(rig.state.space.outputs().collect::<Vec<_>>(), [&outside]);
        rig.state.lid_changed(false);
        assert_eq!(rig.state.backend_data.off, ["DSI-1".to_owned()].into());
        rig.state.lid_changed(true);
        rig.state.set_brightness(0.6);
        assert_eq!(rig.state.backend_data.off.len(), 2);
        rig.state.lid_changed(false);
        assert!(rig.state.backend_data.off.is_empty());
        let panel = &rig.panels[0];
        assert_eq!(rig.state.settings.display.brightness_for(&display_key(panel), &panel.name()), 0.6);
    });
}

#[test]
fn undocking_with_the_lid_shut_keeps_a_dark_desktop() {
    isolated("input_handler::touch_input_tests::lid_tests::undocking_with_the_lid_shut_keeps_a_dark_desktop", || {
        let mut rig = Rig::start();
        rig.state.plug_display("DSI-2", false).unwrap();
        let mut client = Window::framed(&mut rig, 0);
        assert_eq!(client.client.outputs.len(), 1);
        let w = rig.state.space.elements().next().unwrap().clone();
        w.meta().placed.set(true);
        client._toplevel.set_fullscreen(None);
        client.sync(&mut rig);
        let outside = rig.attach("DP-1");
        client.sync(&mut rig);
        assert_eq!(client.client.outputs.len(), 2);
        rig.state.lid_changed(true);
        client.sync(&mut rig);
        assert_eq!(client.client.outputs.len(), 1);
        rig.state.space.refresh();
        assert_eq!(crate::shell::shown_fullscreen(&rig.state.space, &outside).as_ref(), Some(&w));
        rig.state.plug_display("DP-1", false).unwrap();
        client.sync(&mut rig);
        assert_eq!(client.client.outputs.len(), 1);
        rig.state.space.refresh();
        assert_eq!(crate::shell::shown_fullscreen(&rig.state.space, &rig.panels[0]).as_ref(), Some(&w));
        assert_eq!(rig.state.main_output().as_ref(), Some(&rig.panels[0]));
        assert_eq!(rig.state.display_of(&w).as_ref(), Some(&rig.panels[0]));
        assert!(rig.state.backend_data.off.contains("DSI-1"));
        rig.state.lid_changed(false);
        assert!(rig.state.backend_data.off.is_empty());
    });
}

#[test]
fn two_panels_keep_their_windows_when_the_first_monitor_leaves() {
    isolated("input_handler::touch_input_tests::lid_tests::two_panels_keep_their_windows_when_the_first_monitor_leaves", || {
        let mut rig = Rig::start();
        let _clients = [Window::framed(&mut rig, 0), Window::framed(&mut rig, 1)];
        let [left, right] = rig.panels.each_ref().map(|o| {
            let w = rig.state.space.elements().find(|w| rig.state.display_of(w).as_ref() == Some(o)).unwrap().clone();
            w.meta().placed.set(true);
            w
        });
        rig.state.settings.workspace_count = 2;
        rig.state.move_to_workspace(&right, 1);
        rig.state.tile_window(&left, Tile::Left);
        let first = rig.attach("DP-1");
        let second = rig.attach("DP-2");
        rig.state.settings.display.main = Some("DSI-2".into());
        rig.state.lid_changed(true);
        for w in [&left, &right] {
            assert_eq!(rig.state.display_of(w).as_ref(), Some(&first));
        }
        rig.state.plug_display("DP-1", false).unwrap();
        for w in [&left, &right] {
            assert_eq!(rig.state.display_of(w).as_ref(), Some(&second));
        }
        rig.state.lid_changed(false);
        assert_eq!(rig.state.display_of(&left).as_ref(), Some(&rig.panels[0]));
        assert_eq!(rig.state.display_of(&right).as_ref(), Some(&rig.panels[1]));
        assert_eq!(rig.state.workspace_of(&right), 1);
        assert_eq!(AnvilState::<TestBackend>::tile_state(&left).0, Some(Tile::Left));

        rig.state.lid_changed(true);
        rig.request_ok(Request::MoveToWorkspace { id: left.id(), index: 1, output: None });
        rig.state.lid_changed(false);
        assert_eq!(rig.state.display_of(&left), Some(second));
        assert_eq!(rig.state.workspace_of(&left), 1);
    });
}

#[test]
fn a_mirror_takes_over_and_the_panel_cancels_touch() {
    isolated("input_handler::touch_input_tests::lid_tests::a_mirror_takes_over_and_the_panel_cancels_touch", || {
        let mut rig = Rig::start();
        let touch = test_touch_device(2, "right", "DSI-2");
        rig.add(&touch);
        let mut client = Window::on_panel(&mut rig, 1, true);
        let w = rig.state.space.elements().next().unwrap().clone();
        w.meta().placed.set(true);
        let mirror = rig.attach("DP-1");
        rig.state.settings.display.config_mut(&display_key(&mirror), &mirror.name()).mirror = Some(display_key(&rig.panels[1]));
        rig.state.apply_mirroring();
        assert!(rig.state.mirrors.contains(&mirror));
        rig.down(&touch, Some(0), 0.5, 0.5);
        assert!(matches!(&client.take_touch(&mut rig)[..], [Touch::Down(_)]));
        rig.state.pointer.set_location((960.0, 240.0).into());
        rig.state.lid_changed(true);
        assert_eq!(client.take_touch(&mut rig), [Touch::Cancel]);
        assert_eq!(rig.state.display_of(&w).as_ref(), Some(&mirror));
        assert_eq!(rig.state.space.output_under(rig.state.pointer.current_location()).next(), Some(&mirror));
        rig.state.lid_changed(false);
        assert!(rig.state.mirrors.contains(&mirror));
        assert_eq!(rig.state.display_of(&w).as_ref(), Some(&rig.panels[1]));
    });
}

/// A display set to Off whose picture can't be cleared stays lit, so it
/// stays in the desktop (and under the lock screen, if locked) instead of
/// leaving it with its last frame showing. Preferences is told why, and
/// Off isn't saved, so the next start doesn't try again. Asked together
/// with other changes, none of them is made.
#[test]
fn a_display_that_cant_be_switched_off_stays_lit_and_says_so() {
    isolated("input_handler::touch_input_tests::lid_tests::a_display_that_cant_be_switched_off_stays_lit_and_says_so", || {
        let mut rig = Rig::start();
        rig.state.displays_changed();
        rig.state.backend_data.cant_switch_off.insert("DSI-1".to_owned());
        // (The main display, with no place saved: switching it off would
        // save both, for its return.)
        let saved = rig.state.settings.display.clone();
        let off = olo_protocol::OutputConfig { enabled: Some(false), mirror: Some(String::new()), ..Default::default() };
        let refused = rig.state.configure_output("DSI-1", off).unwrap_err();
        assert_eq!(rig.state.settings.display, saved, "a refusal saves nothing");
        assert!(refused.contains("couldn't be switched off"), "{refused}");
        let panel = &rig.panels[0];
        assert!(rig.state.space.outputs().any(|o| o == panel), "still in the desktop");
        assert!(rig.state.backend_data.off.is_empty(), "never taken for dark");
        assert_eq!(rig.state.settings.display.config(&display_key(panel), &panel.name()).and_then(|c| c.enabled), None, "Off isn't saved");
        let info = rig.state.output_infos().into_iter().find(|o| o.name == "DSI-1").unwrap();
        assert!(info.in_desktop(), "the lock screen and Deskbar treat it as lit");

        // Off asked for with a new scale: refused, the scale isn't
        // applied either. Off with a mode it doesn't offer: refused before
        // anything changes.
        let scale = rig.panels[0].current_scale().fractional_scale();
        let off = olo_protocol::OutputConfig { enabled: Some(false), mirror: Some(String::new()), scale: Some(2.0), ..Default::default() };
        assert!(rig.state.configure_output("DSI-1", off).is_err());
        assert_eq!(rig.panels[0].current_scale().fractional_scale(), scale, "the new scale isn't applied");
        let mode = olo_protocol::Mode { width: 123, height: 45, refresh: 60_000 };
        let off = olo_protocol::OutputConfig { enabled: Some(false), mirror: Some(String::new()), scale: Some(2.0), mode: Some(mode), ..Default::default() };
        assert!(rig.state.configure_output("DSI-2", off).unwrap_err().contains("doesn't offer"));
        assert_eq!(rig.state.settings.display, saved, "refusals save nothing");
        assert!(rig.state.backend_data.off.is_empty(), "both still lit");

        // One that can be switched off still is.
        let off = olo_protocol::OutputConfig { enabled: Some(false), mirror: Some(String::new()), ..Default::default() };
        rig.state.configure_output("DSI-2", off).unwrap();
        assert!(rig.state.backend_data.off.contains("DSI-2"));
    });
}

fn set_off(rig: &mut Rig, name: &str, off: bool) -> Result<(), String> {
    let config = olo_protocol::OutputConfig { enabled: Some(!off), mirror: Some(String::new()), ..Default::default() };
    rig.state.configure_output(name, config)
}

fn lit(rig: &Rig) -> Vec<String> {
    let mut names: Vec<String> = rig.state.space.outputs().map(|o| o.name()).filter(|n| !rig.state.backend_data.off.contains(n)).collect();
    names.sort();
    names
}

/// With every monitor set to Off, a panel the brightness slider put dark
/// doesn't count as lit: the main monitor lights until it brightens.
/// Closing the lid lights none (the computer sleeps, as logind has it).
/// Refusing to switch off the last lit screen changes no saved setting.
#[test]
fn a_monitor_set_to_off_lights_while_no_other_screen_can() {
    isolated("input_handler::touch_input_tests::lid_tests::a_monitor_set_to_off_lights_while_no_other_screen_can", || {
        let mut rig = Rig::start();
        rig.state.displays_changed();
        rig.attach("DP-1");
        rig.attach("DP-2");
        rig.state.settings.display.main = Some(display_key(&rig.state.space.outputs().find(|o| o.name() == "DP-2").unwrap().clone()));
        set_off(&mut rig, "DP-1", true).unwrap();
        set_off(&mut rig, "DP-2", true).unwrap();
        assert_eq!(lit(&rig), ["DSI-1", "DSI-2"]);

        // The lid shut: no monitor lit.
        rig.state.lid_changed(true);
        assert!(!lit(&rig).iter().any(|n| n.starts_with("DP")), "{:?}", lit(&rig));
        rig.state.lid_changed(false);
        assert_eq!(lit(&rig), ["DSI-1", "DSI-2"]);

        // The other panel off too, and the slider at the bottom: the
        // main monitor lights, and goes dark as the panel comes back.
        set_off(&mut rig, "DSI-2", true).unwrap();
        rig.state.set_brightness(0.0);
        assert_eq!(lit(&rig), ["DP-2"]);
        rig.state.set_brightness(0.6);
        assert_eq!(lit(&rig), ["DSI-1"]);

        // Dimmed, then the lid shut: the monitor lit for it goes dark
        // again; opened, it lights while the panel stays dim.
        rig.state.set_brightness(0.0);
        rig.state.lid_changed(true);
        assert!(!lit(&rig).iter().any(|n| n.starts_with("DP")), "{:?}", lit(&rig));
        rig.state.lid_changed(false);
        assert_eq!(lit(&rig), ["DP-2"]);
        rig.state.set_brightness(0.6);
        // The lid shut, then dimmed: none lit.
        rig.state.lid_changed(true);
        rig.state.set_brightness(0.0);
        assert!(!lit(&rig).iter().any(|n| n.starts_with("DP")), "{:?}", lit(&rig));
        rig.state.lid_changed(false);
        rig.state.set_brightness(0.6);
        assert_eq!(lit(&rig), ["DSI-1"]);

        // The last lit screen can't be switched off, and nothing is saved.
        let saved = rig.state.settings.display.clone();
        assert!(set_off(&mut rig, "DSI-1", true).unwrap_err().contains("only display on"));
        assert_eq!(rig.state.settings.display, saved);
        assert_eq!(lit(&rig), ["DSI-1"]);
    });
}

/// The last lit monitor unplugged, with the laptop's screens set to Off:
/// a panel lights until the monitor returns.
#[test]
fn unplugging_the_last_lit_monitor_lights_a_screen_until_it_returns() {
    isolated("input_handler::touch_input_tests::lid_tests::unplugging_the_last_lit_monitor_lights_a_screen_until_it_returns", || {
        let mut rig = Rig::start();
        rig.state.displays_changed();
        rig.attach("DP-1");
        set_off(&mut rig, "DSI-1", true).unwrap();
        set_off(&mut rig, "DSI-2", true).unwrap();
        assert_eq!(lit(&rig), ["DP-1"]);
        rig.state.plug_display("DP-1", false).unwrap();
        assert_eq!(lit(&rig).len(), 1, "one panel lit: {:?}", lit(&rig));
        rig.state.plug_display("DP-1", true).unwrap();
        assert_eq!(lit(&rig), ["DP-1"]);
    });
}

/// Off is kept when an app built before it saves all its settings, and a
/// monitor's saved Off follows it to another port, though its serial
/// number arrives after it was set up.
#[test]
fn off_is_remembered_through_an_older_save_and_a_late_serial_number() {
    isolated("input_handler::touch_input_tests::lid_tests::off_is_remembered_through_an_older_save_and_a_late_serial_number", || {
        let mut rig = Rig::start();
        rig.state.displays_changed();
        rig.attach("DP-1");
        set_off(&mut rig, "DP-1", true).unwrap();
        let mut older = serde_json::to_value(&rig.state.settings).unwrap();
        for config in older["display"]["outputs"].as_object_mut().unwrap().values_mut() {
            config.as_object_mut().unwrap().remove("enabled");
        }
        older["tiling"]["gap"] = serde_json::json!(12);
        rig.state.set_settings(serde_json::from_value(older).unwrap());
        assert!(rig.state.displays_off.iter().any(|o| o.name() == "DP-1"), "still off");
        assert_eq!(lit(&rig), ["DSI-1", "DSI-2"]);

        // A monitor known by make, model and serial, off, on a new port
        // that says who it is only after it was set up.
        rig.state.settings.display.outputs.insert("Studio Monitor 4417".into(), olo_protocol::OutputConfig { enabled: Some(false), ..Default::default() });
        let late = rig.attach("DP-3");
        assert!(lit(&rig).contains(&"DP-3".to_owned()), "not known yet: on");
        rig.state.display_identified(&late, "Studio".into(), "Monitor".into(), "4417".into());
        assert!(!lit(&rig).contains(&"DP-3".to_owned()), "its saved Off, once known");
    });
}

/// Rescue lights every screen, one switched off too, on Rescue's
/// workspace; a screenshot of a switched-off display is refused at once,
/// and one still waiting when its display goes off is refused then.
#[test]
fn rescue_and_screenshots_with_a_display_switched_off() {
    isolated("input_handler::touch_input_tests::lid_tests::rescue_and_screenshots_with_a_display_switched_off", || {
        let mut rig = Rig::start();
        rig.state.displays_changed();
        let monitor = rig.attach("DP-1");
        // An odd scale saved for it, which Rescue doesn't keep.
        rig.state.settings.display.config_mut(&display_key(&monitor), "DP-1").scale = Some(1.75);
        rig.state.apply_output_settings(&monitor);
        assert_eq!(monitor.current_scale().fractional_scale(), 1.75);
        let shot = |output: &str| crate::screenshot::Shot { output: Some(output.into()), ..crate::screenshot::Shot::screen("/nonexistent/shot.png".into()) };
        rig.state.request_screenshot(shot("DP-1")).unwrap();
        set_off(&mut rig, "DP-1", true).unwrap();
        assert!(rig.state.ipc.pending_screenshots.is_empty(), "the waiting one refused as it went off");
        assert!(rig.state.request_screenshot(shot("DP-1")).unwrap_err().contains("switched off"));

        rig.state.enter_rescue();
        let workspace = rig.state.rescue.as_ref().unwrap().workspace;
        assert_eq!(lit(&rig), ["DP-1", "DSI-1", "DSI-2"]);
        assert_eq!(rig.state.showing(&monitor), workspace);
        assert_eq!(monitor.current_scale().fractional_scale(), crate::rescue::safe_scale(crate::test_panels::WIDTH, crate::test_panels::HEIGHT), "Rescue's scale");
        rig.state.leave_rescue();
        assert_eq!(lit(&rig), ["DSI-1", "DSI-2"], "off again after Rescue");
    });
}

/// Extended desktop gives a switched-off display back as it was: its
/// place, the main role, and each window's display, place and workspace,
/// after another display went off meanwhile too. A window moved by hand
/// while it was away stays where it was put.
#[test]
fn switching_back_on_restores_the_arrangement_and_windows() {
    isolated("input_handler::touch_input_tests::lid_tests::switching_back_on_restores_the_arrangement_and_windows", || {
        let mut rig = Rig::start();
        // (The scale the stand-in panels were set up at, as Olo would have
        // applied it from the settings.)
        rig.state.settings.display.scale = 1.0;
        rig.state.displays_changed();
        let _clients = [Window::framed(&mut rig, 0), Window::framed(&mut rig, 1), Window::framed(&mut rig, 1)];
        let on = |rig: &Rig, n: usize| rig.state.space.elements().filter(|w| rig.state.display_of(w).as_ref() == Some(&rig.panels[n])).cloned().collect::<Vec<_>>();
        let [left] = on(&rig, 0).try_into().unwrap();
        let [kept, moved]: [_; 2] = on(&rig, 1).try_into().unwrap();
        for w in [&left, &kept, &moved] {
            w.meta().placed.set(true);
        }
        rig.state.settings.workspace_count = 2;
        rig.state.move_to_workspace(&kept, 1);
        rig.state.settings.display.main = Some(display_key(&rig.panels[1]));
        let monitor = rig.attach("DP-1");
        let layout = |rig: &Rig| rig.state.space.outputs().map(|o| (o.name(), rig.state.space.output_geometry(o).unwrap().loc)).collect::<std::collections::BTreeMap<_, _>>();
        let before = layout(&rig);
        let places = |rig: &Rig| [&left, &kept].map(|w| (rig.state.display_of(w), rig.state.space.element_location(w), rig.state.workspace_of(w)));
        let was = places(&rig);

        set_off(&mut rig, "DSI-2", true).unwrap();
        set_off(&mut rig, "DSI-1", true).unwrap();
        assert!(rig.state.display_of(&kept).is_some_and(|o| o == monitor));
        // Moved by hand while its display was off: it stays.
        rig.request_ok(Request::MoveToWorkspace { id: moved.id(), index: 1, output: None });
        let moved_to = rig.state.display_of(&moved);

        set_off(&mut rig, "DSI-1", false).unwrap();
        set_off(&mut rig, "DSI-2", false).unwrap();
        assert_eq!(layout(&rig), before);
        assert_eq!(rig.state.main_output().as_ref(), Some(&rig.panels[1]));
        assert_eq!(places(&rig), was);
        assert_eq!(rig.state.display_of(&moved), moved_to);
    });
}

/// Three screens of unequal sizes with no position saved for any: each
/// switched off alone (left, middle, right), then two at once returned in
/// both orders, gives back the layout, the main display and every
/// window's display, place and workspace.
#[test]
fn unequal_screens_switched_off_and_back_in_any_order() {
    isolated("input_handler::touch_input_tests::lid_tests::unequal_screens_switched_off_and_back_in_any_order", || {
        let mut rig = Rig::start();
        rig.state.settings.display.scale = 1.0;
        rig.state.displays_changed();
        rig.attach_sized("DP-1", 1024, 768);
        let _clients = [Window::framed(&mut rig, 0), Window::framed(&mut rig, 1), Window::framed(&mut rig, 1)];
        let windows: Vec<_> = rig.state.space.elements().cloned().collect();
        for w in &windows {
            w.meta().placed.set(true);
        }
        // One window to the monitor, one to a second workspace.
        rig.state.settings.workspace_count = 2;
        rig.state.run_shortcut(olo_protocol::Shortcut::NextDisplay, Some(windows[2].clone()));
        rig.state.move_to_workspace(&windows[1], 1);
        assert!(rig.state.display_of(&windows[2]).is_some_and(|o| o.name() == "DP-1"));
        assert!(rig.state.settings.display.outputs.values().all(|c| c.position.is_none()), "no place saved yet");

        let layout = |rig: &Rig| rig.state.space.outputs().map(|o| (o.name(), rig.state.space.output_geometry(o).unwrap())).collect::<std::collections::BTreeMap<_, _>>();
        let places = |rig: &Rig| windows.iter().map(|w| (rig.state.display_of(w).map(|o| o.name()), rig.state.space.element_location(w), rig.state.workspace_of(w))).collect::<Vec<_>>();
        let main = |rig: &Rig| rig.state.main_output().map(|o| o.name());
        let (layout0, places0, main0) = (layout(&rig), places(&rig), main(&rig));
        let cases: [(&[&str], &[&str]); 5] = [
            (&["DSI-1"], &["DSI-1"]),
            (&["DSI-2"], &["DSI-2"]),
            (&["DP-1"], &["DP-1"]),
            (&["DSI-1", "DP-1"], &["DSI-1", "DP-1"]),
            (&["DSI-1", "DP-1"], &["DP-1", "DSI-1"]),
        ];
        for (off, back) in cases {
            for name in off {
                set_off(&mut rig, name, true).unwrap();
            }
            for name in back {
                set_off(&mut rig, name, false).unwrap();
            }
            assert_eq!(layout(&rig), layout0, "layout after {off:?} back as {back:?}");
            assert_eq!(main(&rig), main0, "main after {off:?} back as {back:?}");
            assert_eq!(places(&rig), places0, "windows after {off:?} back as {back:?}");
        }
    });
}

/// app_server started again (a reload) with a display set to Off: it
/// stays off, the others keep their places, and switched back on it
/// returns to where it was.
#[test]
fn a_reload_with_a_display_off_keeps_it_off_and_its_place() {
    isolated("input_handler::touch_input_tests::lid_tests::a_reload_with_a_display_off_keeps_it_off_and_its_place", || {
        let layout = |rig: &Rig| rig.state.space.outputs().map(|o| (o.name(), rig.state.space.output_geometry(o).unwrap())).collect::<std::collections::BTreeMap<_, _>>();
        let before = {
            let mut rig = Rig::start();
            rig.state.settings.display.scale = 1.0;
            rig.state.displays_changed();
            rig.attach_sized("DP-1", 1024, 768);
            let before = layout(&rig);
            set_off(&mut rig, "DSI-2", true).unwrap();
            before
        };
        // The same displays, read from what the first saved.
        let mut rig = Rig::start();
        rig.state.displays_changed();
        rig.attach_sized("DP-1", 1024, 768);
        assert_eq!(lit(&rig), ["DP-1", "DSI-1"], "still off after the reload");
        set_off(&mut rig, "DSI-2", false).unwrap();
        assert_eq!(layout(&rig), before);
    });
}

/// The main display switched off with a window on its second workspace,
/// and back on: the window returns to it, on that workspace.
#[test]
fn the_main_display_off_and_on_takes_back_its_second_workspace() {
    isolated("input_handler::touch_input_tests::lid_tests::the_main_display_off_and_on_takes_back_its_second_workspace", || {
        let mut rig = Rig::start();
        rig.state.settings.display.scale = 1.0;
        rig.state.displays_changed();
        let _client = Window::framed(&mut rig, 0);
        let w = rig.state.space.elements().next().unwrap().clone();
        w.meta().placed.set(true);
        rig.state.settings.workspace_count = 2;
        rig.state.move_to_workspace(&w, 1);
        rig.state.settings.display.main = Some(display_key(&rig.panels[0]));
        rig.attach_sized("DP-1", 1024, 768);
        // Showing that workspace as it goes off.
        let panel = rig.panels[0].clone();
        rig.state.switch_workspace_on(&panel, 1);
        let was = (rig.state.display_of(&w), rig.state.space.element_location(&w), rig.state.workspace_of(&w));
        // Twice: the second time as the first.
        for round in 0..2 {
            set_off(&mut rig, "DSI-1", true).unwrap();
            set_off(&mut rig, "DSI-1", false).unwrap();
            assert_eq!((rig.state.display_of(&w), rig.state.space.element_location(&w), rig.state.workspace_of(&w)), was, "round {round}");
        }
    });
}

/// Three windows on the second workspace of a large display, which is
/// switched off and on twice, then off again (a review of #69). One is
/// cut down to fit a smaller screen, one is moved by hand, one is zoomed
/// to fill the display, and Olo is reloaded. When the large display
/// returns, the first gets back its size, place and workspace there, the
/// zoomed one fills it again and Restore gives it back its own frame, and
/// the one moved stays where it was put.
#[test]
fn a_reload_while_off_gives_back_a_cut_down_window_its_size() {
    isolated("input_handler::touch_input_tests::lid_tests::a_reload_while_off_gives_back_a_cut_down_window_its_size", || {
        let mut rig = Rig::start();
        rig.state.settings.display.scale = 1.0;
        rig.state.displays_changed();
        rig.state.settings.workspace_count = 2;
        let big = rig.attach_sized("DP-1", 1600, 1000);
        let mut clients = [Window::framed(&mut rig, 0), Window::framed(&mut rig, 1), Window::framed(&mut rig, 2)];
        for c in &mut clients {
            c.follow_sizes(&mut rig);
        }
        let windows: Vec<_> = ["olo.test.touch-0", "olo.test.touch-1", "olo.test.touch-2"].map(|id| rig.state.space.elements().find(|w| w.app_id() == id).unwrap().clone()).into();
        let area = rig.state.space.output_geometry(&big).unwrap();
        // Every display showing its second workspace, where the windows go.
        for o in rig.state.space.outputs().cloned().collect::<Vec<_>>() {
            rig.state.switch_workspace_on(&o, 1);
        }
        for (i, w) in windows.iter().enumerate() {
            w.meta().placed.set(true);
            rig.request_ok(Request::MoveToWorkspace { id: w.id(), index: 1, output: Some("DP-1".into()) });
            let frame = olo_protocol::Frame { x: area.loc.x + 100 + 300 * i as i32, y: area.loc.y + 100, width: 1000, height: 700 };
            rig.request_ok(Request::Place { id: w.id(), frame });
        }
        // The third zoomed to fill the large display.
        let own = rig.state.space.element_geometry(&windows[2]).unwrap();
        rig.state.zoom_window(&windows[2]);
        for c in &mut clients {
            c.follow_sizes(&mut rig);
        }
        let place = |rig: &Rig, w: &crate::shell::WindowElement| (rig.state.display_of(w).map(|o| o.name()), rig.state.space.element_geometry(w), rig.state.workspace_of(w));
        let was: Vec<_> = windows.iter().map(|w| place(&rig, w)).collect();
        assert!(was.iter().all(|(_, g, _)| g.unwrap().size.w > 640), "bigger than the stand-in panels: {was:?}");

        for round in 0..2 {
            set_off(&mut rig, "DP-1", true).unwrap();
            for c in &mut clients {
                c.follow_sizes(&mut rig);
            }
            assert!(windows.iter().all(|w| rig.state.space.element_geometry(w).unwrap().size.w <= 640), "cut down to fit, round {round}");
            assert!(rig.state.is_zoomed(&windows[2]), "still zoomed, on the panel, round {round}");
            set_off(&mut rig, "DP-1", false).unwrap();
            for c in &mut clients {
                c.follow_sizes(&mut rig);
            }
            assert_eq!(windows.iter().map(|w| place(&rig, w)).collect::<Vec<_>>(), was, "round {round}");
        }

        set_off(&mut rig, "DP-1", true).unwrap();
        let panel = rig.state.display_of(&windows[1]).unwrap();
        let spot = rig.state.space.output_geometry(&panel).unwrap().loc;
        rig.request_ok(Request::Place { id: windows[1].id(), frame: olo_protocol::Frame { x: spot.x + 20, y: spot.y + 40, width: 300, height: 200 } });
        // What a reload keeps of them, as the old app_server wrote it.
        let saved: Vec<_> = windows.iter().map(|w| rig.state.placement_of(w, None).unwrap()).collect();
        let restore = saved[2].pre_zoom.map(|(x, y, w, h)| smithay::utils::Rectangle::new((x, y).into(), (w, h).into()));
        assert!(saved[2].zoomed && restore.is_some());
        drop(clients);
        drop(rig);

        // The new app_server, the same displays (DP-1 still off), and the
        // two apps back.
        let mut rig = Rig::start();
        rig.state.displays_changed();
        rig.state.settings.workspace_count = 2;
        let big = rig.attach_sized("DP-1", 1600, 1000);
        assert_eq!(lit(&rig), ["DSI-1", "DSI-2"]);
        rig.state.showing.insert(display_key(&big), 1);
        // (Showing the workspaces they showed, as a reload puts back.)
        for o in rig.state.space.outputs().cloned().collect::<Vec<_>>() {
            rig.state.switch_workspace_on(&o, 1);
        }
        rig.state.layout = saved.into_iter().map(|p| crate::layout::Placement { client: None, ..p }).collect();
        let mut clients = [Window::framed(&mut rig, 0), Window::framed(&mut rig, 1), Window::framed(&mut rig, 2)];
        for c in &mut clients {
            c.follow_sizes(&mut rig);
        }
        let windows: Vec<_> = ["olo.test.touch-0", "olo.test.touch-1", "olo.test.touch-2"].map(|id| rig.state.space.elements().find(|w| w.app_id() == id).unwrap().clone()).into();
        // Restore on the panel, before its display returns: the frame
        // saved for Restore, not the zoom's own. Then zoomed again. (As a
        // person does, by the zoom box's command.)
        rig.request_ok(Request::ToggleZoom { id: windows[2].id() });
        rig.state.glide_finish(&windows[2]);
        for c in &mut clients {
            c.follow_sizes(&mut rig);
        }
        assert_eq!(rig.state.space.element_geometry(&windows[2]), restore, "Restore after a reload");
        rig.request_ok(Request::ToggleZoom { id: windows[2].id() });
        rig.state.glide_finish(&windows[2]);
        for c in &mut clients {
            c.follow_sizes(&mut rig);
        }
        let spot = |rig: &Rig, w: &crate::shell::WindowElement| (rig.state.display_of(w).map(|o| o.name()), rig.state.space.element_location(w), rig.state.workspace_of(w));
        let moved = spot(&rig, &windows[1]);

        set_off(&mut rig, "DP-1", false).unwrap();
        for c in &mut clients {
            c.follow_sizes(&mut rig);
        }
        assert_eq!(place(&rig, &windows[0]), was[0], "back at its own size, place and workspace");
        assert_eq!(place(&rig, &windows[2]), was[2], "zoomed: zoomed again on its display");
        assert!(rig.state.is_zoomed(&windows[2]));
        // Restore: its own frame there, not a smaller screen's.
        rig.request_ok(Request::ToggleZoom { id: windows[2].id() });
        rig.state.glide_finish(&windows[2]);
        for c in &mut clients {
            c.follow_sizes(&mut rig);
        }
        assert_eq!(rig.state.space.element_geometry(&windows[2]), Some(own), "Restore gives back its own frame");
        // Zoomed as a reload does while its workspace isn't showing: it
        // fills the display once the workspace shows.
        let big = rig.state.display_of(&windows[2]).unwrap();
        rig.state.switch_workspace_on(&big, 0);
        rig.state.zoom_restored(&windows[2], Some(own));
        rig.state.switch_workspace_on(&big, 1);
        for c in &mut clients {
            c.follow_sizes(&mut rig);
        }
        assert_eq!(place(&rig, &windows[2]), was[2], "zoomed where it shows again");
        assert_eq!(spot(&rig, &windows[1]), moved, "moved by hand: left where it was put");
    });
}

/// A laptop with two panels, the second and every monitor set to Off:
/// the lid closed and opened again, the second panel is still listed in
/// Display, and switches back on (a review of #69).
#[test]
fn a_second_panel_set_to_off_comes_back_after_the_lid() {
    isolated("input_handler::touch_input_tests::lid_tests::a_second_panel_set_to_off_comes_back_after_the_lid", || {
        let mut rig = Rig::start();
        rig.state.settings.display.scale = 1.0;
        rig.state.displays_changed();
        rig.attach("DP-1");
        set_off(&mut rig, "DSI-2", true).unwrap();
        set_off(&mut rig, "DP-1", true).unwrap();
        assert_eq!(lit(&rig), ["DSI-1"]);
        rig.state.lid_changed(true);
        rig.state.lid_changed(false);
        let listed: Vec<String> = rig.state.output_infos().into_iter().map(|o| o.name).collect();
        assert!(listed.contains(&"DSI-2".to_owned()), "listed in Display: {listed:?}");
        set_off(&mut rig, "DSI-2", false).unwrap();
        assert_eq!(lit(&rig), ["DSI-1", "DSI-2"]);
    });
}

/// A display switched off and back on somewhere else in the arrangement
/// (its room another than when its windows left: Deskbar not back on it
/// yet does the same on a person's screens): a window cut down to fit
/// the display it went to gets back its own size there, in the same
/// place on it.
#[test]
fn a_display_back_in_another_place_gives_back_a_cut_down_window_its_size() {
    isolated("input_handler::touch_input_tests::lid_tests::a_display_back_in_another_place_gives_back_a_cut_down_window_its_size", || {
        let mut rig = Rig::start();
        rig.state.settings.display.scale = 1.0;
        rig.state.displays_changed();
        let big = rig.attach_sized("DP-1", 1600, 1000);
        let mut client = Window::framed(&mut rig, 0);
        client.follow_sizes(&mut rig);
        let w = rig.state.space.elements().next().unwrap().clone();
        w.meta().placed.set(true);
        let area = rig.state.space.output_geometry(&big).unwrap();
        rig.request_ok(Request::Place { id: w.id(), frame: olo_protocol::Frame { x: area.loc.x + 100, y: area.loc.y + 100, width: 1000, height: 700 } });
        client.follow_sizes(&mut rig);
        let was = rig.state.space.element_geometry(&w).unwrap();
        assert!(was.size.w > 640, "bigger than the stand-in panels: {was:?}");

        set_off(&mut rig, "DP-1", true).unwrap();
        client.follow_sizes(&mut rig);
        assert!(rig.state.space.element_geometry(&w).unwrap().size.w <= 640, "cut down to fit");
        // Put back on the other side of the panels.
        rig.state.settings.display.config_mut(&display_key(&big), "DP-1").position = Some((-1600, 0));
        set_off(&mut rig, "DP-1", false).unwrap();
        client.follow_sizes(&mut rig);
        let moved = rig.state.space.output_geometry(&big).unwrap();
        assert_ne!(moved.loc, area.loc, "the display came back somewhere else");
        let now = rig.state.space.element_geometry(&w).unwrap();
        assert_eq!(rig.state.display_of(&w).map(|o| o.name()).as_deref(), Some("DP-1"));
        assert_eq!(now.size, was.size, "its own size back");
        assert_eq!(now.loc - moved.loc, was.loc - area.loc, "the same place on the display");
    });
}

/// The built-in panel turned down to dark with a monitor lit: programs
/// are told it is dark (the lock screen puts its password box on a
/// display that can be seen), and told again when it brightens.
#[test]
fn programs_are_told_when_the_panel_goes_dark() {
    isolated("input_handler::touch_input_tests::lid_tests::programs_are_told_when_the_panel_goes_dark", || {
        let mut rig = Rig::start();
        rig.state.displays_changed();
        rig.attach("DP-1");
        let mut watcher = rig.request_ok(Request::SubscribeTo { events: vec![olo_protocol::EventKind::Outputs] });
        // The latest of what it was told, once the change has come.
        let mut dark_now = |rig: &mut Rig, want: bool| {
            for _ in 0..8 {
                let olo_protocol::Reply::Event { event: olo_protocol::Event::OutputsChanged { outputs } } = rig.read_reply(&mut watcher) else { continue };
                let dark: Vec<(String, bool)> = outputs.iter().filter(|o| o.in_desktop()).map(|o| (o.name.clone(), o.dark)).collect();
                if dark.iter().any(|(n, d)| n == "DSI-1" && *d == want) {
                    return dark;
                }
            }
            panic!("never told DSI-1 is {}", if want { "dark" } else { "lit" });
        };
        rig.state.set_brightness(0.0);
        let told = dark_now(&mut rig, true);
        assert!(told.iter().any(|(n, d)| n == "DP-1" && !d), "the monitor is lit: {told:?}");
        rig.state.set_brightness(0.6);
        dark_now(&mut rig, false);
    });
}

/// Both panels set to Off and the lid open, the two monitors on one
/// dock taken away together, as a whole display adapter is: a panel
/// lights (keeping its saved Off), and goes dark again when a monitor
/// comes back (a review of #69: that path skipped the mirroring step,
/// and the panels stayed dark with no monitor left).
#[test]
fn a_whole_adapter_gone_lights_a_panel_set_to_off() {
    isolated("input_handler::touch_input_tests::lid_tests::a_whole_adapter_gone_lights_a_panel_set_to_off", || {
        let mut rig = Rig::start();
        rig.state.displays_changed();
        let (a, b) = (rig.attach("DP-1"), rig.attach("DP-2"));
        set_off(&mut rig, "DSI-1", true).unwrap();
        set_off(&mut rig, "DSI-2", true).unwrap();
        assert_eq!(lit(&rig), ["DP-1", "DP-2"]);
        // The dock gone: both its monitors at once, then the rest settled
        // once, as `device_removed` does.
        rig.state.test_display_gone(&a);
        rig.state.test_display_gone(&b);
        rig.state.displays_settled();
        let shown = lit(&rig);
        assert!(shown.iter().any(|n| n.starts_with("DSI")), "a panel lit: {shown:?}");
        let off = |rig: &Rig, n: &str| rig.state.settings.display.config(&display_key(rig.panels.iter().find(|p| p.name() == n).unwrap()), n).and_then(|c| c.enabled);
        assert_eq!((off(&rig, "DSI-1"), off(&rig, "DSI-2")), (Some(false), Some(false)), "both still set to Off");
        rig.state.plug_display("DP-1", true).unwrap();
        assert_eq!(lit(&rig), ["DP-1"], "the panels dark again with a monitor back");
    });
}

/// The lid shut with one monitor lit and another set to Off: the lit one
/// unplugged, the one set to Off stays off and out of the desktop (listed
/// once), and the windows go to the panels, not onto the dark monitor (a
/// review of #69).
#[test]
fn the_lit_monitor_gone_under_a_shut_lid_leaves_one_set_to_off_dark() {
    isolated("input_handler::touch_input_tests::lid_tests::the_lit_monitor_gone_under_a_shut_lid_leaves_one_set_to_off_dark", || {
        let mut rig = Rig::start();
        rig.state.settings.display.scale = 1.0;
        rig.state.displays_changed();
        rig.attach("DP-1");
        rig.attach("DP-2");
        set_off(&mut rig, "DP-2", true).unwrap();
        let _client = Window::framed(&mut rig, 0);
        let w = rig.state.space.elements().next().unwrap().clone();
        w.meta().placed.set(true);
        rig.state.lid_changed(true);
        assert_eq!(rig.state.display_of(&w).map(|o| o.name()).as_deref(), Some("DP-1"));
        rig.state.plug_display("DP-1", false).unwrap();
        assert!(!rig.state.space.outputs().any(|o| o.name() == "DP-2"), "the monitor set to Off isn't in the desktop");
        let listed: Vec<String> = rig.state.output_infos().into_iter().map(|o| o.name).collect();
        assert_eq!(listed.iter().filter(|n| *n == "DP-2").count(), 1, "listed once: {listed:?}");
        assert!(rig.state.output_infos().iter().any(|o| o.name == "DP-2" && o.off));
        assert!(rig.state.display_of(&w).is_some_and(|o| o.name().starts_with("DSI")), "the window went to a panel");
    });
}

#[test]
fn unsupported_refresh_is_refused_before_switching_off() {
    isolated("input_handler::touch_input_tests::lid_tests::unsupported_refresh_is_refused_before_switching_off", || {
        let mut rig = Rig::start();
        rig.state.displays_changed();
        // Reaching the power switch would give a different error.
        rig.state.backend_data.cant_switch_off.insert("DSI-1".into());
        for vrr in [false, true] {
            let off = olo_protocol::OutputConfig { enabled: Some(false), vrr: Some(vrr), ..Default::default() };
            let refused = rig.state.configure_output("DSI-1", off).unwrap_err();
            assert!(refused.contains("refresh"), "{refused}");
        }
    });
}

#[test]
fn a_request_that_fails_partway_is_taken_back() {
    isolated("input_handler::touch_input_tests::lid_tests::a_request_that_fails_partway_is_taken_back", || {
        let mut rig = Rig::start();
        rig.state.settings.display.scale = 1.0;
        rig.state.displays_changed();
        let dp = rig.attach("DP-1");
        let _clients = [Window::framed(&mut rig, 0), Window::framed(&mut rig, 1)];
        let windows: Vec<_> = rig.state.space.elements().cloned().collect();
        for w in &windows {
            w.meta().placed.set(true);
        }
        let layout = |rig: &Rig| rig.state.space.outputs().map(|o| (o.name(), rig.state.space.output_geometry(o).unwrap())).collect::<Vec<_>>();
        let places = |rig: &Rig| windows.iter().map(|w| (rig.state.display_of(w), rig.state.space.element_location(w), rig.state.workspace_of(w))).collect::<Vec<_>>();
        let (layout0, places0) = (layout(&rig), places(&rig));
        assert!(rig.state.settings.display.outputs.values().all(|c| c.position.is_none()));
        for main in [None, Some(display_key(&dp))] {
            rig.state.settings.display.main = main;
            let main0 = rig.state.main_output();
            let saved = rig.state.settings.display.clone();
            crate::desktop::save_settings(&rig.state.settings);
            let path = crate::desktop::config_path();
            let file = std::fs::read(&path).unwrap();
            // The driver advertises another resolution but refuses to set it.
            for output in [&rig.panels[0], &rig.panels[1], &dp] {
                output.add_mode(smithay::output::Mode { size: (800, 600).into(), refresh: 60_000 });
                let mode = olo_protocol::Mode { width: 800, height: 600, refresh: 60_000 };
                let off = olo_protocol::OutputConfig { enabled: Some(false), mode: Some(mode), mirror: Some(String::new()), ..Default::default() };
                assert!(rig.state.configure_output(&output.name(), off).is_err());
                assert_eq!(lit(&rig), ["DP-1", "DSI-1", "DSI-2"]);
                assert_eq!(layout(&rig), layout0, "layout after refusing {}", output.name());
                assert_eq!(rig.state.main_output(), main0);
                assert_eq!(places(&rig), places0);
                assert_eq!(rig.state.settings.display, saved);
                assert_eq!(std::fs::read(&path).unwrap(), file);
            }
        }
    });
}

#[test]
fn saver_restores_the_refresh_rate_after_a_refused_change() {
    use olo_protocol::power_mode::{Mode, Modes, State};
    isolated("input_handler::touch_input_tests::lid_tests::saver_restores_the_refresh_rate_after_a_refused_change", || {
        let mut rig = Rig::start();
        let panel = &rig.panels[0];
        let slow = panel.current_mode().unwrap();
        let fast = smithay::output::Mode { refresh: 120_000, ..slow };
        panel.change_current_state(Some(fast), None, None, None);
        rig.state.backend_data.refuses_vrr = true;
        let modes = Modes { active: Mode::PowerSaver, available: Mode::ALL.to_vec(), degraded: None, drivers: vec![] };
        rig.state.apply_power_policy(State { modes: Some(modes), ..Default::default() });
        assert_eq!(panel.current_mode(), Some(slow));
        let mode = olo_protocol::Mode { width: slow.size.w, height: slow.size.h, refresh: slow.refresh };
        let change = olo_protocol::OutputConfig { mode: Some(mode), vrr: Some(true), ..Default::default() };
        assert!(rig.state.configure_output(&panel.name(), change).is_err());
        rig.state.apply_power_policy(State::default());
        assert_eq!(panel.current_mode(), Some(fast), "a refused choice replaced the pre-Saver rate");
    });
}

#[test]
fn a_failed_restore_reaches_the_caller() {
    isolated("input_handler::touch_input_tests::lid_tests::a_failed_restore_reaches_the_caller", || {
        let mut rig = Rig::start();
        let panel = &rig.panels[0];
        let slow = panel.current_mode().unwrap();
        let fast = smithay::output::Mode { refresh: 120_000, ..slow };
        panel.add_mode(fast);
        rig.state.backend_data.refuses_vrr = true;
        let mode = olo_protocol::Mode { width: fast.size.w, height: fast.size.h, refresh: fast.refresh };
        let change = olo_protocol::OutputConfig { mode: Some(mode), vrr: Some(true), ..Default::default() };
        for refused in [None, Some(slow.refresh)] {
            rig.state.backend_data.refused_refresh = refused;
            let error = rig.state.configure_output(&panel.name(), change.clone()).unwrap_err();
            assert_eq!(panel.current_mode(), Some(if refused.is_some() { fast } else { slow }));
            assert_eq!(error.contains("restore"), refused.is_some(), "{error}");
        }
    });
}
