//! Each agent's SSH agent (its `k.sock`, its `SSH_AUTH_SOCK`): the keys it may sign with
//! now. A terminal a person opened offers first the keys of whoever last typed in it,
//! asked of that person's desktop over their app's keys channel (Olo Passwords, or the
//! desktop's own SSH agent, which may ask them), then the project's shared Vault keys.
//! Other agents see only the shared Vault keys. The Vault service withholds release keys
//! and checks the reservation and sharing again before signing.
//!
//! Each key listed on a connection is kept with where it came from, and a request to sign
//! goes there and nowhere else: a key the typist's desktop listed is signed by that
//! desktop, while the same person still is the typist (never by the vault, which may hold
//! the same key, and never by the next person); a key never listed is refused.

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::endpoints::Endpoint;
use crate::engine::ArmadaEngine;
use crate::keys::{LIST_WAIT, SIGN_WAIT};

pub const FAILURE: u8 = 5;
pub const REQUEST_IDENTITIES: u8 = 11;
pub const IDENTITIES_ANSWER: u8 = 12;
pub const SIGN_REQUEST: u8 = 13;
pub const SIGN_RESPONSE: u8 = 14;
/// The most an agent message may be (OpenSSH's own limit).
pub const MAX_MESSAGE: usize = 256 * 1024;

/// A string as the agent protocol writes it: its length, then it.
pub fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// The next string in `msg` from `at`.
pub fn take<'a>(msg: &'a [u8], at: &mut usize) -> Option<&'a [u8]> {
    let len = u32::from_be_bytes(msg.get(*at..*at + 4)?.try_into().ok()?) as usize;
    let s = msg.get(*at + 4..(*at + 4).checked_add(len)?)?;
    *at += 4 + len;
    Some(s)
}

/// The keys an `IDENTITIES_ANSWER` lists: (blob, comment).
pub fn listed(answer: &[u8]) -> Option<Vec<(Vec<u8>, String)>> {
    if answer.first() != Some(&IDENTITIES_ANSWER) {
        return None;
    }
    let count = u32::from_be_bytes(answer.get(1..5)?.try_into().ok()?) as usize;
    let mut at = 5;
    let mut out = Vec::new();
    for _ in 0..count.min(1024) {
        let blob = take(answer, &mut at)?.to_vec();
        let comment = String::from_utf8_lossy(take(answer, &mut at)?).into_owned();
        out.push((blob, comment));
    }
    Some(out)
}

/// Where a key listed on a connection came from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Origin {
    /// The desktop of app run `writer`, over its channel's `generation`-th opening, in the
    /// terminal's typing turn `turn` (`PtySession::typist`).
    Typist { writer: String, generation: u64, turn: u64 },
    /// The project's Vault, item `item_id`.
    Vault { item_id: String },
}

static CONNECTIONS: AtomicU64 = AtomicU64::new(1);

