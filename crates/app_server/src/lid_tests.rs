//! Drive the same display changes as a lid event, using only test outputs.
use super::{Rig, isolated};
use crate::desktop::display_key;

impl Rig {
    fn lid(&mut self, closed: bool) {
        self.state.lid_changed(closed);
    }
}

#[test]
fn the_lid_and_the_brightness_slider_keep_separate_choices() {
    isolated("input_handler::touch_input_tests::lid_tests::the_lid_and_the_brightness_slider_keep_separate_choices", || {
        let mut rig = Rig::start();
        rig.state.displays_changed();
        rig.state.set_brightness(0.0);
        assert_eq!(rig.state.backend_data.off, ["DSI-1".to_owned()].into());
        rig.lid(true);
        assert_eq!(rig.state.space.outputs().count(), 2);
        assert_eq!(rig.state.backend_data.off.len(), 2);

        let outside = rig.attach("DP-1");
        assert_eq!(rig.state.space.outputs().collect::<Vec<_>>(), [&outside]);
        rig.lid(false);
        assert_eq!(rig.state.backend_data.off, ["DSI-1".to_owned()].into());
        rig.lid(true);
        rig.state.set_brightness(0.6);
        assert_eq!(rig.state.backend_data.off.len(), 2);
        rig.lid(false);
        assert!(rig.state.backend_data.off.is_empty());
        let panel = &rig.panels[0];
        assert_eq!(rig.state.settings.display.brightness_for(&display_key(panel), &panel.name()), 0.6);
    });
}
