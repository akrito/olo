//! Who is here: each of a person's apps holds one connection to the daemon while it is
//! connected (its push stream, made present: [`PRESENT_HEADER`]), and says on it what it
//! has in front of it ([`Place`]) when that changes. The daemon lists each person once,
//! with each app of theirs a place of its own ([`PresencePlace`]), and pushes the list to
//! people's apps when it changes (`ServerPush::PresenceUpdated`). A connection that closes
//! takes its place with it at once. Nothing of it is written down, and an agent reads none
//! of it.

use serde::{Deserialize, Serialize};

use crate::{AuthLevel, UserIdentity};

/// The first line of a presence channel on the daemon's own socket, then a space and a
/// [`Presenting`] as JSON. From then the daemon writes pushes (as `SUBSCRIBE_PUSH`), and
/// the app writes a [`PresenceSays`] a line when what it shows changes. Over QUIC the app
/// writes `AUTH TOKEN PRESENT`, over SSH it runs `stdio-bridge --mode present`, and the
/// bridge writes this line with its own word for who it is.
pub const PRESENT_HEADER: &str = "PRESENT";

/// The longest line an app may write on its channel: a longer one closes it.
pub const SAYS_LINE_MOST: usize = 1024;

/// The longest a tree's id or an agent's handle in a place may be, in characters: a longer
/// one is no tree or agent the daemon has, and is taken as none.
pub const PLACE_NAME_MOST: usize = 128;

/// The most of a person's handle a presence channel keeps, in characters.
pub const HANDLE_MOST: usize = 64;

/// Whether a presence channel of the person of `handle` makes them present, and so begins
/// with `ServerPush::Present`, written once the host's pushes come to it: what an app waits
/// for before it lists the host, so that nothing pushed after the listing is lost. A handle
/// that is nothing in a line presents nobody: its channel is a push stream with no first
/// word.
pub fn presents(handle: &str) -> bool {
    crate::said_in_line(handle, HANDLE_MOST).is_some()
}

/// How long after an app's last key a place still says it is typing, in milliseconds: the
/// app says "stopped" after this much quiet (not for each key).
pub const TYPING_QUIET_MS: u64 = 3000;

/// The fewest milliseconds between two pushes of who is here that only say where people
/// are (a person arriving or leaving is pushed at once): what came between, the latest.
pub const PLACES_PUSHED_EVERY_MS: u64 = 250;

/// The header's JSON: who is present, as the bridge they came through knows them (on the
/// person's own socket, as their app says, as every request there is), and which channel of
/// theirs this one takes the place of (a reconnect, whose last channel the daemon may still
/// hold till its network's timeout).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Presenting {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub quick: u8,
    #[serde(default)]
    pub ports: crate::ports::Support,
    /// The wire level this app reads, also passed through by the SSH and QUIC bridges.
    #[serde(default)]
    pub wire: u32,
    #[serde(default)]
    pub user: Option<UserIdentity>,
    /// The way in, as the bridge says (none on the person's own socket: this computer).
    #[serde(default)]
    pub via: Option<PresenceVia>,
    /// The channel of the same person's this one replaces ([`crate::ServerPush::Present`]'s
    /// `conn`, as its app was told it): let go at once.
    #[serde(default)]
    pub replaces: Option<u64>,
    /// What it draws when asked ([`DRAWS_PIN`]: a pin, for its agent:
    /// `ServerPush::PinDraw`). An older app draws nothing, and is never asked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub draws: Vec<String>,
    /// Deliver agent terminal pushes only for agents attached on this channel
    /// (`Request::PtyAttach` with `present`), and send `PtyOutput` bytes as base64
    /// instead of a JSON integer array. Older apps leave this false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scoped_pty: bool,
}

/// [`Presenting::draws`]: it draws a pin as its Pins tab would, asked.
pub const DRAWS_PIN: &str = "pin";

/// How a person's app reaches the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresenceVia {
    /// The daemon's own socket: an app on this computer.
    #[default]
    Local,
    Ssh,
    Quic,
    #[serde(other)]
    Other,
}

/// What an app shows of a tree, as a place says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceTab {
    /// An agent's terminal, and its message bar.
    Agent,
    Activity,
    Board,
    Pins,
    Vault,
    TokenPool,
    Screens,
    #[serde(other)]
    Other,
}

/// Where a person types to an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TypingInto {
    /// Its terminal, unlocked.
    Terminal,
    /// Its message bar.
    Bar,
}

/// What one app of a person's has in front of it, as it says.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// The tree shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<PlaceTab>,
    /// The agent whose terminal is shown (its handle in the tree): only on the Agent tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Typing to that agent now, and where.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typing: Option<TypingInto>,
    /// Its terminal unlocked for typing in this app.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unlocked: bool,
}

fn is_zero(version: &u8) -> bool {
    *version == 0
}

/// A line an app writes on its presence channel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "says", rename_all = "snake_case")]
pub enum PresenceSays {
    /// The private part never goes into Place or PresenceUpdated.
    Viewing { place: Place, visit: u64, showing: Option<crate::quick::Showing> },
    /// What it has in front of it now.
    Place { place: Place },
    /// A line of a newer app's: nothing.
    #[serde(other)]
    Unknown,
}

/// One app of a person's, as the daemon has it: since when, by which way in, and what it
/// has in front of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresencePlace {
    /// Its channel, the daemon's number for it.
    pub conn: u64,
    pub since_ms: i64,
    #[serde(default)]
    pub via: PresenceVia,
    #[serde(default)]
    pub place: Place,
    /// Since when it has been typing ([`Place::typing`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typing_since_ms: Option<i64>,
    /// When what it shows last changed.
    #[serde(default)]
    pub changed_ms: i64,
}

/// What one app of a person's has in front of it in a tree, as `oa who TREE` says it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Showing {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<PlaceTab>,
    /// The agent whose terminal it shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Typing to that agent now, and where.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typing: Option<TypingInto>,
}

/// A person connected now, as `oa who TREE` gives them (`Request::PeopleHere`): who, and
/// what each of their apps has in front of it in that tree (none: connected, and nothing of
/// this tree in front of them). An agent of the tree is given that and no more: how the
/// host knows them, since when and by which ways in are a person's to read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonHere {
    pub handle: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub showing: Vec<Showing>,
    /// How the host knows them, as told (no address or key). A person's to read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_by: Option<AuthLevel>,
    /// Since when the first of their apps here now has been. A person's to read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_at: Option<i64>,
    /// The ways in their apps came by. A person's to read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ways_in: Vec<PresenceVia>,
}
