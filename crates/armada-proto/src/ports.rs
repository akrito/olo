//! A forward belongs to the project. Each app binds its own local address.
use serde::{Deserialize, Serialize};

pub const VERSION: u8 = 1;
pub const HEADER: &str = "PORT";
pub const READY: &[u8] = b"PORT 1\n";
pub const UPDATE: &str = "Update Armada on both computers to forward ports.";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Support {
    pub version: u8,
    pub ssh: Option<u16>,
    pub bridge: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Forward {
    pub id: String,
    pub tree_id: String,
    pub person: String,
    pub creator: String,
    pub port: u16,
    pub revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Listed {
    pub forward: Forward,
    pub local_ports: Vec<u16>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Change {
    Forward { port: u16, to: String },
    List,
    Edit { id: String, port: u16 },
    Remove { id: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum FromApp {
    Add { tree_id: String, port: u16 },
    Stop { tree_id: String, id: String },
    Bound { id: String, revision: u64, local: Option<u16> },
}

/// The bridge supplies the identity. Only the app that heard this list has its ticket.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Open {
    pub version: u8,
    pub user: crate::UserIdentity,
    pub ticket: String,
    pub id: String,
    pub revision: u64,
}
