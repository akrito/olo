//! What's kept in step with the servers. A sync ([`sync_in`]) looks at
//! each of an account's mailboxes (read only: nothing is marked read by
//! looking): one whose UIDVALIDITY changed is read afresh; otherwise only
//! what came since its next UID was last seen is fetched (a summary
//! each: headers and first words, `imap::SUMMARY_BYTES`), and what's
//! kept has its flags asked again, which says what has gone too. What it
//! found is merged with what's kept as it is now, under the account's
//! lock (the app and its service may both be syncing): a message new to
//! what's kept is new to nobody else, so whoever keeps it first tells of
//! it ([`Synced::new`]). The newest [`KEEP_INBOX`] of the inbox are kept,
//! [`KEEP`] of the others.
//!
//! [`Live`]: an account kept in step on a thread of its own: everything
//! at first, then the inbox the moment the server says it changed (IDLE),
//! everything again every [`FULL_EVERY`], until it's stopped. A failed
//! connection is tried again later, a little longer each time.
//!
//! [`Worker`]: an account's other connection, for what's asked of it
//! now (a message read whole, a change made, a draft appended, a search
//! of the server), one at a time, each told back when it's done.

use std::{
    collections::HashMap,
    net::{Shutdown, TcpStream},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use crate::{
    Account, Auth, Session, auth_of,
    imap::{Fetched, Listed, SUMMARY_BYTES},
    mime,
    store::{Flags, Folder, Role, SUMMARY_VERSION, Store, Summary, key_of},
};

/// How many of a mailbox's newest messages are kept: the inbox's, and
/// every other's.
pub const KEEP_INBOX: u32 = 500;
pub const KEEP: u32 = 250;
/// The most mailboxes of an account kept.
pub const MOST_FOLDERS: usize = 40;
/// How often everything is looked at again while an account's watched
/// (IDLE tells only of the inbox).
pub const FULL_EVERY: Duration = Duration::from_secs(10 * 60);
/// A message that came longer ago than this isn't news (a sync after a
/// week away tells of none of it).
pub const NEWS: i64 = 30 * 60;

/// How a sync is going, for a progress line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub account: String,
    pub folder: String,
    pub done: usize,
    pub of: usize,
}

/// What a sync found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Synced {
    /// Messages new to what's kept, come to the inbox lately and unread:
    /// their keys and summaries (for a notification).
    pub new: Vec<(String, Summary)>,
    /// Something kept changed.
    pub changed: bool,
    /// Mailboxes that couldn't be looked at (their names and why): what's
    /// kept of them is as it was (said "updated", Sent and Trash stayed
    /// old: Astra's review).
    pub partial: Vec<(String, String)>,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// A message's summary, from what was fetched of it.
pub fn summary_of(f: &Fetched) -> Summary {
    let (m, truncated_mixed, fallback_size) = match f.header.as_deref() {
        Some(head) => {
            let body = f.body.as_deref().unwrap_or_default();
            let m = mime::read_parts(head, &body[..body.len().min(SUMMARY_BYTES)]);
            let truncated = body.len() > SUMMARY_BYTES && mime::kind_of_headers(head) == "multipart/mixed";
            (m, truncated, (head.len() + body.len()) as u32)
        }
        None => {
            let raw = f.body.as_deref().unwrap_or_default();
            let m = mime::read(raw);
            let truncated = f.size.is_some_and(|size| size as usize > raw.len()) && mime::kind(raw) == "multipart/mixed";
            (m, truncated, raw.len() as u32)
        }
    };
    from_mail(f, m, truncated_mixed, fallback_size)
}

fn from_mail(f: &Fetched, m: mime::Mail, truncated_mixed: bool, fallback_size: u32) -> Summary {
    let mut attachments = m.attachments.iter().filter(|a| !a.inline).count().min(u16::MAX as usize) as u16;
    // Show a clip for a mixed message only if more parts may follow.
    if attachments == 0 && truncated_mixed {
        attachments = 1;
    }
    Summary {
        uid: f.uid,
        id: m.id,
        in_reply_to: m.in_reply_to,
        references: m.references,
        from: m.from,
        to: m.to,
        cc: m.cc,
        reply_to: m.reply_to,
        subject: m.subject,
        date: m.date.or(f.internal.map(|t| t as i64)).unwrap_or(0),
        snippet: mime::snippet(&m.text, 180),
        flags: Flags::of(f.flags.as_deref().unwrap_or_default()),
        attachments,
        size: f.size.unwrap_or(fallback_size),
        thread: f.thread,
        gm_id: f.gm_id,
        version: SUMMARY_VERSION,
    }
}

/// The mailboxes to keep of what LIST said: those of a role, then the
/// person's own by name, [`MOST_FOLDERS`] at most; each with what was
/// last seen of it.
pub fn folders_of(listed: &[Listed], kept: &[Folder]) -> Vec<Folder> {
    let mut out: Vec<(bool, Folder)> = listed
        .iter()
        // (Gmail's Starred and Important: views of what's elsewhere.)
        .filter(|l| Role::of(&l.name, &l.flags) != Role::Virtual)
        .map(|l| {
            let role = Role::of(&l.name, &l.flags);
            let was = kept.iter().find(|k| k.name == l.name);
            (
                Role::said(&l.flags),
                Folder { name: l.name.clone(), role, delimiter: l.delimiter, validity: was.map_or(0, |w| w.validity), uid_next: was.map_or(0, |w| w.uid_next), exists: was.map_or(0, |w| w.exists) },
            )
        })
        .collect();
    // (A role the server said before one a name suggests: a folder of
    // the person's called "Bin" isn't the trash beside the server's own.)
    out.sort_by_key(|(said, f)| (f.role == Role::Other, f.role != Role::Inbox, !said, f.name.to_lowercase()));
    let mut out: Vec<Folder> = out.into_iter().map(|(_, f)| f).collect();
    // (Two of one role: the first is it, the rest the person's own.)
    let mut seen: Vec<Role> = Vec::new();
    for f in &mut out {
        if f.role != Role::Other && f.role != Role::Virtual {
            if seen.contains(&f.role) {
                f.role = Role::Other;
            } else {
                seen.push(f.role);
            }
        }
    }
    out.truncate(MOST_FOLDERS);
    out
}

