//! A private terminal. Only the opening line contains JSON. No stream
//! message belongs in an RPC, push, saved state or transcript.
use crate::{CliKind, UserIdentity};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use zeroize::Zeroizing;

pub const HEADER: &str = "ACCOUNT_LOGIN";
pub const VERSION: u8 = 1;
pub const MAX_HEADER: usize = 4096;
pub const MAX_BYTES: usize = 8192;
pub const KEY_BYTES: usize = 32;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    pub version: u8,
    pub user: UserIdentity,
    pub ticket: String,
    pub program: CliKind,
}

impl Open {
    /// Both remote bridges supply the identity they authenticated.
    pub fn forwarded(line: &[u8], user: &UserIdentity) -> Option<Self> {
        if !matches!(&user.auth_level, crate::AuthLevel::VerifiedKey { fingerprint } if !fingerprint.is_empty()) { return None }
        let mut open = serde_json::from_slice::<Self>(line).ok()?;
        open.user = user.clone();
        Some(open)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Kind {
    Start = 1, Attach, Input, Size, Close, Cancel, Confirm, Decline, Retry,
    Key, Output, Exited, NoAccount, SaveFailed, Standby, AlreadyActive, InUse, Added,
}

impl Kind {
    fn accepts(self, n: usize) -> bool {
        match self {
            Self::Key | Self::Attach => n == KEY_BYTES,
            Self::Input | Self::Output => (1..=MAX_BYTES).contains(&n),
            Self::Size => n == 4,
            _ => n == 0,
        }
    }

    pub fn send(self, mut to: impl Write, bytes: &[u8]) -> io::Result<()> {
        if !self.accepts(bytes.len()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let [hi, lo] = (bytes.len() as u16).to_be_bytes();
        to.write_all(&[self as u8, hi, lo])?;
        to.write_all(bytes)
    }

    pub fn read(mut from: impl Read) -> io::Result<(Self, Zeroizing<Vec<u8>>)> {
        use Kind::*;
        let mut header = [0; 3];
        from.read_exact(&mut header)?;
        let [tag, hi, lo] = header;
        let n = u16::from_be_bytes([hi, lo]) as usize;
        let kind = [Start, Attach, Input, Size, Close, Cancel, Confirm, Decline, Retry,
            Key, Output, Exited, NoAccount, SaveFailed, Standby, AlreadyActive, InUse, Added]
            .into_iter().find(|k| *k as u8 == tag && k.accepts(n)).ok_or(io::ErrorKind::InvalidData)?;
        let mut bytes = Zeroizing::new(vec![0; n]);
        from.read_exact(&mut bytes)?;
        Ok((kind, bytes))
    }
}

#[test]
fn bridges_bind_their_user_and_a_bad_frame_cannot_become_input() {
    use crate::AuthLevel;
    let user = |name: &str| UserIdentity { handle: name.into(), email: String::new(), display_name: name.into(), auth_level: AuthLevel::VerifiedKey { fingerprint: format!("fictional {name}") } };
    let open = Open { version: VERSION, ticket: "made up".into(), user: user("sam"), program: CliKind::Claude };
    let bytes = serde_json::to_vec(&open).unwrap();
    let forwarded = Open::forwarded(&bytes, &user("ana")).unwrap();
    assert_eq!(forwarded.user, user("ana"));
    let mut claimed = user("ana");
    claimed.auth_level = AuthLevel::ClaimedHandle { handle: "ana".into(), email: String::new() };
    assert!(Open::forwarded(&bytes, &claimed).is_none());
    for header in [[Kind::Input as u8, 255, 255], [Kind::Confirm as u8, 0, 1], [0, 0, 0]] {
        assert!(matches!(Kind::read(header.as_slice()), Err(e) if e.kind() == io::ErrorKind::InvalidData));
    }
}
