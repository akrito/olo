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
/// Off isn't saved, so the next start doesn't try again.
#[test]
fn a_display_that_cant_be_switched_off_stays_lit_and_says_so() {
    isolated("input_handler::touch_input_tests::lid_tests::a_display_that_cant_be_switched_off_stays_lit_and_says_so", || {
        let mut rig = Rig::start();
        rig.state.displays_changed();
        rig.state.backend_data.cant_switch_off.insert("DSI-1".to_owned());
        let off = olo_protocol::OutputConfig { enabled: Some(false), mirror: Some(String::new()), ..Default::default() };
        let refused = rig.state.configure_output("DSI-1", off).unwrap_err();
        assert!(refused.contains("couldn't be switched off"), "{refused}");
        let panel = &rig.panels[0];
        assert!(rig.state.space.outputs().any(|o| o == panel), "still in the desktop");
        assert!(rig.state.backend_data.off.is_empty(), "never taken for dark");
        assert_eq!(rig.state.settings.display.config(&display_key(panel), &panel.name()).and_then(|c| c.enabled), None, "Off isn't saved");
        let info = rig.state.output_infos().into_iter().find(|o| o.name == "DSI-1").unwrap();
        assert!(info.in_desktop(), "the lock screen and Deskbar treat it as lit");

        // One that can be switched off still is.
        let off = olo_protocol::OutputConfig { enabled: Some(false), mirror: Some(String::new()), ..Default::default() };
        rig.state.configure_output("DSI-2", off).unwrap();
        assert!(rig.state.backend_data.off.contains("DSI-2"));
    });
}