/// Sync `account` now: signed in, every mailbox looked at, signed out.
/// Blocking: a worker's.
pub fn sync(account: &Account, store: &Store, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Synced, String> {
    let auth = auth_of(account)?;
    let mut s = Session::open(account, &auth)?;
    let r = sync_in(&mut s, account, store, None, cancel, progress);
    s.close();
    r
}

/// Sync with `s` signed in: every mailbox, or only those of `only`'s
/// roles (the inbox, when IDLE said it changed). It ends with the inbox
/// open (for IDLE).
pub fn sync_in(s: &mut Session, account: &Account, store: &Store, only: Option<&[Role]>, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Synced, String> {
    let id = account.id();
    // (Kept from another server, before the account was changed to this
    // one: let go of, not read as this server's. What this session
    // reaches is the server it opened, not what the list says now.)
    // Checked against what the account reaches now first: a session
    // opened before the account was moved never wipes the new server's
    // mail, or marks it as the old one's.
    let reach = s.reach().map(str::to_owned);
    if let Some(reach) = &reach {
        store.keep_reach(&id, reach, || crate::servers::reach(account))?;
    }
    // (The account moved to another server while this ran: nothing more
    // of this one's kept as the new one's.)
    let moved = |store: &Store| reach.as_deref().is_some_and(|r| !store.reach_is(&id, r));
    let kept_folders = store.folders(&id);
    let first = kept_folders.is_empty();
    let listed = only.is_none() || first;
    let folders: Vec<Folder> = if listed { folders_of(&s.list_all()?, &kept_folders) } else { kept_folders.clone() };
    let mut todo: Vec<usize> = (0..folders.len()).filter(|&i| folders[i].role != Role::Virtual && only.is_none_or(|o| o.contains(&folders[i].role))).collect();
    // (The inbox last: what came to it while the others were looked at
    // is seen, and IDLE waits on it from there.)
    todo.sort_by_key(|&i| folders[i].role == Role::Inbox);
    let mut out = Synced::default();
    for (n, &i) in todo.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if moved(store) {
            return Err(format!("{} moved to another server while it was read: what was read is let go of", account.address));
        }
        progress(Progress { account: id.clone(), folder: folders[i].shown(), done: n, of: todo.len() });
        sync_folder(s, account, store, &folders[i], first, &mut out)?;
    }
    // The mailboxes as listed now (each looked at has its numbers kept
    // with its messages, above; one not looked at as it's kept now:
    // another's pass may have moved it on); those gone, let go of.
    if listed {
        let _held = store.lock_at(&id, reach.as_deref())?;
        let current = store.folders(&id);
        for gone in current.iter().filter(|c| !folders.iter().any(|f| f.name == c.name)) {
            store.forget_folder(&id, &gone.name);
        }
        let next: Vec<Folder> = folders.iter().map(|f| current.iter().find(|c| c.name == f.name).map_or_else(|| f.clone(), |c| Folder { role: f.role, delimiter: f.delimiter, ..c.clone() })).collect();
        if next != current {
            store.save_folders(&id, &next).map_err(|e| e.to_string())?;
            out.changed = true;
        }
    }
    // The inbox open again, for IDLE: what came to it since it was looked
    // at (while the others were, or in the moment between) looked at now,
    // or IDLE would wait for the next to tell of it.
    for _ in 0..3 {
        // (Open already, as it's looked at last: asked nothing of (NOOP),
        // which tells of flags changed meanwhile; opened again, it didn't,
        // and IDLE waited ten minutes with them as they were: Astra's and
        // Neon's reviews.)
        let o = if s.is_open("INBOX") { s.noop_news()? } else { s.open_box("INBOX", true)? };
        let Some(inbox) = store.folders(&id).into_iter().find(|f| f.role == Role::Inbox) else { break };
        if cancel.load(Ordering::Relaxed) || (inbox.uid_next == o.uid_next && inbox.exists == o.exists && inbox.validity == o.validity && !o.news) {
            break;
        }
        sync_folder(s, account, store, &inbox, false, &mut out)?;
    }
    Ok(out)
}

/// Whether IMAP flags say a message is deleted (gone, as far as a list's
/// concerned, until the server takes it away).
fn deleted(flags: &[String]) -> bool {
    flags.iter().any(|f| f.eq_ignore_ascii_case("\\Deleted"))
}

fn usable_summary_fetch(m: &Fetched) -> bool {
    m.header.is_some() && !m.flags.as_deref().is_some_and(deleted)
}

/// Old identities of repaired rows, only for the duration of an
/// account-locked update. A corrected Message-ID can change the key
/// of another Gmail message with the same ID, even in another folder.
#[derive(Default)]
struct Repairs {
    previous: HashMap<u32, Summary>,
    read_as: Option<(u32, String)>,
}

impl Repairs {
    fn merge(&mut self, existing: &mut Summary, mut new: Summary) {
        // Sync already merged flags under the lock. A search reply
        // can predate a star or a read in another window.
        new.flags = existing.flags;
        new.gm_id = new.gm_id.or(existing.gm_id);
        new.thread = new.thread.or(existing.thread);
        if new.date == 0 {
            new.date = existing.date;
        }
        if new.size == 0 {
            new.size = existing.size;
        }
        let old = std::mem::replace(existing, new);
        if existing.id != old.id || existing.gm_id != old.gm_id {
            self.previous.insert(old.uid, old);
        }
    }

    fn keep_bodies(&self, store: &Store, id: &str, folder: &str, validity: u32, kept: &[Summary]) -> std::io::Result<()> {
        use crate::book::{letter_key, shared_ids};
        if self.previous.is_empty() {
            return Ok(());
        }
        let mut others = Vec::new();
        if kept.iter().any(|m| m.gm_id.is_some() && self.previous.contains_key(&m.uid)) {
            for f in store.folders(id).into_iter().filter(|f| f.name != folder) {
                let messages = store.summaries(id, &f.name);
                others.push((f, messages));
            }
        }
        let siblings = others.iter().flat_map(|(_, rows)| rows);
        let before = shared_ids(siblings.clone().chain(kept.iter().map(|m| self.previous.get(&m.uid).unwrap_or(m))));
        let after = shared_ids(siblings.chain(kept));
        let link = |name: &str, numbering, old: &Summary, new: &Summary| -> std::io::Result<()> {
            let from = match &self.read_as {
                Some((uid, key)) if folder == name && *uid == new.uid => key.clone(),
                _ => letter_key(id, old, name, numbering, &before),
            };
            let to = letter_key(id, new, name, numbering, &after);
            if from != to {
                store.link_body(id, &from, &to)?;
            }
            Ok(())
        };
        let changed = |m: &Summary| before.contains(&m.id) != after.contains(&m.id);
        for m in kept {
            if let Some(old) = self.previous.get(&m.uid) {
                link(folder, validity, old, m)?;
            } else if changed(m) {
                link(folder, validity, m, m)?;
            }
        }
        for (f, rows) in others {
            for m in rows.iter().filter(|m| changed(m)) {
                link(&f.name, f.validity, m, m)?;
            }
        }
        Ok(())
    }
}

fn merge_healed(now_kept: &mut [Summary], healed: &[Fetched]) -> Repairs {
    let mut repairs = Repairs::default();
    for fm in healed {
        if let Some(existing) = now_kept.iter_mut().find(|m| m.uid == fm.uid && m.needs_heal()) {
            repairs.merge(existing, summary_of(fm));
        }
    }
    repairs
}

/// One mailbox looked at with `s`, what's kept of it brought up to date:
/// what came since the last look's cursor (its UIDNEXT then); the flags
/// of what's kept (what's no longer there, gone); the newest again where
/// too few are left. Committed under the account's lock with its numbers
/// (a UIDVALIDITY never kept apart from the messages read for it), merged
/// with what's kept as it is now: a flag changed here since it was read
/// (the window marked it read meanwhile) stays, the server's taken only
/// where nothing here changed it.
fn sync_folder(s: &mut Session, account: &Account, store: &Store, f: &Folder, first: bool, out: &mut Synced) -> Result<(), String> {
    let id = account.id();
    let opened = match s.open_box(&f.name, true) {
        Ok(o) => o,
        // (The rest are still looked at; this one's said not to have
        // been, its old state kept: gone or refused alike, till a listing
        // says it's gone.)
        Err(e) => {
            tracing::info!("mail: {}: {} couldn’t be opened ({e})", account.address, f.name);
            out.partial.push((f.shown(), e));
            return Ok(());
        }
    };
    let was = store.folders(&id).into_iter().find(|k| k.name == f.name);
    let same = was.as_ref().is_some_and(|k| k.validity == opened.validity);
    let keep = if f.role == Role::Inbox { KEEP_INBOX } else { KEEP };
    let kept: Vec<Summary> = if same { store.summaries(&id, &f.name) } else { Vec::new() };
    let known_next = if same { was.as_ref().map_or(0, |k| k.uid_next) } else { 0 };
    // What came since the cursor: not since the highest UID kept, which a
    // move or a draft put here may have set past mail that came meanwhile
    // (asked from there, that mail was never seen). More than are kept
    // came (a week away): only the newest asked for.
    let mut fetched: Vec<Fetched> = if kept.is_empty() || known_next == 0 {
        s.newest(opened.exists, keep)?
    } else if opened.uid_next == 0 || opened.uid_next > known_next {
        if opened.uid_next.saturating_sub(known_next) > keep { s.newest(opened.exists, keep)? } else { s.summaries(&format!("{known_next}:*"))?.into_iter().filter(|m| m.uid >= known_next).collect() }
    } else {
        Vec::new()
    };
    // What's still there of what's kept, and its flags now.
    let uids: Vec<u32> = kept.iter().map(|m| m.uid).collect();
    let flags: Option<Vec<(u32, Vec<String>)>> = if uids.is_empty() {
        None
    } else if opened.exists == 0 {
        Some(Vec::new())
    } else {
        Some(s.fetch_items(true, &crate::imap::set_of(&uids), "UID FLAGS")?.into_iter().map(|m| (m.uid, m.flags.unwrap_or_default())).collect())
    };
    // Far fewer known than there are (within what's kept): most of what
    // was kept moved elsewhere, or one conversation would be all the
    // mailbox showed. Only what's missing read, the older end of what's
    // kept; and not for one message gone: the newest 500 read again
    // (6 MB) at every archive from a big inbox: Neon's review.
    let known = (flags.as_ref().map_or(0, Vec::len) + fetched.len()) as u32;
    let want = keep.min(opened.exists);
    if !kept.is_empty() && known < want.saturating_mul(3) / 4 {
        let last = opened.exists.saturating_sub(known);
        let first = opened.exists.saturating_sub(want).saturating_add(1);
        if first <= last {
            for m in s.older(first, last)? {
                if !uids.contains(&m.uid) && !fetched.iter().any(|x| x.uid == m.uid) {
                    fetched.push(m);
                }
            }
        }
    }
    let stale: Vec<u32> =
        if same { kept.iter().filter(|m| m.needs_heal() && flags.as_ref().is_some_and(|fl| fl.iter().any(|(u, f)| *u == m.uid && !deleted(f)))).map(|m| m.uid).collect() } else { Vec::new() };
    let mut healed: Vec<Fetched> = if stale.is_empty() { Vec::new() } else { s.summaries(&crate::imap::set_of(&stale))? };
    healed.retain(usable_summary_fetch);
    // (A message asked for whose words didn't come (a server's flags news
    // told in their place): not kept blank, and the cursor not moved past
    // it: read again next time.)
    let mut cursor = opened.uid_next;
    fetched.retain(|m| {
        let whole = m.header.is_some() || m.flags.as_deref().is_some_and(deleted);
        if !whole && m.uid >= known_next {
            cursor = cursor.min(m.uid);
        }
        whole
    });
    let _held = store.lock_at(&id, s.reach())?;
    // (Another pass (the service's, a refresh) committed this mailbox
    // since this one read it: its work is newer, kept; this pass's let go
    // of (merged over it, an empty start took its rows and cursor back:
    // Astra's review).)
    let now_was = store.folders(&id).into_iter().find(|k| k.name == f.name);
    if now_was.as_ref().map(|k| (k.validity, k.uid_next)) != was.as_ref().map(|k| (k.validity, k.uid_next)) {
        return Ok(());
    }
    let mut now_kept: Vec<Summary> = if same { store.summaries(&id, &f.name) } else { Vec::new() };
    let before = now_kept.clone();
    if let Some(flags) = &flags {
        now_kept.retain(|m| !uids.contains(&m.uid) || flags.iter().any(|(u, fl)| *u == m.uid && !deleted(fl)));
        for m in &mut now_kept {
            let Some((_, fl)) = flags.iter().find(|(u, _)| *u == m.uid) else { continue };
            let then = kept.iter().find(|k| k.uid == m.uid).map(|k| k.flags);
            if then.is_none_or(|then| then == m.flags) {
                m.flags = Flags::of(fl);
            }
        }
    }
    let repairs = merge_healed(&mut now_kept, &healed);
    let t = now();
    let mut shared: Option<std::collections::HashSet<String>> = None;
    for fm in &fetched {
        if now_kept.iter().any(|m| m.uid == fm.uid) || fm.flags.as_deref().is_some_and(deleted) {
            continue;
        }
        let sm = summary_of(fm);
        let lately = fm.internal.is_none_or(|at| t - at as i64 <= NEWS);
        if !first && f.role == Role::Inbox && !sm.flags.seen && lately {
            // (Keyed as the book keys it: one of Gmail's sharing its
            // Message-ID with another, by its Gmail id too, never the plain
            // key, the other's: Astra's and Neon's reviews. What's kept of
            // the account read only for such a one.)
            let key = if sm.gm_id.is_some() && !sm.id.is_empty() {
                let shared = shared.get_or_insert_with(|| {
                    let mut all: Vec<Summary> = store.folders(&id).iter().filter(|k| k.name != f.name).flat_map(|k| store.summaries(&id, &k.name)).collect();
                    all.extend(now_kept.iter().cloned());
                    all.extend(fetched.iter().map(summary_of));
                    crate::book::shared_ids(all.iter())
                });
                crate::book::letter_key(&id, &sm, &f.name, opened.validity, shared)
            } else {
                key_of(&id, &sm.id, &f.name, opened.validity, sm.uid)
            };
            out.new.push((key, sm.clone()));
        }
        // (A draft new here: saved again somewhere, maybe, under its old
        // Message-ID. Its words kept from before are another revision's,
        // let go of: shown beside the new one's snippet, for ever after a
        // restart: Neon's and Astra's reviews.)
        if sm.flags.draft && !sm.id.is_empty() {
            store.forget_body(&id, &key_of(&id, &sm.id, &f.name, opened.validity, sm.uid));
        }
        now_kept.push(sm);
    }
    now_kept.sort_by_key(|m| m.uid);
    if now_kept.len() > keep as usize {
        let extra = now_kept.len() - keep as usize;
        now_kept.drain(..extra);
    }
    if now_kept != before || !same {
        repairs.keep_bodies(store, &id, &f.name, opened.validity, &now_kept).map_err(|e| e.to_string())?;
        store.save_summaries(&id, &f.name, &now_kept).map_err(|e| e.to_string())?;
        out.changed = true;
    }
    let mut entries = store.folders(&id);
    let now_entry = Folder { validity: opened.validity, uid_next: cursor, exists: opened.exists, ..f.clone() };
    match entries.iter_mut().find(|k| k.name == f.name) {
        Some(k) if *k == now_entry => return Ok(()),
        Some(k) => *k = Folder { role: k.role, delimiter: k.delimiter, ..now_entry },
        None => entries.push(now_entry),
    }
    store.save_folders(&id, &entries).map_err(|e| e.to_string())?;
    out.changed = true;
    Ok(())
}

/// A change to make on an account's server. Every UID comes with the
/// UIDVALIDITY of its mailbox when it was read (0: not known): changed
/// since, the UID may name another message, and nothing is done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// A flag (`\Seen`, `\Flagged`, `\Answered`) set or cleared on
    /// messages of a mailbox.
    Flag { folder: String, validity: u32, uids: Vec<u32>, flag: String, on: bool },
    /// Messages moved (archived, to the trash, to a label) or copied.
    Move { from: String, validity: u32, uids: Vec<u32>, to: String, copy: bool },
    /// Messages found by Message-ID in `from` moved (or copied) to `to`:
    /// a move taken back, wherever the server numbered them (Gmail's
    /// archive taken back is a copy into the inbox: All Mail keeps it).
    MoveIds { from: String, ids: Vec<String>, to: String, copy: bool },
    /// Messages gone for good (from the trash).
    Delete { folder: String, validity: u32, uids: Vec<u32> },
}