/// Serves one program's conversation with `ep`'s agent till it hangs up.
pub fn serve(engine: &Arc<ArmadaEngine>, mut stream: UnixStream, ep: &Endpoint) {
    let conn = CONNECTIONS.fetch_add(1, Ordering::Relaxed);
    let mut offered: HashMap<Vec<u8>, Origin> = HashMap::new();
    loop {
        let mut len = [0u8; 4];
        if stream.read_exact(&mut len).is_err() {
            return;
        }
        let len = u32::from_be_bytes(len) as usize;
        if len == 0 || len > MAX_MESSAGE {
            return;
        }
        let mut msg = vec![0u8; len];
        if stream.read_exact(&mut msg).is_err() {
            return;
        }
        let answer = if ep.is_closed() {
            None
        } else {
            match msg[0] {
                REQUEST_IDENTITIES => Some(identities(engine, ep, conn, &mut offered)),
                SIGN_REQUEST => sign(engine, ep, conn, &offered, &msg),
                // (Adding keys, removing them, locking, extensions: none here.)
                _ => None,
            }
        };
        let answer = answer.unwrap_or_else(|| vec![FAILURE]);
        let mut out = (answer.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(&answer);
        if stream.write_all(&out).is_err() {
            return;
        }
    }
}

/// The person whose desktop `ep`'s terminal asks for keys now, with their channel and the
/// turn they have typed in since: none for anything but a terminal started as a person's,
/// or where nobody (or no app run with a channel) typed last.
fn typist(engine: &ArmadaEngine, ep: &Endpoint) -> Option<(Arc<crate::keys::KeysChannel>, u64)> {
    // (The terminal of this run of sockets, not one started since or at once under its name:
    // a run put out of its place by another start asked for that one's typist. A person's
    // as it was started, not as its record says now: a terminal's record changed into a
    // harness's and started again asked its last typist's desktop for keys.)
    let pty = engine.ptys.get(&ep.tree_id, &ep.handle).filter(|pty| olo_armada_pty::pty::same_run(pty.run, ep.spawn) && pty.personal)?;
    let (writer, turn) = pty.typist()?;
    engine.keys.channel(&writer).map(|chan| (chan, turn))
}

fn identities(engine: &ArmadaEngine, ep: &Endpoint, conn: u64, offered: &mut HashMap<Vec<u8>, Origin>) -> Vec<u8> {
    offered.clear();
    let mut keys: Vec<(Vec<u8>, String)> = Vec::new();
    let asked = typist(engine, ep).map(|(chan, turn)| {
        let terminal = format!("{}/{}", ep.tree_id, ep.handle);
        let theirs = chan.ask(&terminal, conn, &[REQUEST_IDENTITIES], Instant::now() + LIST_WAIT).and_then(|a| listed(&a)).unwrap_or_default();
        (chan, turn, theirs)
    });
    let vault = engine.db.get_agent_by_id(&ep.agent_id).map(|agent| engine.vault_ssh_keys(&agent)).unwrap_or_default();
    if let Some((chan, turn, theirs)) = asked {
        // (Someone else typed while their desktop answered, or while the vault's were found:
        // the first one's keys, their names and comments, aren't shown to what the second
        // runs. Nor where the first typed again since: their earlier turn's answer.)
        let still = typist(engine, ep).is_some_and(|(now, now_turn)| now.writer == chan.writer && now.generation == chan.generation && now_turn == turn);
        for (blob, comment) in theirs.into_iter().filter(|_| still) {
            if !offered.contains_key(&blob) {
                offered.insert(blob.clone(), Origin::Typist { writer: chan.writer.clone(), generation: chan.generation, turn });
                keys.push((blob, comment));
            }
        }
    }
    for (blob, comment, item_id) in vault {
        if !offered.contains_key(&blob) {
            offered.insert(blob.clone(), Origin::Vault { item_id });
            keys.push((blob, comment));
        }
    }
    let mut out = vec![IDENTITIES_ANSWER];
    out.extend_from_slice(&(keys.len() as u32).to_be_bytes());
    for (blob, comment) in keys {
        put(&mut out, &blob);
        put(&mut out, comment.as_bytes());
    }
    out
}

fn sign(engine: &ArmadaEngine, ep: &Endpoint, conn: u64, offered: &HashMap<Vec<u8>, Origin>, msg: &[u8]) -> Option<Vec<u8>> {
    let mut at = 1;
    let blob = take(msg, &mut at)?;
    let data = take(msg, &mut at)?;
    // (Its flags whole, and nothing after them: one cut short was read as none, which is
    // RSA's SHA-1.)
    let flags = u32::from_be_bytes(msg.get(at..)?.try_into().ok()?);
    match offered.get(blob)? {
        Origin::Typist { writer, generation, turn } => {
            let same = |(chan, now): &(Arc<crate::keys::KeysChannel>, u64)| chan.writer == *writer && chan.generation == *generation && now == turn;
            let (chan, _) = typist(engine, ep).filter(same)?;
            let terminal = format!("{}/{}", ep.tree_id, ep.handle);
            let answer = chan.ask(&terminal, conn, msg, Instant::now() + SIGN_WAIT)?;
            // (Someone else typed meanwhile: what was asked of the first is not used for the
            // second.)
            typist(engine, ep).filter(same)?;
            (answer.first() == Some(&SIGN_RESPONSE)).then_some(answer)
        }
        Origin::Vault { item_id } => {
            let signature =
                engine.vault_sign(&ep.agent_id, item_id, blob, data, flags).inspect_err(|why| tracing::info!(agent = %ep.handle, item = %item_id, "a vault key didn't sign: {why}")).ok()?;
            let mut out = vec![SIGN_RESPONSE];
            put(&mut out, &signature);
            Some(out)
        }
    }
}
