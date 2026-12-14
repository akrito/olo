use rustc_hash::FxHashMap;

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
    use super::{SerialKind, SerialTracker};

    #[test]
    fn latest_press_tracks_most_recent_mouse_or_key_press_only() {
        let mut tracker = SerialTracker::new();
        assert_eq!(tracker.latest_press(), 0);

        tracker.update(SerialKind::MouseEnter, 10);
        assert_eq!(tracker.latest_press(), 0);

        tracker.update(SerialKind::MousePress, 11);
        assert_eq!(tracker.latest_press(), 11);

        tracker.update(SerialKind::DataDevice, 12);
        assert_eq!(tracker.latest_press(), 11);

        tracker.update(SerialKind::KeyPress, 15);
        assert_eq!(tracker.latest_press(), 15);
        assert_eq!(tracker.get(SerialKind::MousePress), 11);
        assert_eq!(tracker.get(SerialKind::KeyPress), 15);
    }
}