/// What a change did: each message moved's UID and its new one, and the
/// UIDVALIDITY of where they went (0: not said). `moved_keys`: the
/// asker's own word on which letters those were (their keys, where they
/// went, their UID there, their Message-IDs), for taking the move back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Done {
    pub moved: Vec<(u32, u32)>,
    pub validity: u32,
    pub moved_keys: Vec<(String, String, u32, String)>,
}

/// The words of a change refused because its mailbox was renumbered.
pub const RENUMBERED: &str = "the mailbox changed on its server since it was read (it’s read again now): nothing was done";

/// `folder` opened with `s` (to change it, or read only), its
/// UIDVALIDITY what `validity` says (0: not known). Another: what's kept
/// of it let go of (read afresh at the next sync), and Err.
fn open_as_read(s: &mut Session, store: &Store, id: &str, folder: &str, validity: u32, read_only: bool) -> Result<crate::imap::Opened, String> {
    let opened = s.open_box(folder, read_only)?;
    // (Not known, on either side: a UID can't be trusted to name what it
    // named. Taken as "any", a UID kept was used on a renumbered mailbox:
    // Astra's review.)
    if validity == 0 || opened.validity == 0 {
        return Err(UNNUMBERED.into());
    }
    if opened.validity != validity {
        let _held = store.lock_at(id, s.reach())?;
        // (What's kept let go of only where it's still of the old
        // numbering: read already in the new one (another pass since),
        // it's right, and stays: Astra's review.)
        let mut entries = store.folders(id);
        if let Some(k) = entries.iter_mut().find(|k| k.name == folder && k.validity == validity) {
            store.forget_folder(id, folder);
            (k.validity, k.uid_next) = (0, 0);
            let _ = store.save_folders(id, &entries);
        }
        return Err(RENUMBERED.into());
    }
    Ok(opened)
}

