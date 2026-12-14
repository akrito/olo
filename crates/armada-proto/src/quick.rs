//! An answer to one question on one person's attached terminal.
//! None of these fields goes into a public place or an agent listing.
use serde::{Deserialize, Serialize};

pub const VERSION: u8 = 1;
pub const MAX_WRITE_BYTES: usize = 4096;

/// Only an app and bridge that both understand this version can opt in.
pub fn supported(version: u8) -> u8 {
    if version == VERSION { VERSION } else { 0 }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Showing {
    pub view_seq: u64,
    pub pty_id: String,
    pub question_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Choice {
    Pick { option: [u8; 32] },
    Write { line: String },
}

/// The ticket was issued on this channel. The token names an offer
/// shown on it. Neither is a credential for a different channel.
#[derive(Clone, Serialize, Deserialize)]
pub struct Answer {
    pub version: u8,
    pub conn: u64,
    pub ticket: [u8; 32],
    pub visit: u64,
    pub view_seq: u64,
    pub token: String,
    pub number: u64,
    pub choice: Choice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Sending,
    Refused,
    Pending,
    Confirmed,
    Uncertain,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Offer {
    pub token: String,
    pub title: String,
    pub choices: Vec<([u8; 32], String)>,
    /// Space for a written answer in this editor, excluding the caret.
    /// An older host offers only the printed choices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_cells: Option<u16>,
}

/// Only the channel that asked receives these pushes. A missing offer
/// withdraws the buttons without settling a pending receipt.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Notice {
    Ready { version: u8, conn: u64, ticket: [u8; 32] },
    Current { visit: u64, showing: Showing, offer: Option<Offer> },
    Result { visit: u64, token: String, number: u64, status: Status },
}

impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Answer").field("number", &self.number).finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Ready { .. } => "Ready",
            Self::Current { .. } => "Current",
            Self::Result { .. } => "Result",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offer_from_an_older_host_keeps_the_printed_other_choice() {
        let id = [7u8; 32];
        let old = serde_json::json!({"token":"week","title":"Which day?","choices":[[id,"Other"]]});
        let offer: Offer = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(offer.choices, [(id, "Other".to_owned())]);
        assert_eq!(offer.write_cells, None);
        assert!(serde_json::to_value(offer).unwrap() == old);
    }
}
