//! What a person had in front of them as they sent a message: where, and what was
//! selected there, by ids (ARMADA-HOST-3 B2; Ben, 2026-12-08: "if i select an item in a
//! column/table and then type something in the bottom message bar it should provide the
//! context of what i had selected to the agent"). The app sends a place and ids, never
//! words: the daemon says the place and each item from its own records, in its own line
//! under who sent it, and uses nothing of the app's `place` words then. Only a person's
//! message carries it: an agent's is ignored. (An older daemon ignores the field, and the
//! app's `place` words stand; a daemon that reads it says so, `DaemonStatus::sent_about`.)

use serde::{Deserialize, Serialize};

/// The longest id a daemon looks up: a longer one is said as no item there. (Only the
/// first five of a message's are looked up; the rest are counted.)
pub const ABOUT_ID_MAX: usize = 200;

/// The most past messages kept for one message bar.
pub const MESSAGE_HISTORY_MAX: usize = 100;

/// Place wording for the Agent tab's message bar (`Request::Send::place`).
pub const PLACE_AGENT_TAB: &str = "Olo Agent Armada's Agent tab";

/// Place wording for the Status tab's message bar (`Request::Send::place`).
pub const PLACE_STATUS_TAB: &str = "Olo Agent Armada's Status tab";

/// Prefix for view-qualified Status tab place strings (e.g. `"Olo Agent Armada's Status tab (its List)"`).
pub const PLACE_STATUS_TAB_PREFIX: &str = "Olo Agent Armada's Status tab (";

/// Place wording for the Agent Pins tab's message bar (`Request::Send::place`).
pub const PLACE_PINS_TAB: &str = "Olo Agent Armada's Agent Pins tab";

/// Which of Olo Agent Armada's message bars a history query is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageBarPlace {
    /// The Agent tab's bar, to one agent of the project.
    Agent,
    /// The Status tab's bar, across the project.
    Status,
    /// The Agent Pins tab's bar, across the project.
    Pins,
}

impl MessageBarPlace {
    /// Stored tag in `inbox.from_bar`.
    pub fn as_str(self) -> &'static str {
        match self {
            MessageBarPlace::Agent => "agent",
            MessageBarPlace::Status => "status",
            MessageBarPlace::Pins => "pins",
        }
    }

    /// Place wording sent with `Request::Send::place` from this bar.
    pub fn place(self) -> &'static str {
        match self {
            MessageBarPlace::Agent => PLACE_AGENT_TAB,
            MessageBarPlace::Status => PLACE_STATUS_TAB,
            MessageBarPlace::Pins => PLACE_PINS_TAB,
        }
    }

    /// Map a `Request::Send::place` string back to its message bar, if it came from one.
    pub fn from_place(place: &str) -> Option<Self> {
        match place {
            PLACE_AGENT_TAB => Some(MessageBarPlace::Agent),
            PLACE_STATUS_TAB => Some(MessageBarPlace::Status),
            p if p.starts_with(PLACE_STATUS_TAB_PREFIX) => Some(MessageBarPlace::Status),
            PLACE_PINS_TAB => Some(MessageBarPlace::Pins),
            _ => None,
        }
    }
}

/// One past message sent by the calling person from a message bar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentMessage {
    pub text: String,
    /// How many files were attached when this message was sent (0 if none).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub files: u32,
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// Where a person sent a message from, and what was selected there ([`crate::Request::Send`]'s
/// `about`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum SentAbout {
    /// The Agent Pins tab: the daemon names the pins it shows (the project's).
    Pins,
    /// The Status tab, in `view`, with what was selected there.
    Board {
        #[serde(default)]
        view: BoardViewShown,
        /// Its entries, by id.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        entries: Vec<String>,
        /// Jobs, by id.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        jobs: Vec<String>,
        /// Slots, by name.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        slots: Vec<String>,
    },
    /// A place a newer app names that this daemon doesn't know: said as the Status tab,
    /// never refused.
    #[serde(other)]
    Unknown,
}

/// Which of the Status tab's views showed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardViewShown {
    List,
    Board,
    Fleet,
    Jobs,
    Ports,
    /// One this daemon doesn't know (a newer app's), or none said: the Status tab alone.
    #[default]
    #[serde(other)]
    Unknown,
}

impl SentAbout {
    /// The place in words, as the line before a person's message says where they sent it
    /// from.
    pub fn place(&self) -> &'static str {
        match self {
            SentAbout::Pins => PLACE_PINS_TAB,
            SentAbout::Board { view: BoardViewShown::List, .. } => "Olo Agent Armada's Status tab (its List)",
            SentAbout::Board { view: BoardViewShown::Board, .. } => "Olo Agent Armada's Status tab (its Board)",
            SentAbout::Board { view: BoardViewShown::Fleet, .. } => "Olo Agent Armada's Status tab (its Fleet)",
            SentAbout::Board { view: BoardViewShown::Ports, .. } => "Olo Agent Armada's Status tab (its Ports)",
            SentAbout::Board { view: BoardViewShown::Jobs, .. } => "Olo Agent Armada's Status tab (its Jobs)",
            SentAbout::Board { view: BoardViewShown::Unknown, .. } | SentAbout::Unknown => PLACE_STATUS_TAB,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A newer app's place, or view, is the Status tab, never a message refused; and the
    /// ids of a kind this daemon doesn't know are passed over.
    #[test]
    fn a_newer_apps_place_is_the_status_tab() {
        let newer: SentAbout = serde_json::from_str(r#"{"from":"timeline","at":3}"#).unwrap();
        assert_eq!(newer.place(), "Olo Agent Armada's Status tab");
        let view: SentAbout = serde_json::from_str(r#"{"from":"board","view":"gantt","entries":["e1"],"locks":["l"]}"#).unwrap();
        assert_eq!(view, SentAbout::Board { view: BoardViewShown::Unknown, entries: vec!["e1".into()], jobs: Vec::new(), slots: Vec::new() });
        assert_eq!(view.place(), PLACE_STATUS_TAB);
        for view in [BoardViewShown::List, BoardViewShown::Board, BoardViewShown::Fleet, BoardViewShown::Jobs, BoardViewShown::Ports] {
            let p = SentAbout::Board { view, entries: Vec::new(), jobs: Vec::new(), slots: Vec::new() }.place();
            assert!(p.starts_with(PLACE_STATUS_TAB_PREFIX), "{p}");
            assert_eq!(MessageBarPlace::from_place(p), Some(MessageBarPlace::Status));
        }
        assert_eq!(MessageBarPlace::from_place(SentAbout::Pins.place()), Some(MessageBarPlace::Pins));
        assert_eq!(MessageBarPlace::from_place(PLACE_AGENT_TAB), Some(MessageBarPlace::Agent));
    }
}