/// The words of a change refused because its mailbox's numbering isn't
/// known (read again first).
pub const UNNUMBERED: &str = "the mailbox’s numbering isn’t known yet (it’s read again now): nothing was done";

/// Whether two summaries are one message (its Gmail id, else its
/// Message-ID).
fn same_message(a: &Summary, b: &Summary) -> bool {
    match (a.gm_id, b.gm_id) {
        (Some(x), Some(y)) => x == y,
        _ => !a.id.is_empty() && a.id == b.id,
    }
}

/// `act` made on the server with `s`, and what's kept changed to match
/// (so the app's other windows, its service and Deskbar see it at once).
pub fn act_in(s: &mut Session, account: &Account, store: &Store, act: &Act) -> Result<Done, String> {
    let id = account.id();
    // (Gmail's way of keeping mail, by its server's word: an IMAP
    // account may be on Gmail's servers too.)
    let gmail = account.provider == crate::Provider::Gmail || s.can("X-GM-EXT-1");
    match act {
        Act::Flag { folder, validity, uids, flag, on } => {
            open_as_read(s, store, &id, folder, *validity, false)?;
            s.store_flags(uids, *on, &[flag.as_str()])?;
            let _held = store.lock_at(&id, s.reach())?;
            let set = |m: &mut Summary| match flag.as_str() {
                "\\Seen" => m.flags.seen = *on,
                "\\Flagged" => m.flags.flagged = *on,
                "\\Answered" => m.flags.answered = *on,
                _ => {}
            };
            let mut kept = store.summaries(&id, folder);
            let changed: Vec<Summary> = kept.iter().filter(|m| uids.contains(&m.uid)).cloned().collect();
            kept.iter_mut().filter(|m| uids.contains(&m.uid)).for_each(set);
            store.save_summaries(&id, folder, &kept).map_err(|e| e.to_string())?;
            // (Gmail: one message, in every label it has, its flags the
            // same in each: the others kept so too. Left, a star taken
            // away came back from All Mail's copy.)
            if gmail {
                for other in store.folders(&id).iter().filter(|f| f.name != *folder) {
                    let mut there = store.summaries(&id, &other.name);
                    let mut touched = false;
                    for m in there.iter_mut().filter(|m| changed.iter().any(|c| same_message(c, m))) {
                        set(m);
                        touched = true;
                    }
                    if touched {
                        store.save_summaries(&id, &other.name, &there).map_err(|e| e.to_string())?;
                    }
                }
            }
            Ok(Done::default())
        }
        Act::Move { from, validity, uids, to, copy } => {
            open_as_read(s, store, &id, from, *validity, false)?;
            let moved = s.transfer(uids, to, !copy)?;
            keep_moved(store, s.reach(), account, from, *validity, to, uids, &moved, *copy)?;
            Ok(Done { moved: moved.map, validity: moved.validity, ..Done::default() })
        }
        Act::MoveIds { from, ids, to, copy } => {
            let opened = s.open_box(from, false)?;
            let mut uids = Vec::new();
            for mid in ids {
                let found = s.search(&format!("HEADER Message-ID {}", crate::quoted(&format!("<{mid}>"))))?;
                // (Each one message: more than one of the id there, which
                // was moved isn't known, and every one would go.)
                if found.len() > 1 {
                    return Err("more than one message there has its id: it’s left where it is".into());
                }
                uids.extend(found);
            }
            if uids.is_empty() {
                return Err("it isn’t where it was put any more".into());
            }
            let moved = s.transfer(&uids, to, !copy)?;
            keep_moved(store, s.reach(), account, from, opened.validity, to, &uids, &moved, *copy)?;
            Ok(Done { moved: moved.map, validity: moved.validity, ..Done::default() })
        }
        Act::Delete { folder, validity, uids } => {
            if uids.is_empty() {
                return Ok(Done::default());
            }
            // (Asked first, nothing changed if not: flagged deleted on a
            // server that can't take only these, they went from every
            // list and another program's EXPUNGE took them for good,
            // though Mail said it couldn't: Astra's review.)
            if !s.can("UIDPLUS") {
                return Err("this server can’t delete only these messages (it has no UIDPLUS): nothing was changed".into());
            }
            open_as_read(s, store, &id, folder, *validity, false)?;
            s.store_flags(uids, true, &["\\Deleted"])?;
            s.expunge(uids)?;
            let _held = store.lock_at(&id, s.reach())?;
            let mut kept = store.summaries(&id, folder);
            kept.retain(|m| !uids.contains(&m.uid));
            store.save_summaries(&id, folder, &kept).map_err(|e| e.to_string())?;
            Ok(Done::default())
        }
    }
}

