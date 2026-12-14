use rustc_hash::FxHashMap;
use wayland_client::protocol::{wl_keyboard::KeyState, wl_pointer::ButtonState};

#[derive(Debug, Hash, PartialEq, Eq)]
pub(crate) enum SerialKind {
    DataDevice,
    InputMethod,
    MouseEnter,
    MousePress,
    KeyPress,
}

#[derive(Debug)]
struct SerialData {
    serial: u32,
}

impl SerialData {
    fn new(value: u32) -> Self {
        Self { serial: value }
    }
}

#[derive(Debug)]
/// Helper for tracking of different serial kinds.
pub(crate) struct SerialTracker {
    serials: FxHashMap<SerialKind, SerialData>,
    /// Olo: the most recent press serial across pointer and keyboard
    /// (`ButtonState::Pressed` or `KeyState::Pressed`), used for
    /// `xdg_popup.grab` so both mouse-click and keyboard-opened menus pass
    /// a compositor's implicit-grab serial check (Mutter rejects release serials).
    latest_press: u32,
}

impl SerialTracker {
    pub fn new() -> Self {
        Self { serials: FxHashMap::default(), latest_press: 0 }
    }

    pub fn key(&mut self, state: KeyState, serial: u32) {
        if state == KeyState::Pressed {
            self.update(SerialKind::KeyPress, serial);
        }
    }

    // The kit receives a touch tap as a pointer press and release too.
    pub fn button(&mut self, state: ButtonState, serial: u32) {
        if state == ButtonState::Pressed {
            self.update(SerialKind::MousePress, serial);
        }
    }

    pub fn update(&mut self, kind: SerialKind, value: u32) {
        if matches!(kind, SerialKind::MousePress | SerialKind::KeyPress) {
            self.latest_press = value;
        }
        self.serials.insert(kind, SerialData::new(value));
    }

    /// Returns the latest tracked serial of the provided [`SerialKind`]
    ///
    /// Will return 0 if not tracked.
    pub fn get(&self, kind: SerialKind) -> u32 {
        self.serials.get(&kind).map(|serial_data| serial_data.serial).unwrap_or(0)
    }

    /// Returns the most recent pointer or keyboard press serial (0 if none).
    pub fn latest_press(&self) -> u32 {
        self.latest_press
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_grabs_keep_the_press_across_releases_and_serial_wrap() {
        let mut tracker = SerialTracker::new();
        tracker.update(SerialKind::MouseEnter, 10);
        tracker.key(KeyState::Released, 11);
        assert_eq!(tracker.latest_press(), 0);

        // A menu opened by a tap can reach the display thread after
        // both pointer events. The release cannot authorize its grab.
        tracker.button(ButtonState::Pressed, u32::MAX - 1);
        tracker.button(ButtonState::Released, u32::MAX);
        assert_eq!(tracker.latest_press(), u32::MAX - 1);

        tracker.key(KeyState::Pressed, 1);
        tracker.update(SerialKind::DataDevice, 2);
        tracker.key(KeyState::Released, 3);
        tracker.button(ButtonState::Released, 4);
        assert_eq!(tracker.latest_press(), 1);
        assert_eq!(tracker.get(SerialKind::MousePress), u32::MAX - 1);
        assert_eq!(tracker.get(SerialKind::KeyPress), 1);

        tracker.button(ButtonState::Pressed, 5);
        tracker.update(SerialKind::InputMethod, 6);
        assert_eq!(tracker.latest_press(), 5);
    }
}