/// A move kept: the messages gone from where they were (a copy stays),
/// and where the server said their new UIDs, there. Gmail's trash takes
/// a message from every label it had (as Gmail does): from what's kept
/// of each too, or it came back from All Mail's or a label's copy. Only
/// where what's kept of `from` is still in the numbering the move was
/// made in (`from_validity`): renumbered since by another pass, its UIDs
/// name other messages, one of which was put in the move's place: left
/// to the next sync (Astra's and Neon's reviews).
#[allow(clippy::too_many_arguments)]
fn keep_moved(store: &Store, reach: Option<&str>, account: &Account, from: &str, from_validity: u32, to: &str, uids: &[u32], moved: &crate::imap::Moved, copy: bool) -> Result<(), String> {
    let id = account.id();
    let _held = store.lock_at(&id, reach)?;
    let folders = store.folders(&id);
    if !folders.iter().any(|f| f.name == from && f.validity != 0 && f.validity == from_validity) {
        return Ok(());
    }
    let mut source = store.summaries(&id, from);
    let going: Vec<Summary> = source.iter().filter(|m| uids.contains(&m.uid)).cloned().collect();
    if !copy {
        source.retain(|m| !uids.contains(&m.uid));
        store.save_summaries(&id, from, &source).map_err(|e| e.to_string())?;
    }
    let to_trash = folders.iter().any(|f| f.name == to && f.role == Role::Trash);
    if account.provider == crate::Provider::Gmail && to_trash && !copy {
        for other in folders.iter().filter(|f| f.name != from && f.name != to) {
            let mut there = store.summaries(&id, &other.name);
            let n = there.len();
            there.retain(|m| !going.iter().any(|g| same_message(g, m)));
            if there.len() != n {
                store.save_summaries(&id, &other.name, &there).map_err(|e| e.to_string())?;
            }
        }
    }
    // (Into a mailbox kept, numbered as COPYUID says it's numbered (another
    // numbering's UID put in with this one's named another message:
    // Astra's review): Gmail's All Mail had it already, by its id.)
    if folders.iter().any(|f| f.name == to && f.validity != 0 && f.validity == moved.validity) {
        let mut there = store.summaries(&id, to);
        for m in going {
            let Some(&(_, new)) = moved.map.iter().find(|(old, _)| *old == m.uid) else { continue };
            // (The one message by its own id: another of Gmail's with the
            // same Message-ID went with it: Astra's and Neon's reviews.)
            there.retain(|t| t.uid != new && !same_message(&m, t));
            there.push(Summary { uid: new, ..m });
        }
        there.sort_by_key(|m| m.uid);
        store.save_summaries(&id, to, &there).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A message read whole before, kept on this computer: no server asked
/// (one can be read with no connection at all).
pub fn kept_body(account: &Account, store: &Store, reach: Option<&str>, key: &str) -> Option<Vec<u8>> {
    // (Read under the account's lock, and only while what's kept is
    // `reach`'s: never another version's bytes for the same key.)
    let _held = store.lock_at(&account.id(), reach).ok()?;
    store.body(&account.id(), key)
}

#[allow(clippy::too_many_arguments)]
fn heal_summary_from_raw(account: &Account, store: &Store, reach: Option<&str>, folder: &str, validity: u32, uid: u32, key: &str, raw: &[u8]) {
    let id = account.id();
    let new = from_mail(&Fetched { uid, ..Fetched::default() }, mime::read(raw), false, raw.len() as u32);
    let Ok(_held) = store.lock_at(&id, reach) else { return };
    if validity == 0 || !store.folders(&id).iter().any(|f| f.name == folder && f.validity == validity) {
        return;
    }
    let mut kept = store.summaries(&id, folder);
    let Some(existing) = kept.iter_mut().find(|s| s.uid == uid) else { return };
    let was = existing.clone();
    let mut repairs = Repairs::default();
    repairs.merge(existing, new);
    let changed = *existing != was;
    // The read may have started under a UID key before another
    // worker repaired the row. The body arrived under that old key.
    if key != key_of(&id, &existing.id, folder, validity, uid) {
        repairs.read_as = Some((uid, key.to_owned()));
        repairs.previous.entry(uid).or_insert(was);
    }
    if let Err(e) = repairs.keep_bodies(store, &id, folder, validity, &kept) {
        tracing::warn!("mail: could not keep the body under its new key ({e})");
    } else if changed && let Err(e) = store.save_summaries(&id, folder, &kept) {
        tracing::warn!("mail: could not keep the corrected summary ({e})");
    }
}

/// Message `uid` of `folder` (numbered as `validity` says, 0: not known)
/// read whole with `s` (kept for next time); `fresh`, from the server
/// whatever's kept.
#[allow(clippy::too_many_arguments)]
pub fn whole_in(s: &mut Session, account: &Account, store: &Store, folder: &str, validity: u32, uid: u32, key: &str, fresh: bool) -> Result<Vec<u8>, String> {
    if !fresh && let Some(raw) = kept_body(account, store, s.reach(), key) {
        heal_summary_from_raw(account, store, s.reach(), folder, validity, uid, key, &raw);
        return Ok(raw);
    }
    open_as_read(s, store, &account.id(), folder, validity, true)?;
    let raw = s.whole(uid)?;
    // (Kept only while the account's mail is kept as this server's.)
    if let Ok(_held) = store.lock_at(&account.id(), s.reach()) {
        let _ = store.save_body(&account.id(), key, &raw);
    }
    heal_summary_from_raw(account, store, s.reach(), folder, validity, uid, key, &raw);
    Ok(raw)
}

/// The server asked to search (its `criteria`, IMAP's keys): in the
/// mailbox `within`, or else the account's inbox, sent mail and where it
/// keeps everything (Gmail's All Mail, Fastmail's Archive). The newest
/// `most` found in each, kept beside what was synced, and said (its
/// mailbox and summary): what was found, whatever its words say where a
/// list can see them.
pub fn search_in(s: &mut Session, account: &Account, store: &Store, criteria: &str, most: usize, within: &[String]) -> Result<Vec<(String, u32, Summary)>, String> {
    let id = account.id();
    let folders = store.folders(&id);
    let mut out = Vec::new();
    for f in folders.iter().filter(|f| if within.is_empty() { matches!(f.role, Role::Inbox | Role::All | Role::Archive | Role::Sent) } else { within.contains(&f.name) }) {
        let Ok(opened) = s.open_box(&f.name, true) else { continue };
        if opened.validity == 0 {
            continue;
        }
        let mut uids = s.search(criteria)?;
        uids.sort_unstable();
        let newest: Vec<u32> = uids.into_iter().rev().take(most).collect();
        if newest.is_empty() {
            continue;
        }
        let found: Vec<Summary> = s.summaries(&crate::imap::set_of(&newest))?.iter().filter(|m| usable_summary_fetch(m)).map(summary_of).collect();
        let _held = store.lock_at(&id, s.reach())?;
        // (Kept only where what's kept is of the numbering it was found
        // in: renumbered between, a UID of the old one put in the new one
        // named another message: Astra's review.)
        if !store.folders(&id).iter().any(|k| k.name == f.name && k.validity == opened.validity) {
            continue;
        }
        let mut kept = store.summaries(&id, &f.name);
        let mut repairs = Repairs::default();
        for mut m in found {
            match kept.iter_mut().find(|k| k.uid == m.uid) {
                Some(existing) if existing.needs_heal() => {
                    repairs.merge(existing, m);
                    m = existing.clone();
                }
                Some(_) => {}
                None => kept.push(m.clone()),
            }
            out.push((f.name.clone(), opened.validity, m));
        }
        kept.sort_by_key(|m| m.uid);
        repairs.keep_bodies(store, &id, &f.name, opened.validity, &kept).map_err(|e| e.to_string())?;
        store.save_summaries(&id, &f.name, &kept).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// A draft's last copy on the server, to take out once its new one is
/// in: its UID, its mailbox's UIDVALIDITY then (renumbered since, it's
/// left: the UID may be another draft), and its key (its body as kept,
/// let go of: the new copy keeps the Message-ID).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Replacing {
    /// Its mailbox: the Drafts it was put in (another may be Drafts now,
    /// and the UID there another message: Astra's review).
    pub folder: String,
    pub uid: u32,
    pub validity: u32,
    pub key: String,
    /// The server it was put on ([`crate::store::OnServer::reach`]): let
    /// go of only there.
    pub reach: Option<String>,
}

/// `raw` put in the account's mailbox of `role` (a draft, a message
/// sent), and kept there; `replacing` (a draft's last copy) taken out.
/// Where it went: the mailbox, its UIDVALIDITY and the UID, where the
/// server says.
pub fn append_in(s: &mut Session, account: &Account, store: &Store, role: Role, raw: &[u8], flags: &[&str], replacing: Option<&Replacing>) -> Result<Option<crate::store::OnServer>, String> {
    let id = account.id();
    // (A server that files what it sends itself needs no Sent of Olo's
    // finding: nothing is put there.)
    if role == Role::Sent && sent_copy(account) == crate::SentCopy::ServerKeeps {
        return Ok(None);
    }
    let folder = store.folders(&id).into_iter().find(|f| f.role == role).map(|f| f.name).ok_or_else(|| format!("{} has no {role:?} mailbox", account.address))?;
    let mid = mime::read(raw).id;
    if role == Role::Sent {
        match server_filed(s, account, &folder, &mid) {
            Filed::No => {}
            Filed::Yes => return Ok(None),
            // (Sent couldn't be looked in: a copy put there might be its
            // second, so none is. Said in the log.)
            Filed::Unknown(e) => {
                tracing::warn!("mail: couldn’t look in {} for what was sent ({e}); no copy put there", account.address);
                return Ok(None);
            }
        }
    }
    let mut put = s.append(&folder, flags, raw)?;
    // (No APPENDUID: found by its Message-ID, where it's the only one of
    // it, so it's replaced, not put there again beside, at the next save:
    // Astra's review.)
    // (The copy it replaces, which has its Message-ID too, isn't the one:
    // taken for a second, nothing was found, and every save after put
    // another copy there: Astra's and Neon's reviews.)
    if put.is_none_or(|(validity, _)| validity == 0)
        && !mid.is_empty()
        && let Ok(opened) = s.open_box(&folder, true)
        && let Ok(found) = s.search(&format!("HEADER Message-ID {}", crate::quoted(&format!("<{mid}>"))))
        && let [uid] = found.iter().copied().filter(|&u| !replacing.is_some_and(|old| old.folder == folder && old.validity == opened.validity && old.uid == u)).collect::<Vec<_>>()[..]
    {
        put = Some((opened.validity, uid));
    }
    let mut gone = None;
    // (Only on the server it was put on: on one the account was moved to,
    // its numbers may be another's draft.)
    if let Some(old) = replacing.filter(|old| old.reach.as_deref() == s.reach()) {
        // (In its own mailbox, numbered as it was: else left.)
        let can = s.can("UIDPLUS");
        if can && open_as_read(s, store, &id, &old.folder, old.validity, false).is_ok() && s.store_flags(&[old.uid], true, &["\\Deleted"]).and_then(|()| s.expunge(&[old.uid])).is_ok() {
            gone = Some(old);
        }
    }
    let _held = store.lock_at(&id, s.reach())?;
    // (Its body here let go of only while what's kept is this server's.)
    if let Some(old) = replacing.filter(|old| old.reach.as_deref() == s.reach()) {
        store.forget_body(&id, &old.key);
    }
    let entries = store.folders(&id);
    if let Some(old) = gone {
        let mut there = store.summaries(&id, &old.folder);
        there.retain(|m| m.uid != old.uid);
        store.save_summaries(&id, &old.folder, &there).map_err(|e| e.to_string())?;
    }
    // (Kept in the numbering APPENDUID says it went into, only.)
    if let Some((validity, uid)) = put
        && validity != 0
        && entries.iter().any(|k| k.name == folder && k.validity == validity)
    {
        let mut kept = store.summaries(&id, &folder);
        let f = Fetched { uid, flags: Some(flags.iter().map(|f| f.to_string()).collect()), body: Some(raw.to_vec()), size: Some(raw.len() as u32), ..Fetched::default() };
        kept.retain(|m| m.uid != uid);
        kept.push(summary_of(&f));
        kept.sort_by_key(|m| m.uid);
        store.save_summaries(&id, &folder, &kept).map_err(|e| e.to_string())?;
    }
    Ok(put.filter(|(validity, _)| *validity != 0).map(|(validity, uid)| crate::store::OnServer {
        account: id.clone(),
        folder: folder.clone(),
        uid,
        validity,
        key: key_of(&id, &mid, &folder, validity, uid),
        reach: s.reach().map(str::to_owned),
    }))
}

/// Whether the server filed message `mid`, just sent, in Sent itself, so
/// no copy is to be put there. Gmail's servers do, Fastmail's don't. An
/// IMAP account's server may (Office 365, Yahoo): Mail looks in `sent`
/// for it, and where it isn't there yet, waits on Sent for the server to
/// say a message came (IDLE, or NOOP for a server without it:
/// [`Session::wait`]) and looks again, for [`FILED_WITHIN`] at most,
/// before a copy is put there ([`crate::SentCopy::Detect`]). SMTP's 250
/// comes before a server files its copy, so its absence at once says
/// nothing. The wait sleeps on the connection, not on a timer: what
/// ends it is the server's word, the time running out, or the
/// connection shut from another thread ([`Session::stopper`]), and then
/// the copy is put there. Blocking.
fn server_filed(s: &mut Session, account: &Account, sent: &str, mid: &str) -> Filed {
    match sent_copy(account) {
        crate::SentCopy::Append => Filed::No,
        crate::SentCopy::ServerKeeps => Filed::Yes,
        crate::SentCopy::Detect => {
            if mid.is_empty() {
                return Filed::No;
            }
            let wanted = format!("HEADER Message-ID {}", crate::quoted(&format!("<{mid}>")));
            let look = |s: &mut Session| -> Result<bool, String> {
                s.open_box(sent, true)?;
                Ok(!s.search(&wanted)?.is_empty())
            };
            let until = Instant::now() + FILED_WITHIN;
            loop {
                match look(s) {
                    Ok(true) => return Filed::Yes,
                    Ok(false) => {}
                    Err(e) => return Filed::Unknown(e),
                }
                // (Time up, or the connection gone: one last look, for a
                // copy filed while the wait began.)
                if !matches!(s.wait(until), Ok(true)) {
                    return match look(s) {
                        Ok(true) => Filed::Yes,
                        Ok(false) => Filed::No,
                        Err(e) => Filed::Unknown(e),
                    };
                }
            }
        }
    }
}

/// What Mail found of a message just sent in Sent.
enum Filed {
    /// The server filed it: no copy is put there.
    Yes,
    /// It isn't there: a copy is put there.
    No,
    /// Sent couldn't be opened or searched: not known.
    Unknown(String),
}

/// What becomes of a copy of what `account` sends.
fn sent_copy(account: &Account) -> crate::SentCopy {
    crate::servers::servers_of(account).map_or(crate::SentCopy::Append, |v| v.sent_copy)
}

/// How long Mail waits for a server to file a sent message in Sent
/// itself before it puts a copy there.
const FILED_WITHIN: Duration = Duration::from_secs(5);

/// Shared between a thread that works on an account and who stops it.
struct Stop {
    stopped: AtomicBool,
    /// Its connection, while it has one: shut to stop a wait.
    socket: Mutex<Option<TcpStream>>,
    /// Asked to look at everything again now.
    kicked: AtomicBool,
    nap: (Mutex<()>, Condvar),
}

impl Stop {
    fn new() -> Arc<Stop> {
        Arc::new(Stop { stopped: AtomicBool::new(false), socket: Mutex::new(None), kicked: AtomicBool::new(false), nap: (Mutex::new(()), Condvar::new()) })
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    fn hold(&self, s: &Session) {
        *self.socket.lock().unwrap_or_else(|e| e.into_inner()) = s.stopper();
    }

    fn shut(&self) {
        if let Some(s) = self.socket.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    /// Wait `for_` (woken early by a stop or a kick).
    fn nap(&self, for_: Duration) {
        let (lock, cv) = &self.nap;
        let held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = cv.wait_timeout_while(held, for_, |_| !self.stopped() && !self.kicked.load(Ordering::SeqCst));
    }

    /// A napper woken (after its flag's set). Told while holding the
    /// nap's lock: else a napper that had just looked at the flags and
    /// not yet slept missed it, and slept on, a kick or a stop unheard
    /// for up to fifteen minutes.
    fn wake(&self) {
        let _held = self.nap.0.lock().unwrap_or_else(|e| e.into_inner());
        self.nap.1.notify_all();
    }
}

/// What a [`Live`] account tells as it goes.
#[derive(Debug, Clone, PartialEq)]
pub enum Told {
    Progress(Progress),
    Synced(Synced),
    /// It couldn't (its words): tried again later.
    Failed(String),
}

/// An account kept in step on a thread of its own ("mail-live").
pub struct Live {
    stop: Arc<Stop>,
}

impl Live {
    /// Watch `account` where it reaches `reach` (as its starter read it,
    /// [`crate::servers::reach`]; None: no server of its own to check),
    /// keeping `store` in step, telling `told`. A session that opens
    /// anywhere else is let go of unused.
    pub fn start(account: Account, store: Store, reach: Option<String>, told: impl Fn(Told) + Send + 'static) -> Live {
        let stop = Stop::new();
        let st = stop.clone();
        let _ = std::thread::Builder::new().name("mail-live".into()).spawn(move || live(&account, &store, reach.as_deref(), &st, &told));
        Live { stop }
    }

    /// Everything looked at again now (Refresh).
    pub fn kick(&self) {
        self.stop.kicked.store(true, Ordering::SeqCst);
        self.stop.shut();
        self.stop.wake();
    }

    pub fn stop(&self) {
        self.stop.stopped.store(true, Ordering::SeqCst);
        self.stop.shut();
        self.stop.wake();
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop();
    }
}

fn live(account: &Account, store: &Store, reach: Option<&str>, stop: &Stop, told: &dyn Fn(Told)) {
    let mut wait = Duration::from_secs(20);
    let never = AtomicBool::new(false);
    while !stop.stopped() {
        stop.kicked.store(false, Ordering::SeqCst);
        let r = (|| -> Result<(), String> {
            let auth = auth_of(account)?;
            let mut s = Session::open(account, &auth)?;
            if s.reach() != reach {
                s.close();
                return Err(format!("{} was moved to another server: it’s watched there", account.address));
            }
            stop.hold(&s);
            if stop.stopped() {
                return Ok(());
            }
            let mut progress = |p: Progress| told(Told::Progress(p));
            told(Told::Synced(sync_in(&mut s, account, store, None, &never, &mut progress)?));
            wait = Duration::from_secs(20);
            let mut full = Instant::now();
            loop {
                if stop.stopped() || stop.kicked.load(Ordering::SeqCst) {
                    return Ok(());
                }
                let until = full + FULL_EVERY;
                let changed = s.changes(until)?;
                if stop.stopped() || stop.kicked.load(Ordering::SeqCst) {
                    return Ok(());
                }
                if Instant::now() >= until {
                    told(Told::Synced(sync_in(&mut s, account, store, None, &never, &mut progress)?));
                    full = Instant::now();
                } else if changed {
                    told(Told::Synced(sync_in(&mut s, account, store, Some(&[Role::Inbox]), &never, &mut progress)?));
                }
            }
        })();
        if stop.stopped() {
            break;
        }
        if stop.kicked.load(Ordering::SeqCst) {
            continue;
        }
        if let Err(e) = r {
            tracing::info!("mail: {}: {e}", account.address);
            told(Told::Failed(e));
            stop.nap(wait);
            wait = (wait * 2).min(Duration::from_secs(15 * 60));
        }
    }
}

/// A job's answer, told from the worker's thread.
pub type Reply<T> = Box<dyn FnOnce(Result<T, String>) + Send>;

/// What a [`Worker`] is asked.
pub enum Job {
    /// A message read whole (by its mailbox, that mailbox's UIDVALIDITY
    /// and its UID; its key, to keep it). `fresh`: from its server, not
    /// what's kept (a draft saved again: its words changed under the same
    /// Message-ID, so the same key).
    Whole {
        folder: String,
        validity: u32,
        uid: u32,
        key: String,
        fresh: bool,
        reply: Reply<Vec<u8>>,
    },
    Act {
        act: Act,
        reply: Reply<Done>,
    },
    /// The server searched (IMAP's keys), the newest found: in one
    /// mailbox, or the account's usual ones.
    /// The server searched: in the mailboxes `within` (none: the usual
    /// ones), what's found as (mailbox, its UIDVALIDITY, summary).
    Search {
        criteria: String,
        most: usize,
        within: Vec<String>,
        reply: Reply<Vec<(String, u32, Summary)>>,
    },
    /// A message put in a mailbox of a role.
    Append {
        role: Role,
        raw: Vec<u8>,
        flags: Vec<String>,
        replacing: Option<Replacing>,
        /// Only through this saved version of the account (its
        /// password's name in the keyring, [`Session::secret`]): a
        /// message sent through one isn't filed through another.
        through: Option<String>,
        reply: Reply<Option<crate::store::OnServer>>,
    },
    Sync {
        reply: Reply<Synced>,
    },
}

/// An account's connection for what's asked of it now, on a thread of
/// its own ("mail-work"), one job at a time.
pub struct Worker {
    tx: mpsc::Sender<Job>,
    stop: Arc<Stop>,
}

impl Worker {
    /// A worker for `account` where it reaches `reach` (as its starter
    /// read it, [`crate::servers::reach`]; None: no server of its own to
    /// check): its sessions, its answers and what it keeps are that
    /// server's, or none.
    pub fn start(account: Account, store: Store, reach: Option<String>) -> Worker {
        let (tx, rx) = mpsc::channel::<Job>();
        let stop = Stop::new();
        let st = stop.clone();
        let _ = std::thread::Builder::new().name("mail-work".into()).spawn(move || work(&account, &store, reach, &st, rx));
        Worker { tx, stop }
    }

    pub fn ask(&self, job: Job) {
        if let Err(mpsc::SendError(job)) = self.tx.send(job) {
            cancel(job);
        }
    }

    pub fn stop(&self) {
        self.stop.stopped.store(true, Ordering::SeqCst);
        self.stop.shut();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Whether an error says the connection was lost.
fn lost(e: &str) -> bool {
    e.contains("stopped answering") || e.contains("couldn’t write") || e.contains("closed") || e.contains("ended the connection")
}

/// A job not done, its asker told (the account's connection closed):
/// never left without an answer (a search waited for for ever, and no
/// other could start: Astra's and Neon's reviews).
fn cancel(job: Job) {
    let gone = || "the account’s connection has closed: nothing was done".to_owned();
    match job {
        Job::Whole { reply, .. } => reply(Err(gone())),
        Job::Act { reply, .. } => reply(Err(gone())),
        Job::Search { reply, .. } => reply(Err(gone())),
        Job::Append { reply, .. } => reply(Err(gone())),
        Job::Sync { reply } => reply(Err(gone())),
    }
}

/// `r`, where `account` still reaches what this worker began with
/// (`bound`); an Err where it was moved to another server since, so
/// nothing read from the last one is taken as the new one's.
fn still<T>(account: &Account, bound: &Option<String>, r: Result<T, String>) -> Result<T, String> {
    if crate::servers::reach(account) != *bound {
        return Err(format!("{} was moved to another server: asked again there", account.address));
    }
    r
}

fn work(account: &Account, store: &Store, bound: Option<String>, stop: &Stop, rx: mpsc::Receiver<Job>) {
    let mut session: Option<Session> = None;
    let never = AtomicBool::new(false);
    while let Ok(job) = rx.recv() {
        if stop.stopped() {
            cancel(job);
            for left in rx.try_iter() {
                cancel(left);
            }
            break;
        }
        // (Nothing asked of a version of the account saved over since:
        // its numbers may be another message's on the new one.)
        if crate::servers::reach(account) != bound {
            if let Some(s) = session.take() {
                s.close();
            }
            cancel(job);
            continue;
        }
        // (Signed in once, and again if the connection was lost. What
        // changes nothing is tried again on a new connection. A change is
        // made only on a connection just seen to answer (a NOOP first, on
        // one kept from before): lost while it was being made, it may have
        // been, so it isn't sent again (a draft or a copy made twice) but
        // said to be uncertain.)
        let run = |session: &mut Option<Session>, changes: bool, job: &mut dyn FnMut(&mut Session) -> Result<(), String>| -> Result<(), String> {
            for attempt in 0..2 {
                if let Some(s) = session.as_mut()
                    && changes
                    && s.noop().is_err()
                {
                    *session = None;
                }
                if session.is_none() {
                    let auth: Auth = auth_of(account)?;
                    let s = Session::open(account, &auth)?;
                    if s.reach() != bound.as_deref() {
                        s.close();
                        return Err(format!("{} was moved to another server: asked again there", account.address));
                    }
                    stop.hold(&s);
                    *session = Some(s);
                }
                // (Stopped while signing in: nothing changed now.)
                if changes && stop.stopped() {
                    return Err("the account’s connection has closed: nothing was done".into());
                }
                let Some(s) = session.as_mut() else { continue };
                let r = job(s);
                // (Out of step with the server (an answer refused part way):
                // never used again.)
                if s.broken() {
                    *session = None;
                }
                match r {
                    Ok(()) => return Ok(()),
                    Err(e) if lost(&e) && changes => {
                        *session = None;
                        return Err(format!("the connection was lost while it was being done ({e}): it may have been; look before doing it again"));
                    }
                    Err(e) if attempt == 0 && lost(&e) => *session = None,
                    Err(e) => return Err(e),
                }
            }
            Err("the server couldn’t be reached".into())
        };
        match job {
            Job::Whole { folder, validity, uid, key, fresh, reply } => {
                // (Kept here: no connection needed, none made. Asked
                // fresh, read past it, not let go of first: offline, it
                // was lost: Neon's review; the new read writes over it.)
                if !fresh && let Some(raw) = kept_body(account, store, bound.as_deref(), &key) {
                    heal_summary_from_raw(account, store, bound.as_deref(), &folder, validity, uid, &key, &raw);
                    reply(still(account, &bound, Ok(raw)));
                    continue;
                }
                let mut got = None;
                let r = run(&mut session, false, &mut |s| whole_in(s, account, store, &folder, validity, uid, &key, fresh).map(|raw| got = Some(raw)));
                reply(still(account, &bound, r.and_then(|()| got.ok_or_else(|| "nothing came".to_owned()))));
            }
            Job::Act { act, reply } => {
                let mut got = None;
                let r = run(&mut session, true, &mut |s| act_in(s, account, store, &act).map(|d| got = Some(d)));
                reply(still(account, &bound, r.map(|()| got.unwrap_or_default())));
            }
            Job::Search { criteria, most, within, reply } => {
                let mut got = None;
                let r = run(&mut session, false, &mut |s| search_in(s, account, store, &criteria, most, &within).map(|f| got = Some(f)));
                reply(still(account, &bound, r.map(|()| got.unwrap_or_default())));
            }
            Job::Append { role, raw, flags, replacing, through, reply } => {
                let mut got = None;
                let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
                let r = run(&mut session, true, &mut |s| {
                    if through.is_some() && s.secret() != through.as_deref() {
                        return Err(format!("{} was saved again with another password since: it isn’t put there", account.address));
                    }
                    append_in(s, account, store, role, &raw, &flags, replacing.as_ref()).map(|u| got = Some(u))
                });
                reply(still(account, &bound, r.map(|()| got.flatten())));
            }
            Job::Sync { reply } => {
                let mut got = None;
                let r = run(&mut session, false, &mut |s| sync_in(s, account, store, None, &never, &mut |_| {}).map(|x| got = Some(x)));
                reply(still(account, &bound, r.map(|()| got.unwrap_or_default())));
            }
        }
    }
    if let Some(s) = session {
        s.close();
    }
}

#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Provider;

    #[test]
    fn heal_summary_rejects_zero_validity() {
        let dir = test_dir::new("mail-zero-validity-");
        let store = Store::at(dir.path());
        let account = Account { provider: Provider::Fastmail, address: "zero@example.com".into() };
        let fid = account.id();
        store.save_folders(&fid, &[Folder { name: "INBOX".into(), role: Role::Inbox, delimiter: Some('/'), validity: 0, uid_next: 2, exists: 1 }]).unwrap();
        let before = Summary { uid: 1, size: 20_000, ..Summary::default() };
        store.save_summaries(&fid, "INBOX", std::slice::from_ref(&before)).unwrap();

        let raw = b"From: <a@example.com>\r\nSubject: Should not heal\r\nMessage-ID: <z@example.com>\r\n\r\nBody.\r\n";
        let key = key_of(&fid, "", "INBOX", 0, 1);
        heal_summary_from_raw(&account, &store, None, "INBOX", 0, 1, &key, raw);

        assert_eq!(store.summaries(&fid, "INBOX"), [before]);
    }

    #[test]
    fn heal_summary_uses_gmail_shared_id_key() {
        let dir = test_dir::new("mail-gmail-shared-id-");
        let store = Store::at(dir.path());
        let account = Account { provider: Provider::Gmail, address: "ada@example.com".into() };
        let fid = account.id();
        store.save_folders(&fid, &[Folder { name: "INBOX".into(), role: Role::Inbox, delimiter: Some('/'), validity: 1, uid_next: 3, exists: 2 }]).unwrap();
        let truncated = Summary { uid: 1, size: 20_000, gm_id: Some(100), ..Summary::default() };
        let other =
            Summary { uid: 2, id: "dup@example.com".into(), subject: "Other copy".into(), snippet: "Other".into(), size: 500, gm_id: Some(200), version: SUMMARY_VERSION, ..Summary::default() };
        store.save_summaries(&fid, "INBOX", &[truncated, other.clone()]).unwrap();

        let old_key = key_of(&fid, "", "INBOX", 1, 1);
        let raw = b"From: <a@example.com>\r\nSubject: First copy\r\nMessage-ID: <dup@example.com>\r\n\r\nHello.\r\n";
        store.save_body(&fid, &old_key, raw).unwrap();

        heal_summary_from_raw(&account, &store, None, "INBOX", 1, 1, &old_key, raw);

        let summaries = store.summaries(&fid, "INBOX");
        let healed = summaries.iter().find(|s| s.uid == 1).unwrap();
        assert_eq!(healed.id, "dup@example.com");
        let shared = crate::book::shared_ids(summaries.iter());
        let expected_key = crate::book::letter_key(&fid, healed, "INBOX", 1, &shared);
        let plain_key = key_of(&fid, "dup@example.com", "INBOX", 1, 1);
        assert_ne!(expected_key, plain_key);
        assert_eq!(store.body(&fid, &expected_key).as_deref(), Some(&raw[..]));
        assert_eq!(store.body(&fid, &plain_key), None);
    }

    #[test]
    fn usable_summary_fetch_filters_flags_only_and_deleted() {
        let flags_only = Fetched { uid: 1, flags: Some(vec!["\\Seen".into()]), ..Fetched::default() };
        assert!(!usable_summary_fetch(&flags_only));
        let deleted_fetch = Fetched { uid: 2, header: Some(b"Subject: Gone\r\n\r\n".to_vec()), flags: Some(vec!["\\Deleted".into()]), ..Fetched::default() };
        assert!(!usable_summary_fetch(&deleted_fetch));
        let header_only = Fetched { uid: 3, header: Some(b"Subject: Kept\r\n\r\n".to_vec()), ..Fetched::default() };
        assert!(usable_summary_fetch(&header_only));
    }

    #[test]
    fn merge_healed_skips_current_version_and_preserves_flags() {
        let mut kept = vec![
            Summary { uid: 1, id: "full@x".into(), subject: "Full".into(), snippet: "Full body".into(), attachments: 3, size: 30_000, version: SUMMARY_VERSION, ..Summary::default() },
            Summary { uid: 2, size: 30_000, flags: Flags { seen: true, flagged: true, ..Flags::default() }, ..Summary::default() },
            Summary { uid: 3, size: 30_000, flags: Flags { seen: true, ..Flags::default() }, ..Summary::default() },
        ];
        let healed = vec![
            Fetched { uid: 1, header: Some(b"Subject: Partial\r\nMessage-ID: <full@x>\r\n\r\n".to_vec()), body: Some(b"Partial".to_vec()), size: Some(30_000), ..Fetched::default() },
            Fetched {
                uid: 2,
                header: Some(b"From: <a@x>\r\nSubject: Two\r\nMessage-ID: <two@x>\r\n\r\n".to_vec()),
                body: Some(b"Hello two".to_vec()),
                flags: None,
                size: Some(30_000),
                ..Fetched::default()
            },
            Fetched {
                uid: 3,
                header: Some(b"From: <b@x>\r\nSubject: Three\r\nMessage-ID: <three@x>\r\n\r\n".to_vec()),
                body: Some(b"Hello three".to_vec()),
                flags: Some(vec![]),
                size: Some(30_000),
                ..Fetched::default()
            },
        ];
        merge_healed(&mut kept, &healed);

        assert_eq!(kept[0].subject, "Full");
        assert_eq!(kept[0].attachments, 3);

        assert_eq!(kept[1].subject, "Two");
        assert_eq!(kept[1].version, SUMMARY_VERSION);
        assert_eq!(kept[1].flags, Flags { seen: true, flagged: true, ..Flags::default() });

        assert_eq!(kept[2].subject, "Three");
        assert_eq!(kept[2].version, SUMMARY_VERSION);
        assert_eq!(kept[2].flags, Flags { seen: true, ..Flags::default() });
    }
}
